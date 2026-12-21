//! The Iced application shell: the welcome screen, the open project, and the
//! Immich connection overlay; the Immich tab's picker lives here too, since
//! it needs the connection.

mod about;
mod connection;
mod icon;
mod menu;
mod picker;
mod project_view;
mod session;
mod shortcuts;
mod taskbar;

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use iced::widget::{
    button, checkbox, column, container, operation, row, rule, scrollable, text, text_input,
};
use iced::{Element, Length, Subscription, Task, Theme};

use crate::immich::Asset;
use crate::import::{self, Imported};
use crate::project::{GalleryFile, Project, lock};
use crate::settings::Settings;
use connection::{Connected, ConnectionView};
use menu::{Command, Event};
use picker::PickerView;
use project_view::ProjectView;
use shortcuts::Shortcuts;

const WINDOW_SIZE: iced::Size = iced::Size::new(1200.0, 760.0);

/// How many assets to download at once during an import.
const IMPORT_CONCURRENCY: usize = 3;

/// How long to wait for the last project's drive before giving up at startup.
/// A disconnected network share can otherwise stall for a minute or more.
const REOPEN_TIMEOUT: Duration = Duration::from_secs(10);

pub fn run() -> iced::Result {
    iced::application(App::new, App::update_and_sync_menu, App::view)
        .title(App::title)
        .subscription(App::subscription)
        .theme(|_: &App| Theme::Light)
        .window(iced::window::Settings {
            size: WINDOW_SIZE,
            icon: icon::window_icon(),
            // We save and release the lock first; see `Message::CloseRequested`.
            exit_on_close_request: false,
            ..Default::default()
        })
        .run()
}

struct App {
    settings: Settings,
    immich: Option<Connected>,
    screen: Screen,
    overlay: Option<Overlay>,
    error: Option<String>,
    /// Saving failed on the last close request; the next one quits anyway.
    close_anyway: bool,
    /// The open project's Immich tab, made when first shown (it needs a
    /// connection). Kept while the project is open, so switching tabs keeps
    /// the album and selection.
    picker: Option<Box<PickerView>>,
    /// Logical window size, which the project view lays its grid out by.
    window_size: iced::Size,
}

enum Screen {
    Welcome {
        new_title: String,
        /// The gallery that was open last time, while it's being reopened or
        /// if it couldn't be.
        last: Option<LastProject>,
    },
    Project(Box<ProjectView>),
}

struct LastProject {
    path: PathBuf,
    /// Why it couldn't be opened; `None` while it's being checked.
    problem: Option<String>,
}

enum Overlay {
    Connection(ConnectionView),
    Settings { ask_before_removing: bool },
    About(about::About),
}

#[derive(Debug, Clone)]
enum Message {
    NewTitleChanged(String),
    CreateProject,
    CreateLocationPicked(Option<PathBuf>),
    OpenProject,
    OpenLocationPicked(Option<PathBuf>),
    ShowConnection,
    CloseOverlay,
    SavedConnection(Result<Connected, String>),
    /// Sent once at startup, when the event loop is running: sets the Dock
    /// icon and puts up the menu bar.
    Started,
    /// Windows: our window, for the menu bar, taskbar progress and closing
    /// when Windows asks (see [`menu::install`]).
    AttachMenu(isize),
    /// A menu item, or its shortcut.
    Menu(Command),
    /// The Settings pane's "Ask before removing pictures".
    AskBeforeRemoving(bool),
    NameFilesFromCaptions(bool),
    /// About: the open-source list's filter.
    AboutFilter(String),
    /// About: show or hide a package's license.
    AboutToggle(usize),
    /// The user closed the window.
    CloseRequested,
    /// A key press that no widget used (shortcuts).
    Key(iced::keyboard::Key, iced::keyboard::Modifiers),
    /// The held modifier keys changed (Shift/⌘-click selects more).
    Modifiers(iced::keyboard::Modifiers),
    Resized(iced::Size),
    /// The last project's folder was checked at startup (`Err` if unreachable).
    ReopenChecked(PathBuf, Result<(), String>),
    /// Open a project from the recent list (welcome screen or menu).
    OpenRecentProject(PathBuf),
    /// The recent project's folder was checked before opening it (`Err` if
    /// unreachable).
    RecentChecked(PathBuf, Result<(), String>),
    ProjectOpened(Result<(Project, GalleryFile), String>),
    ProjectCreated(Result<Project, String>),
    /// Try the last gallery again (its drive may be connected now).
    RetryReopen,
    /// Stop offering the last gallery.
    ForgetLastProject,
    Imported {
        folder: String,
        name: String,
        result: Result<Imported, String>,
    },
    DismissError,
    Project(project_view::Message),
    Connection(connection::Message),
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let settings = Settings::load();
        let saved_connection: Option<Task<Result<Connected, String>>>;
        #[cfg(not(test))]
        {
            saved_connection = connection::connect_saved(&settings);
        }
        #[cfg(test)]
        {
            saved_connection = None;
        }
        let task = saved_connection
            .map(|t| t.map(Message::SavedConnection))
            .unwrap_or_else(Task::none);
        let reopen = settings
            .last_project
            .clone()
            .map(reopen)
            .unwrap_or_else(Task::none);
        let task = Task::batch([Task::done(Message::Started), task, reopen]);
        let last = settings.last_project.clone().map(|path| LastProject {
            path,
            problem: None,
        });
        let app = Self {
            settings,
            immich: None,
            screen: Screen::Welcome {
                new_title: String::new(),
                last,
            },
            overlay: None,
            error: None,
            close_anyway: false,
            picker: None,
            window_size: WINDOW_SIZE,
        };
        (app, task)
    }

    fn title(&self) -> String {
        match &self.screen {
            Screen::Welcome { .. } => "Plakkard".into(),
            Screen::Project(v) => format!("{} — Plakkard", v.title()),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let close = iced::window::close_requests().map(|_| Message::CloseRequested);
        let resize = iced::window::resize_events().map(|(_, size)| Message::Resized(size));
        // Keys no widget used. (⌘1/⌘2 are taken earlier, by `Shortcuts`.)
        let keys = iced::keyboard::listen().filter_map(|event| match event {
            iced::keyboard::Event::KeyPressed { key, modifiers, .. } => {
                Some(Message::Key(key, modifiers))
            }
            iced::keyboard::Event::ModifiersChanged(m) => Some(Message::Modifiers(m)),
            _ => None,
        });
        let heartbeat = match &self.screen {
            Screen::Project(view) => {
                let interval = if view.retrying_picture_lock() {
                    Duration::from_secs(1)
                } else {
                    lock::HEARTBEAT_INTERVAL
                };
                Subscription::batch([
                    iced::time::every(interval)
                        .map(|_| Message::Project(project_view::Message::Tick)),
                    view.subscription().map(Message::Project),
                ])
            }
            Screen::Welcome { .. } => Subscription::none(),
        };
        let menu = menu::events().map(|e| match e {
            Event::Command(command) => Message::Menu(command),
            Event::OpenProject(path) => Message::OpenRecentProject(path),
        });
        Subscription::batch([close, resize, keys, heartbeat, menu])
    }

    fn update_and_sync_menu(&mut self, message: Message) -> Task<Message> {
        let task = self.update(message);
        menu::sync(self.menu_state());
        menu::sync_recent(&self.settings.recent_projects);
        task
    }

    fn menu_state(&self) -> menu::State {
        let state = match &self.screen {
            Screen::Project(view) => view.menu_state(),
            Screen::Welcome { .. } => menu::State::default(),
        };
        menu::State {
            blocked: state.blocked || self.overlay.is_some(),
            ..state
        }
    }

    fn command(&mut self, command: Command) -> Task<Message> {
        use project_view::{Message as P, Shortcut, Tab};
        if !menu::enabled(command, &self.menu_state()) {
            return Task::none();
        }
        match command {
            Command::Settings => {
                self.overlay = Some(Overlay::Settings {
                    ask_before_removing: !Settings::load().skip_remove_confirmation,
                });
                Task::none()
            }
            Command::About => {
                self.overlay = Some(Overlay::About(about::About::default()));
                Task::none()
            }
            Command::Quit => self.update(Message::CloseRequested),
            Command::NewProject => {
                if matches!(self.screen, Screen::Project(_)) {
                    return self.update_project(P::Close);
                }
                if !matches!(self.screen, Screen::Welcome { .. }) {
                    return Task::none(); // couldn't save; the error says so
                }
                operation::focus(new_title_id())
            }
            Command::OpenProject => self.update(Message::OpenProject),
            Command::CloseProject => self.update_project(P::Close),
            Command::ImmichConnection => self.update(Message::ShowConnection),
            Command::Immich => self.update_project(P::Shortcut(Shortcut::Tab(Tab::Immich))),
            Command::Organize => self.update_project(P::Shortcut(Shortcut::Tab(Tab::Organize))),
            Command::Captions => self.update_project(P::Shortcut(Shortcut::Tab(Tab::Captions))),
            Command::EditCaption => self.update_project(P::Shortcut(Shortcut::Caption)),
            Command::EditDescription => self.update_project(P::Shortcut(Shortcut::Description)),
            Command::MoveEarlier => self.update_project(P::MoveSelected(-1)),
            Command::MoveLater => self.update_project(P::MoveSelected(1)),
            Command::MoveToFolder => self.update_project(P::Shortcut(Shortcut::MoveToFolder)),
            Command::SortByDate => self.update_project(P::Shortcut(Shortcut::SortByDate)),
            Command::RenameFolder => self.update_project(P::Shortcut(Shortcut::RenameFolder)),
            Command::Remove => self.update_project(P::Remove),
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::DismissError => {
                self.error = None;
                self.close_anyway = false;
            }
            Message::Key(iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape), _)
                if matches!(
                    self.overlay,
                    Some(Overlay::Settings { .. } | Overlay::About(_))
                ) =>
            {
                self.overlay = None;
            }
            Message::Key(key, modifiers) => {
                // Shortcuts belong to the project screen, not to an open dialog.
                if self.overlay.is_none() && matches!(self.screen, Screen::Project(_)) {
                    return self.update_project(project_view::Message::Key(key, modifiers));
                }
            }
            Message::Modifiers(m) => {
                if matches!(self.screen, Screen::Project(_)) {
                    return self.update_project(project_view::Message::Modifiers(m));
                }
            }
            Message::Resized(size) => {
                self.window_size = size;
                if let Screen::Project(view) = &mut self.screen {
                    view.set_window_size(size);
                }
            }
            Message::CloseRequested => {
                if let Screen::Project(view) = &mut self.screen {
                    if view.is_saving() {
                        if let Some(task) = view.defer_quit() {
                            return task.map(Message::Project);
                        }
                    } else if !self.close_anyway
                        && let Some(task) = view.defer_quit()
                    {
                        return task.map(Message::Project);
                    }
                }
                // Drop the project before exiting: that releases the edit lock.
                // It stays remembered, so it reopens next time.
                self.screen = Screen::Welcome {
                    new_title: String::new(),
                    last: None,
                };
                return iced::exit();
            }
            Message::Started => {
                icon::set_dock_icon();
                return menu::install(Message::AttachMenu);
            }
            Message::AttachMenu(window) => {
                taskbar::set_window(window);
                session::close_when_asked(window);
                menu::attach(window);
            }
            Message::Menu(command) => return self.command(command),
            Message::AboutFilter(filter) => {
                if let Some(Overlay::About(about)) = &mut self.overlay {
                    about.filter = filter;
                }
            }
            Message::AboutToggle(i) => {
                if let Some(Overlay::About(about)) = &mut self.overlay {
                    about.open = (about.open != Some(i)).then_some(i);
                }
            }
            Message::AskBeforeRemoving(ask) => {
                match Settings::update(|s| s.skip_remove_confirmation = !ask) {
                    Ok(saved) => self.settings = saved,
                    Err(e) => {
                        self.error = Some(format!("Couldn't save the setting: {e}"));
                        return Task::none();
                    }
                }
                if let Some(Overlay::Settings {
                    ask_before_removing,
                }) = &mut self.overlay
                {
                    *ask_before_removing = ask;
                }
                if let Screen::Project(view) = &mut self.screen {
                    view.set_ask_before_removing(ask);
                }
            }

            Message::NameFilesFromCaptions(on) => {
                match Settings::update(|s| s.keep_file_names = !on) {
                    Ok(saved) => self.settings = saved,
                    Err(e) => {
                        self.error = Some(format!("Couldn't save the setting: {e}"));
                        return Task::none();
                    }
                }
                if let Screen::Project(view) = &mut self.screen {
                    view.set_name_files(on);
                }
            }

            Message::NewTitleChanged(t) => {
                if let Screen::Welcome { new_title, .. } = &mut self.screen {
                    *new_title = t;
                }
            }
            Message::CreateProject => {
                let Screen::Welcome { new_title, .. } = &self.screen else {
                    return Task::none();
                };
                let name = format!("{}.gallery", new_title.trim());
                return Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_title("Create gallery project")
                            .set_file_name(name)
                            .save_file()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    Message::CreateLocationPicked,
                );
            }
            Message::CreateLocationPicked(Some(path)) => {
                let Screen::Welcome { new_title, .. } = &self.screen else {
                    return Task::none();
                };
                let title = new_title.trim().to_string();
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            Project::create(&path, &title).map_err(|e| e.to_string())
                        })
                        .await
                        .map_err(|e| e.to_string())?
                    },
                    Message::ProjectCreated,
                );
            }
            Message::OpenProject => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Open gallery project")
                            .pick_folder()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    Message::OpenLocationPicked,
                );
            }
            Message::OpenLocationPicked(Some(path)) => return self.open_at(path),
            Message::CreateLocationPicked(None) | Message::OpenLocationPicked(None) => {}

            Message::ReopenChecked(path, result) => {
                // The user may have opened something else while we waited.
                if !matches!(self.screen, Screen::Welcome { .. }) {
                    return Task::none();
                }
                // Keep remembering it on failure: the drive may just not be
                // connected yet. The welcome screen offers to try again.
                match result {
                    Ok(()) => return self.open_at(path),
                    Err(e) => {
                        if let Screen::Welcome { last, .. } = &mut self.screen {
                            *last = Some(LastProject {
                                path,
                                problem: Some(e),
                            });
                        }
                    }
                }
            }
            Message::OpenRecentProject(path) => return open_recent(path),
            Message::ProjectOpened(result) => match result {
                Ok((project, persisted_gallery)) => {
                    return self.show_project(project, Some(persisted_gallery));
                }
                Err(e) => self.error = Some(e),
            },
            Message::ProjectCreated(result) => match result {
                Ok(project) => return self.show_project(project, None),
                Err(e) => self.error = Some(e),
            },
            Message::Project(project_view::Message::OpenAfterSave(path)) => {
                return self.open_at(path);
            }
            Message::Project(project_view::Message::QuitAfterSave) => {
                self.screen = Screen::Welcome {
                    new_title: String::new(),
                    last: None,
                };
                return iced::exit();
            }
            Message::RecentChecked(path, result) => match result {
                Ok(()) => return self.open_at(path),
                Err(e) => {
                    self.error = Some(format!("Couldn't open {}: {e}", path.display()));
                }
            },
            Message::RetryReopen => {
                if let Screen::Welcome {
                    last: Some(last), ..
                } = &mut self.screen
                {
                    last.problem = None;
                    return reopen(last.path.clone());
                }
            }
            Message::ForgetLastProject => {
                self.remember_project(None);
                if let Screen::Welcome { last, .. } = &mut self.screen {
                    *last = None;
                }
            }

            Message::SavedConnection(result) => match result {
                Ok(c) => {
                    self.immich = Some(c);
                    self.picker = None; // a new connection: start the tab afresh
                    return self.ensure_picker();
                }
                Err(e) => {
                    self.error = Some(format!(
                        "Couldn't connect to Immich with the saved settings: {e}"
                    ))
                }
            },
            Message::ShowConnection => {
                self.overlay = Some(Overlay::Connection(ConnectionView::new(
                    &self.settings,
                    self.immich.as_ref(),
                )));
            }
            Message::CloseOverlay => self.overlay = None,
            Message::Connection(msg) => {
                let Some(Overlay::Connection(view)) = &mut self.overlay else {
                    return Task::none();
                };
                let (task, event) = view.update(msg);
                let mut task = task.map(Message::Connection);
                if let connection::Event::Connected(c) = event {
                    self.settings.server_url = Some(c.client.server_url().to_string());
                    self.immich = Some(c);
                    self.picker = None;
                    task = Task::batch([task, self.ensure_picker()]);
                }
                return task;
            }

            Message::Imported {
                folder,
                name,
                result,
            } => {
                if let Screen::Project(view) = &mut self.screen {
                    if let Some(summary) = view.import_finished(&folder, name, result) {
                        self.error = Some(summary);
                    }
                    if let Some(picker) = &mut self.picker {
                        picker.set_in_gallery(view.asset_ids());
                    }
                    // Thumbnails for what just arrived.
                    let load = view.load_pictures().map(Message::Project);
                    let save = if view.importing() {
                        Task::none()
                    } else {
                        view.update(project_view::Message::Save)
                            .map(|task| task.map(Message::Project))
                            .unwrap_or_else(|e| {
                                self.error = Some(e);
                                Task::none()
                            })
                    };
                    return Task::batch([load, save]);
                }
            }

            Message::Project(msg) => return self.update_project(msg),
        }
        Task::none()
    }

    fn update_project(&mut self, msg: project_view::Message) -> Task<Message> {
        let Screen::Project(view) = &mut self.screen else {
            return Task::none();
        };
        match msg {
            project_view::Message::Close => {
                if let Some(task) = view.defer_close() {
                    return task.map(Message::Project);
                }
                // Closing on purpose means "don't bring this back next time".
                self.remember_project(None);
                // Dropping the view drops the lock, which releases it.
                self.screen = Screen::Welcome {
                    new_title: String::new(),
                    last: None,
                };
                self.overlay = None;
                self.picker = None;
            }
            project_view::Message::ImmichSettings => {
                return self.update(Message::ShowConnection);
            }
            project_view::Message::Picker(msg) => return self.update_picker(msg),
            msg => {
                let save_finished = matches!(&msg, project_view::Message::SaveFinished(_));
                let quitting_after_save = save_finished && view.will_quit_after_save();
                match view.update(msg) {
                    // Showing the Immich tab may need its picker made.
                    Ok(task) => {
                        if save_finished && !view.is_saving() && !view.needs_save() {
                            self.close_anyway = false;
                        }
                        return Task::batch([task.map(Message::Project), self.ensure_picker()]);
                    }
                    Err(e) => {
                        if quitting_after_save {
                            self.close_anyway = true;
                            self.error = Some(format!(
                                "Couldn't save your changes: {e}\n\
                                 Close the window again to quit without saving them."
                            ));
                        } else {
                            self.error = Some(e);
                        }
                    }
                }
            }
        }
        Task::none()
    }

    fn update_picker(&mut self, msg: picker::Message) -> Task<Message> {
        let Some(picker) = &mut self.picker else {
            return Task::none();
        };
        let (task, event) = picker.update(msg);
        let task = task.map(|m| Message::Project(project_view::Message::Picker(m)));
        let then = match event {
            picker::Event::None => Task::none(),
            picker::Event::Add(assets) => {
                picker.clear_selection();
                self.start_import(assets)
            }
            picker::Event::Destination(folder) => {
                self.update_project(project_view::Message::SelectFolder(folder))
            }
            picker::Event::ShowConnection => self.update(Message::ShowConnection),
        };
        Task::batch([task, then])
    }

    /// Makes the Immich tab's picker once that tab shows and there's a
    /// connection.
    fn ensure_picker(&mut self) -> Task<Message> {
        let (Screen::Project(view), Some(c), None) = (&self.screen, &self.immich, &self.picker)
        else {
            return Task::none();
        };
        if view.tab() != project_view::Tab::Immich {
            return Task::none();
        }
        let (picker, task) = PickerView::new(c.client.clone(), view.asset_ids());
        self.picker = Some(Box::new(picker));
        task.map(|m| Message::Project(project_view::Message::Picker(m)))
    }

    fn start_import(&mut self, assets: Vec<Asset>) -> Task<Message> {
        let (Screen::Project(view), Some(c)) = (&mut self.screen, &self.immich) else {
            return Task::none();
        };
        if assets.is_empty() || !view.editable() || view.importing() {
            return Task::none();
        }
        if let Err(e) = view.link_server(c.client.server_url()) {
            self.error = Some(e);
            return Task::none();
        }
        // Don't add the same Immich asset twice (e.g. when retrying a failed import).
        let existing = view.asset_ids();
        let (assets, skipped): (Vec<Asset>, Vec<Asset>) =
            assets.into_iter().partition(|a| !existing.contains(&a.id));
        let skipped = skipped.into_iter().map(|a| a.original_file_name).collect();
        if assets.is_empty() {
            view.begin_import(0, skipped);
            self.error = view.finish_import();
            return view
                .update(project_view::Message::Save)
                .map(|task| task.map(Message::Project))
                .unwrap_or_else(|e| {
                    self.error = Some(e);
                    Task::none()
                });
        }
        let import_transaction = match view.begin_import_transaction() {
            Ok(transaction) => std::sync::Arc::new(transaction),
            Err(error) => {
                self.error = Some(error);
                return Task::none();
            }
        };
        view.begin_import(assets.len(), skipped);

        let folder = view.current_folder().to_string();
        let dest_dir = view.project().path_of(&folder);
        let client = c.client.clone();
        let user = whoami::username().unwrap_or_else(|_| "unknown".into());

        let stream = futures_util::stream::iter(assets)
            .map(move |asset| {
                let client = client.clone();
                let dest_dir = dest_dir.clone();
                let user = user.clone();
                let transaction = import_transaction.clone();
                async move {
                    let result = import::import_asset(&client, &asset, &dest_dir, &user)
                        .await
                        .map_err(|e| e.to_string());
                    drop(transaction);
                    (asset.original_file_name, result)
                }
            })
            .buffered(IMPORT_CONCURRENCY);
        Task::run(stream, move |(name, result)| Message::Imported {
            folder: folder.clone(),
            name,
            result,
        })
    }

    /// Opens the project at `path`, saving the open project first (opening
    /// another project closes this one).
    fn open_at(&mut self, path: PathBuf) -> Task<Message> {
        if let Screen::Project(view) = &mut self.screen {
            if view.project().root == path {
                return Task::none(); // already open
            }
            if let Some(task) = view.defer_open(path.clone()) {
                return task.map(Message::Project);
            }
        }
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let _transaction = lock::ProjectLock::acquire(&path)
                        .map_err(|e| format!("Couldn't take the project lock: {e}"))?;
                    let (project, report) = Project::open(&path).map_err(|e| e.to_string())?;
                    if report.changed {
                        project
                            .save()
                            .map_err(|e| format!("Couldn't save reconciled gallery: {e}"))?;
                    }
                    let persisted = project.gallery.clone();
                    Ok((project, persisted))
                })
                .await
                .map_err(|e| e.to_string())?
            },
            Message::ProjectOpened,
        )
    }

    fn show_project(
        &mut self,
        project: Project,
        persisted_gallery: Option<GalleryFile>,
    ) -> Task<Message> {
        self.remember_project(Some(&project.root));
        self.picker = None;
        let (mut view, error) = ProjectView::new(project);
        view.set_window_size(self.window_size);
        if let Some(gallery) = persisted_gallery {
            view.set_saved_gallery(gallery);
        }
        let task = view
            .update(project_view::Message::Save)
            .map(|task| task.map(Message::Project))
            .unwrap_or_else(|e| {
                self.error = Some(e);
                Task::none()
            });
        self.error = error;
        self.screen = Screen::Project(Box::new(view));
        task
    }

    /// Saves which project to reopen at the next startup, and remembers it in
    /// the recent-projects list. Failing to save this is not worth interrupting
    /// the user for.
    fn remember_project(&mut self, root: Option<&Path>) {
        let root = root.map(Path::to_path_buf);
        match Settings::update(|s| {
            s.last_project = root;
            let root = s.last_project.clone();
            if let Some(root) = root {
                s.remember_recent(&root);
            }
        }) {
            Ok(saved) => self.settings = saved,
            Err(e) => eprintln!("couldn't remember the open project: {e}"),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let body: Element<'_, Message> = match &self.overlay {
            Some(Overlay::Connection(v)) => container(
                column![
                    v.view().map(Message::Connection),
                    button("Done")
                        .style(button::secondary)
                        .on_press(Message::CloseOverlay),
                ]
                .spacing(16),
            )
            .padding(24)
            .center_x(Length::Fill)
            .into(),
            Some(Overlay::Settings {
                ask_before_removing,
            }) => settings_pane(
                *ask_before_removing,
                !self.settings.keep_file_names,
                self.immich.as_ref(),
            ),
            Some(Overlay::About(state)) => about::view(state),
            None => match &self.screen {
                Screen::Welcome { new_title, last } => welcome(
                    new_title,
                    last.as_ref(),
                    self.immich.as_ref(),
                    &self.settings.recent_projects,
                ),
                Screen::Project(v) => {
                    let picker = self
                        .picker
                        .as_ref()
                        .filter(|_| v.tab() == project_view::Tab::Immich)
                        .map(|p| {
                            let (folders, current) = v.folder_choices();
                            p.view(folders, current, v.editable() && !v.importing())
                        });
                    v.view(self.immich.is_some(), picker).map(Message::Project)
                }
            },
        };
        // App-wide ⌘-keys, before text fields can type them. (On macOS the
        // menu bar takes them first; this is for Windows.)
        let body: Element<'_, Message> =
            Shortcuts::new(body, |key, m| menu::shortcut(key, m).map(Message::Menu)).into();
        match &self.error {
            None => body,
            Some(e) => column![
                container(
                    row![
                        scrollable(text(e))
                            .height(Length::Shrink)
                            .width(Length::Fill),
                        button("Dismiss").on_press(Message::DismissError)
                    ]
                    .spacing(12)
                )
                .padding(10)
                .max_height(160)
                .style(container::danger)
                .width(Length::Fill),
                body
            ]
            .into(),
        }
    }
}

/// Checks that the gallery at `path` can be reached, then opens it.
fn reopen(path: PathBuf) -> Task<Message> {
    Task::perform(check_reachable(path.clone()), move |r| {
        Message::ReopenChecked(path.clone(), r)
    })
}

/// Checks that a recent project can be reached, then opens it. The check
/// keeps a disconnected network share from stalling the app (see `reopen`).
fn open_recent(path: PathBuf) -> Task<Message> {
    Task::perform(check_reachable(path.clone()), move |r| {
        Message::RecentChecked(path, r)
    })
}

/// How a project is named in lists and menus: its folder's name
/// ("Trip.gallery"), or the whole path if there isn't one.
pub(crate) fn project_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The last gallery, while it's reopened or when it couldn't be.
fn last_project(last: &LastProject) -> Element<'_, Message> {
    let name = project_name(&last.path);
    let Some(problem) = &last.problem else {
        return text(format!("Opening {name}…"))
            .size(14)
            .style(text::secondary)
            .into();
    };
    container(
        column![
            text(format!("Couldn't open your last gallery, {name}")).size(16),
            text(format!("{}: {problem}.", last.path.display())).size(12),
            text(
                "If it's on a network drive, connect to the drive (in Finder, or \
                 File Explorer on Windows), then try again.",
            )
            .size(12),
            row![
                button("Try again").on_press(Message::RetryReopen),
                button("Forget it")
                    .style(button::secondary)
                    .on_press(Message::ForgetLastProject),
            ]
            .spacing(8),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::Fill)
    .style(container::bordered_box)
    .into()
}

/// One entry in the welcome screen's recent-projects list: the project's
/// name, with where it lives alongside.
fn recent_project(path: &Path) -> Element<'static, Message> {
    let parent = path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    row![
        button(text(project_name(path)).size(14))
            .style(button::text)
            .on_press(Message::OpenRecentProject(path.to_path_buf())),
        text(parent).size(12).style(text::secondary),
    ]
    .spacing(8)
    .align_y(iced::Center)
    .into()
}

fn welcome<'a>(
    new_title: &'a str,
    last: Option<&'a LastProject>,
    immich: Option<&'a Connected>,
    recent: &'a [PathBuf],
) -> Element<'a, Message> {
    let can_create = !new_title.trim().is_empty();
    let connection = match immich {
        Some(c) => c.describe(),
        None => "Not connected to Immich.".into(),
    };
    let mut page = column![text("Plakkard").size(28)]
        .spacing(14)
        .max_width(560);
    if let Some(last) = last {
        page = page.push(last_project(last));
    }
    let mut page = page
        .push(text("Open a gallery project, or create a new one.").size(14))
        .push(button("Open project…").on_press(Message::OpenProject));
    if !recent.is_empty() {
        let mut list = column![text("Recent projects").size(18)].spacing(6);
        for path in recent {
            list = list.push(recent_project(path));
        }
        page = page.push(rule::horizontal(1)).push(list);
    }
    let page = page
        .push(rule::horizontal(1))
        .push(text("New project").size(18))
        .push(
            row![
                text_input("Gallery title", new_title)
                    .id(new_title_id())
                    .on_input(Message::NewTitleChanged)
                    .on_submit_maybe(can_create.then_some(Message::CreateProject))
                    .width(320),
                button("Create…").on_press_maybe(can_create.then_some(Message::CreateProject)),
            ]
            .spacing(8),
        )
        .push(rule::horizontal(1))
        .push(
            row![
                text(connection).size(13).width(Length::Fill),
                button("Immich connection…")
                    .style(button::secondary)
                    .on_press(Message::ShowConnection),
            ]
            .spacing(8)
            .align_y(iced::Center),
        );
    container(page).center(Length::Fill).into()
}

fn new_title_id() -> iced::widget::Id {
    iced::widget::Id::new("new-title")
}

fn settings_pane(
    ask_before_removing: bool,
    name_files: bool,
    immich: Option<&Connected>,
) -> Element<'_, Message> {
    let connection = match immich {
        Some(c) => c.describe(),
        None => "Not connected to Immich.".into(),
    };
    container(
        column![
            text("Settings").size(24),
            text("Removing pictures").size(16),
            checkbox(ask_before_removing)
                .label("Ask before removing pictures")
                .on_toggle(Message::AskBeforeRemoving),
            text(format!(
                "Removed pictures are moved to the hidden “{}” folder inside the project, \
                 not deleted.",
                crate::project::REMOVED_DIR
            ))
            .size(12),
            rule::horizontal(1),
            text("File names").size(16),
            checkbox(name_files)
                .label("Name files after their captions")
                .on_toggle(Message::NameFilesFromCaptions),
            text(
                "When a picture is saved, its file is renamed to the day it was taken and \
                 its caption, made safe for web addresses: “Sunset at the lake” taken on \
                 4 July 2026 becomes 2026-07-04-sunset-at-the-lake.jpg. Pictures in a folder \
                 with the same caption are numbered (-2, -3…). Without a caption, the name \
                 it came with is used.",
            )
            .size(12),
            rule::horizontal(1),
            text("Immich").size(16),
            row![
                text(connection).size(13).width(Length::Fill),
                button("Immich connection…")
                    .style(button::secondary)
                    .on_press(Message::ShowConnection),
            ]
            .spacing(8)
            .align_y(iced::Center),
            rule::horizontal(1),
            row![
                text(format!("Plakkard {}", about::version()))
                    .size(13)
                    .width(Length::Fill),
                button("About Plakkard…")
                    .style(button::secondary)
                    .on_press(Message::Menu(Command::About)),
            ]
            .spacing(8)
            .align_y(iced::Center),
            rule::horizontal(1),
            button("Done").on_press(Message::CloseOverlay),
        ]
        .spacing(14)
        .max_width(560),
    )
    .padding(24)
    .center_x(Length::Fill)
    .into()
}

/// Checks that a project folder can be reached, without hanging on a
/// disconnected network drive.
async fn check_reachable(path: PathBuf) -> Result<(), String> {
    let gallery = path.join(crate::project::GALLERY_FILE);
    match tokio::time::timeout(REOPEN_TIMEOUT, tokio::fs::metadata(&gallery)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("it isn't there any more (or its drive isn't connected)".into())
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("its drive didn't respond".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reachable_only_when_the_gallery_file_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        Project::create(&root, "Trip").unwrap();
        assert_eq!(check_reachable(root.clone()).await, Ok(()));

        let err = check_reachable(dir.path().join("Gone.gallery"))
            .await
            .unwrap_err();
        assert!(err.contains("isn't there"), "{err}");
    }

    #[test]
    fn a_missing_last_gallery_can_be_tried_again() {
        let (mut app, _) = App::new();
        let path = PathBuf::from("/Volumes/Gone/Trip.gallery");
        app.screen = Screen::Welcome {
            new_title: String::new(),
            last: Some(LastProject {
                path: path.clone(),
                problem: None,
            }),
        };
        let problem = |app: &App| match &app.screen {
            Screen::Welcome { last: Some(l), .. } => Some(l.problem.clone()),
            _ => None,
        };
        let _ = app.update(Message::ReopenChecked(
            path.clone(),
            Err("not there".into()),
        ));
        assert_eq!(problem(&app), Some(Some("not there".to_string())));
        // Not as an error banner: on the welcome screen, with Try again.
        assert_eq!(app.error, None);
        let _ = app.update(Message::RetryReopen);
        assert_eq!(problem(&app), Some(None));
    }

    #[test]
    fn a_recent_project_that_cant_be_reached_shows_an_error() {
        let (mut app, _) = App::new();
        let path = PathBuf::from("/Volumes/Gone/Trip.gallery");
        let _ = app.update(Message::RecentChecked(
            path,
            Err("its drive didn't respond".into()),
        ));
        let err = app.error.as_deref().unwrap_or_default();
        assert!(err.contains("Trip.gallery"), "{err}");
        assert!(err.contains("didn't respond"), "{err}");
    }
}

//! The native menu bar: the app menu bar on macOS, a menu bar in the window
//! on Windows (none elsewhere). Every item is a [`Command`]; the app decides
//! what each one does and when it is available ([`enabled`]), so the menu and
//! the keyboard shortcuts behind it always agree.
//!
//! On macOS the menu takes its shortcuts before the window sees them. On
//! Windows the menu only shows them; the same keys reach the app as ordinary
//! key presses, which [`shortcut`] turns into the same commands.
//!
//! The File menu's "Recent Projects" submenu is rebuilt whenever the list of
//! recent projects changes ([`sync_recent`]); its items arrive as
//! [`Event::OpenProject`].

use std::path::{Path, PathBuf};

use iced::keyboard::{Key, Modifiers};

/// What the user chose from the menu bar.
#[derive(Debug, Clone)]
pub enum Event {
    /// A fixed menu item, or its shortcut.
    Command(Command),
    /// A project from the "Recent Projects" submenu.
    OpenProject(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    About,
    Settings,
    Quit,
    NewProject,
    OpenProject,
    CloseProject,
    ImmichConnection,
    Organize,
    Captions,
    Immich,
    EditCaption,
    EditDescription,
    MoveEarlier,
    MoveLater,
    MoveToFolder,
    SortByDate,
    RenameFolder,
    Remove,
}

impl Command {
    const ALL: [Command; 18] = [
        Command::About,
        Command::Settings,
        Command::Quit,
        Command::NewProject,
        Command::OpenProject,
        Command::CloseProject,
        Command::ImmichConnection,
        Command::Organize,
        Command::Captions,
        Command::Immich,
        Command::EditCaption,
        Command::EditDescription,
        Command::MoveEarlier,
        Command::MoveLater,
        Command::MoveToFolder,
        Command::SortByDate,
        Command::RenameFolder,
        Command::Remove,
    ];

    /// The menu item's id.
    fn id(self) -> String {
        format!("{self:?}")
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }
}

/// The id prefix for the "Recent Projects" submenu's items. The rest of the
/// id is the project's path, so an item always names the project it opens.
const RECENT_PREFIX: &str = "Recent:";

fn recent_id(path: &Path) -> String {
    format!("{RECENT_PREFIX}{}", path.display())
}

/// The project's path from a "Recent Projects" item's id, if that's what it
/// is. Only the first colon is the prefix's: Windows paths contain more.
fn recent_path(id: &str) -> Option<PathBuf> {
    id.strip_prefix(RECENT_PREFIX).map(PathBuf::from)
}

/// What the app is doing, as far as the menu cares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct State {
    /// A dialog or a full-window pane (settings, picker, connection, the
    /// remove question) is open: only it takes input.
    pub blocked: bool,
    pub project_open: bool,
    /// The project is open for editing (we hold its lock).
    pub editable: bool,
    pub can_move_earlier: bool,
    pub can_move_later: bool,
    /// Pictures are selected (and can be removed).
    pub can_remove: bool,
    /// Pictures or folders are selected (and can be moved to a folder).
    pub can_file: bool,
    /// The folder has pictures to sort.
    pub can_sort: bool,
    /// A folder is selected or shown (not the gallery itself).
    pub can_rename: bool,
}

/// Whether `command` can run now. Commands that aren't are greyed out in the
/// menu, and their keys do nothing.
pub fn enabled(command: Command, s: &State) -> bool {
    use Command::*;
    let project = s.project_open && !s.blocked;
    match command {
        Quit => true,
        // From Settings too, which is a pane of its own.
        About => true,
        Settings | NewProject | OpenProject | ImmichConnection => !s.blocked,
        CloseProject | Organize | Captions | Immich | EditCaption | EditDescription => project,
        MoveEarlier => project && s.can_move_earlier,
        MoveLater => project && s.can_move_later,
        Remove => project && s.can_remove,
        MoveToFolder => project && s.can_file,
        SortByDate => project && s.can_sort,
        RenameFolder => project && s.can_rename,
    }
}

/// The app-wide ⌘-keys (⌘ is Ctrl on Windows). The project's own keys
/// (⌘1/⌘2/⌘3/⌘E/⌘D/⌘R/⇧⌘M/⇧⌘D) are taken by the project view.
pub fn shortcut(key: &Key, m: Modifiers) -> Option<Command> {
    if !m.command() || m.alt() {
        return None;
    }
    let Key::Character(c) = key.as_ref() else {
        return None;
    };
    match (c.to_lowercase().as_str(), m.shift()) {
        (",", false) => Some(Command::Settings),
        ("n", false) => Some(Command::NewProject),
        ("o", false) => Some(Command::OpenProject),
        ("w", false) => Some(Command::CloseProject),
        ("q", false) if cfg!(target_os = "macos") => Some(Command::Quit),
        _ => None,
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use native::{attach, events, install, sync, sync_recent};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use none::{attach, events, install, sync, sync_recent};

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;

    use iced::futures::{SinkExt, Stream, StreamExt};
    use iced::{Subscription, Task};
    use muda::accelerator::{Accelerator, CMD_OR_CTRL, Code, Modifiers};
    use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    use super::{Command, Event, State, enabled, recent_id, recent_path};
    use crate::app::project_name;

    struct Installed {
        // Kept alive for as long as the app runs.
        _menu: Menu,
        items: HashMap<Command, MenuItem>,
        state: Option<State>,
        /// The "Recent Projects" submenu and its items, rebuilt whenever the
        /// list of recent projects changes.
        recent: Submenu,
        recent_paths: Vec<PathBuf>,
        recent_items: Vec<MenuItem>,
    }

    thread_local! {
        // Menus live on the main thread, like the app's update and view.
        static MENU: RefCell<Option<Installed>> = const { RefCell::new(None) };
    }

    fn item(
        items: &mut HashMap<Command, MenuItem>,
        command: Command,
        text: &str,
        key: Option<(Modifiers, Code)>,
    ) -> MenuItem {
        let accelerator = key.map(|(m, code)| Accelerator::new(m, code));
        let item = MenuItem::with_id(command.id(), text, false, accelerator);
        items.insert(command, item.clone());
        item
    }

    fn build() -> Result<(Menu, HashMap<Command, MenuItem>, Submenu), muda::Error> {
        let mut items = HashMap::new();
        let i = &mut items;
        let cmd = CMD_OR_CTRL;
        let sep = PredefinedMenuItem::separator;
        let menu = Menu::new();

        // "&" marks the Alt-key letter on Windows (Alt+F opens File, then N
        // is New Project…); macOS leaves it out.
        let settings = item(i, Command::Settings, "&Settings…", Some((cmd, Code::Comma)));
        // Our own pane (with the open-source licenses), not the system's.
        let about = item(i, Command::About, "&About Plakkard", None);

        #[cfg(target_os = "macos")]
        {
            let quit = item(i, Command::Quit, "Quit Plakkard", Some((cmd, Code::KeyQ)));
            menu.append(&Submenu::with_items(
                "Plakkard",
                true,
                &[
                    &about,
                    &sep(),
                    &settings,
                    &sep(),
                    &PredefinedMenuItem::services(None),
                    &sep(),
                    &PredefinedMenuItem::hide(None),
                    &PredefinedMenuItem::hide_others(None),
                    &PredefinedMenuItem::show_all(None),
                    &sep(),
                    &quit,
                ],
            )?)?;
        }

        // The recent projects are filled in by `sync_recent`, once the app
        // knows them; the submenu starts out greyed while the list is empty.
        let recent = Submenu::new("&Recent Projects", false);
        let file = Submenu::with_items(
            "&File",
            true,
            &[
                &item(
                    i,
                    Command::NewProject,
                    "&New Project…",
                    Some((cmd, Code::KeyN)),
                ),
                &item(
                    i,
                    Command::OpenProject,
                    "&Open Project…",
                    Some((cmd, Code::KeyO)),
                ),
                &sep(),
                &recent,
                &sep(),
                &item(
                    i,
                    Command::CloseProject,
                    "&Close Project",
                    Some((cmd, Code::KeyW)),
                ),
                &sep(),
                &item(i, Command::ImmichConnection, "&Immich Connection…", None),
            ],
        )?;
        // Alt+F4 is the system's: it closes the window, which quits the same
        // way (saving first). The menu only shows it.
        #[cfg(target_os = "windows")]
        file.append_items(&[
            &sep(),
            &settings,
            &sep(),
            &item(i, Command::Quit, "E&xit", Some((Modifiers::ALT, Code::F4))),
        ])?;
        menu.append(&file)?;

        menu.append(&Submenu::with_items(
            "&View",
            true,
            &[
                &item(i, Command::Organize, "&Organize", Some((cmd, Code::Digit1))),
                &item(i, Command::Captions, "&Captions", Some((cmd, Code::Digit2))),
                &item(i, Command::Immich, "&Immich", Some((cmd, Code::Digit3))),
            ],
        )?)?;

        // No shortcuts on moving and removing: ⌥←/→ and ⌫ also edit text, and
        // a menu shortcut would take them from the text fields.
        let shift_cmd = cmd | Modifiers::SHIFT;
        menu.append(&Submenu::with_items(
            "&Pictures",
            true,
            &[
                &item(
                    i,
                    Command::EditCaption,
                    "Edit &Caption",
                    Some((cmd, Code::KeyE)),
                ),
                &item(
                    i,
                    Command::EditDescription,
                    "Edit &Description",
                    Some((cmd, Code::KeyD)),
                ),
                &sep(),
                &item(i, Command::MoveEarlier, "Move &Earlier", None),
                &item(i, Command::MoveLater, "Move &Later", None),
                &item(
                    i,
                    Command::MoveToFolder,
                    "&Move to Folder…",
                    Some((shift_cmd, Code::KeyM)),
                ),
                &item(
                    i,
                    Command::RenameFolder,
                    "Rename Folder…",
                    Some((cmd, Code::KeyR)),
                ),
                &item(
                    i,
                    Command::SortByDate,
                    "&Sort by Date Taken",
                    Some((shift_cmd, Code::KeyD)),
                ),
                &sep(),
                &item(i, Command::Remove, "&Remove…", None),
            ],
        )?)?;

        #[cfg(target_os = "macos")]
        {
            let window = Submenu::with_items(
                "Window",
                true,
                &[
                    &PredefinedMenuItem::minimize(None),
                    &PredefinedMenuItem::maximize(Some("Zoom")),
                    &sep(),
                    &PredefinedMenuItem::fullscreen(None),
                ],
            )?;
            window.set_as_windows_menu_for_nsapp();
            menu.append(&window)?;
        }
        #[cfg(target_os = "windows")]
        menu.append(&Submenu::with_items("&Help", true, &[&about])?)?;

        Ok((menu, items, recent))
    }

    fn keep(menu: Menu, items: HashMap<Command, MenuItem>, recent: Submenu) {
        MENU.with_borrow_mut(|m| {
            *m = Some(Installed {
                _menu: menu,
                items,
                state: None,
                recent,
                recent_paths: Vec::new(),
                recent_items: Vec::new(),
            })
        });
    }

    /// Puts up the menu bar. Call once the app is running (on macOS that
    /// replaces the default menu made at launch). On Windows the menu goes
    /// in the window, which takes a round trip: `attach` makes the message
    /// that brings the window back to the app, which then calls [`attach`].
    #[cfg(target_os = "macos")]
    pub fn install<T: Send + 'static>(_attach: fn(isize) -> T) -> Task<T> {
        match build() {
            Ok((menu, items, recent)) => {
                menu.init_for_nsapp();
                keep(menu, items, recent);
            }
            Err(e) => eprintln!("couldn't build the menu bar: {e}"),
        }
        Task::none()
    }

    #[cfg(target_os = "macos")]
    pub fn attach(_window: isize) {}

    #[cfg(target_os = "windows")]
    pub fn install<T: Send + 'static>(attach: fn(isize) -> T) -> Task<T> {
        use iced::window::raw_window_handle::RawWindowHandle;
        iced::window::oldest()
            .and_then(|id| {
                iced::window::run(id, |window| match window.window_handle() {
                    Ok(handle) => match handle.as_raw() {
                        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                        _ => None,
                    },
                    Err(_) => None,
                })
            })
            .and_then(move |hwnd| Task::done(attach(hwnd)))
    }

    /// Puts the menu bar in the window `hwnd`. Must run on the main thread,
    /// which owns the window (the app's `update` does).
    #[cfg(target_os = "windows")]
    pub fn attach(hwnd: isize) {
        match build() {
            // SAFETY: `hwnd` is our window's, just handed back by Iced.
            Ok((menu, items, recent)) => match unsafe { menu.init_for_hwnd(hwnd) } {
                Ok(()) => keep(menu, items, recent),
                Err(e) => eprintln!("couldn't put up the menu bar: {e}"),
            },
            Err(e) => eprintln!("couldn't build the menu bar: {e}"),
        }
    }

    /// Greys out what can't run now.
    pub fn sync(state: State) {
        MENU.with_borrow_mut(|m| {
            let Some(m) = m else { return };
            if m.state == Some(state) {
                return;
            }
            for (command, item) in &m.items {
                item.set_enabled(enabled(*command, &state));
            }
            for item in &m.recent_items {
                item.set_enabled(!state.blocked);
            }
            m.state = Some(state);
        })
    }

    /// Rebuilds the "Recent Projects" submenu when the list of recent
    /// projects changes. Runs on the main thread, like [`sync`].
    pub fn sync_recent(recent: &[PathBuf]) {
        MENU.with_borrow_mut(|m| {
            let Some(m) = m else { return };
            if m.recent_paths == recent {
                return;
            }
            m.recent_paths = recent.to_vec();
            // Replace the submenu's items.
            while m.recent.remove_at(0).is_some() {}
            m.recent_items.clear();
            let enabled = m.state.map(|s| !s.blocked).unwrap_or(false);
            for path in recent {
                let item = MenuItem::with_id(recent_id(path), project_name(path), enabled, None);
                if m.recent.append(&item).is_err() {
                    eprintln!("couldn't add a recent project to the menu");
                }
                m.recent_items.push(item);
            }
            m.recent.set_enabled(!recent.is_empty());
        })
    }

    /// The menu items the user chooses.
    pub fn events() -> Subscription<Event> {
        Subscription::run(stream)
    }

    fn stream() -> impl Stream<Item = Event> {
        iced::stream::channel(16, async |mut output| {
            let (sender, mut receiver) = iced::futures::channel::mpsc::unbounded();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                let _ = sender.unbounded_send(event.id);
            })));
            while let Some(id) = receiver.next().await {
                let event = match recent_path(id.as_ref()) {
                    Some(path) => Event::OpenProject(path),
                    None => match Command::from_id(id.as_ref()) {
                        Some(command) => Event::Command(command),
                        None => continue,
                    },
                };
                if output.send(event).await.is_err() {
                    break;
                }
            }
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod none {
    use std::path::PathBuf;

    use iced::{Subscription, Task};

    use super::{Event, State};

    pub fn install<T: Send + 'static>(_attach: fn(isize) -> T) -> Task<T> {
        Task::none()
    }

    pub fn attach(_window: isize) {}

    pub fn sync(_: State) {}

    pub fn sync_recent(_: &[PathBuf]) {}

    pub fn events() -> Subscription<Event> {
        Subscription::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        for c in Command::ALL {
            assert_eq!(Command::from_id(&c.id()), Some(c));
            // Recent-project ids never collide with a command's.
            assert!(recent_path(&c.id()).is_none());
        }
    }

    #[test]
    fn recent_project_ids_round_trip() {
        let path = PathBuf::from("/Volumes/share/Trip.gallery");
        assert_eq!(recent_path(&recent_id(&path)), Some(path));
        // Windows paths contain a colon of their own; only the prefix's is
        // stripped.
        let win = PathBuf::from(r"C:\Users\me\Trip.gallery");
        assert_eq!(recent_path(&recent_id(&win)), Some(win));
    }

    #[test]
    fn project_commands_wait_for_dialogs() {
        let open = State {
            project_open: true,
            editable: true,
            can_remove: true,
            ..Default::default()
        };
        assert!(enabled(Command::Remove, &open));
        assert!(!enabled(Command::MoveEarlier, &open));

        let blocked = State {
            blocked: true,
            ..open
        };
        for c in Command::ALL {
            // About opens from Settings, which is a pane of its own.
            let always = matches!(c, Command::Quit | Command::About);
            assert_eq!(enabled(c, &blocked), always, "{c:?}");
        }

        let welcome = State::default();
        assert!(enabled(Command::OpenProject, &welcome));
        assert!(!enabled(Command::CloseProject, &welcome));
        assert!(!enabled(Command::Organize, &welcome));
    }

    #[test]
    fn app_shortcuts() {
        let cmd = Modifiers::COMMAND;
        let key = |c: &str| Key::Character(c.into());
        assert_eq!(shortcut(&key("o"), cmd), Some(Command::OpenProject));
        assert_eq!(shortcut(&key(","), cmd), Some(Command::Settings));
        assert_eq!(shortcut(&key("I"), cmd | Modifiers::SHIFT), None);
        assert_eq!(shortcut(&key("o"), Modifiers::empty()), None);
        assert_eq!(shortcut(&key("o"), cmd | Modifiers::ALT), None);
        assert_eq!(shortcut(&key("e"), cmd), None);
    }
}

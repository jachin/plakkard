//! The main editing screen for an open project.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use futures_util::StreamExt;
use iced::widget::operation::{self, AbsoluteOffset};
use iced::widget::{
    button, center, checkbox, column, container, image, mouse_area, opaque, pick_list,
    progress_bar, row, rule, scrollable, slider, space, stack, text, text_editor, text_input,
};
use iced::{ContentFit, Element, Length, Point, Size as WindowSize, Task, keyboard, mouse};

/// How long after the last edit to save. Short enough that quitting soon after
/// typing loses nothing; long enough not to write on every keystroke.
const SAVE_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

use crate::import::Imported;
use crate::project::lock::{self, LockError, LockInfo, ProjectLock};
use crate::project::{GalleryFile, Item, Project, REMOVED_DIR, is_within, join_key};
use crate::settings::Settings;
use crate::thumbs::{self, Size};

use super::shortcuts::Shortcuts;

#[derive(Debug, Clone)]
pub enum Message {
    ShowTab(Tab),
    /// A key taken before text fields see it; see [`shortcut`].
    Shortcut(Shortcut),
    SelectFolder(String),
    /// A press on a card or list row (Shift adds a range, ⌘ toggles). On a
    /// picture in Organize it may become a drag; see [`Drag`].
    SelectItem(String),
    /// Move the selected pictures into this folder (a drop, or the chooser).
    MoveToFolder(String),
    /// The folder chooser (⇧⌘M): its filter text, ↑/↓, Return, Esc, and
    /// its list's scroll offset and visible height.
    ChooserFilter(String),
    ChooserStep(isize),
    ChooserPick,
    ChooserCancel,
    ChooserScrolled(f32, f32),
    /// The pointer, while a press on a card may turn into a drag.
    PointerMoved(Point),
    PointerReleased,
    /// The pointer entered / left a folder (a card, or one in the sidebar).
    DropTarget(String),
    DropTargetLeft(String),
    /// Double-clicked in Organize: open a folder, or write about a picture.
    Open(String),
    /// Previous (-1) or next (+1) picture in the Captions view.
    Step(isize),
    /// Move the selected cards earlier (-1) or later (+1) in their folder.
    MoveSelected(isize),
    /// Remove the selected pictures (asks first, unless told not to).
    Remove,
    /// The "Don't ask again" box in the remove dialog.
    RemoveDontAsk(bool),
    /// The remove dialog's answer.
    RemoveConfirmed(bool),
    /// The rename dialog's name field.
    RenameChanged(String),
    /// The rename dialog's answer: Save (Return) or Cancel (Esc).
    RenameConfirmed(bool),
    /// Return in the caption field: on to the next picture.
    CaptionSubmitted,
    /// A key press no text field used.
    Key(keyboard::Key, keyboard::Modifiers),
    /// The held modifier keys changed.
    Modifiers(keyboard::Modifiers),
    /// Scroll offset and visible height of the Organize grid / Captions list.
    GridScrolled(f32, f32),
    ListScrolled(f32, f32),
    ThumbLoaded(String, Result<image::Handle, String>),
    PreviewLoaded(String, Result<image::Handle, String>),
    /// Play or pause the video in the Captions view (also Space).
    PlayPause,
    /// The video's slider moved: jump to this many seconds.
    SeekTo(f32),
    /// The window is about to draw: time to fetch the video's next frame.
    VideoFrame,
    /// Open the video in the system's own player (where Plakkard has none).
    OpenVideo,
    CaptionChanged(String),
    DescriptionEdited(text_editor::Action),
    NewFolderNameChanged(String),
    CreateFolder,
    Save,
    /// The save delay after edit number `.0` has passed.
    SaveDue(u64),
    /// A background gallery write finished.
    SaveFinished(Result<Box<SaveOutcome>, String>),
    WaitingTick,
    Tick,
    BreakLock,
    BreakLockConfirmed(bool),
    // Handled by the parent:
    Close,
    OpenAfterSave(PathBuf),
    QuitAfterSave,
    ImmichSettings,
    /// The Immich tab, whose picker the parent owns.
    Picker(super::picker::Message),
}

#[derive(Debug, Clone)]
pub struct SaveOutcome {
    project: Project,
    persisted_gallery: GalleryFile,
    renamed: Vec<(String, String)>,
    checked_dates: HashSet<String>,
    naming_error: Option<String>,
    save_error: Option<String>,
}

struct SaveFlight {
    revision: u64,
    baseline: GalleryFile,
    spare_current: bool,
}

#[derive(Clone)]
enum Navigation {
    Tab(Tab),
    Step { delta: isize, extend: bool },
    Open(String),
    Focus(Field),
}

#[derive(Clone)]
enum AfterSave {
    Close,
    Open(PathBuf),
    Quit,
}

struct ImportProgress {
    total: usize,
    done: usize,
    skipped: Vec<String>,
    failures: Vec<(String, String)>,
}

/// Asking before pictures are removed.
/// Choosing a folder to move the selected pictures to, by keyboard.
struct FolderChooser {
    /// What's being moved, e.g. "2 pictures and a folder".
    what: String,
    filter: String,
    /// Index into [`ProjectView::chooser_options`].
    highlighted: usize,
    viewport: (f32, f32),
}

/// A press on a selected picture in Organize, which becomes a drag once the
/// pointer has moved a little. Dropped on a folder, it moves the selection.
struct Drag {
    /// Where the pointer was first seen after the press.
    from: Option<Point>,
    at: Point,
    started: bool,
    /// A plain press on one of several selected cards keeps them all
    /// selected, to drag them together; if no drag follows, the release
    /// selects just this one, like a click.
    collapse_to: Option<String>,
}

/// The video in the Captions view, once Play (or the slider) loaded it.
struct Video {
    key: String,
    player: crate::player::Player,
    /// The last frame shown; until the first, the still preview is.
    frame: Option<image::Handle>,
    /// Waiting for a frame after loading or seeking while paused.
    frame_due: bool,
    error: Option<String>,
}

/// Renaming a folder: which one, and the name typed so far.
struct RenameDialog {
    key: String,
    name: String,
}

struct RemoveDialog {
    /// The pictures and folders to remove, in folder order.
    keys: Vec<String>,
    /// "2 pictures and a folder".
    what: String,
    /// How many folders are among them, and how many pictures in those.
    folders: usize,
    inside: usize,
    dont_ask: bool,
}

pub struct ProjectView {
    project: Project,
    /// Last gallery snapshot known to be persisted (before local unsaved edits).
    saved_gallery: GalleryFile,
    picture_locks: HashMap<String, ProjectLock>,
    blocked_picture: Option<(String, Option<LockInfo>)>,
    blocked_transaction: bool,
    folder: String,
    /// The current card: the one the caption editor shows and the arrow keys
    /// move from. Always part of `selection` when there is one.
    item: Option<String>,
    /// Every selected card in the current folder (Shift / ⌘ add more).
    selection: Vec<String>,
    /// Where a Shift range starts.
    anchor: Option<String>,
    /// Modifier keys held right now, for clicks.
    modifiers: keyboard::Modifiers,
    remove_dialog: Option<RemoveDialog>,
    rename: Option<RenameDialog>,
    ask_before_removing: bool,
    /// Rename files to match their captions (a setting).
    name_files: bool,
    /// The current picture's caption was typed in since it became current:
    /// its file is renamed once the user moves on.
    caption_edited: bool,
    /// Items whose file was read for when it was taken, found or not.
    dates_checked: HashSet<String>,
    chooser: Option<FolderChooser>,
    drag: Option<Drag>,
    /// The folder under the pointer, where a drag would drop.
    drop_target: Option<String>,
    caption: String,
    description: text_editor::Content,
    dirty: bool,
    /// Counts edits, so a delayed save only runs if no edit came after it.
    edits: u64,
    save_flight: Option<SaveFlight>,
    pending_navigation: VecDeque<Navigation>,
    after_save: Option<AfterSave>,
    waiting: bool,
    waiting_frame: usize,
    new_folder_name: String,
    importing: Option<ImportProgress>,
    tab: Tab,
    /// Thumbnails by item key, for the grid and the Captions list.
    thumbs: HashMap<String, Picture>,
    /// The large picture of one item, for the Captions view.
    preview: Option<(String, Picture)>,
    video: Option<Video>,
    cache_dir: Option<PathBuf>,
    /// Logical window size; the grid's columns follow from it.
    window: WindowSize,
    grid_viewport: Option<(f32, f32)>,
    list_viewport: Option<(f32, f32)>,
}

impl ProjectView {
    /// Wraps an opened project, taking the edit lock if it's free.
    /// Returns the view plus a non-fatal error to show, if any.
    pub fn new(project: Project) -> (Self, Option<String>) {
        let saved_gallery = project.gallery.clone();
        let view = Self {
            project,
            saved_gallery,
            picture_locks: HashMap::new(),
            blocked_picture: None,
            blocked_transaction: false,
            folder: String::new(),
            item: None,
            selection: Vec::new(),
            anchor: None,
            modifiers: keyboard::Modifiers::empty(),
            remove_dialog: None,
            rename: None,
            chooser: None,
            drag: None,
            drop_target: None,
            // Tests never read or write the user's real settings.
            ask_before_removing: cfg!(test) || !Settings::load().skip_remove_confirmation,
            name_files: !cfg!(test) && !Settings::load().keep_file_names,
            caption_edited: false,
            dates_checked: HashSet::new(),
            caption: String::new(),
            description: text_editor::Content::new(),
            dirty: false,
            edits: 0,
            save_flight: None,
            pending_navigation: VecDeque::new(),
            after_save: None,
            waiting: false,
            waiting_frame: 0,
            new_folder_name: String::new(),
            importing: None,
            tab: Tab::Organize,
            thumbs: HashMap::new(),
            preview: None,
            video: None,
            cache_dir: thumbs::default_cache_dir(),
            window: WindowSize::new(1200.0, 760.0),
            grid_viewport: None,
            list_viewport: None,
        };
        (view, None)
    }

    pub fn set_saved_gallery(&mut self, gallery: GalleryFile) {
        self.saved_gallery = gallery;
    }

    pub fn title(&self) -> String {
        let ro = if self.editable() { "" } else { " (read-only)" };
        let dirty = if self.dirty { " •" } else { "" };
        format!("{}{dirty}{ro}", self.project.gallery.title)
    }

    pub fn editable(&self) -> bool {
        self.tab != Tab::Captions
            || self
                .selected_picture()
                .is_none_or(|key| self.picture_locks.contains_key(key))
    }

    /// What the menu bar needs to know (see [`super::menu::enabled`]).
    pub fn menu_state(&self) -> super::menu::State {
        // The selection isn't on screen on the Immich tab: leave it be.
        let cards = self.tab != Tab::Immich && self.editable();
        super::menu::State {
            blocked: self.remove_dialog.is_some()
                || self.chooser.is_some()
                || self.rename.is_some(),
            project_open: true,
            editable: self.editable(),
            can_move_earlier: cards && self.can_move(-1),
            can_move_later: cards && self.can_move(1),
            can_remove: cards && !self.selected_cards().is_empty(),
            can_file: cards && !self.selected_cards().is_empty(),
            can_sort: cards && self.items_in_folder().len() > 1,
            can_rename: self.rename_target().is_some(),
        }
    }

    /// The Settings pane's "Ask before removing pictures".
    pub fn set_ask_before_removing(&mut self, ask: bool) {
        self.ask_before_removing = ask;
    }

    /// The Settings pane's "Name files after their captions". Turned on, the
    /// files are renamed at the next save.
    pub fn set_name_files(&mut self, on: bool) {
        let changed = self.name_files != on;
        self.name_files = on;
        if changed && self.editable() {
            self.touch();
        }
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    pub fn importing(&self) -> bool {
        self.importing.is_some()
    }

    pub fn retrying_picture_lock(&self) -> bool {
        self.blocked_picture.is_some()
    }

    /// Every folder, for choosing one, and the current one among them.
    pub fn folder_choices(&self) -> (Vec<FolderChoice>, Option<FolderChoice>) {
        let folders = self.all_folders();
        let current = folders.iter().find(|f| f.key == self.folder).cloned();
        (folders, current)
    }

    pub fn current_folder(&self) -> &str {
        &self.folder
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Immich asset IDs already in this gallery.
    pub fn asset_ids(&self) -> HashSet<String> {
        self.project
            .gallery
            .items
            .values()
            .filter_map(|i| i.immich.as_ref().map(|l| l.asset_id.clone()))
            .collect()
    }

    /// Records which Immich server this gallery's assets come from. Fails if
    /// the gallery is already linked to a different server.
    pub fn link_server(&mut self, server_url: &str) -> Result<(), String> {
        match &self.project.gallery.immich {
            Some(s) if s.server_url != server_url => Err(format!(
                "This gallery's assets come from {}, but you're connected to {server_url}.",
                s.server_url
            )),
            Some(_) => Ok(()),
            None => {
                self.project.gallery.immich = Some(crate::project::gallery::ImmichServer {
                    server_url: server_url.to_string(),
                });
                self.touch();
                Ok(())
            }
        }
    }

    /// Starts tracking an import of `total` assets. `skipped` names assets
    /// left out because they were already in the gallery.
    pub fn begin_import(&mut self, total: usize, skipped: Vec<String>) {
        self.importing = Some(ImportProgress {
            total,
            done: 0,
            skipped,
            failures: Vec::new(),
        });
        super::taskbar::progress(0, total);
    }

    /// Records one finished import. When the last one finishes, returns a
    /// summary of failures, if any.
    pub fn import_finished(
        &mut self,
        folder: &str,
        name: String,
        result: Result<Imported, String>,
    ) -> Option<String> {
        let changed = result.is_ok();
        let finished = {
            let progress = self.importing.as_mut()?;
            progress.done += 1;
            match result {
                Ok(imported) => {
                    self.project
                        .add_item(folder, &imported.file_name, imported.item);
                }
                Err(e) => progress.failures.push((name, e)),
            }
            progress.done == progress.total
        };
        if changed {
            self.touch();
        }
        if !finished {
            let progress = self.importing.as_ref()?;
            super::taskbar::progress(progress.done, progress.total);
            return None;
        }
        self.finish_import()
    }

    /// Ends the import (also used when everything was skipped), returning a
    /// summary if there's anything to report.
    pub fn finish_import(&mut self) -> Option<String> {
        let progress = self.importing.take()?;
        super::taskbar::clear();
        let mut summary = Vec::new();
        summary.extend(crate::import::summarize(
            progress.total,
            &progress.skipped,
            &progress.failures,
        ));
        (!summary.is_empty()).then(|| summary.join("\n"))
    }

    /// Marks the project changed by an edit; it's saved [`SAVE_DELAY`] later.
    fn touch(&mut self) {
        self.dirty = true;
        self.edits += 1;
    }

    pub fn update(&mut self, message: Message) -> Result<Task<Message>, String> {
        let edits_before = self.edits;
        let handled = self.handle(message)?;
        self.sync_picture_locks()?;
        // The video stops when its picture is no longer the one shown.
        if self
            .video
            .as_ref()
            .is_some_and(|v| self.tab != Tab::Captions || self.selected_picture() != Some(&v.key))
        {
            self.video = None;
        }
        let task = Task::batch([handled, self.load_pictures()]);
        if self.edits == edits_before {
            return Ok(task);
        }
        let edit = self.edits;
        let save_later = Task::perform(async { tokio::time::sleep(SAVE_DELAY).await }, move |()| {
            Message::SaveDue(edit)
        });
        Ok(Task::batch([task, save_later]))
    }

    fn handle(&mut self, message: Message) -> Result<Task<Message>, String> {
        if self.save_flight.is_some()
            && matches!(
                &message,
                Message::MoveToFolder(_)
                    | Message::CreateFolder
                    | Message::RemoveConfirmed(true)
                    | Message::RenameConfirmed(true)
                    | Message::BreakLockConfirmed(true)
            )
        {
            return Ok(Task::none());
        }
        match message {
            Message::ShowTab(tab) => return Ok(self.navigate_tab(tab)),
            Message::Shortcut(shortcut) => return Ok(self.on_shortcut(shortcut)),
            Message::SelectFolder(key) => {
                self.folder = key;
                let first = match self.tab {
                    Tab::Captions => self.items_in_folder().into_iter().next(),
                    Tab::Organize | Tab::Immich => None,
                };
                self.select_item(first);
                self.grid_viewport = None;
                self.list_viewport = None;
            }
            Message::SelectItem(key) => self.press(key),
            Message::MoveToFolder(to) => return self.move_to_folder(to),
            Message::ChooserFilter(filter) => {
                if let Some(c) = &mut self.chooser {
                    c.filter = filter;
                    c.highlighted = 0;
                }
                return Ok(self.reveal_chosen());
            }
            Message::ChooserStep(delta) => {
                let count = self.chooser_options().len();
                if let Some(c) = &mut self.chooser
                    && count > 0
                {
                    c.highlighted = c.highlighted.saturating_add_signed(delta).min(count - 1);
                }
                return Ok(self.reveal_chosen());
            }
            Message::ChooserPick => {
                let chosen = self.chooser.as_ref().and_then(|c| {
                    self.chooser_options()
                        .into_iter()
                        .nth(c.highlighted)
                        .map(|f| f.key)
                });
                if let Some(to) = chosen {
                    return self.move_to_folder(to);
                }
            }
            Message::ChooserCancel => self.chooser = None,
            Message::RenameChanged(name) => {
                if let Some(r) = &mut self.rename {
                    r.name = name;
                }
            }
            Message::RenameConfirmed(false) => self.rename = None,
            Message::RenameConfirmed(true) => return self.confirm_rename(),
            Message::ChooserScrolled(offset, visible) => {
                if let Some(c) = &mut self.chooser {
                    c.viewport = (offset, visible);
                }
            }
            Message::PointerMoved(at) => {
                if let Some(drag) = &mut self.drag {
                    let from = *drag.from.get_or_insert(at);
                    drag.at = at;
                    let (dx, dy) = (at.x - from.x, at.y - from.y);
                    drag.started |= dx * dx + dy * dy > DRAG_START * DRAG_START;
                }
            }
            Message::PointerReleased => {
                if let Some(drag) = self.drag.take() {
                    if drag.started {
                        if let Some(to) = self.drop_target.clone() {
                            return self.move_to_folder(to);
                        }
                    } else if let Some(key) = drag.collapse_to {
                        self.select_item(Some(key));
                    }
                }
            }
            Message::DropTarget(key) => self.drop_target = Some(key),
            Message::DropTargetLeft(key) => {
                if self.drop_target.as_ref() == Some(&key) {
                    self.drop_target = None;
                }
            }
            Message::Open(key) => return Ok(self.navigate_open(key)),
            Message::Step(delta) => return Ok(self.navigate_step(delta, false)),
            Message::MoveSelected(delta) => return Ok(self.move_selected(delta)),
            Message::Remove => return self.request_remove(),
            Message::RemoveDontAsk(checked) => {
                if let Some(dialog) = &mut self.remove_dialog {
                    dialog.dont_ask = checked;
                }
            }
            Message::RemoveConfirmed(yes) => return self.confirm_remove(yes),
            Message::CaptionSubmitted => return Ok(self.navigate_step(1, false)),
            Message::Key(key, modifiers) => {
                self.modifiers = modifiers;
                return self.on_key(key, modifiers);
            }
            Message::Modifiers(modifiers) => self.modifiers = modifiers,
            Message::GridScrolled(offset, height) => self.grid_viewport = Some((offset, height)),
            Message::ListScrolled(offset, height) => self.list_viewport = Some((offset, height)),
            Message::ThumbLoaded(key, result) => {
                self.thumbs.insert(key, Picture::from(result));
            }
            Message::PlayPause => self.play_pause()?,
            Message::SeekTo(seconds) => {
                if let Some(video) = self.load_video()? {
                    video.player.seek(seconds.into());
                    video.frame_due = true;
                }
            }
            Message::VideoFrame => {
                if let Some(video) = &mut self.video {
                    if let Some(e) = video.player.error() {
                        video.error = Some(e);
                        video.frame_due = false;
                    }
                    if let Some(f) = video.player.frame() {
                        video.frame = Some(image::Handle::from_rgba(f.width, f.height, f.rgba));
                        video.frame_due = false;
                    }
                }
            }
            Message::OpenVideo => {
                if let Some(key) = self.selected_picture() {
                    crate::player::open_externally(&self.project.path_of(key))?;
                }
            }
            Message::PreviewLoaded(key, result) => {
                if self.preview.as_ref().is_some_and(|(k, _)| *k == key) {
                    self.preview = Some((key, Picture::from(result)));
                }
            }
            Message::CaptionChanged(c) if self.editable() => {
                self.caption = c.clone();
                if let Some(item) = self.current_item_mut() {
                    item.caption = c;
                    self.caption_edited = true;
                    self.touch();
                }
            }
            Message::DescriptionEdited(action) => {
                let is_edit = action.is_edit();
                if is_edit && !self.editable() {
                    return Ok(Task::none());
                }
                self.description.perform(action);
                if is_edit {
                    let d = self.description.text();
                    if let Some(item) = self.current_item_mut() {
                        item.description = d;
                        self.touch();
                    }
                }
            }
            Message::NewFolderNameChanged(n) => self.new_folder_name = n,
            Message::CreateFolder if self.editable() => {
                let name = std::mem::take(&mut self.new_folder_name);
                let _transaction = self.begin_organization()?;
                self.project
                    .create_folder(&self.folder, &name)
                    .map_err(|e| format!("Couldn't create folder {name:?}: {e}"))?;
                self.touch();
            }
            Message::Save => return Ok(self.start_save(false)),
            Message::SaveDue(edit) if edit == self.edits => {
                return Ok(self.start_save(true));
            }
            Message::SaveFinished(result) => return self.finish_save(result),
            Message::WaitingTick => {
                self.waiting_frame = self.waiting_frame.wrapping_add(1);
                return Ok(if self.waiting {
                    waiting_animation()
                } else {
                    Task::none()
                });
            }
            Message::Tick => return self.tick(),
            Message::BreakLock => {
                let holder = self
                    .blocked_picture
                    .as_ref()
                    .and_then(|(_, info)| info.as_ref())
                    .map(|info| format!("{} on {}", info.user, info.host))
                    .unwrap_or_else(|| "an unknown user".into());
                let (title, description) = if self.blocked_transaction {
                    (
                        "Break project transaction lock?",
                        format!(
                            "A project transaction is held by {holder}. Only break it if you're sure the other editor is no longer working."
                        ),
                    )
                } else {
                    (
                        "Break picture lock?",
                        format!(
                            "This picture is open for editing by {holder}. Only break the lock if you're sure they are no longer editing — otherwise one of you will lose changes."
                        ),
                    )
                };
                return Ok(Task::perform(
                    rfd::AsyncMessageDialog::new()
                        .set_level(rfd::MessageLevel::Warning)
                        .set_title(title)
                        .set_description(description)
                        .set_buttons(rfd::MessageButtons::YesNo)
                        .show(),
                    |r| Message::BreakLockConfirmed(r == rfd::MessageDialogResult::Yes),
                ));
            }
            Message::BreakLockConfirmed(true) => {
                if let Some((key, info)) = self.blocked_picture.clone() {
                    if self.blocked_transaction {
                        lock::break_project_lock_if_holder(&self.project.root, info.as_ref())
                            .map_err(|e| format!("Couldn't break the project lock: {e}"))?;
                    } else {
                        let _transaction = ProjectLock::acquire(&self.project.root)
                            .map_err(|e| format!("Couldn't take the project lock: {e}"))?;
                        lock::break_item_lock_if_holder(&self.project.root, &key, info.as_ref())
                            .map_err(|e| format!("Couldn't break the picture lock: {e}"))?;
                    }
                    self.blocked_picture = None;
                    self.blocked_transaction = false;
                }
            }
            _ => {}
        }
        Ok(Task::none())
    }

    fn tick(&mut self) -> Result<Task<Message>, String> {
        if lock::is_rekeying() {
            return Ok(Task::none());
        }
        let mut lost = Vec::new();
        for (key, lock) in &mut self.picture_locks {
            if let Err(error) = lock.heartbeat() {
                let info = match error {
                    LockError::Held(info) => Some(info),
                    _ => None,
                };
                lost.push((key.clone(), info));
            }
        }
        for (key, info) in lost {
            self.picture_locks.remove(&key);
            if self.tab == Tab::Captions && self.selected_picture() == Some(&key) {
                self.blocked_picture = Some((key, info));
            }
        }
        self.sync_picture_locks()?;
        Ok(self.start_save(true))
    }

    fn sync_picture_locks(&mut self) -> Result<(), String> {
        let desired = if self.tab == Tab::Captions {
            self.selected_picture().cloned()
        } else {
            None
        };
        if self
            .blocked_picture
            .as_ref()
            .is_some_and(|(key, _)| Some(key) != desired.as_ref())
        {
            self.blocked_picture = None;
            self.blocked_transaction = false;
        }

        let keep_all = self.dirty || self.save_flight.is_some();
        self.picture_locks
            .retain(|key, _| keep_all || Some(key) == desired.as_ref());

        if let Some(key) = desired
            && !self.picture_locks.contains_key(&key)
        {
            match ProjectLock::acquire_item(&self.project.root, &key) {
                Ok(lock) => {
                    self.picture_locks.insert(key, lock);
                    self.blocked_picture = None;
                    self.blocked_transaction = false;
                }
                Err(LockError::Held(info)) => {
                    self.blocked_picture = Some((key, Some(info)));
                    self.blocked_transaction = false;
                }
                Err(LockError::TransactionHeld(info)) => {
                    self.blocked_picture = Some((key, Some(info)));
                    self.blocked_transaction = true;
                }
                Err(LockError::TransactionUnreadable(_)) => {
                    self.blocked_picture = Some((key, None));
                    self.blocked_transaction = true;
                }
                Err(LockError::Unreadable(_)) => {
                    self.blocked_picture = Some((key, None));
                    self.blocked_transaction = false;
                }
                Err(LockError::Io(error)) => {
                    self.blocked_picture = Some((key, None));
                    self.blocked_transaction = false;
                    return Err(format!("Couldn't take the picture lock: {error}"));
                }
            }
        }
        Ok(())
    }

    fn begin_organization(&self) -> Result<ProjectLock, String> {
        if !self.picture_locks.is_empty() {
            return Err("Finish caption editing and saving before reorganizing pictures.".into());
        }
        let transaction = ProjectLock::acquire(&self.project.root)
            .map_err(|e| format!("Couldn't take the project lock: {e}"))?;
        if lock::has_item_locks_except(&self.project.root, &[])
            .map_err(|e| format!("Couldn't check picture locks: {e}"))?
        {
            return Err("Can't reorganize while another editor has a picture open.".into());
        }
        Ok(transaction)
    }

    pub fn begin_import_transaction(&self) -> Result<ProjectLock, String> {
        self.begin_organization()
    }

    fn persist_if_editable(&mut self) -> Result<(), String> {
        self.project
            .save()
            .map_err(|e| format!("Save failed: {e}"))?;
        self.saved_gallery = self.project.gallery.clone();
        Ok(())
    }

    fn start_save(&mut self, spare_current: bool) -> Task<Message> {
        if self.save_flight.is_some() || !self.dirty {
            return Task::none();
        }
        let revision = self.edits;
        let baseline = self.project.gallery.clone();
        let save_baseline = self.saved_gallery.clone();
        let project = self.project.snapshot();
        let keep = self
            .item
            .clone()
            .filter(|_| spare_current && self.caption_edited);
        let name_files = self.name_files;
        let checked_dates = self.dates_checked.clone();
        let held_locks: Vec<(String, LockInfo)> = self
            .picture_locks
            .iter()
            .map(|(key, lock)| (key.clone(), lock.info().clone()))
            .collect();
        self.save_flight = Some(SaveFlight {
            revision,
            baseline,
            spare_current,
        });
        let write = Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    save_project(
                        project,
                        save_baseline,
                        name_files,
                        keep,
                        checked_dates,
                        held_locks,
                    )
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result)
            },
            |result| Message::SaveFinished(result.map(Box::new)),
        );
        if self.waiting {
            Task::batch([write, waiting_animation()])
        } else {
            write
        }
    }

    fn finish_save(
        &mut self,
        result: Result<Box<SaveOutcome>, String>,
    ) -> Result<Task<Message>, String> {
        let Some(flight) = self.save_flight.take() else {
            return Ok(Task::none());
        };
        let outcome = match result {
            Ok(outcome) => *outcome,
            Err(error) => {
                self.dirty = true;
                self.pending_navigation.clear();
                self.after_save = None;
                self.waiting = false;
                return Err(format!("Save failed: {error}"));
            }
        };

        let current = &self.project.gallery;
        let baseline = &flight.baseline;
        self.saved_gallery = outcome.persisted_gallery.clone();
        let mut gallery = outcome.project.gallery.clone();
        for key in baseline.items.keys().chain(current.items.keys()) {
            match (baseline.items.get(key), current.items.get(key)) {
                (Some(before), Some(now)) if before != now => {
                    gallery
                        .items
                        .insert(renamed_key(key, &outcome.renamed), now.clone());
                }
                (None, Some(now)) => {
                    gallery
                        .items
                        .insert(renamed_key(key, &outcome.renamed), now.clone());
                }
                (Some(_), None) => {
                    gallery.items.remove(&renamed_key(key, &outcome.renamed));
                }
                _ => {}
            }
        }
        for key in baseline.folders.keys().chain(current.folders.keys()) {
            match (baseline.folders.get(key), current.folders.get(key)) {
                (Some(before), Some(now)) if before != now => {
                    gallery.folders.insert(key.clone(), now.clone());
                }
                (None, Some(now)) => {
                    gallery.folders.insert(key.clone(), now.clone());
                }
                (Some(_), None) => {
                    gallery.folders.remove(key);
                }
                _ => {}
            }
        }
        if baseline.title != current.title {
            gallery.title.clone_from(&current.title);
        }
        if baseline.description != current.description {
            gallery.description.clone_from(&current.description);
        }
        if baseline.immich != current.immich {
            gallery.immich.clone_from(&current.immich);
        }
        self.project.gallery = gallery;
        self.project.missing = outcome.project.missing;
        self.dates_checked.extend(outcome.checked_dates);
        for (old, new) in &outcome.renamed {
            if let Some(mut lock) = self.picture_locks.remove(old) {
                lock.retarget_item(&self.project.root, new);
                self.picture_locks.insert(new.clone(), lock);
            }
        }
        self.apply_renames(&outcome.renamed);

        let failure = outcome
            .naming_error
            .map(|e| format!("Couldn't name files from captions: {e}"))
            .or_else(|| outcome.save_error.map(|e| format!("Save failed: {e}")));
        self.dirty = self.edits != flight.revision || failure.is_some();
        if let Some(error) = failure {
            self.pending_navigation.clear();
            self.after_save = None;
            self.waiting = false;
            return Err(error);
        }
        if self.dirty {
            return Ok(self.start_save(flight.spare_current));
        }

        if let Some(after) = self.after_save.take() {
            self.pending_navigation.clear();
            self.waiting = false;
            return Ok(Task::done(match after {
                AfterSave::Close => Message::Close,
                AfterSave::Open(path) => Message::OpenAfterSave(path),
                AfterSave::Quit => Message::QuitAfterSave,
            }));
        }
        let navigation = std::mem::take(&mut self.pending_navigation);
        self.waiting = false;
        Ok(Task::batch(
            navigation
                .into_iter()
                .map(|action| self.run_navigation(action)),
        ))
    }

    fn apply_renames(&mut self, renamed: &[(String, String)]) {
        let rekey = |key: &mut String| *key = renamed_key(key, renamed);
        self.item.iter_mut().for_each(rekey);
        self.anchor.iter_mut().for_each(rekey);
        self.selection.iter_mut().for_each(rekey);
        if let Some(drag) = &mut self.drag {
            drag.collapse_to.iter_mut().for_each(rekey);
        }
        if let Some(dialog) = &mut self.remove_dialog {
            dialog.keys.iter_mut().for_each(rekey);
        }
        if let Some((key, _)) = &mut self.preview {
            rekey(key);
        }
        for (old, new) in renamed {
            if let Some(thumb) = self.thumbs.remove(old) {
                self.thumbs.insert(new.clone(), thumb);
            }
            if self.dates_checked.remove(old) {
                self.dates_checked.insert(new.clone());
            }
        }
    }

    fn defer_after_save(&mut self, after: AfterSave) -> Option<Task<Message>> {
        if !self.dirty && self.save_flight.is_none() {
            return None;
        }
        self.after_save = Some(after);
        self.pending_navigation.clear();
        self.waiting = true;
        Some(self.start_save(false))
    }

    pub fn defer_close(&mut self) -> Option<Task<Message>> {
        self.defer_after_save(AfterSave::Close)
    }

    pub fn defer_open(&mut self, path: PathBuf) -> Option<Task<Message>> {
        self.defer_after_save(AfterSave::Open(path))
    }

    pub fn defer_quit(&mut self) -> Option<Task<Message>> {
        self.defer_after_save(AfterSave::Quit)
    }

    pub fn is_saving(&self) -> bool {
        self.save_flight.is_some()
    }

    pub fn needs_save(&self) -> bool {
        self.dirty
    }

    pub fn will_quit_after_save(&self) -> bool {
        matches!(self.after_save.as_ref(), Some(AfterSave::Quit))
    }

    /// Selects just `key` (or nothing).
    fn select_item(&mut self, key: Option<String>) {
        self.set_current(key);
        self.selection = self.item.iter().cloned().collect();
        self.anchor = self.item.clone();
    }

    /// A press on a card: a click, unless it starts dragging the selection.
    fn press(&mut self, key: String) {
        let plain = !self.modifiers.shift() && !self.modifiers.command();
        let keep = plain && self.is_selected(&key) && self.selection.len() > 1;
        if keep {
            self.set_current(Some(key.clone()));
        } else {
            self.click(key.clone());
        }
        let draggable = self.tab == Tab::Organize
            && self.editable()
            && (self.project.gallery.items.contains_key(&key) || self.project.is_folder(&key))
            && self.is_selected(&key);
        self.drag = draggable.then(|| Drag {
            from: None,
            at: Point::ORIGIN,
            started: false,
            collapse_to: keep.then(|| key.clone()),
        });
        if keep && !draggable {
            self.select_item(Some(key));
        }
    }

    /// A click: Shift selects the range from the anchor, ⌘ (Ctrl) adds or
    /// takes away one card, a plain click selects just this one.
    fn click(&mut self, key: String) {
        if self.modifiers.shift() {
            self.extend_to(key);
        } else if self.modifiers.command() {
            self.toggle(key);
        } else {
            self.select_item(Some(key));
        }
    }

    /// Selects every card from the anchor to `key`, which becomes current.
    fn extend_to(&mut self, key: String) {
        let keys: Vec<String> = self
            .project
            .children(&self.folder)
            .iter()
            .map(|c| join_key(&self.folder, c))
            .collect();
        let anchor = self.anchor.clone().or(self.item.clone());
        let at = |k: &String| keys.iter().position(|c| c == k);
        let (Some(from), Some(to)) = (anchor.as_ref().and_then(at), at(&key)) else {
            return self.select_item(Some(key));
        };
        self.selection = keys[from.min(to)..=from.max(to)].to_vec();
        self.anchor = anchor;
        self.set_current(Some(key));
    }

    fn toggle(&mut self, key: String) {
        if let Some(i) = self.selection.iter().position(|k| *k == key) {
            self.selection.remove(i);
            let current = self.selection.last().cloned();
            self.set_current(current);
        } else {
            self.selection.push(key.clone());
            self.set_current(Some(key.clone()));
        }
        self.anchor = Some(key);
    }

    /// ⌘A: every card in the folder (Organize), every picture in the list
    /// (Captions), or the Immich tab's "Select all".
    fn select_all(&mut self) -> Task<Message> {
        let all: Vec<String> = match self.tab {
            Tab::Immich => {
                return Task::done(Message::Picker(super::picker::Message::SelectAll));
            }
            Tab::Organize => self
                .project
                .children(&self.folder)
                .iter()
                .map(|c| join_key(&self.folder, c))
                .collect(),
            Tab::Captions => self.items_in_folder(),
        };
        // Keep the current card if there is one, so the view doesn't jump.
        let current = self
            .item
            .clone()
            .filter(|k| all.contains(k))
            .or_else(|| all.first().cloned());
        self.anchor = all.first().cloned();
        self.selection = all;
        self.set_current(current);
        Task::none()
    }

    /// Reads when each picture was taken from its file, for those that don't
    /// say yet (added by hand, or imported before dates were kept). Each file
    /// is read once.
    fn fill_dates(&mut self) {
        let todo: Vec<String> = self
            .project
            .gallery
            .items
            .iter()
            .filter(|(k, i)| i.taken_at.is_none() && !self.dates_checked.contains(*k))
            .map(|(k, _)| k.clone())
            .collect();
        for key in todo {
            let taken = crate::metadata::read_taken_at(&self.project.path_of(&key));
            if let (Some(taken), Some(item)) = (taken, self.project.gallery.items.get_mut(&key)) {
                item.taken_at = Some(taken);
                self.touch();
            }
            self.dates_checked.insert(key);
        }
    }

    /// ⇧⌘D: the folder's pictures and videos from the oldest to the newest.
    /// Sub-folders keep their places; ones with no date go last, in the order
    /// they were.
    fn sort_by_date(&mut self) -> Task<Message> {
        if !self.editable() || self.tab == Tab::Immich {
            return Task::none();
        }
        self.fill_dates();
        let order = self.project.children(&self.folder).to_vec();
        let mut pictures: Vec<(Option<chrono::DateTime<chrono::Utc>>, String)> = order
            .iter()
            .filter_map(|name| {
                let item = self
                    .project
                    .gallery
                    .items
                    .get(&join_key(&self.folder, name))?;
                Some((item.taken_at.map(|t| t.to_utc()), name.clone()))
            })
            .collect();
        pictures.sort_by_key(|(t, _)| (t.is_none(), *t));
        let mut sorted = pictures.into_iter().map(|(_, n)| n);
        let new: Vec<String> = order
            .iter()
            .map(|name| {
                if self
                    .project
                    .gallery
                    .items
                    .contains_key(&join_key(&self.folder, name))
                {
                    sorted.next().expect("as many as there are pictures")
                } else {
                    name.clone()
                }
            })
            .collect();
        if new != order
            && let Some(f) = self.project.gallery.folders.get_mut(&self.folder)
        {
            f.order = new;
            self.touch();
        }
        self.reveal_selection()
    }

    fn is_selected(&self, key: &str) -> bool {
        self.selection.iter().any(|k| k == key)
    }

    /// The selected pictures (not folders), in folder order.
    #[cfg(test)]
    fn selected_pictures(&self) -> Vec<String> {
        self.project
            .children(&self.folder)
            .iter()
            .map(|c| join_key(&self.folder, c))
            .filter(|k| self.is_selected(k) && self.project.gallery.items.contains_key(k))
            .collect()
    }

    /// The selected pictures and folders, in folder order: what moving to
    /// another folder takes along.
    fn selected_cards(&self) -> Vec<String> {
        self.project
            .children(&self.folder)
            .iter()
            .map(|c| join_key(&self.folder, c))
            .filter(|k| self.is_selected(k))
            .collect()
    }

    /// "this picture", "2 pictures and a folder"….
    fn describe(&self, keys: &[String]) -> String {
        let folders = keys.iter().filter(|k| self.project.is_folder(k)).count();
        let pictures = keys.len() - folders;
        let part = |n: usize, one: &str| match n {
            0 => None,
            1 if keys.len() == 1 => Some(format!("this {one}")),
            1 => Some(format!("a {one}")),
            n => Some(format!("{n} {one}s")),
        };
        match (part(pictures, "picture"), part(folders, "folder")) {
            (Some(p), Some(f)) => format!("{p} and {f}"),
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => "nothing".into(),
        }
    }

    /// Whether `to` can take the selection: not where it is now, and not
    /// one of the selected folders or inside one.
    fn can_take(&self, to: &str) -> bool {
        to != self.folder
            && !self
                .selection
                .iter()
                .any(|k| self.project.is_folder(k) && is_within(to, k))
    }

    /// Makes `key` the current card, loading its text into the editor.
    fn set_current(&mut self, key: Option<String>) {
        // Moving on from a picture whose caption was typed: save soon, which
        // renames its file.
        if self.caption_edited && key != self.item {
            self.caption_edited = false;
            if self.name_files && self.editable() {
                self.touch();
            }
        }
        let item = key.as_ref().and_then(|k| self.project.gallery.items.get(k));
        self.caption = item.map(|i| i.caption.clone()).unwrap_or_default();
        self.description =
            text_editor::Content::with_text(item.map(|i| i.description.as_str()).unwrap_or(""));
        self.item =
            key.filter(|k| self.project.gallery.items.contains_key(k) || self.project.is_folder(k));
    }

    /// The selection, if it's a picture (in Organize a folder card can be selected).
    fn selected_picture(&self) -> Option<&String> {
        self.item
            .as_ref()
            .filter(|k| self.project.gallery.items.contains_key(*k))
    }

    pub fn set_window_size(&mut self, size: WindowSize) {
        self.window = size;
    }

    // ----- Keyboard and navigation -----

    /// Key presses no text field used. While typing a caption, ↑/↓ still
    /// arrive (a one-line field has no use for them); ←/→ and ⌫ stay with
    /// the text. ⌘-shortcuts and Tab come through [`shortcut`] instead.
    fn on_key(
        &mut self,
        key: keyboard::Key,
        m: keyboard::Modifiers,
    ) -> Result<Task<Message>, String> {
        use keyboard::Key::Named;
        use keyboard::key::Named as N;
        // ⌘A: select all. Only reaches us when no text field is being typed
        // in (those take ⌘A to select their text).
        if let keyboard::Key::Character(c) = key.as_ref()
            && c.eq_ignore_ascii_case("a")
            && m.command()
            && !m.shift()
            && !m.alt()
            && self.chooser.is_none()
            && self.remove_dialog.is_none()
            && self.rename.is_none()
        {
            return Ok(self.select_all());
        }
        let Named(named) = key.as_ref() else {
            return Ok(Task::none());
        };
        if self.chooser.is_some() || self.rename.is_some() || self.tab == Tab::Immich {
            // The chooser takes its own keys; the Immich tab has no
            // selection of ours to act on.
            return Ok(Task::none());
        }
        if self.remove_dialog.is_some() {
            return match named {
                N::Enter => self.confirm_remove(true),
                N::Escape => self.confirm_remove(false),
                _ => Ok(Task::none()),
            };
        }
        if named == N::Escape && self.drag.take().is_some() {
            return Ok(Task::none());
        }
        // ⌫ or Delete, with or without ⌘ (Finder's ⌘⌫).
        if matches!(named, N::Backspace | N::Delete) && !m.shift() && !m.alt() {
            return self.request_remove();
        }
        if m.command() || m.control() {
            return Ok(Task::none());
        }
        let columns = self.columns() as isize;
        let (more, alt) = (m.shift(), m.alt());
        Ok(match (self.tab, named) {
            (_, N::ArrowLeft) if alt => self.move_selected(-1),
            (_, N::ArrowRight) if alt => self.move_selected(1),
            _ if alt => Task::none(),
            (Tab::Organize, N::ArrowLeft) => self.move_selection(-1, more),
            (Tab::Organize, N::ArrowRight) => self.move_selection(1, more),
            (Tab::Organize, N::ArrowUp) => self.move_selection(-columns, more),
            (Tab::Organize, N::ArrowDown) => self.move_selection(columns, more),
            (Tab::Organize, N::Enter) if !more => match self.item.clone() {
                Some(key) => self.open(key),
                None => Task::none(),
            },
            (Tab::Captions, N::ArrowUp | N::ArrowLeft) => self.navigate_step(-1, more),
            (Tab::Captions, N::ArrowDown | N::ArrowRight) => self.navigate_step(1, more),
            (Tab::Captions, N::Enter) if !more => operation::focus(caption_id()),
            (Tab::Captions, N::Space) if !more => {
                self.play_pause()?;
                Task::none()
            }
            _ => Task::none(),
        })
    }

    fn on_shortcut(&mut self, shortcut: Shortcut) -> Task<Message> {
        if self.remove_dialog.is_some() || self.chooser.is_some() || self.rename.is_some() {
            return Task::none();
        }
        match shortcut {
            Shortcut::MoveToFolder if self.tab == Tab::Immich => Task::none(),
            Shortcut::MoveToFolder => self.open_chooser(),
            Shortcut::Tab(tab) => self.navigate_tab(tab),
            Shortcut::Caption => self.focus_field(Field::Caption),
            Shortcut::Description => self.focus_field(Field::Description),
            Shortcut::SortByDate => self.sort_by_date(),
            Shortcut::RenameFolder => self.open_rename(),
            Shortcut::FocusNext => operation::focus_next(),
            Shortcut::FocusPrevious => operation::focus_previous(),
        }
    }

    /// Puts the cursor at the end of the caption or description of the
    /// selected picture, switching to Captions first if needed (with the
    /// folder's first picture if no picture is selected).
    fn focus_field(&mut self, field: Field) -> Task<Message> {
        if self.tab != Tab::Captions
            && (self.dirty || self.save_flight.is_some() || !self.pending_navigation.is_empty())
        {
            self.pending_navigation
                .push_back(Navigation::Tab(Tab::Captions));
            self.pending_navigation.push_back(Navigation::Focus(field));
            self.waiting = true;
            return Task::batch([self.start_save(false), waiting_animation()]);
        }
        let reveal = self.show_tab(Tab::Captions);
        if self.selected_picture().is_none() {
            return reveal;
        }
        let focus = match field {
            Field::Caption => Task::batch([
                operation::focus(caption_id()),
                operation::move_cursor_to_end(caption_id()),
            ]),
            Field::Description => {
                let end = text_editor::Motion::DocumentEnd;
                self.description.perform(text_editor::Action::Move(end));
                operation::focus(description_id())
            }
        };
        Task::batch([reveal, focus])
    }

    fn show_tab(&mut self, tab: Tab) -> Task<Message> {
        self.tab = tab;
        if tab == Tab::Captions {
            // Writing needs a picture: keep the selection if it is one, else the first.
            let here = self.items_in_folder();
            if !self.item.as_ref().is_some_and(|k| here.contains(k)) {
                self.select_item(here.into_iter().next());
            }
        }
        self.reveal_selection()
    }

    fn navigate_tab(&mut self, tab: Tab) -> Task<Message> {
        if tab == self.tab && self.pending_navigation.is_empty() {
            return self.show_tab(tab);
        }
        if self.dirty || self.save_flight.is_some() || !self.pending_navigation.is_empty() {
            if self.tab == Tab::Captions && tab != Tab::Captions {
                self.prepare_to_leave_caption();
            }
            self.pending_navigation.push_back(Navigation::Tab(tab));
            self.waiting = true;
            return Task::batch([self.start_save(false), waiting_animation()]);
        }
        self.show_tab(tab)
    }

    /// Opens a folder card, or a picture in Captions with the caption field ready.
    fn open(&mut self, key: String) -> Task<Message> {
        if self.project.is_folder(&key) {
            self.folder = key;
            self.select_item(None);
            self.grid_viewport = None;
            return operation::scroll_to(grid_id(), AbsoluteOffset { x: 0.0, y: 0.0 });
        }
        self.tab = Tab::Captions;
        self.select_item(Some(key));
        Task::batch([
            self.reveal_selection(),
            operation::focus(caption_id()),
            operation::move_cursor_to_end(caption_id()),
        ])
    }

    fn navigate_open(&mut self, key: String) -> Task<Message> {
        if self.project.is_folder(&key) {
            return self.open(key);
        }
        if self.dirty || self.save_flight.is_some() || !self.pending_navigation.is_empty() {
            if self.tab == Tab::Captions {
                self.prepare_to_leave_caption();
            }
            self.pending_navigation.push_back(Navigation::Open(key));
            self.waiting = true;
            return Task::batch([self.start_save(false), waiting_animation()]);
        }
        self.open(key)
    }

    fn can_step(&self, delta: isize) -> bool {
        let items = self.items_in_folder();
        self.item
            .as_ref()
            .and_then(|key| items.iter().position(|item| item == key))
            .and_then(|at| at.checked_add_signed(delta))
            .is_some_and(|next| items.get(next).is_some())
    }

    fn navigate_step(&mut self, delta: isize, extend: bool) -> Task<Message> {
        if !self.can_step(delta) {
            return self.step(delta, extend);
        }
        if self.dirty || self.save_flight.is_some() || !self.pending_navigation.is_empty() {
            self.prepare_to_leave_caption();
            self.pending_navigation
                .push_back(Navigation::Step { delta, extend });
            self.waiting = true;
            return Task::batch([self.start_save(false), waiting_animation()]);
        }
        self.step(delta, extend)
    }

    fn prepare_to_leave_caption(&mut self) {
        if self.caption_edited {
            self.caption_edited = false;
            if self.name_files && self.editable() {
                self.touch();
            }
        }
    }

    fn run_navigation(&mut self, navigation: Navigation) -> Task<Message> {
        match navigation {
            Navigation::Tab(tab) => self.show_tab(tab),
            Navigation::Step { delta, extend } => self.step(delta, extend),
            Navigation::Open(key) => self.open(key),
            Navigation::Focus(field) => self.focus_field(field),
        }
    }

    /// Organize: moves the selection by `delta` cards (±1, or ± a row);
    /// with `extend` (Shift) the cards passed over are selected too.
    fn move_selection(&mut self, delta: isize, extend: bool) -> Task<Message> {
        let children = self.project.children(&self.folder);
        if children.is_empty() {
            return Task::none();
        }
        let last = children.len() as isize - 1;
        let at = self.item.as_ref().and_then(|k| {
            children
                .iter()
                .position(|c| join_key(&self.folder, c) == *k)
        });
        let to = match at {
            None => 0,
            Some(at) => (at as isize + delta).clamp(0, last),
        };
        let key = join_key(&self.folder, &children[to as usize]);
        if extend && at.is_some() {
            self.extend_to(key);
        } else {
            self.select_item(Some(key));
        }
        self.reveal_selection()
    }

    /// Captions: previous or next picture, keeping the caption field's focus;
    /// with `extend` (Shift) keeping the pictures passed over selected.
    fn step(&mut self, delta: isize, extend: bool) -> Task<Message> {
        let items = self.items_in_folder();
        let at = self
            .item
            .as_ref()
            .and_then(|k| items.iter().position(|i| i == k));
        if let Some(at) = at
            && let Some(next) = at.checked_add_signed(delta).and_then(|i| items.get(i))
        {
            if extend {
                self.extend_to(next.clone());
            } else {
                self.select_item(Some(next.clone()));
            }
            return Task::batch([
                self.reveal_selection(),
                operation::move_cursor_to_end(caption_id()),
            ]);
        }
        Task::none()
    }

    /// Moves the selected cards one place earlier (-1) or later (+1), together.
    fn move_selected(&mut self, delta: isize) -> Task<Message> {
        if !self.editable() {
            return Task::none();
        }
        let names: Vec<String> = self
            .project
            .children(&self.folder)
            .iter()
            .filter(|c| self.is_selected(&join_key(&self.folder, c)))
            .cloned()
            .collect();
        if self.project.move_children(&self.folder, &names, delta < 0) {
            self.touch();
        }
        self.reveal_selection()
    }

    /// Whether [`Self::move_selected`] would move anything.
    fn can_move(&self, delta: isize) -> bool {
        let selected: Vec<bool> = self
            .project
            .children(&self.folder)
            .iter()
            .map(|c| self.is_selected(&join_key(&self.folder, c)))
            .collect();
        let gap_before = |i: usize| selected[i] && !selected[i - 1];
        let gap_after = |i: usize| selected[i - 1] && !selected[i];
        self.editable()
            && (1..selected.len()).any(|i| {
                if delta < 0 {
                    gap_before(i)
                } else {
                    gap_after(i)
                }
            })
    }

    /// ⌫ or the Remove button: asks first, unless "Don't ask again" was
    /// ticked. Always asks for folders, which may hold many pictures.
    fn request_remove(&mut self) -> Result<Task<Message>, String> {
        let keys = self.selected_cards();
        if !self.editable() || keys.is_empty() {
            return Ok(Task::none());
        }
        let folders: Vec<&String> = keys.iter().filter(|k| self.project.is_folder(k)).collect();
        if !self.ask_before_removing && folders.is_empty() {
            return self.remove_now(keys);
        }
        let inside = self
            .project
            .gallery
            .items
            .keys()
            .filter(|k| folders.iter().any(|f| is_within(k, f)))
            .count();
        self.remove_dialog = Some(RemoveDialog {
            what: self.describe(&keys),
            folders: folders.len(),
            inside,
            keys,
            dont_ask: false,
        });
        // Out of any text field, so Return and Esc reach the dialog.
        Ok(operation::focus(iced::widget::Id::new("no-field")))
    }

    fn confirm_remove(&mut self, yes: bool) -> Result<Task<Message>, String> {
        let Some(dialog) = self.remove_dialog.take() else {
            return Ok(Task::none());
        };
        if !yes {
            return Ok(Task::none());
        }
        let mut remembered = Ok(());
        if dialog.dont_ask {
            self.ask_before_removing = false;
            if !cfg!(test) {
                remembered = Settings::update(|s| s.skip_remove_confirmation = true).map(|_| ());
            }
        }
        let task = self.remove_now(dialog.keys)?;
        remembered.map_err(|e| format!("Couldn't remember “Don't ask again”: {e}"))?;
        Ok(task)
    }

    /// Removes the pictures and saves at once (their files have moved), then
    /// selects the card after them, or before them at the end of the folder.
    fn remove_now(&mut self, keys: Vec<String>) -> Result<Task<Message>, String> {
        if self.save_flight.is_some() {
            return Ok(Task::none());
        }
        let _transaction = self.begin_organization()?;
        let next = self.next_after(&keys);
        let removed = self.project.remove_items(&keys);
        let items = &self.project.gallery.items;
        self.thumbs.retain(|k, _| items.contains_key(k));
        if self
            .preview
            .as_ref()
            .is_some_and(|(k, _)| !items.contains_key(k))
        {
            self.preview = None;
        }
        self.select_item(next);
        let saved = self.persist_if_editable();
        removed.map_err(|e| format!("Couldn't remove it: {e}"))?;
        saved?;
        Ok(self.reveal_selection())
    }

    /// Moves the selected pictures into the folder `to` and saves at once
    /// (their files have moved). The selection goes on to the card after
    /// them, as when removing.
    fn move_to_folder(&mut self, to: String) -> Result<Task<Message>, String> {
        if self.save_flight.is_some() {
            return Ok(Task::none());
        }
        self.chooser = None;
        self.drop_target = None;
        let keys = self.selected_cards();
        if !self.editable() || keys.is_empty() || !self.can_take(&to) {
            return Ok(Task::none());
        }
        let _transaction = self.begin_organization()?;
        let next = self.next_after(&keys);
        let mut moved = Vec::new();
        let result = self.project.move_items(&keys, &to, &mut moved);
        // Keys inside a moved folder change too.
        let rekey = |k: &String| {
            moved.iter().find_map(|(old, new)| {
                k.strip_prefix(old.as_str())
                    .filter(|rest| rest.is_empty() || rest.starts_with('/'))
                    .map(|rest| format!("{new}{rest}"))
            })
        };
        self.thumbs = std::mem::take(&mut self.thumbs)
            .into_iter()
            .map(|(k, v)| (rekey(&k).unwrap_or(k), v))
            .collect();
        if let Some((key, _)) = &mut self.preview
            && let Some(new) = rekey(key)
        {
            *key = new;
        }
        self.select_item(next);
        let saved = self.persist_if_editable();
        result.map_err(|e| format!("Couldn't move it: {e}"))?;
        saved?;
        Ok(self.reveal_selection())
    }

    /// The folder ⌘R renames: the selected folder card, else the folder
    /// being shown (not the gallery itself).
    fn rename_target(&self) -> Option<String> {
        if !self.editable() || self.tab == Tab::Immich {
            return None;
        }
        let cards = self.selected_cards();
        match cards.as_slice() {
            [one] if self.tab == Tab::Organize && self.project.is_folder(one) => Some(one.clone()),
            _ => (!self.folder.is_empty()).then(|| self.folder.clone()),
        }
    }

    /// ⌘R: asks for the folder's new name.
    fn open_rename(&mut self) -> Task<Message> {
        let Some(key) = self.rename_target() else {
            return Task::none();
        };
        let name = key.rsplit('/').next().unwrap_or(&key).to_string();
        self.rename = Some(RenameDialog { key, name });
        Task::batch([
            operation::focus(rename_field_id()),
            operation::select_all(rename_field_id()),
        ])
    }

    /// Save in the rename dialog: renames the folder and saves at once (its
    /// files have moved). A name that's taken leaves the dialog open; it
    /// already says why.
    fn confirm_rename(&mut self) -> Result<Task<Message>, String> {
        if self.save_flight.is_some() {
            return Ok(Task::none());
        }
        let Some(dialog) = &self.rename else {
            return Ok(Task::none());
        };
        if self
            .project
            .folder_name_problem(&dialog.key, &dialog.name)
            .is_some()
        {
            return Ok(Task::none());
        }
        let _transaction = self.begin_organization()?;
        let RenameDialog { key, name } = self.rename.take().expect("checked above");
        let result = self.project.rename_folder(&key, &name);
        if let Ok(new) = &result {
            let rekey = |k: &mut String| {
                if is_within(k, &key) && !key.is_empty() {
                    *k = format!("{new}{}", &k[key.len()..]);
                }
            };
            rekey(&mut self.folder);
            self.item.iter_mut().for_each(rekey);
            self.anchor.iter_mut().for_each(rekey);
            self.selection.iter_mut().for_each(rekey);
            if let Some((k, _)) = &mut self.preview {
                rekey(k);
            }
            self.thumbs = std::mem::take(&mut self.thumbs)
                .into_iter()
                .map(|(mut k, v)| {
                    rekey(&mut k);
                    (k, v)
                })
                .collect();
            self.dates_checked = std::mem::take(&mut self.dates_checked)
                .into_iter()
                .map(|mut k| {
                    rekey(&mut k);
                    k
                })
                .collect();
            self.video = None;
        }
        let saved = self.persist_if_editable();
        result.map_err(|e| format!("Couldn't rename the folder: {e}"))?;
        saved?;
        Ok(Task::none())
    }

    /// ⇧⌘M: choose a folder for the selected pictures and folders.
    fn open_chooser(&mut self) -> Task<Message> {
        let keys = self.selected_cards();
        if !self.editable() || keys.is_empty() {
            return Task::none();
        }
        self.chooser = Some(FolderChooser {
            what: self.describe(&keys),
            filter: String::new(),
            highlighted: 0,
            viewport: (0.0, CHOOSER_HEIGHT),
        });
        Task::batch([
            operation::focus(chooser_filter_id()),
            operation::scroll_to(chooser_list_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
        ])
    }

    /// The folders the chooser offers: every one that can take the selection
    /// (see [`Self::can_take`]), matching the filter (any part of the name or
    /// path, ignoring case).
    fn chooser_options(&self) -> Vec<FolderChoice> {
        let filter = self
            .chooser
            .as_ref()
            .map(|c| c.filter.trim().to_lowercase())
            .unwrap_or_default();
        self.all_folders()
            .into_iter()
            .filter(|f| self.can_take(&f.key) && f.label.to_lowercase().contains(&filter))
            .collect()
    }

    fn reveal_chosen(&self) -> Task<Message> {
        let Some(c) = &self.chooser else {
            return Task::none();
        };
        let top = c.highlighted as f32 * (CHOOSER_ROW + CHOOSER_GAP);
        scroll_into_view(chooser_list_id(), top, CHOOSER_ROW, c.viewport)
    }

    /// The card to select once `keys` leave the folder: the first one after
    /// them, or else the last one before them.
    fn next_after(&self, keys: &[String]) -> Option<String> {
        let around: Vec<String> = match self.tab {
            Tab::Organize | Tab::Immich => self
                .project
                .children(&self.folder)
                .iter()
                .map(|c| join_key(&self.folder, c))
                .collect(),
            Tab::Captions => self.items_in_folder(),
        };
        let kept = |k: &&String| !keys.contains(k);
        around
            .iter()
            .rposition(|k| keys.contains(k))
            .and_then(|last| {
                around[last + 1..]
                    .iter()
                    .find(kept)
                    .or_else(|| around[..last].iter().rev().find(kept))
                    .cloned()
            })
    }

    /// Cards per row in the Organize grid, from the window width.
    fn columns(&self) -> usize {
        let width = self.window.width - SIDEBAR - GRID_CHROME;
        (((width + GAP) / (CARD_WIDTH + GAP)).floor() as usize).max(1)
    }

    /// Scrolls the grid or list so the selection is in view.
    fn reveal_selection(&self) -> Task<Message> {
        let Some(key) = &self.item else {
            return Task::none();
        };
        match self.tab {
            Tab::Organize => {
                let children = self.project.children(&self.folder);
                let Some(i) = children
                    .iter()
                    .position(|c| join_key(&self.folder, c) == *key)
                else {
                    return Task::none();
                };
                let top = (i / self.columns()) as f32 * (CARD_HEIGHT + GAP);
                let viewport = self
                    .grid_viewport
                    .unwrap_or((0.0, self.window.height - GRID_TOP));
                scroll_into_view(grid_id(), top, CARD_HEIGHT, viewport)
            }
            Tab::Captions => {
                let Some(i) = self.items_in_folder().iter().position(|k| k == key) else {
                    return Task::none();
                };
                let top = i as f32 * (LIST_ROW + LIST_GAP);
                let viewport = self
                    .list_viewport
                    .unwrap_or((0.0, self.window.height - LIST_TOP));
                scroll_into_view(list_id(), top, LIST_ROW, viewport)
            }
            Tab::Immich => Task::none(),
        }
    }

    fn current_item_mut(&mut self) -> Option<&mut Item> {
        self.project.gallery.items.get_mut(self.item.as_ref()?)
    }

    /// `connected`: whether there is a working Immich connection.
    /// `immich`: the Immich tab's picker, when that tab shows and there is one.
    pub fn view<'a>(
        &'a self,
        connected: bool,
        immich: Option<Element<'a, super::picker::Message>>,
    ) -> Element<'a, Message> {
        let body = match (self.tab, immich) {
            (Tab::Organize, _) => self.organize_view(),
            (Tab::Captions, _) => self.captions_view(),
            (Tab::Immich, Some(picker)) => picker.map(Message::Picker),
            (Tab::Immich, None) => not_connected(connected),
        };
        let screen = column![self.header(), rule::horizontal(1), body];
        let screen = Shortcuts::new(screen, |key, m| shortcut(key, m).map(Message::Shortcut));
        // Follow the pointer only while a press may become a drag.
        let mut screen = mouse_area(screen).on_release(Message::PointerReleased);
        if self.drag.is_some() {
            screen = screen.on_move(Message::PointerMoved);
        }
        let mut layers: Vec<Element<'_, Message>> = vec![screen.into()];
        if let Some(drag) = self.drag.as_ref().filter(|d| d.started) {
            layers.push(self.drag_badge(drag.at));
        }
        let dialog = match (&self.remove_dialog, &self.chooser, &self.rename) {
            (Some(d), _, _) => Some(remove_dialog(d)),
            (None, Some(c), _) => Some(self.chooser_dialog(c)),
            (None, None, Some(r)) => Some(self.rename_dialog(r)),
            (None, None, None) => None,
        };
        if let Some(dialog) = dialog {
            let dim = center(dialog).style(|_| container::Style {
                background: Some(iced::Color::BLACK.scale_alpha(0.35).into()),
                ..Default::default()
            });
            layers.push(opaque(dim));
        }
        if self.waiting {
            let spinner = ["◴", "◷", "◶", "◵"][self.waiting_frame % 4];
            let message = column![
                row![text(spinner).size(22), text("Saving changes…").size(17)]
                    .spacing(12)
                    .align_y(iced::Center),
                progress_bar(0.0..=1.0, 0.5),
            ]
            .spacing(12)
            .width(240);
            let modal = center(
                container(message)
                    .padding(20)
                    .style(container::bordered_box),
            )
            .style(|_| container::Style {
                background: Some(iced::Color::BLACK.scale_alpha(0.35).into()),
                ..Default::default()
            });
            layers.push(opaque(modal));
        }
        stack(layers).into()
    }

    /// Follows the pointer during a drag: what's moving, and where to.
    fn drag_badge(&self, at: Point) -> Element<'_, Message> {
        let what = self.describe(&self.selected_cards());
        let (label, ready) = match self.valid_drop_target() {
            Some(to) => (format!("Move {what} to {}", folder_label(to)), true),
            None => (capitalize(&what), false),
        };
        let badge =
            container(text(label).size(13))
                .padding([4, 10])
                .style(move |t: &iced::Theme| {
                    let palette = t.extended_palette();
                    let pair = if ready {
                        palette.primary.strong
                    } else {
                        palette.background.strong
                    };
                    container::Style {
                        background: Some(pair.color.into()),
                        text_color: Some(pair.text),
                        border: iced::Border::default().rounded(6),
                        ..Default::default()
                    }
                });
        container(badge)
            .padding(iced::Padding {
                top: at.y + 14.0,
                left: at.x + 14.0,
                ..Default::default()
            })
            .into()
    }

    /// The folder a drag is over, if it can take what's dragged.
    fn valid_drop_target(&self) -> Option<&String> {
        self.drag.as_ref().filter(|d| d.started)?;
        self.drop_target.as_ref().filter(|t| self.can_take(t))
    }

    /// The new name, with why it can't be used, if it can't: Save stays off
    /// until it can.
    fn rename_dialog<'a>(&self, dialog: &'a RenameDialog) -> Element<'a, Message> {
        let current = dialog.key.rsplit('/').next().unwrap_or(&dialog.key);
        let problem = self.project.folder_name_problem(&dialog.key, &dialog.name);
        let unchanged = dialog.name.trim() == current;
        let mut body = column![
            text(format!("Rename “{current}”")).size(18),
            text_input("Folder name", &dialog.name)
                .id(rename_field_id())
                .on_input(Message::RenameChanged),
        ]
        .spacing(12);
        if let Some(problem) = problem.clone() {
            body = body.push(text(problem).size(13).style(text::danger));
        }
        let buttons = row![
            text("Return saves · Esc cancels")
                .size(12)
                .style(text::secondary),
            space::horizontal(),
            button("Cancel")
                .style(button::secondary)
                .on_press(Message::RenameConfirmed(false)),
            button("Save").on_press_maybe(
                (problem.is_none() && !unchanged).then_some(Message::RenameConfirmed(true))
            ),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let dialog = container(body.push(buttons))
            .padding(20)
            .width(440)
            .style(dialog_style);
        Shortcuts::new(dialog, rename_key).into()
    }

    fn chooser_dialog(&self, chooser: &FolderChooser) -> Element<'_, Message> {
        let title = format!("Move {} to…", chooser.what);
        let options = self.chooser_options();
        let list: Element<'_, Message> = if options.is_empty() {
            text(if chooser.filter.trim().is_empty() {
                "There's no folder to move it to. Make one in the sidebar first."
            } else {
                "No folder matches."
            })
            .size(13)
            .style(text::secondary)
            .into()
        } else {
            let rows = options.into_iter().enumerate().map(|(i, f)| {
                let style = if i == chooser.highlighted {
                    button::primary
                } else {
                    button::text
                };
                button(text(f.label).size(14))
                    .style(style)
                    .width(Length::Fill)
                    .height(CHOOSER_ROW)
                    .on_press(Message::MoveToFolder(f.key))
                    .into()
            });
            let list = scrollable(column(rows).spacing(CHOOSER_GAP))
                .id(chooser_list_id())
                .on_scroll(|v| Message::ChooserScrolled(v.absolute_offset().y, v.bounds().height))
                .height(Length::Shrink);
            container(list).max_height(CHOOSER_HEIGHT).into()
        };
        let body = column![
            text(title).size(18),
            text_input("Type to filter folders", &chooser.filter)
                .id(chooser_filter_id())
                .on_input(Message::ChooserFilter),
            list,
            row![
                text(format!("↑/↓ choose · {RETURN} moves · Esc cancels"))
                    .size(12)
                    .style(text::secondary),
                space::horizontal(),
                button("Cancel")
                    .style(button::secondary)
                    .on_press(Message::ChooserCancel),
            ]
            .align_y(iced::Center),
        ]
        .spacing(12);
        let dialog = container(body).padding(20).width(420).style(dialog_style);
        // The chooser's keys come first, even in the filter field.
        Shortcuts::new(dialog, chooser_key).into()
    }

    fn header(&self) -> Element<'_, Message> {
        let blocked = self
            .blocked_picture
            .as_ref()
            .filter(|(key, _)| self.tab == Tab::Captions && self.selected_picture() == Some(key));
        let status: Element<'_, Message> = match (&self.importing, blocked) {
            // A bar for more than a couple; a few go by quickly.
            (Some(p), _) if p.total > 2 => row![
                text(format!(
                    "Adding {} of {}…",
                    (p.done + 1).min(p.total),
                    p.total
                )),
                progress_bar(0.0..=p.total as f32, p.done as f32)
                    .length(180)
                    .girth(8),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
            (Some(p), _) => text(format!("Adding {} of {}…", p.done + 1, p.total)).into(),
            (None, None) => text("Editing").into(),
            (None, Some((_, info))) => {
                let (label, can_break, button_label) = if self.blocked_transaction {
                    let stale = info.as_ref().is_none_or(|i| i.is_stale(chrono::Utc::now()));
                    let holder = info
                        .as_ref()
                        .map(|i| format!("{} on {}", i.user, i.host))
                        .unwrap_or_else(|| "an unknown editor".into());
                    (
                        format!("Project transaction held by {holder}"),
                        stale,
                        "Break project lock…",
                    )
                } else {
                    match info {
                        Some(i) => (
                            format!(
                                "Picture open by {} on {} since {}",
                                i.user,
                                i.host,
                                i.acquired_at
                                    .with_timezone(&chrono::Local)
                                    .format("%b %-d %H:%M")
                            ),
                            i.is_stale(chrono::Utc::now()),
                            "Break picture lock…",
                        ),
                        None => (
                            "Picture lock is unreadable".into(),
                            true,
                            "Break picture lock…",
                        ),
                    }
                };
                row![
                    text(label),
                    button(button_label).on_press_maybe(can_break.then_some(Message::BreakLock)),
                ]
                .spacing(8)
                .into()
            }
        };
        let tab = |label: &'static str, tab, shortcut: &'static str| {
            button(
                row![
                    text(label),
                    text(format!("{CMD}{shortcut}"))
                        .size(11)
                        .style(text::secondary)
                ]
                .spacing(6)
                .align_y(iced::Center),
            )
            .style(if self.tab == tab {
                button::primary
            } else {
                button::secondary
            })
            .on_press(Message::ShowTab(tab))
        };
        row![
            text(&self.project.gallery.title).size(20),
            row![
                tab("Organize", Tab::Organize, "1"),
                tab("Captions", Tab::Captions, "2"),
                tab("Immich", Tab::Immich, "3"),
            ]
            .spacing(2),
            space::horizontal(),
            status,
            button("Save").on_press_maybe(self.dirty.then_some(Message::Save)),
            button("Close")
                .style(button::secondary)
                .on_press_maybe(self.importing.is_none().then_some(Message::Close)),
        ]
        .spacing(12)
        .padding(10)
        .align_y(iced::Center)
        .into()
    }

    // ----- Organize -----

    fn organize_view(&self) -> Element<'_, Message> {
        row![
            container(self.folder_tree()).width(240).padding(10),
            rule::vertical(1),
            container(self.grid()).width(Length::Fill).padding(10),
        ]
        .height(Length::Fill)
        .into()
    }

    fn folder_tree(&self) -> Element<'_, Message> {
        let mut buttons = vec![self.folder_button("", "Gallery root", 0)];
        self.collect_subfolders("", 1, &mut buttons);
        let list = column(buttons).spacing(2);

        let mut col = column![scrollable(list).height(Length::Fill)].spacing(8);
        if self.editable() {
            col = col.push(
                row![
                    text_input("New folder", &self.new_folder_name)
                        .on_input(Message::NewFolderNameChanged)
                        .on_submit(Message::CreateFolder),
                    button("+").on_press(Message::CreateFolder),
                ]
                .spacing(4),
            );
        }
        if !self.project.missing.is_empty() {
            col =
                col.push(text(format!("{} missing file(s)", self.project.missing.len())).size(12));
        }
        col.into()
    }

    /// Appends a button per sub-folder of `parent`, depth-first, in display order.
    fn collect_subfolders<'a>(
        &'a self,
        parent: &str,
        depth: u16,
        out: &mut Vec<Element<'a, Message>>,
    ) {
        for name in self.project.children(parent) {
            let key = join_key(parent, name);
            if self.project.is_folder(&key) {
                out.push(self.folder_button(&key, name, depth));
                self.collect_subfolders(&key, depth + 1, out);
            }
        }
    }

    fn folder_button<'a>(&self, key: &str, label: &'a str, depth: u16) -> Element<'a, Message> {
        let target = self.valid_drop_target().is_some_and(|t| t == key);
        let style = if self.folder == key || target {
            button::primary
        } else {
            button::text
        };
        let button = button(text(label))
            .style(style)
            .width(Length::Fill)
            .padding([4, 8 + depth * 14])
            .on_press(Message::SelectFolder(key.to_string()));
        mouse_area(button)
            .on_enter(Message::DropTarget(key.to_string()))
            .on_exit(Message::DropTargetLeft(key.to_string()))
            .into()
    }

    /// The current folder's sub-folders and pictures as fixed-size cards, in
    /// gallery order, laid out in as many columns as the window allows (the
    /// same count the arrow keys use).
    fn grid(&self) -> Element<'_, Message> {
        let children = self.project.children(&self.folder);
        let items = self.items_in_folder();
        let captioned = items
            .iter()
            .filter(|k| !self.project.gallery.items[*k].caption.trim().is_empty())
            .count();
        let selected = self.selection.len();
        let mut counts = format!("{} picture(s), {captioned} with a caption", items.len());
        if selected > 1 {
            counts.push_str(&format!(" · {selected} selected"));
        }
        let can_remove = self.editable() && !self.selected_cards().is_empty();
        let toolbar = row![
            text(folder_label(&self.folder)).size(16),
            text(counts).size(12).style(text::secondary),
            space::horizontal(),
            text(format!(
                "Arrows select (Shift: more) · {ALT}←/→ moves · {SHIFT_CMD}M or drag to a folder \
                 · {DELETE} removes"
            ))
            .size(12)
            .style(text::secondary),
            button(text("◀ Earlier").size(13))
                .style(button::secondary)
                .on_press_maybe(self.can_move(-1).then_some(Message::MoveSelected(-1))),
            button(text("Later ▶").size(13))
                .style(button::secondary)
                .on_press_maybe(self.can_move(1).then_some(Message::MoveSelected(1))),
            button(text("Remove").size(13))
                .style(button::secondary)
                .on_press_maybe(can_remove.then_some(Message::Remove)),
        ]
        .spacing(10)
        .align_y(iced::Center);

        if children.is_empty() {
            return column![
                toolbar,
                text("This folder is empty. Use the Immich tab ({CMD}3) to add photos and videos."),
            ]
            .spacing(12)
            .into();
        }
        let mut cards = children
            .iter()
            .map(|name| {
                let key = join_key(&self.folder, name);
                if self.project.is_folder(&key) {
                    self.folder_card(key, name)
                } else {
                    self.picture_card(key, name)
                }
            })
            .peekable();
        let mut rows: Vec<Element<'_, Message>> = Vec::new();
        while cards.peek().is_some() {
            let chunk: Vec<_> = cards.by_ref().take(self.columns()).collect();
            rows.push(row(chunk).spacing(GAP).into());
        }
        column![
            toolbar,
            scrollable(column(rows).spacing(GAP))
                .id(grid_id())
                .on_scroll(|v| Message::GridScrolled(v.absolute_offset().y, v.bounds().height))
                .width(Length::Fill)
                .height(Length::Fill),
        ]
        .spacing(12)
        .into()
    }

    fn folder_card<'a>(&self, key: String, name: &'a str) -> Element<'a, Message> {
        let selected = self.is_selected(&key);
        let count = self.project.children(&key).len();
        let face = container(
            column![
                text("Folder").size(12).style(text::secondary),
                text(name).size(16),
                text(format!("{count} item(s)"))
                    .size(12)
                    .style(text::secondary),
            ]
            .spacing(4)
            .align_x(iced::Center),
        )
        .center(THUMB)
        .style(|t: &iced::Theme| container::Style {
            background: Some(t.extended_palette().background.weak.color.into()),
            border: iced::Border::default().rounded(4),
            ..Default::default()
        });
        let hint = text("Double-click to open").size(11).style(text::secondary);
        let card = container(column![face, hint].spacing(6))
            .padding(8)
            .width(CARD_WIDTH)
            .height(CARD_HEIGHT)
            .style(card_style(
                selected || self.valid_drop_target() == Some(&key),
            ));
        mouse_area(card)
            .on_press(Message::SelectItem(key.clone()))
            .on_double_click(Message::Open(key.clone()))
            .on_enter(Message::DropTarget(key.clone()))
            .on_exit(Message::DropTargetLeft(key))
            .interaction(mouse::Interaction::Pointer)
            .into()
    }

    fn picture_card<'a>(&'a self, key: String, name: &'a str) -> Element<'a, Message> {
        let item = &self.project.gallery.items[&key];
        let selected = self.is_selected(&key);
        let caption = item.caption.trim();
        let caption: Element<'_, Message> = if caption.is_empty() {
            text("No caption yet")
                .size(13)
                .style(text::secondary)
                .into()
        } else {
            text(truncate(caption, 60)).size(13).into()
        };
        let kind = if is_video(name) { " · video" } else { "" };
        let card = container(
            column![
                self.picture(&key, THUMB, Size::Thumb),
                // Fixed height (two lines), so every card is the same size.
                container(caption).height(CAPTION_HEIGHT).clip(true),
                text(format!("{name}{kind}"))
                    .size(11)
                    .style(text::secondary),
            ]
            .spacing(6),
        )
        .padding(8)
        .width(CARD_WIDTH)
        .height(CARD_HEIGHT)
        .clip(true)
        .style(card_style(selected));
        mouse_area(card)
            .on_press(Message::SelectItem(key.clone()))
            .on_double_click(Message::Open(key))
            .interaction(mouse::Interaction::Pointer)
            .into()
    }

    /// The thumbnail or preview of `key`, centered in a `side`×`side` box.
    fn picture(&self, key: &str, side: f32, size: Size) -> Element<'_, Message> {
        let state = match size {
            Size::Thumb => self.thumbs.get(key),
            Size::Preview => self
                .preview
                .as_ref()
                .filter(|(k, _)| k == key)
                .map(|(_, p)| p),
        };
        let content: Element<'_, Message> = match state {
            Some(Picture::Ready(handle)) => image(handle.clone())
                .content_fit(ContentFit::Contain)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            Some(Picture::Failed(e)) => text(format!("No picture: {e}"))
                .size(12)
                .style(text::danger)
                .into(),
            Some(Picture::Loading) | None => {
                text("Loading…").size(12).style(text::secondary).into()
            }
        };
        let boxed = container(content).style(|t: &iced::Theme| container::Style {
            background: Some(t.extended_palette().background.weak.color.into()),
            ..Default::default()
        });
        if side.is_finite() {
            boxed.center(side).into()
        } else {
            boxed.center(Length::Fill).into()
        }
    }

    // ----- Captions -----

    /// The current picture's video player, loading it if needed. `None` if
    /// the current picture isn't a video.
    fn load_video(&mut self) -> Result<Option<&mut Video>, String> {
        let Some(key) = self.selected_picture().filter(|k| is_video(k)).cloned() else {
            return Ok(None);
        };
        if self.video.as_ref().is_none_or(|v| v.key != key) {
            let player = crate::player::Player::open(&self.project.path_of(&key))?;
            self.video = Some(Video {
                key,
                player,
                frame: None,
                frame_due: true,
                error: None,
            });
        }
        Ok(self.video.as_mut())
    }

    /// Space / the Play button.
    fn play_pause(&mut self) -> Result<(), String> {
        if !cfg!(any(target_os = "macos", windows)) {
            return self.update(Message::OpenVideo).map(|_| ());
        }
        if let Some(video) = self.load_video()? {
            if video.player.is_playing() {
                video.player.pause();
                // The frame it stopped on.
                video.frame_due = true;
            } else {
                video.player.play();
            }
        }
        Ok(())
    }

    /// Frames while a video plays, or until one shows after loading or
    /// seeking. Nothing otherwise, so a paused video costs nothing.
    pub fn subscription(&self) -> iced::Subscription<Message> {
        match &self.video {
            Some(v) if v.frame_due || v.player.is_playing() => {
                iced::window::frames().map(|_| Message::VideoFrame)
            }
            _ => iced::Subscription::none(),
        }
    }

    /// The video's picture and its controls: Play/Pause, a slider through
    /// it, and the time.
    fn video_view<'a>(&'a self, key: &'a str) -> Element<'a, Message> {
        let video = self.video.as_ref().filter(|v| v.key == key);
        let picture: Element<'_, Message> = match video.and_then(|v| v.frame.clone()) {
            Some(frame) => container(
                image(frame)
                    .content_fit(ContentFit::Contain)
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .style(|t: &iced::Theme| container::Style {
                background: Some(t.extended_palette().background.weak.color.into()),
                ..Default::default()
            })
            .center(Length::Fill)
            .into(),
            None => self.picture(key, f32::INFINITY, Size::Preview),
        };
        let controls: Element<'_, Message> = if cfg!(any(target_os = "macos", windows)) {
            let playing = video.is_some_and(|v| v.player.is_playing());
            let position = video.map_or(0.0, |v| v.player.position());
            let duration = video.and_then(|v| v.player.duration());
            let play = button(if playing { "❚❚ Pause" } else { "▶ Play" })
                .on_press(Message::PlayPause)
                .width(96);
            let track: Element<'_, Message> = match duration {
                Some(d) => slider(0.0..=d as f32, position as f32, Message::SeekTo)
                    .step(0.01_f32)
                    .into(),
                None => space::horizontal().into(),
            };
            let time = match duration {
                Some(d) => format!("{} / {}", clock(position), clock(d)),
                None => "Video".into(),
            };
            let mut controls = row![play, track, text(time).size(12)]
                .spacing(10)
                .align_y(iced::Center);
            if let Some(e) = video.and_then(|v| v.error.as_deref()) {
                controls = controls.push(text(e).size(12).style(text::danger));
            }
            controls.into()
        } else {
            button("▶ Play in the system's player")
                .on_press(Message::OpenVideo)
                .into()
        };
        column![picture, controls].spacing(8).into()
    }

    fn captions_view(&self) -> Element<'_, Message> {
        row![
            container(self.caption_list()).width(280).padding(10),
            rule::vertical(1),
            container(self.picture_or_hint())
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(10),
            rule::vertical(1),
            container(self.item_editor()).width(380).padding(10),
        ]
        .height(Length::Fill)
        .into()
    }

    fn picture_or_hint(&self) -> Element<'_, Message> {
        match self.selected_picture() {
            Some(key) if is_video(key) => self.video_view(key),
            Some(key) => self.picture(key, f32::INFINITY, Size::Preview),
            None => container(text("This folder has no pictures.").style(text::secondary))
                .center(Length::Fill)
                .into(),
        }
    }

    /// The current folder's pictures, with a folder chooser above.
    fn caption_list(&self) -> Element<'_, Message> {
        let folders = self.all_folders();
        let current = folders.iter().find(|f| f.key == self.folder).cloned();
        let rows = self.items_in_folder().into_iter().map(|key| {
            let item = &self.project.gallery.items[&key];
            let name = key.rsplit('/').next().unwrap_or(&key).to_string();
            let caption: Element<'_, Message> = if item.caption.trim().is_empty() {
                text("No caption yet")
                    .size(12)
                    .style(text::secondary)
                    .into()
            } else {
                text(truncate(item.caption.trim(), 60)).size(12).into()
            };
            let selected = self.is_selected(&key);
            button(
                row![
                    self.picture(&key, LIST_THUMB, Size::Thumb),
                    column![text(name).size(13), caption].spacing(2),
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .style(if selected {
                button::primary
            } else {
                button::text
            })
            .width(Length::Fill)
            .height(LIST_ROW)
            .clip(true)
            .on_press(Message::SelectItem(key))
            .into()
        });
        column![
            pick_list(folders, current, |f: FolderChoice| Message::SelectFolder(
                f.key
            ))
            .width(Length::Fill),
            scrollable(column(rows).spacing(LIST_GAP))
                .id(list_id())
                .on_scroll(|v| Message::ListScrolled(v.absolute_offset().y, v.bounds().height))
                .height(Length::Fill),
        ]
        .spacing(8)
        .into()
    }

    fn item_editor(&self) -> Element<'_, Message> {
        let Some(key) = self.selected_picture() else {
            return text("Pick a folder with pictures on the left.").into();
        };
        let editable = self.editable();
        let mut caption = text_input("Caption", &self.caption).id(caption_id());
        if editable {
            caption = caption
                .on_input(Message::CaptionChanged)
                .on_submit(Message::CaptionSubmitted);
        }
        let item = self.project.gallery.items.get(key);
        let immich = match item.and_then(|i| i.immich.as_ref()) {
            Some(link) => format!(
                "From Immich: {} ({})",
                link.original_file_name, link.asset_id
            ),
            None => "Not linked to an Immich asset".into(),
        };
        let conversion = match item.and_then(|i| i.conversion.as_deref()) {
            Some("none") | None => String::new(),
            Some(c) => format!("Converted: {c}"),
        };
        let items = self.items_in_folder();
        let position = items.iter().position(|k| k == key).unwrap_or(0);
        let nav = row![
            button("◀ Previous")
                .style(button::secondary)
                .on_press_maybe((position > 0).then_some(Message::Step(-1))),
            space::horizontal(),
            text(format!("{} of {}", position + 1, items.len())).size(13),
            space::horizontal(),
            button("Next ▶")
                .style(button::secondary)
                .on_press_maybe((position + 1 < items.len()).then_some(Message::Step(1))),
        ]
        .align_y(iced::Center);
        column![
            nav,
            text(key.as_str()).size(16),
            text(immich).size(12).style(text::secondary),
            text(conversion).size(12).style(text::secondary),
            field_label("Caption", "E"),
            caption,
            field_label("Description", "D"),
            text_editor(&self.description)
                .id(description_id())
                .placeholder("Description")
                .on_action(Message::DescriptionEdited)
                .height(Length::Fill),
            text(format!(
                "↑/↓: previous/next picture, also while typing a caption · {RETURN}: next · \
                 Tab: next field · Esc leaves a text field · {ALT}←/→ moves the picture · \
                 {DELETE} removes it"
            ))
            .size(11)
            .style(text::secondary),
        ]
        .spacing(8)
        .into()
    }

    // ----- Helpers -----

    /// Keys of the pictures (not sub-folders) directly in the current folder, in order.
    fn items_in_folder(&self) -> Vec<String> {
        self.project
            .children(&self.folder)
            .iter()
            .map(|name| join_key(&self.folder, name))
            .filter(|key| self.project.gallery.items.contains_key(key))
            .collect()
    }

    /// Every folder, depth-first in display order, for the Captions folder chooser.
    fn all_folders(&self) -> Vec<FolderChoice> {
        fn walk(view: &ProjectView, parent: &str, out: &mut Vec<FolderChoice>) {
            for name in view.project.children(parent) {
                let key = join_key(parent, name);
                if view.project.is_folder(&key) {
                    out.push(FolderChoice {
                        label: folder_label(&key),
                        key: key.clone(),
                    });
                    walk(view, &key, out);
                }
            }
        }
        let mut out = vec![FolderChoice {
            key: String::new(),
            label: folder_label(""),
        }];
        walk(self, "", &mut out);
        out
    }

    /// Starts loading any thumbnails the current folder still needs, and the
    /// large picture when the Captions view shows one.
    pub fn load_pictures(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();

        let wanted: Vec<String> = self
            .items_in_folder()
            .into_iter()
            .filter(|k| !self.thumbs.contains_key(k))
            .collect();
        if !wanted.is_empty() {
            let jobs: Vec<(String, PathBuf)> = wanted
                .into_iter()
                .map(|k| {
                    self.thumbs.insert(k.clone(), Picture::Loading);
                    let path = self.project.path_of(&k);
                    (k, path)
                })
                .collect();
            let cache = self.cache_dir.clone();
            let stream = futures_util::stream::iter(jobs)
                .map(move |(key, path)| {
                    let cache = cache.clone();
                    async move {
                        let result = thumbs::load(path, Size::Thumb, cache).await;
                        (key, result.map(image::Handle::from_bytes))
                    }
                })
                .buffered(THUMB_CONCURRENCY);
            tasks.push(Task::run(stream, |(key, result)| {
                Message::ThumbLoaded(key, result)
            }));
        }

        if self.tab == Tab::Captions
            && let Some(key) = self.selected_picture()
            && self.preview.as_ref().is_none_or(|(k, _)| k != key)
        {
            let key = key.clone();
            self.preview = Some((key.clone(), Picture::Loading));
            let path = self.project.path_of(&key);
            let cache = self.cache_dir.clone();
            tasks.push(Task::perform(
                async move {
                    let result = thumbs::load(path, Size::Preview, cache).await;
                    result.map(image::Handle::from_bytes)
                },
                move |result| Message::PreviewLoaded(key.clone(), result),
            ));
        }
        Task::batch(tasks)
    }
}

fn waiting_animation() -> Task<Message> {
    Task::perform(
        async { tokio::time::sleep(std::time::Duration::from_millis(120)).await },
        |_| Message::WaitingTick,
    )
}

fn save_project(
    mut project: Project,
    baseline: GalleryFile,
    name_files: bool,
    keep: Option<String>,
    mut checked_dates: HashSet<String>,
    held_locks: Vec<(String, LockInfo)>,
) -> Result<SaveOutcome, String> {
    let root = project.root.clone();
    let _transaction =
        ProjectLock::acquire(&root).map_err(|e| format!("Couldn't take the project lock: {e}"))?;
    for (key, expected) in &held_locks {
        let current = lock::read_item(&root, key)
            .map_err(|e| format!("Couldn't verify picture lock for {key}: {e}"))?;
        if !current.is_some_and(|current| current.is_same_holder(expected)) {
            return Err(format!(
                "Lost the edit lock for picture {key}; nothing was saved."
            ));
        }
    }

    let held_keys: HashSet<String> = held_locks.iter().map(|(key, _)| key.clone()).collect();
    for key in baseline.items.keys().chain(project.gallery.items.keys()) {
        let changed_text = matches!(
            (baseline.items.get(key), project.gallery.items.get(key)),
            (Some(before), Some(now))
                if before.caption != now.caption || before.description != now.description
        );
        let removed = baseline.items.contains_key(key) && !project.gallery.items.contains_key(key);
        if (changed_text || removed) && !held_keys.contains(key) {
            return Err(format!(
                "Can't save changes to picture {key} without its edit lock."
            ));
        }
    }

    let latest = Project::load_gallery(&root)
        .map_err(|e| format!("Couldn't load the latest gallery before saving: {e}"))?;
    project.gallery = merge_gallery(&baseline, &project.gallery, latest)?;
    let persisted_before_rename = project.gallery.clone();

    let held_keys: Vec<String> = held_keys.into_iter().collect();
    if name_files
        && lock::has_item_locks_except(&root, &held_keys)
            .map_err(|e| format!("Couldn't check picture locks before renaming: {e}"))?
    {
        return Err("Can't rename files while another editor has a picture open.".into());
    }

    for (key, item) in &mut project.gallery.items {
        if item.taken_at.is_none() && checked_dates.insert(key.clone()) {
            item.taken_at = crate::metadata::read_taken_at(&root.join(key));
        }
    }
    let mut renamed = Vec::new();
    let naming_error = if name_files {
        project
            .name_by_captions(keep.as_deref(), &mut renamed)
            .err()
            .map(|e| e.to_string())
    } else {
        None
    };
    let lease_renames: Vec<(String, String)> = held_locks
        .iter()
        .filter_map(|(key, _)| {
            let new_key = renamed_key(key, &renamed);
            (new_key != *key).then(|| (key.clone(), new_key))
        })
        .collect();
    lock::rekey_item_locks(&root, &lease_renames, &held_locks)
        .map_err(|e| format!("Couldn't move picture locks after file renaming: {e}"))?;
    let save_error = project.save().err().map(|e| e.to_string());
    let persisted_gallery = if save_error.is_some() {
        persisted_before_rename
    } else {
        project.gallery.clone()
    };
    Ok(SaveOutcome {
        project,
        persisted_gallery,
        renamed,
        checked_dates,
        naming_error,
        save_error,
    })
}

fn merge_gallery(
    baseline: &GalleryFile,
    local: &GalleryFile,
    mut latest: GalleryFile,
) -> Result<GalleryFile, String> {
    latest.items = merge_map("picture", &baseline.items, &local.items, latest.items)?;
    latest.folders = merge_map("folder", &baseline.folders, &local.folders, latest.folders)?;
    latest.title = merge_value("gallery title", &baseline.title, &local.title, latest.title)?;
    latest.description = merge_value(
        "gallery description",
        &baseline.description,
        &local.description,
        latest.description,
    )?;
    latest.immich = merge_value(
        "Immich settings",
        &baseline.immich,
        &local.immich,
        latest.immich,
    )?;
    Ok(latest)
}

fn merge_value<T: Clone + PartialEq>(
    label: &str,
    baseline: &T,
    local: &T,
    latest: T,
) -> Result<T, String> {
    if baseline == local {
        Ok(latest)
    } else if latest == *baseline || latest == *local {
        Ok(local.clone())
    } else {
        Err(format!(
            "Concurrent changes to {label}; reload the gallery before saving."
        ))
    }
}

fn merge_map<T: Clone + PartialEq>(
    label: &str,
    baseline: &BTreeMap<String, T>,
    local: &BTreeMap<String, T>,
    mut latest: BTreeMap<String, T>,
) -> Result<BTreeMap<String, T>, String> {
    for key in baseline.keys().chain(local.keys()) {
        let before = baseline.get(key);
        let now = local.get(key);
        if before == now {
            continue;
        }
        let on_disk = latest.get(key);
        if on_disk != before && on_disk != now {
            return Err(format!(
                "Concurrent changes to {label} {key:?}; reload the gallery before saving."
            ));
        }
        match now {
            Some(value) => {
                latest.insert(key.clone(), value.clone());
            }
            None => {
                latest.remove(key);
            }
        }
    }
    Ok(latest)
}

fn renamed_key(key: &str, renamed: &[(String, String)]) -> String {
    let mut key = key.to_string();
    for (old, new) in renamed {
        if key == *old {
            key.clone_from(new);
        }
    }
    key
}

/// How many thumbnails to make at once.
const THUMB_CONCURRENCY: usize = 4;
/// How far (logical px) the pointer moves after a press before it's a drag.
const DRAG_START: f32 = 5.0;
/// The folder chooser's rows and list height.
const CHOOSER_ROW: f32 = 30.0;
const CHOOSER_GAP: f32 = 2.0;
const CHOOSER_HEIGHT: f32 = 320.0;
/// The square a grid card's thumbnail fits in.
const THUMB: f32 = 180.0;
const CARD_WIDTH: f32 = THUMB + 16.0;
/// Room for two lines of caption under a thumbnail.
const CAPTION_HEIGHT: f32 = 36.0;
/// Padding 8 + thumbnail + 6 + caption + 6 + file name (~15) + 8.
const CARD_HEIGHT: f32 = 8.0 + THUMB + 6.0 + CAPTION_HEIGHT + 6.0 + 15.0 + 8.0;
/// Space between cards, both ways.
const GAP: f32 = 12.0;
/// Organize: folder tree width plus its divider.
const SIDEBAR: f32 = 241.0;
/// Organize: grid padding (2 × 10) plus room for the scroll bar.
const GRID_CHROME: f32 = 36.0;
/// Organize: window height above and below the grid's scroll area.
const GRID_TOP: f32 = 125.0;
/// Captions list: row height, thumbnail size, gap, and height around the list.
const LIST_ROW: f32 = 68.0;
const LIST_THUMB: f32 = 56.0;
const LIST_GAP: f32 = 2.0;
const LIST_TOP: f32 = 120.0;

/// How the platform's command key is written in shortcut hints.
const CMD: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl+"
};
/// Option on a Mac.
const ALT: &str = if cfg!(target_os = "macos") {
    "⌥"
} else {
    "Alt+"
};
const DELETE: &str = if cfg!(target_os = "macos") {
    "⌫"
} else {
    "Delete"
};
/// Shift with the command key: "⇧⌘" on a Mac, "Ctrl+Shift+" elsewhere.
const SHIFT_CMD: &str = if cfg!(target_os = "macos") {
    "⇧⌘"
} else {
    "Ctrl+Shift+"
};
/// The Return key, which Windows and Linux keyboards call Enter.
const RETURN: &str = if cfg!(target_os = "macos") {
    "Return"
} else {
    "Enter"
};

fn remove_dialog(dialog: &RemoveDialog) -> Element<'_, Message> {
    let mut body = column![
        text(format!("Remove {}?", dialog.what)).size(18),
        text(format!(
            "It comes out of the gallery, with captions and descriptions. The files \
             move to the hidden “{REMOVED_DIR}” folder in the project, so they can \
             still be got back by hand."
        ))
        .size(13),
    ]
    .spacing(12);
    if dialog.folders > 0 {
        let them = if dialog.folders == 1 {
            "The folder goes"
        } else {
            "The folders go"
        };
        let inside = match dialog.inside {
            0 => "nothing in it".to_string(),
            1 => "the 1 picture in it".to_string(),
            n => format!("the {n} pictures in it"),
        };
        body = body.push(text(format!("{them} with {inside}, sub-folders included.")).size(13));
    }
    // "Don't ask again" is about pictures: folders are always asked about.
    let dont_ask: Element<'_, Message> = if dialog.folders == 0 {
        checkbox(dialog.dont_ask)
            .label("Don't ask again")
            .on_toggle(Message::RemoveDontAsk)
            .into()
    } else {
        space::horizontal().width(0).into()
    };
    let buttons = row![
        dont_ask,
        space::horizontal(),
        button("Cancel")
            .style(button::secondary)
            .on_press(Message::RemoveConfirmed(false)),
        button("Remove")
            .style(button::danger)
            .on_press(Message::RemoveConfirmed(true)),
    ]
    .spacing(8)
    .align_y(iced::Center);
    container(body.push(buttons))
        .padding(20)
        .max_width(440)
        .style(dialog_style)
        .into()
}

fn dialog_style(t: &iced::Theme) -> container::Style {
    let palette = t.extended_palette();
    container::Style {
        background: Some(palette.background.base.color.into()),
        border: iced::Border {
            color: palette.background.strong.color,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

/// The rename dialog's keys, taken before the name field sees them.
fn rename_key(key: &keyboard::Key, m: keyboard::Modifiers) -> Option<Message> {
    use keyboard::key::Named as N;
    if m.command() || m.alt() || m.control() {
        return None;
    }
    match key.as_ref() {
        keyboard::Key::Named(N::Enter) => Some(Message::RenameConfirmed(true)),
        keyboard::Key::Named(N::Escape) => Some(Message::RenameConfirmed(false)),
        _ => None,
    }
}

fn rename_field_id() -> iced::widget::Id {
    iced::widget::Id::new("rename-folder")
}

/// The folder chooser's keys.
fn chooser_key(key: &keyboard::Key, m: keyboard::Modifiers) -> Option<Message> {
    use keyboard::key::Named as N;
    let keyboard::Key::Named(named) = key.as_ref() else {
        return None;
    };
    if m.command() || m.alt() || m.control() {
        return None;
    }
    match named {
        N::ArrowUp => Some(Message::ChooserStep(-1)),
        N::ArrowDown => Some(Message::ChooserStep(1)),
        N::Enter => Some(Message::ChooserPick),
        N::Escape => Some(Message::ChooserCancel),
        _ => None,
    }
}

fn chooser_filter_id() -> iced::widget::Id {
    iced::widget::Id::new("chooser-filter")
}

fn chooser_list_id() -> iced::widget::Id {
    iced::widget::Id::new("chooser-list")
}

fn grid_id() -> iced::widget::Id {
    iced::widget::Id::new("grid")
}

fn list_id() -> iced::widget::Id {
    iced::widget::Id::new("caption-list")
}

fn caption_id() -> iced::widget::Id {
    iced::widget::Id::new("caption")
}

fn description_id() -> iced::widget::Id {
    iced::widget::Id::new("description")
}

/// Scrolls `id` the least amount that shows the band from `top` to
/// `top + height`, given its current `(offset, visible height)`.
fn scroll_into_view<T>(
    id: iced::widget::Id,
    top: f32,
    height: f32,
    (offset, visible): (f32, f32),
) -> Task<T> {
    let y = if top < offset {
        top
    } else if top + height > offset + visible {
        top + height - visible
    } else {
        return Task::none();
    };
    operation::scroll_to(id, AbsoluteOffset { x: 0.0, y })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// Adding and arranging pictures, with thumbnails.
    Organize,
    /// Writing captions and descriptions, with a large picture.
    Captions,
    /// Choosing photos and videos in Immich to add.
    Immich,
}

enum Picture {
    Loading,
    Ready(image::Handle),
    Failed(String),
}

impl From<Result<image::Handle, String>> for Picture {
    fn from(result: Result<image::Handle, String>) -> Self {
        match result {
            Ok(handle) => Picture::Ready(handle),
            Err(e) => Picture::Failed(e),
        }
    }
}

/// An entry in the Captions view's folder chooser.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderChoice {
    pub key: String,
    pub label: String,
}

impl std::fmt::Display for FolderChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// Keys the app takes before any text field sees them (see [`Shortcuts`]),
/// so they work while typing. ⌘ is Ctrl on Windows and Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// ⌘1 / ⌘2.
    Tab(Tab),
    /// ⌘E: type the caption.
    Caption,
    /// ⌘D: type the description.
    Description,
    /// ⇧⌘M: choose a folder to move the selected pictures to.
    MoveToFolder,
    /// ⇧⌘D: sort the folder by when its pictures were taken.
    SortByDate,
    /// ⌘R: rename the selected folder, or the one being shown.
    RenameFolder,
    /// Tab / Shift+Tab: the next / previous text field.
    FocusNext,
    FocusPrevious,
}

#[derive(Debug, Clone, Copy)]
enum Field {
    Caption,
    Description,
}

/// Which [`Shortcut`] a key press is, if any. Never with Alt: AltGr, which
/// types characters such as @ on many keyboards, arrives as Ctrl+Alt on
/// Windows. Other ⌘-keys (⌘C, ⌘V, ⌘A…) are left to the text fields.
pub fn shortcut(key: &keyboard::Key, m: keyboard::Modifiers) -> Option<Shortcut> {
    use keyboard::Key::{Character, Named};
    use keyboard::key::Named as N;
    if m.alt() {
        return None;
    }
    if m.command() && m.shift() {
        return match key.as_ref() {
            Character(c) if c.eq_ignore_ascii_case("m") => Some(Shortcut::MoveToFolder),
            Character(c) if c.eq_ignore_ascii_case("d") => Some(Shortcut::SortByDate),
            _ => None,
        };
    }
    if m.command() {
        return match key.as_ref() {
            Character("1") => Some(Shortcut::Tab(Tab::Organize)),
            Character("2") => Some(Shortcut::Tab(Tab::Captions)),
            Character("3") => Some(Shortcut::Tab(Tab::Immich)),
            Character("e") => Some(Shortcut::Caption),
            Character("d") => Some(Shortcut::Description),
            Character("r") => Some(Shortcut::RenameFolder),
            _ => None,
        };
    }
    match key.as_ref() {
        Named(N::Tab) if !m.command() && !m.control() => Some(if m.shift() {
            Shortcut::FocusPrevious
        } else {
            Shortcut::FocusNext
        }),
        _ => None,
    }
}

/// A field heading with its shortcut, e.g. "Caption  ⌘E".
fn field_label<'a>(label: &'a str, key: &'static str) -> Element<'a, Message> {
    row![
        text(label).size(13),
        text(format!("{CMD}{key}")).size(11).style(text::secondary),
    ]
    .spacing(6)
    .align_y(iced::Center)
    .into()
}

/// The Immich tab without a connection (or before its picker exists).
fn not_connected<'a>(connected: bool) -> Element<'a, Message> {
    let body: Element<'a, Message> = if connected {
        text("Loading…").into()
    } else {
        column![
            text("Connect to Immich to add photos and videos.").size(16),
            button("Immich connection…").on_press(Message::ImmichSettings),
        ]
        .spacing(12)
        .align_x(iced::Center)
        .into()
    };
    center(body).into()
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn folder_label(key: &str) -> String {
    if key.is_empty() {
        "Gallery root".into()
    } else {
        key.replace('/', " / ")
    }
}

/// Seconds as "1:05", or "1:02:05" past an hour.
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0).floor() as u64;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

fn is_video(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".mp4")
}

/// `s` cut to at most `max` characters, with an ellipsis if cut.
fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s.to_string(),
    }
}

fn card_style(selected: bool) -> impl Fn(&iced::Theme) -> container::Style {
    move |t: &iced::Theme| {
        let palette = t.extended_palette();
        container::Style {
            background: Some(if selected {
                palette.primary.weak.color.scale_alpha(0.25).into()
            } else {
                palette.background.base.color.into()
            }),
            border: iced::Border {
                color: if selected {
                    palette.primary.base.color
                } else {
                    palette.background.strong.color
                },
                // Same width either way, so selecting never shifts anything.
                width: 2.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_caption(root: &std::path::Path) -> String {
        let (project, _) = Project::open(root).unwrap();
        project.gallery.items["a.jpg"].caption.clone()
    }

    fn complete_snapshot(
        view: &mut ProjectView,
        project: Project,
        name_files: bool,
        keep: Option<String>,
    ) -> Result<Task<Message>, String> {
        let checked_dates = view.dates_checked.clone();
        let baseline = view.saved_gallery.clone();
        let held_locks = view
            .picture_locks
            .iter()
            .map(|(key, lock)| (key.clone(), lock.info().clone()))
            .collect();
        let result = save_project(
            project,
            baseline,
            name_files,
            keep,
            checked_dates,
            held_locks,
        )
        .map(Box::new);
        view.finish_save(result)
    }

    #[test]
    fn independent_picture_edits_merge_and_organization_waits_for_open_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(root.join(name), b"").unwrap();
            project.add_item("", name, Item::default());
        }
        project.save().unwrap();

        let (mut first, _) = ProjectView::new(Project::open(&root).unwrap().0);
        let (mut second, _) = ProjectView::new(Project::open(&root).unwrap().0);
        let (organizer, _) = ProjectView::new(Project::open(&root).unwrap().0);
        for (view, key) in [(&mut first, "a.jpg"), (&mut second, "b.jpg")] {
            let _ = view.update(Message::SelectItem(key.into())).unwrap();
            let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
            assert!(view.editable());
        }

        assert!(organizer.begin_organization().is_err());

        let _ = first
            .update(Message::CaptionChanged("First caption".into()))
            .unwrap();
        let first_snapshot = first.project.snapshot();
        let _ = first.update(Message::Save).unwrap();
        let _ = complete_snapshot(&mut first, first_snapshot, false, None).unwrap();

        let _ = second
            .update(Message::CaptionChanged("Second caption".into()))
            .unwrap();
        let second_snapshot = second.project.snapshot();
        let _ = second.update(Message::Save).unwrap();
        let _ = complete_snapshot(&mut second, second_snapshot, false, None).unwrap();

        let (saved, _) = Project::open(&root).unwrap();
        assert_eq!(saved.gallery.items["a.jpg"].caption, "First caption");
        assert_eq!(saved.gallery.items["b.jpg"].caption, "Second caption");
    }

    #[test]
    fn a_picture_lock_is_held_only_while_open_in_captions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(Project::open(&root).unwrap().0);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();

        assert!(lock::read_item(&root, "a.jpg").unwrap().is_some());
        let _ = view.update(Message::ShowTab(Tab::Organize)).unwrap();
        assert!(lock::read_item(&root, "a.jpg").unwrap().is_none());
    }

    #[test]
    fn another_view_cannot_edit_the_same_open_picture() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut first, _) = ProjectView::new(Project::open(&root).unwrap().0);
        let (mut second, _) = ProjectView::new(Project::open(&root).unwrap().0);
        for view in [&mut first, &mut second] {
            let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
            let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        }

        assert!(first.editable());
        assert!(!second.editable());
    }

    #[test]
    fn losing_a_picture_lock_blocks_edits_until_it_can_be_reacquired() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(Project::open(&root).unwrap().0);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        lock::break_item_lock(&root, "a.jpg").unwrap();
        let other = ProjectLock::acquire_item(&root, "a.jpg").unwrap();

        let _ = view.update(Message::Tick).unwrap();
        assert!(!view.editable());

        drop(other);
        let _ = view.update(Message::Tick).unwrap();
        assert!(view.editable());
    }

    #[test]
    fn a_queued_save_is_rejected_if_its_picture_lock_was_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(Project::open(&root).unwrap().0);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        let _ = view
            .update(Message::CaptionChanged("Keep this edit local".into()))
            .unwrap();
        let snapshot = view.project.snapshot();
        let _ = view.update(Message::Save).unwrap();

        lock::break_item_lock(&root, "a.jpg").unwrap();
        let other = ProjectLock::acquire_item(&root, "a.jpg").unwrap();
        let error = complete_snapshot(&mut view, snapshot, false, None).unwrap_err();

        assert!(error.contains("Lost the edit lock"));
        assert_eq!(saved_caption(&root), "");
        assert!(view.dirty);
        drop(other);
    }

    #[test]
    fn stale_save_deadlines_are_ignored_and_latest_edits_are_saved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();

        let (mut view, error) = ProjectView::new(project);
        assert_eq!(error, None);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();

        let _ = view.update(Message::CaptionChanged("Sun".into())).unwrap();
        let _ = view
            .update(Message::CaptionChanged("Sunset".into()))
            .unwrap();
        // The delay from the first keystroke ends, but another came after it.
        let current_edit = view.edits;
        let _ = view.update(Message::SaveDue(current_edit - 1)).unwrap();
        assert_eq!(saved_caption(&root), "");
        assert!(view.dirty);
        assert!(view.save_flight.is_none());

        // The last edit starts one background save and only its completion
        // updates the on-disk gallery.
        let snapshot = view.project.snapshot();
        let _ = view.update(Message::SaveDue(current_edit)).unwrap();
        assert!(view.save_flight.is_some());
        assert_eq!(saved_caption(&root), "");
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();
        assert_eq!(saved_caption(&root), "Sunset");
        assert!(!view.dirty);
    }

    #[test]
    fn edits_during_a_save_are_written_by_a_serial_follow_up() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        let _ = view
            .update(Message::CaptionChanged("First".into()))
            .unwrap();
        let revision = view.edits;
        let snapshot = view.project.snapshot();
        let _ = view.update(Message::SaveDue(revision)).unwrap();

        let _ = view
            .update(Message::CaptionChanged("Second".into()))
            .unwrap();
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();
        assert_eq!(saved_caption(&root), "First");
        assert!(view.dirty);
        assert!(view.save_flight.is_some(), "follow-up is serialized");

        let next_snapshot = view.project.snapshot();
        let _ = complete_snapshot(&mut view, next_snapshot, false, None).unwrap();
        assert_eq!(saved_caption(&root), "Second");
        assert!(!view.dirty);
    }

    #[test]
    fn auto_save_follow_up_still_preserves_the_current_photo_filename() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        view.set_name_files(true);
        let _ = view
            .update(Message::CaptionChanged("First caption".into()))
            .unwrap();
        let revision = view.edits;
        let first_snapshot = view.project.snapshot();
        let _ = view.update(Message::SaveDue(revision)).unwrap();
        assert!(view.save_flight.as_ref().unwrap().spare_current);

        let _ = view
            .update(Message::CaptionChanged("Second caption".into()))
            .unwrap();
        let _ = complete_snapshot(&mut view, first_snapshot, true, Some("a.jpg".into())).unwrap();
        assert!(view.dirty);
        assert!(view.save_flight.as_ref().unwrap().spare_current);

        let next_snapshot = view.project.snapshot();
        let _ = complete_snapshot(&mut view, next_snapshot, true, Some("a.jpg".into())).unwrap();
        assert!(root.join("a.jpg").exists());
        assert!(!root.join("second-caption.jpg").exists());
        assert_eq!(view.item.as_deref(), Some("a.jpg"));
        assert_eq!(saved_caption(&root), "Second caption");
    }

    #[test]
    fn photo_navigation_waits_for_the_pending_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(root.join(name), b"").unwrap();
            project.add_item("", name, Item::default());
        }
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        let initial = view.project.snapshot();
        let _ = view.update(Message::Save).unwrap();
        let _ = complete_snapshot(&mut view, initial, false, None).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        assert_eq!(view.item.as_deref(), Some("a.jpg"));
        let _ = view
            .update(Message::CaptionChanged("A caption".into()))
            .unwrap();

        let _ = view.update(Message::Step(1)).unwrap();
        assert!(view.waiting);
        assert_eq!(view.item.as_deref(), Some("a.jpg"));
        assert_eq!(view.pending_navigation.len(), 1);
        let snapshot = view.project.snapshot();
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();

        assert_eq!(view.item.as_deref(), Some("b.jpg"));
        assert!(!view.waiting);
        assert_eq!(saved_caption(&root), "A caption");
    }

    #[test]
    fn save_failure_keeps_changes_retryable_without_releasing_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        let _ = view
            .update(Message::CaptionChanged("Keep this edit".into()))
            .unwrap();
        let _ = view.update(Message::Save).unwrap();
        assert!(view.is_saving());
        assert!(view.editable());

        assert_eq!(
            view.update(Message::SaveFinished(Err("drive unavailable".into())))
                .unwrap_err(),
            "Save failed: drive unavailable"
        );
        assert!(view.dirty);
        assert!(!view.is_saving());
        assert!(view.editable());

        let _ = view.update(Message::Save).unwrap();
        let snapshot = view.project.snapshot();
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();
        assert!(!view.dirty);
        assert_eq!(saved_caption(&root), "Keep this edit");
        assert!(
            view.editable(),
            "the project lock is held through completion"
        );
    }

    #[test]
    fn close_waits_for_the_save_and_holds_the_lock_until_completion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view
            .update(Message::CaptionChanged("Saved before close".into()))
            .unwrap();

        let _task = view.defer_close().expect("dirty view must defer closing");
        assert!(view.waiting);
        assert!(view.is_saving());
        assert!(view.editable());
        let snapshot = view.project.snapshot();
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();

        assert!(!view.waiting);
        assert!(!view.dirty);
        assert!(!view.is_saving());
        assert!(view.editable(), "the app releases the lock after Close");
        assert_eq!(saved_caption(&root), "Saved before close");
    }

    #[test]
    fn save_completion_rekeys_the_selected_caption_named_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        let _ = view.update(Message::SelectItem("a.jpg".into())).unwrap();
        let _ = view.update(Message::ShowTab(Tab::Captions)).unwrap();
        view.set_name_files(true);
        let _ = view
            .update(Message::CaptionChanged("Sunset".into()))
            .unwrap();
        let snapshot = view.project.snapshot();
        let _ = view.update(Message::Save).unwrap();
        let _ = complete_snapshot(&mut view, snapshot, true, None).unwrap();

        assert!(root.join("Sunset.jpg").exists());
        assert_eq!(view.item.as_deref(), Some("sunset.jpg"));
        assert!(view.project.gallery.items.contains_key("sunset.jpg"));
        assert!(!view.dirty);
    }

    #[test]
    fn captions_tab_walks_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        project.create_folder("", "Day 1").unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(root.join(name), b"").unwrap();
            project.add_item("", name, Item::default());
        }
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };

        send(&mut view, Message::ShowTab(Tab::Captions));
        assert_eq!(
            view.item.as_deref(),
            Some("a.jpg"),
            "first picture, not the folder"
        );
        assert!(matches!(&view.preview, Some((k, _)) if k == "a.jpg"));

        send(&mut view, Message::Step(1));
        assert_eq!(view.item.as_deref(), Some("b.jpg"));
        send(&mut view, Message::Step(1));
        assert_eq!(view.item.as_deref(), Some("b.jpg"), "stays on the last one");

        // An empty folder has nothing to write about.
        send(&mut view, Message::SelectFolder("Day 1".into()));
        assert_eq!(view.item, None);
    }

    #[test]
    fn keyboard_moves_selection_reorders_and_switches_tabs() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for name in ["a", "b", "c", "d", "e", "f", "g"] {
            let file = format!("{name}.jpg");
            std::fs::write(root.join(&file), b"").unwrap();
            project.add_item("", &file, Item::default());
        }
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        view.set_window_size(WindowSize::new(900.0, 700.0));
        assert_eq!(view.columns(), 3);

        // As in the app: shortcuts go through `shortcut`, other keys to `Key`.
        let press = |view: &mut ProjectView, key: Key, m: Modifiers| {
            let _ = match shortcut(&key, m) {
                Some(s) => view.update(Message::Shortcut(s)),
                None => view.update(Message::Key(key, m)),
            }
            .unwrap();
        };
        let arrow = |n| Key::Named(n);
        let none = Modifiers::empty();

        press(&mut view, arrow(Named::ArrowDown), none);
        assert_eq!(
            view.item.as_deref(),
            Some("a.jpg"),
            "first key selects the first card"
        );
        press(&mut view, arrow(Named::ArrowRight), none);
        press(&mut view, arrow(Named::ArrowDown), none);
        assert_eq!(
            view.item.as_deref(),
            Some("e.jpg"),
            "down is one row of three"
        );
        press(&mut view, arrow(Named::ArrowDown), none);
        assert_eq!(
            view.item.as_deref(),
            Some("g.jpg"),
            "stops at the last card"
        );

        press(&mut view, arrow(Named::ArrowLeft), Modifiers::ALT);
        assert_eq!(
            view.project.children(""),
            [
                "a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "g.jpg", "f.jpg"
            ]
        );
        assert_eq!(
            view.item.as_deref(),
            Some("g.jpg"),
            "the moved card stays selected"
        );
        assert!(view.dirty);

        press(&mut view, Key::Character("2".into()), Modifiers::COMMAND);
        assert_eq!(view.tab, Tab::Organize, "the tab change waits for the save");
        let snapshot = view.project.snapshot();
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();
        assert_eq!(view.tab, Tab::Captions);
        assert_eq!(
            view.item.as_deref(),
            Some("g.jpg"),
            "selection carries over"
        );
        press(&mut view, arrow(Named::ArrowUp), none);
        assert_eq!(view.item.as_deref(), Some("e.jpg"));

        press(&mut view, Key::Character("1".into()), Modifiers::COMMAND);
        assert_eq!(view.tab, Tab::Organize);
        assert_eq!(view.item.as_deref(), Some("e.jpg"), "and back again");
    }

    #[test]
    fn shortcut_keys() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};
        let ch = |c: &str| Key::Character(c.into());
        let cmd = Modifiers::COMMAND;
        assert_eq!(shortcut(&ch("1"), cmd), Some(Shortcut::Tab(Tab::Organize)));
        assert_eq!(shortcut(&ch("2"), cmd), Some(Shortcut::Tab(Tab::Captions)));
        assert_eq!(shortcut(&ch("e"), cmd), Some(Shortcut::Caption));
        assert_eq!(shortcut(&ch("d"), cmd), Some(Shortcut::Description));
        let tab = Key::Named(Named::Tab);
        assert_eq!(
            shortcut(&tab, Modifiers::empty()),
            Some(Shortcut::FocusNext)
        );
        assert_eq!(
            shortcut(&tab, Modifiers::SHIFT),
            Some(Shortcut::FocusPrevious)
        );

        // Plain letters are typing; ⌘C must still reach text fields; AltGr types.
        assert_eq!(shortcut(&ch("e"), Modifiers::empty()), None);
        assert_eq!(shortcut(&ch("c"), cmd), None);
        assert_eq!(shortcut(&ch("1"), cmd | Modifiers::ALT), None);
    }

    #[test]
    fn caption_and_description_shortcuts_jump_from_organize() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        project.create_folder("", "Day 1").unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(root.join(name), b"").unwrap();
            project.add_item("", name, Item::default());
        }
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };

        // From Organize with b selected: straight to b's caption in Captions.
        send(&mut view, Message::SelectItem("b.jpg".into()));
        send(&mut view, Message::Shortcut(Shortcut::Caption));
        assert_eq!(view.tab, Tab::Captions);
        assert_eq!(view.item.as_deref(), Some("b.jpg"));

        // A folder card selected: the folder's first picture instead.
        send(&mut view, Message::ShowTab(Tab::Organize));
        send(&mut view, Message::SelectItem("Day 1".into()));
        send(&mut view, Message::Shortcut(Shortcut::Description));
        assert_eq!(view.tab, Tab::Captions);
        assert_eq!(view.item.as_deref(), Some("a.jpg"));
    }

    #[test]
    fn select_several_then_move_and_remove_them() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for name in ["a", "b", "c", "d", "e"] {
            let file = format!("{name}.jpg");
            std::fs::write(root.join(&file), b"").unwrap();
            project.add_item("", &file, Item::default());
        }
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        let key = |n| Message::Key(Key::Named(n), Modifiers::empty());
        let with = |n, m| Message::Key(Key::Named(n), m);

        // Click b, Shift+→ adds c, ⌘-click e adds e.
        send(&mut view, Message::SelectItem("b.jpg".into()));
        send(&mut view, with(Named::ArrowRight, Modifiers::SHIFT));
        send(&mut view, Message::Modifiers(Modifiers::COMMAND));
        send(&mut view, Message::SelectItem("e.jpg".into()));
        send(&mut view, Message::Modifiers(Modifiers::empty()));
        assert_eq!(view.selected_pictures(), ["b.jpg", "c.jpg", "e.jpg"]);

        // Option+← moves them all one place earlier.
        send(&mut view, with(Named::ArrowLeft, Modifiers::ALT));
        assert_eq!(
            view.project.children(""),
            ["b.jpg", "c.jpg", "a.jpg", "e.jpg", "d.jpg"]
        );

        // ⌫ asks first; Esc keeps them.
        send(&mut view, key(Named::Backspace));
        assert_eq!(view.remove_dialog.as_ref().unwrap().keys.len(), 3);
        send(&mut view, key(Named::Escape));
        assert!(view.remove_dialog.is_none());
        assert_eq!(view.project.children("").len(), 5);

        // ⌫ again, tick "Don't ask again", Return removes them.
        send(&mut view, key(Named::Backspace));
        send(&mut view, Message::RemoveDontAsk(true));
        send(&mut view, key(Named::Enter));
        assert_eq!(view.project.children(""), ["a.jpg", "d.jpg"]);
        assert!(root.join(REMOVED_DIR).join("e.jpg").exists());
        assert_eq!(view.item.as_deref(), Some("d.jpg"), "the card after them");
        let (saved, _) = Project::open(&root).unwrap();
        assert_eq!(saved.children(""), ["a.jpg", "d.jpg"], "saved at once");

        // Now it doesn't ask.
        send(&mut view, key(Named::Delete));
        assert!(view.remove_dialog.is_none());
        assert_eq!(view.project.children(""), ["a.jpg"]);
    }

    #[test]
    fn drag_onto_a_folder_or_file_with_the_chooser() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        project.create_folder("", "Day 1").unwrap();
        project.create_folder("", "Day 2").unwrap();
        for name in ["a", "b", "c", "d"] {
            let file = format!("{name}.jpg");
            std::fs::write(root.join(&file), b"").unwrap();
            project.add_item("", &file, Item::default());
        }
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        let at = |x| Message::PointerMoved(Point::new(x, 10.0));

        // Select b and c, press b (both stay selected), drag onto Day 2.
        send(&mut view, Message::SelectItem("b.jpg".into()));
        send(
            &mut view,
            Message::Key(Key::Named(Named::ArrowRight), Modifiers::SHIFT),
        );
        send(&mut view, Message::Modifiers(Modifiers::empty())); // Shift let go
        send(&mut view, Message::SelectItem("b.jpg".into()));
        assert_eq!(view.selected_pictures(), ["b.jpg", "c.jpg"]);
        send(&mut view, at(100.0));
        send(&mut view, Message::DropTarget("Day 2".into()));
        send(&mut view, at(102.0));
        assert!(view.valid_drop_target().is_none(), "not a drag yet");
        send(&mut view, at(140.0));
        assert_eq!(view.valid_drop_target().map(String::as_str), Some("Day 2"));
        send(&mut view, Message::PointerReleased);
        assert_eq!(
            view.project.children(""),
            ["Day 1", "Day 2", "a.jpg", "d.jpg"]
        );
        assert_eq!(view.project.children("Day 2"), ["b.jpg", "c.jpg"]);
        assert_eq!(view.item.as_deref(), Some("d.jpg"), "the card after them");

        // A press without a drag is a plain click.
        send(&mut view, Message::DropTargetLeft("Day 2".into()));
        send(&mut view, Message::Modifiers(Modifiers::COMMAND));
        send(&mut view, Message::SelectItem("a.jpg".into()));
        send(&mut view, Message::Modifiers(Modifiers::empty()));
        assert_eq!(view.selected_pictures(), ["a.jpg", "d.jpg"]);
        send(&mut view, Message::SelectItem("d.jpg".into()));
        send(&mut view, Message::PointerReleased);
        assert_eq!(view.selected_pictures(), ["d.jpg"]);

        // ⇧⌘M: every other folder, filtered by typing; ↓ and Return file it.
        send(&mut view, Message::Shortcut(Shortcut::MoveToFolder));
        let labels = |v: &ProjectView| -> Vec<String> {
            v.chooser_options().into_iter().map(|f| f.label).collect()
        };
        assert_eq!(labels(&view), ["Day 1", "Day 2"]);
        send(&mut view, Message::ChooserFilter("2".into()));
        assert_eq!(labels(&view), ["Day 2"]);
        send(&mut view, Message::ChooserFilter(String::new()));
        send(&mut view, Message::ChooserStep(1));
        send(&mut view, Message::ChooserStep(1));
        send(&mut view, Message::ChooserPick);
        assert!(view.chooser.is_none());
        assert_eq!(view.project.children("Day 2"), ["b.jpg", "c.jpg", "d.jpg"]);

        let (saved, _) = Project::open(&root).unwrap();
        assert_eq!(
            saved.children("Day 2"),
            ["b.jpg", "c.jpg", "d.jpg"],
            "saved at once"
        );
        assert!(root.join("Day 2").join("d.jpg").exists());
    }

    #[test]
    fn folders_move_too_but_never_into_themselves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        project.create_folder("", "Day 1").unwrap();
        project.create_folder("", "Day 2").unwrap();
        project.create_folder("Day 1", "Evening").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        std::fs::write(root.join("Day 1").join("b.jpg"), b"").unwrap();
        project.add_item("Day 1", "b.jpg", Item::default());
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        let at = |x| Message::PointerMoved(Point::new(x, 10.0));

        // Dragging Day 1 over itself doesn't count as a target; onto Day 2 does.
        send(&mut view, Message::SelectItem("Day 1".into()));
        send(&mut view, Message::DropTarget("Day 1".into()));
        send(&mut view, at(0.0));
        send(&mut view, at(50.0));
        assert!(view.valid_drop_target().is_none());
        send(&mut view, Message::DropTargetLeft("Day 1".into()));
        send(&mut view, Message::DropTarget("Day 2".into()));
        send(&mut view, Message::PointerReleased);
        assert_eq!(view.project.children(""), ["Day 2", "a.jpg"]);
        assert_eq!(view.project.children("Day 2"), ["Day 1"]);
        assert!(view.project.gallery.items.contains_key("Day 2/Day 1/b.jpg"));

        // The chooser leaves out a selected folder and what's inside it.
        send(&mut view, Message::DropTargetLeft("Day 2".into()));
        send(&mut view, Message::SelectFolder("Day 2".into()));
        send(&mut view, Message::SelectItem("Day 2/Day 1".into()));
        send(&mut view, Message::PointerReleased);
        send(&mut view, Message::Shortcut(Shortcut::MoveToFolder));
        assert_eq!(view.chooser.as_ref().unwrap().what, "this folder");
        let keys: Vec<String> = view.chooser_options().into_iter().map(|f| f.key).collect();
        assert_eq!(
            keys,
            [""],
            "only the root: not Day 2 (here), Day 1 or Day 1/Evening"
        );
        send(&mut view, Message::ChooserPick);
        assert_eq!(view.project.children(""), ["Day 2", "a.jpg", "Day 1"]);
        assert!(view.project.is_folder("Day 1/Evening"));

        let (saved, report) = Project::open(&root).unwrap();
        assert!(report.added_folders.is_empty() && report.missing_items.is_empty());
        assert_eq!(saved.children(""), ["Day 2", "a.jpg", "Day 1"]);
    }

    #[test]
    fn immich_tab_leaves_the_selection_alone() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(root.join(name), b"").unwrap();
            project.add_item("", name, Item::default());
        }
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        send(&mut view, Message::SelectItem("a.jpg".into()));
        send(&mut view, Message::PointerReleased);

        let cmd3 = shortcut(&Key::Character("3".into()), Modifiers::COMMAND);
        assert_eq!(cmd3, Some(Shortcut::Tab(Tab::Immich)));
        send(&mut view, Message::Shortcut(cmd3.unwrap()));
        assert_eq!(view.tab(), Tab::Immich);

        // ⌫, ⌥→ and ⇧⌘M do nothing to the (hidden) selection here.
        let state = view.menu_state();
        assert!(!state.can_remove && !state.can_file && !state.can_move_later);
        send(
            &mut view,
            Message::Key(Key::Named(Named::Backspace), Modifiers::empty()),
        );
        send(
            &mut view,
            Message::Key(Key::Named(Named::ArrowRight), Modifiers::ALT),
        );
        send(&mut view, Message::Shortcut(Shortcut::MoveToFolder));
        assert!(view.remove_dialog.is_none() && view.chooser.is_none());
        assert_eq!(view.project.children(""), ["a.jpg", "b.jpg"]);

        // Back on Organize the selection is as it was.
        send(&mut view, Message::Shortcut(Shortcut::Tab(Tab::Organize)));
        assert_eq!(view.selected_pictures(), ["a.jpg"]);
    }

    #[test]
    fn command_a_selects_everything_in_the_folder() {
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            std::fs::write(root.join(name), b"").unwrap();
            project.add_item("", name, Item::default());
        }
        project.create_folder("", "Day 1").unwrap();
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        let cmd_a = |view: &mut ProjectView| {
            send(
                view,
                Message::Key(Key::Character("a".into()), Modifiers::COMMAND),
            );
            // ⌘ let go again, as the app hears it.
            send(view, Message::Modifiers(Modifiers::empty()));
        };
        send(&mut view, Message::SelectItem("b.jpg".into()));
        send(&mut view, Message::PointerReleased);

        // Organize: every card, folders too; b stays current.
        cmd_a(&mut view);
        assert_eq!(view.selected_cards(), ["a.jpg", "b.jpg", "c.jpg", "Day 1"]);
        assert_eq!(view.item.as_deref(), Some("b.jpg"));
        // Plain "a" (no ⌘) does nothing.
        send(&mut view, Message::SelectItem("c.jpg".into()));
        send(&mut view, Message::PointerReleased);
        send(
            &mut view,
            Message::Key(Key::Character("a".into()), Modifiers::empty()),
        );
        assert_eq!(view.selected_cards(), ["c.jpg"]);

        // Captions: the pictures in the list.
        send(&mut view, Message::Shortcut(Shortcut::Tab(Tab::Captions)));
        cmd_a(&mut view);
        assert_eq!(view.selected_pictures(), ["a.jpg", "b.jpg", "c.jpg"]);

        // Not while the folder chooser is open.
        send(&mut view, Message::Shortcut(Shortcut::Tab(Tab::Organize)));
        send(&mut view, Message::SelectItem("a.jpg".into()));
        send(&mut view, Message::PointerReleased);
        send(&mut view, Message::Shortcut(Shortcut::MoveToFolder));
        assert!(view.chooser.is_some());
        cmd_a(&mut view);
        assert_eq!(view.selected_cards(), ["a.jpg"]);
        send(&mut view, Message::ChooserCancel);

        // The Immich tab passes it on to its picker; ours is left alone.
        send(&mut view, Message::Shortcut(Shortcut::Tab(Tab::Immich)));
        cmd_a(&mut view);
        assert_eq!(view.selected_cards(), ["a.jpg"]);
    }

    fn dated(s: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        Some(chrono::DateTime::parse_from_rfc3339(s).unwrap())
    }

    #[test]
    fn files_are_named_after_captions_when_saved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        for (name, taken) in [
            ("IMG_1.JPG", dated("2026-07-04T20:00:00-05:00")),
            ("IMG_2.jpg", dated("2026-07-04T21:00:00-05:00")),
            ("clip.mp4", None),
        ] {
            std::fs::write(root.join(name), b"").unwrap();
            let item = Item {
                taken_at: taken,
                ..Item::default()
            };
            project.add_item("", name, item);
        }
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);
        view.name_files = true;
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        let save_due = |view: &mut ProjectView| {
            let edits = view.edits;
            let snapshot = view.project.snapshot();
            let keep = view.item.clone().filter(|_| view.caption_edited);
            send(view, Message::SaveDue(edits));
            let _ = complete_snapshot(view, snapshot, true, keep).unwrap();
        };
        let files = || {
            let mut names: Vec<String> = std::fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| !n.starts_with('.') && n != "gallery.json")
                .collect();
            names.sort();
            names
        };

        // Typing a caption: the autosave leaves that picture's name alone
        // (it's still being typed), but names the others.
        send(&mut view, Message::ShowTab(Tab::Captions));
        send(&mut view, Message::SelectItem("IMG_1.JPG".into()));
        send(&mut view, Message::PointerReleased);
        send(
            &mut view,
            Message::CaptionChanged("Fireworks over the lake!".into()),
        );
        save_due(&mut view);
        assert_eq!(files(), ["2026-07-04-img-2.jpg", "IMG_1.JPG", "clip.mp4"]);

        // Moving on renames it.
        send(
            &mut view,
            Message::SelectItem("2026-07-04-img-2.jpg".into()),
        );
        send(&mut view, Message::PointerReleased);
        save_due(&mut view);
        assert_eq!(
            files(),
            [
                "2026-07-04-fireworks-over-the-lake.jpg",
                "2026-07-04-img-2.jpg",
                "clip.mp4"
            ]
        );
        let first = "2026-07-04-fireworks-over-the-lake.jpg";
        assert_eq!(
            view.project.gallery.items[first].caption,
            "Fireworks over the lake!"
        );

        // The same caption again is numbered; the current picture follows its file.
        send(
            &mut view,
            Message::CaptionChanged("Fireworks over the lake".into()),
        );
        let snapshot = view.project.snapshot();
        send(&mut view, Message::Save);
        let _ = complete_snapshot(&mut view, snapshot, true, None).unwrap();
        let second = "2026-07-04-fireworks-over-the-lake-2.jpg";
        assert_eq!(view.item.as_deref(), Some(second));
        assert_eq!(view.selected_cards(), [second]);
        assert_eq!(view.project.children(""), [first, second, "clip.mp4"]);

        // Saved like that, and the gallery matches the files when reopened.
        let (reopened, report) = Project::open(&root).unwrap();
        assert!(report.added_items.is_empty() && report.missing_items.is_empty());
        assert_eq!(reopened.children(""), [first, second, "clip.mp4"]);

        // Turned off: names stay.
        view.name_files = false;
        send(&mut view, Message::CaptionChanged("Something else".into()));
        let snapshot = view.project.snapshot();
        send(&mut view, Message::Save);
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();
        assert_eq!(view.item.as_deref(), Some(second));
    }

    #[test]
    fn shift_command_d_sorts_by_date_taken() {
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        // Times in different zones: 17:00 UTC, 16:00 UTC, none, 18:00 UTC.
        for (name, taken) in [
            ("a.jpg", dated("2026-07-04T12:00:00-05:00")),
            ("b.jpg", dated("2026-07-04T18:00:00+02:00")),
            ("c.jpg", None),
            ("d.jpg", None),
        ] {
            std::fs::write(root.join(name), b"").unwrap();
            let item = Item {
                taken_at: taken,
                ..Item::default()
            };
            project.add_item("", name, item);
        }
        // d's date is only in the file.
        ::image::RgbImage::new(4, 4)
            .save(root.join("d.jpg"))
            .unwrap();
        crate::metadata::write_jpeg_taken_at(
            &root.join("d.jpg"),
            dated("2026-07-04T18:00:00+00:00").unwrap(),
        )
        .unwrap();
        project.create_folder("", "Day 1").unwrap();
        project.gallery.folders.get_mut("").unwrap().order =
            ["d.jpg", "Day 1", "c.jpg", "a.jpg", "b.jpg"]
                .map(String::from)
                .to_vec();
        project.save().unwrap();
        let (mut view, _) = ProjectView::new(project);

        let m = Modifiers::COMMAND | Modifiers::SHIFT;
        let shortcut = shortcut(&Key::Character("D".into()), m).unwrap();
        assert!(matches!(shortcut, Shortcut::SortByDate));
        assert!(view.menu_state().can_sort);
        let _ = view.update(Message::Shortcut(shortcut)).unwrap();
        // The folder keeps its place; c has no date and goes last.
        assert_eq!(
            view.project.children(""),
            ["b.jpg", "Day 1", "a.jpg", "d.jpg", "c.jpg"]
        );
        assert!(view.project.gallery.items["d.jpg"].taken_at.is_some());
        assert!(view.dirty);

        // Not on the Immich tab.
        let snapshot = view.project.snapshot();
        let _ = view
            .update(Message::Shortcut(Shortcut::Tab(Tab::Immich)))
            .unwrap();
        assert_eq!(view.tab, Tab::Organize, "the tab change waits for the save");
        let _ = complete_snapshot(&mut view, snapshot, false, None).unwrap();
        assert_eq!(view.tab, Tab::Immich);
        view.project
            .gallery
            .folders
            .get_mut("")
            .unwrap()
            .order
            .reverse();
        assert!(!view.menu_state().can_sort);
        let _ = view
            .update(Message::Shortcut(Shortcut::SortByDate))
            .unwrap();
        assert_eq!(view.project.children("")[0], "c.jpg");
    }

    #[test]
    fn video_times_read_like_a_clock() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(65.9), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(f64::NAN), "0:00");
    }

    #[test]
    fn removing_a_folder_asks_and_takes_its_pictures() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        std::fs::write(root.join("a.jpg"), b"").unwrap();
        project.add_item("", "a.jpg", Item::default());
        let day = project.create_folder("", "Day 1").unwrap();
        project.create_folder(&day, "Beach").unwrap();
        for key in ["Day 1/b.jpg", "Day 1/Beach/c.jpg"] {
            std::fs::write(project.path_of(key), b"").unwrap();
            let (folder, name) = key.rsplit_once('/').unwrap();
            project.add_item(folder, name, Item::default());
        }
        std::fs::write(root.join("z.jpg"), b"").unwrap();
        project.add_item("", "z.jpg", Item::default());
        let (mut view, _) = ProjectView::new(project);
        // "Don't ask again" was ticked, for pictures.
        view.ask_before_removing = false;
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };
        let backspace = Message::Key(Key::Named(Named::Backspace), Modifiers::empty());

        send(&mut view, Message::SelectItem("Day 1".into()));
        send(&mut view, Message::PointerReleased);
        assert!(view.menu_state().can_remove);
        send(&mut view, backspace.clone());
        // Asked anyway, saying what's inside.
        let dialog = view.remove_dialog.as_ref().expect("asks about folders");
        assert_eq!(dialog.what, "this folder");
        assert_eq!((dialog.folders, dialog.inside), (1, 2));
        send(&mut view, Message::RemoveConfirmed(true));

        assert_eq!(view.project.children(""), ["a.jpg", "z.jpg"]);
        assert!(
            view.all_folders()
                .iter()
                .all(|f| !f.key.starts_with("Day 1"))
        );
        assert!(!view.project.gallery.items.contains_key("Day 1/Beach/c.jpg"));
        assert!(root.join(REMOVED_DIR).join("Day 1/Beach/c.jpg").exists());
        // On to the next card, and saved.
        assert_eq!(view.item.as_deref(), Some("z.jpg"));
        let (reopened, _) = Project::open(&root).unwrap();
        assert_eq!(reopened.children(""), ["a.jpg", "z.jpg"]);

        // A picture alone still goes without asking.
        send(&mut view, backspace);
        assert!(view.remove_dialog.is_none());
        assert_eq!(view.project.children(""), ["a.jpg"]);
    }

    #[test]
    fn renaming_a_folder_refuses_a_taken_name() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        project.create_folder("", "Day 1").unwrap();
        project.create_folder("", "Day 2").unwrap();
        std::fs::write(root.join("Day 1/b.jpg"), b"").unwrap();
        project.add_item("Day 1", "b.jpg", Item::default());
        let (mut view, _) = ProjectView::new(project);
        let send = |view: &mut ProjectView, m| {
            let _ = view.update(m).unwrap();
        };

        // Nothing to rename at the top of the gallery.
        assert!(!view.menu_state().can_rename);
        send(&mut view, Message::SelectFolder("Day 1".into()));
        send(&mut view, Message::SelectItem("Day 1/b.jpg".into()));
        assert!(view.menu_state().can_rename, "the folder being shown");
        send(&mut view, Message::Shortcut(Shortcut::RenameFolder));
        assert_eq!(view.rename.as_ref().unwrap().name, "Day 1");
        // ⌫ edits the name; it doesn't remove the picture.
        send(
            &mut view,
            Message::Key(Key::Named(Named::Backspace), Modifiers::empty()),
        );
        assert!(view.remove_dialog.is_none());

        // A taken name: Save does nothing, and the dialog stays.
        send(&mut view, Message::RenameChanged("day 2".into()));
        send(&mut view, Message::RenameConfirmed(true));
        assert!(view.rename.is_some());
        assert!(root.join("Day 1").exists());

        send(&mut view, Message::RenameChanged("Arrival".into()));
        send(&mut view, Message::RenameConfirmed(true));
        assert!(view.rename.is_none());
        assert_eq!(view.folder, "Arrival");
        assert_eq!(view.item.as_deref(), Some("Arrival/b.jpg"));
        let (reopened, _) = Project::open(&root).unwrap();
        assert_eq!(reopened.children(""), ["Arrival", "Day 2"]);
    }
}

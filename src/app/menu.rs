//! The native menu bar: the app menu bar on macOS, a menu bar in the window
//! on Windows (none elsewhere). Every item is a [`Command`]; the app decides
//! what each one does and when it is available ([`enabled`]), so the menu and
//! the keyboard shortcuts behind it always agree.
//!
//! On macOS the menu takes its shortcuts before the window sees them. On
//! Windows the menu only shows them; the same keys reach the app as ordinary
//! key presses, which [`shortcut`] turns into the same commands.

use iced::keyboard::{Key, Modifiers};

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
pub use native::{attach, events, install, sync};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use none::{attach, events, install, sync};

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use iced::futures::{SinkExt, Stream, StreamExt};
    use iced::{Subscription, Task};
    use muda::accelerator::{Accelerator, CMD_OR_CTRL, Code, Modifiers};
    use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    use super::{Command, State, enabled};

    struct Installed {
        // Kept alive for as long as the app runs.
        _menu: Menu,
        items: HashMap<Command, MenuItem>,
        state: Option<State>,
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

    fn build() -> Result<(Menu, HashMap<Command, MenuItem>), muda::Error> {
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

        Ok((menu, items))
    }

    fn keep(menu: Menu, items: HashMap<Command, MenuItem>) {
        MENU.with_borrow_mut(|m| {
            *m = Some(Installed {
                _menu: menu,
                items,
                state: None,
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
            Ok((menu, items)) => {
                menu.init_for_nsapp();
                keep(menu, items);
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
            Ok((menu, items)) => match unsafe { menu.init_for_hwnd(hwnd) } {
                Ok(()) => keep(menu, items),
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
            m.state = Some(state);
        })
    }

    /// The menu items the user chooses.
    pub fn events() -> Subscription<Command> {
        Subscription::run(stream)
    }

    fn stream() -> impl Stream<Item = Command> {
        iced::stream::channel(16, async |mut output| {
            let (sender, mut receiver) = iced::futures::channel::mpsc::unbounded();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                let _ = sender.unbounded_send(event.id);
            })));
            while let Some(id) = receiver.next().await {
                if let Some(command) = Command::from_id(id.as_ref())
                    && output.send(command).await.is_err()
                {
                    break;
                }
            }
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod none {
    use iced::{Subscription, Task};

    use super::{Command, State};

    pub fn install<T: Send + 'static>(_attach: fn(isize) -> T) -> Task<T> {
        Task::none()
    }

    pub fn attach(_window: isize) {}

    pub fn sync(_: State) {}

    pub fn events() -> Subscription<Command> {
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
        }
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

//! Closing properly when Windows ends the app: when the user signs out or
//! shuts down, or a program's update uses the Restart Manager. Windows asks
//! with `WM_QUERYENDSESSION`, which winit ignores; this turns it into a
//! normal close, so the gallery is saved and its edit lock released
//! (`Message::CloseRequested`). Plakkard's own installer closes it another
//! way (scripts\plakkard.iss). Nothing elsewhere.

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE, WM_QUERYENDSESSION};

    /// Watches the window `hwnd` for Windows asking the app to end. On the
    /// window's thread (the app's `update` runs there).
    pub fn close_when_asked(hwnd: isize) {
        // SAFETY: our window, and a procedure that lives as long as the app.
        let ok = unsafe { SetWindowSubclass(HWND(hwnd as *mut _), Some(watch), 1, 0) };
        if !ok.as_bool() {
            eprintln!("couldn't watch for Windows ending the session");
        }
    }

    unsafe extern "system" fn watch(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_QUERYENDSESSION {
            // Yes, it may end; and close as if the window's close button
            // were clicked, once this message has been answered.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            return LRESULT(1);
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn close_when_asked(_: isize) {}
}

pub use imp::*;

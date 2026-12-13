//! Import progress on the app's taskbar button, on Windows: it fills as
//! pictures arrive, so a long import can be watched from another app.
//! Nothing elsewhere.

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TaskbarList,
    };

    thread_local! {
        /// The window, and the taskbar's interface once made. On the main
        /// thread, which owns the window (COM is set up there by winit).
        static TASKBAR: RefCell<(Option<HWND>, Option<ITaskbarList3>)> =
            const { RefCell::new((None, None)) };
    }

    pub fn set_window(hwnd: isize) {
        TASKBAR.with_borrow_mut(|t| t.0 = Some(HWND(hwnd as *mut _)));
    }

    fn with(f: impl FnOnce(&ITaskbarList3, HWND) -> windows::core::Result<()>) {
        TASKBAR.with_borrow_mut(|(hwnd, list)| {
            let Some(hwnd) = *hwnd else { return };
            if list.is_none() {
                // SAFETY: plain COM calls on the window's thread.
                *list = unsafe {
                    CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
                        .and_then(|l| l.HrInit().map(|()| l))
                }
                .ok();
            }
            if let Some(list) = list
                && let Err(e) = f(list, hwnd)
            {
                eprintln!("couldn't show progress on the taskbar: {e}");
            }
        });
    }

    pub fn progress(done: usize, total: usize) {
        with(|list, hwnd| unsafe {
            if done == 0 {
                // Busy, nothing finished yet.
                list.SetProgressState(hwnd, TBPF_INDETERMINATE)
            } else {
                list.SetProgressState(hwnd, TBPF_NORMAL)?;
                list.SetProgressValue(hwnd, done as u64, total.max(done) as u64)
            }
        });
    }

    pub fn clear() {
        with(|list, hwnd| unsafe { list.SetProgressState(hwnd, TBPF_NOPROGRESS) });
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn set_window(_: isize) {}
    pub fn progress(_: usize, _: usize) {}
    pub fn clear() {}
}

pub use imp::*;

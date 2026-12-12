//! The app icon (generated from `assets/icon.svg` by `devbox run icons`).

use iced::window;

pub const PNG: &[u8] = include_bytes!("../../assets/icon.png");

/// Icon for the window: used by Windows and Linux for the title bar and taskbar.
/// macOS ignores window icons; see [`set_dock_icon`].
pub fn window_icon() -> Option<window::Icon> {
    window::icon::from_file_data(PNG, None).ok()
}

/// Shows the icon in the Dock. An app bundle gets its icon from `icon.icns`, but
/// a bare binary (`cargo run`) would otherwise show a generic one.
///
/// Must run on the main thread after the event loop has started (it uses the
/// app object winit created), so it is called from `update`, never from `main`.
#[cfg(target_os = "macos")]
pub fn set_dock_icon() {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(PNG);
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(mtm);
        unsafe { app.setApplicationIconImage(Some(&image)) };
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_dock_icon() {}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_icon_decodes() {
        assert!(super::window_icon().is_some());
    }
}

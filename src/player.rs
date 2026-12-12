//! Plays a video in the Captions view.
//!
//! On macOS the system's AVPlayer does the work: it decodes (in hardware),
//! keeps time and plays the sound. Each time the window draws, the app asks
//! it for the frame of the moment ([`Player::frame`]) and shows that as an
//! image. Elsewhere there is no player yet: [`Player::open`] says so, and the
//! video can be opened in the system's own player instead.

use std::path::Path;

/// One video frame, ready for an image widget.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Frames are made at most this big on their longest side: the preview is
/// never larger, and a 4K frame per draw would be a lot of copying.
const MAX_SIDE: f64 = 1920.0;

#[cfg(target_os = "macos")]
pub use apple::Player;

#[cfg(not(target_os = "macos"))]
pub use other::Player;

/// Opens the video in the system's default player.
pub fn open_externally(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open the video: {e}"))
}

#[cfg(target_os = "macos")]
mod apple {
    use std::cell::OnceCell;
    use std::path::Path;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_av_foundation::{
        AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput,
    };
    use objc2_core_foundation::CFString;
    use objc2_core_media::{CMTime, kCMTimeZero};
    use objc2_core_video::{
        CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress, kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey,
        kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA,
    };
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

    use super::{Frame, MAX_SIDE};

    pub struct Player {
        player: Retained<AVPlayer>,
        item: Retained<AVPlayerItem>,
        /// Made once the video's size is known (when it's ready to play).
        output: OnceCell<Retained<AVPlayerItemVideoOutput>>,
    }

    impl Player {
        /// Loads the video at `path`, paused at the start. Must be called on
        /// the main thread (where the app's update runs).
        pub fn open(path: &Path) -> Result<Self, String> {
            let mtm = MainThreadMarker::new().ok_or("the player needs the main thread")?;
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let item = unsafe { AVPlayerItem::playerItemWithURL(&url, mtm) };
            let player = unsafe { AVPlayer::playerWithPlayerItem(Some(&item), mtm) };
            Ok(Self {
                player,
                item,
                output: OnceCell::new(),
            })
        }

        /// The video couldn't be read.
        pub fn error(&self) -> Option<String> {
            let item = &self.item;
            let status = unsafe { item.status() };
            (status == AVPlayerItemStatus::Failed).then(|| {
                unsafe { item.error() }
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "the video can't be played".into())
            })
        }

        pub fn play(&self) {
            if self.at_end() {
                self.seek(0.0);
            }
            unsafe { self.player.play() };
        }

        pub fn pause(&self) {
            unsafe { self.player.pause() };
        }

        pub fn is_playing(&self) -> bool {
            let rate = unsafe { self.player.rate() };
            rate != 0.0
        }

        /// Seconds from the start.
        pub fn position(&self) -> f64 {
            let s = unsafe { self.item.currentTime().seconds() };
            if s.is_finite() { s.max(0.0) } else { 0.0 }
        }

        /// Seconds, once known.
        pub fn duration(&self) -> Option<f64> {
            let s = unsafe { self.item.duration().seconds() };
            (s.is_finite() && s > 0.0).then_some(s)
        }

        pub fn at_end(&self) -> bool {
            self.duration().is_some_and(|d| self.position() >= d - 0.05)
        }

        /// Jumps to `seconds`, to the exact frame.
        pub fn seek(&self, seconds: f64) {
            unsafe {
                let time = CMTime::with_seconds(seconds.max(0.0), 600);
                self.player.seekToTime_toleranceBefore_toleranceAfter(
                    time,
                    kCMTimeZero,
                    kCMTimeZero,
                );
            }
        }

        /// The frame for now, if it changed since the last one.
        pub fn frame(&self) -> Option<Frame> {
            let output = self.output()?;
            let now = unsafe { self.item.currentTime() };
            if !unsafe { output.hasNewPixelBufferForItemTime(now) } {
                return None;
            }
            let buffer = unsafe {
                output.copyPixelBufferForItemTime_itemTimeForDisplay(now, std::ptr::null_mut())
            }?;
            let flags = CVPixelBufferLockFlags::ReadOnly;
            if unsafe { CVPixelBufferLockBaseAddress(&buffer, flags) } != 0 {
                return None;
            }
            let (width, height) = (
                CVPixelBufferGetWidth(&buffer),
                CVPixelBufferGetHeight(&buffer),
            );
            let stride = CVPixelBufferGetBytesPerRow(&buffer);
            let base = CVPixelBufferGetBaseAddress(&buffer) as *const u8;
            let mut rgba = Vec::with_capacity(width * height * 4);
            if !base.is_null() {
                // SAFETY: locked, and `stride * height` bytes long.
                let bytes = unsafe { std::slice::from_raw_parts(base, stride * height) };
                for row in bytes.chunks_exact(stride) {
                    for bgra in row[..width * 4].as_chunks::<4>().0 {
                        rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
                    }
                }
            }
            unsafe { CVPixelBufferUnlockBaseAddress(&buffer, flags) };
            (rgba.len() == width * height * 4).then_some(Frame {
                width: width as u32,
                height: height as u32,
                rgba,
            })
        }

        /// The frame output, made at the video's shape (scaled down to
        /// [`MAX_SIDE`]) once its size is known.
        fn output(&self) -> Option<&Retained<AVPlayerItemVideoOutput>> {
            if let Some(output) = self.output.get() {
                return Some(output);
            }
            if unsafe { self.item.status() } != AVPlayerItemStatus::ReadyToPlay {
                return None;
            }
            let size = unsafe { self.item.presentationSize() };
            if size.width <= 0.0 || size.height <= 0.0 {
                return None;
            }
            let scale = (MAX_SIDE / size.width.max(size.height)).min(1.0);
            // Even sizes, which the scaler likes.
            let even = |v: f64| ((v * scale / 2.0).round() * 2.0).max(2.0) as i32;
            let key = |k: &CFString| -> Retained<NSString> {
                // CFString and NSString are the same object ("toll-free bridged").
                unsafe { Retained::retain(k as *const CFString as *mut NSString) }
                    .expect("a constant")
            };
            let values: [Retained<AnyObject>; 3] = [
                NSNumber::new_u32(kCVPixelFormatType_32BGRA).into(),
                NSNumber::new_i32(even(size.width)).into(),
                NSNumber::new_i32(even(size.height)).into(),
            ];
            let keys = unsafe {
                [
                    key(kCVPixelBufferPixelFormatTypeKey),
                    key(kCVPixelBufferWidthKey),
                    key(kCVPixelBufferHeightKey),
                ]
            };
            let attributes = NSDictionary::from_retained_objects(
                &keys.iter().map(|k| &**k).collect::<Vec<_>>(),
                &values,
            );
            let output = unsafe {
                AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                    AVPlayerItemVideoOutput::alloc(),
                    Some(&attributes),
                )
            };
            unsafe { self.item.addOutput(&output) };
            Some(self.output.get_or_init(|| output))
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            // Stops the sound now, not whenever AVFoundation lets go of it.
            self.pause();
            unsafe { self.player.replaceCurrentItemWithPlayerItem(None) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod other {
    use std::path::Path;

    use super::Frame;

    /// No player on this system yet; see `docs/windows-video.md`.
    pub struct Player;

    impl Player {
        pub fn open(_: &Path) -> Result<Self, String> {
            Err("Videos can't be played in Plakkard on this system yet.".into())
        }
        pub fn error(&self) -> Option<String> {
            None
        }
        pub fn play(&self) {}
        pub fn pause(&self) {}
        pub fn is_playing(&self) -> bool {
            false
        }
        pub fn position(&self) -> f64 {
            0.0
        }
        pub fn duration(&self) -> Option<f64> {
            None
        }
        pub fn at_end(&self) -> bool {
            false
        }
        pub fn seek(&self, _: f64) {}
        pub fn frame(&self) -> Option<Frame> {
            None
        }
    }
}

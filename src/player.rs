//! Plays a video in the Captions view.
//!
//! The system's player does the work: AVPlayer on macOS, Media Foundation's
//! Media Engine on Windows. It decodes (in hardware), keeps time and plays
//! the sound. Each time the window draws, the app asks it for the frame of
//! the moment ([`Player::frame`]) and shows that as an image. Elsewhere there
//! is no player yet: [`Player::open`] says so, and the video can be opened in
//! the system's own player instead.

use std::path::Path;

/// One video frame, ready for an image widget.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Frames are made at most this big on their longest side: the preview is
/// never larger, and a 4K frame per draw would be a lot of copying.
#[cfg(any(target_os = "macos", windows))]
const MAX_SIDE: f64 = 1920.0;

/// A frame size of `width`×`height` scaled down to fit [`MAX_SIDE`], in even
/// numbers, which scalers like.
#[cfg(any(target_os = "macos", windows))]
fn fit(width: f64, height: f64) -> (u32, u32) {
    let scale = (MAX_SIDE / width.max(height)).min(1.0);
    let even = |v: f64| ((v * scale / 2.0).round() * 2.0).max(2.0) as u32;
    (even(width), even(height))
}

#[cfg(target_os = "macos")]
pub use apple::Player;

#[cfg(windows)]
pub use self::windows::Player;

#[cfg(not(any(target_os = "macos", windows)))]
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

    use super::{Frame, fit};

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
        /// [`super::MAX_SIDE`]) once its size is known.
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
            let (width, height) = fit(size.width, size.height);
            let key = |k: &CFString| -> Retained<NSString> {
                // CFString and NSString are the same object ("toll-free bridged").
                unsafe { Retained::retain(k as *const CFString as *mut NSString) }
                    .expect("a constant")
            };
            let values: [Retained<AnyObject>; 3] = [
                NSNumber::new_u32(kCVPixelFormatType_32BGRA).into(),
                NSNumber::new_u32(width).into(),
                NSNumber::new_u32(height).into(),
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

#[cfg(windows)]
mod windows {
    use std::cell::Cell;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use windows::Win32::Foundation::{HMODULE, RECT, S_OK};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Media::MediaFoundation::{
        CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory,
        IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_MEDIA_ENGINE_CALLBACK,
        MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_ERROR,
        MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MFCreateAttributes, MFCreateDXGIDeviceManager,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::{BSTR, Interface, implement};

    use super::{Frame, fit};

    pub struct Player {
        engine: IMFMediaEngine,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        /// What went wrong, as the engine reported it.
        error: Arc<Mutex<Option<String>>>,
        /// The textures frames are drawn into and read back from, made at
        /// the video's shape once its size is known.
        target: Cell<Option<Target>>,
        /// A frame is wanted even if the engine has no new one (after a
        /// seek or a pause, it may have shown it already).
        stale: Cell<bool>,
        /// The engine has had a frame to show (before, there's nothing to
        /// copy but black).
        started: Cell<bool>,
    }

    #[derive(Clone)]
    struct Target {
        width: u32,
        height: u32,
        draw: ID3D11Texture2D,
        read: ID3D11Texture2D,
    }

    /// Hears from the engine, on its own threads; only errors matter here.
    #[implement(IMFMediaEngineNotify)]
    struct Notify {
        error: Arc<Mutex<Option<String>>>,
    }

    impl IMFMediaEngineNotify_Impl for Notify_Impl {
        fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
            if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
                // param1: the kind of error (as in HTML's MediaError);
                // param2: the HRESULT behind it.
                let why = match param1 {
                    2 => "reading it failed".to_string(),
                    3 => "decoding it failed".to_string(),
                    4 => "Windows can't play this kind of video".to_string(),
                    _ => windows::core::Error::from_hresult(windows::core::HRESULT(param2 as i32))
                        .message()
                        .trim()
                        .to_string(),
                };
                *self.error.lock().unwrap() = Some(why);
            }
            Ok(())
        }
    }

    fn message(e: windows::core::Error) -> String {
        format!("The video can't be played: {}", e.message().trim())
    }

    impl Player {
        /// Loads the video at `path`, paused at the start.
        pub fn open(path: &Path) -> Result<Self, String> {
            crate::video::windows::start().map_err(message)?;
            unsafe { Self::open_with_engine(path) }.map_err(message)
        }

        unsafe fn open_with_engine(path: &Path) -> windows::core::Result<Self> {
            unsafe {
                // A device of its own, for decoding on the GPU and drawing
                // frames; used from the engine's threads too.
                let (mut device, mut context) = (None, None);
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
                let device = device.ok_or_else(windows::core::Error::empty)?;
                let context = context.ok_or_else(windows::core::Error::empty)?;
                let _ = device
                    .cast::<ID3D11Multithread>()?
                    .SetMultithreadProtected(true);
                let (mut token, mut manager) = (0, None);
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager = manager.ok_or_else(windows::core::Error::empty)?;
                manager.ResetDevice(&device, token)?;

                let error = Arc::new(Mutex::new(None));
                let notify: IMFMediaEngineNotify = Notify {
                    error: error.clone(),
                }
                .into();
                let mut attributes = None;
                MFCreateAttributes(&mut attributes, 3)?;
                let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
                attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
                attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
                attributes.SetUINT32(
                    &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
                )?;
                let factory: IMFMediaEngineClassFactory =
                    CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
                let engine = factory.CreateInstance(0, &attributes)?;
                engine.SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;
                Ok(Self {
                    engine,
                    device,
                    context,
                    error,
                    target: Cell::new(None),
                    stale: Cell::new(true),
                    started: Cell::new(false),
                })
            }
        }

        /// The video couldn't be read.
        pub fn error(&self) -> Option<String> {
            self.error.lock().unwrap().clone()
        }

        pub fn play(&self) {
            unsafe {
                if self.engine.IsEnded().as_bool() {
                    self.seek(0.0);
                }
                let _ = self.engine.Play();
            }
        }

        pub fn pause(&self) {
            let _ = unsafe { self.engine.Pause() };
            // The view asks for the frame it stopped on.
            self.stale.set(true);
        }

        pub fn is_playing(&self) -> bool {
            unsafe { !self.engine.IsPaused().as_bool() && !self.engine.IsEnded().as_bool() }
        }

        /// Seconds from the start.
        pub fn position(&self) -> f64 {
            let s = unsafe { self.engine.GetCurrentTime() };
            if s.is_finite() { s.max(0.0) } else { 0.0 }
        }

        /// Seconds, once known.
        pub fn duration(&self) -> Option<f64> {
            let s = unsafe { self.engine.GetDuration() };
            (s.is_finite() && s > 0.0).then_some(s)
        }

        /// Jumps to `seconds`.
        pub fn seek(&self, seconds: f64) {
            let _ = unsafe { self.engine.SetCurrentTime(seconds.max(0.0)) };
            self.stale.set(true);
        }

        /// The frame for now, if it changed since the last one.
        pub fn frame(&self) -> Option<Frame> {
            let target = self.target()?;
            // S_OK: there's a new frame (S_FALSE: the same one as before).
            let mut pts = 0;
            let new = unsafe {
                (Interface::vtable(&self.engine).OnVideoStreamTick)(
                    Interface::as_raw(&self.engine),
                    &mut pts,
                )
            } == S_OK;
            if new {
                self.started.set(true);
            }
            if !self.started.get() || (!new && !self.stale.get()) {
                return None;
            }
            let rect = RECT {
                left: 0,
                top: 0,
                right: target.width as i32,
                bottom: target.height as i32,
            };
            unsafe {
                self.engine
                    .TransferVideoFrame(&target.draw, None, &rect, None)
                    .ok()?;
                self.context.CopyResource(&target.read, &target.draw);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&target.read, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .ok()?;
                let (width, height) = (target.width as usize, target.height as usize);
                let stride = mapped.RowPitch as usize;
                // SAFETY: mapped, `stride * height` bytes long, until Unmap.
                let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, stride * height);
                let mut rgba = Vec::with_capacity(width * height * 4);
                for row in bytes.chunks_exact(stride) {
                    for bgra in row[..width * 4].as_chunks::<4>().0 {
                        rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
                    }
                }
                self.context.Unmap(&target.read, 0);
                self.stale.set(false);
                Some(Frame {
                    width: target.width,
                    height: target.height,
                    rgba,
                })
            }
        }

        /// The textures, made at the video's shape (scaled down to
        /// [`super::MAX_SIDE`]) once its size is known.
        fn target(&self) -> Option<Target> {
            let made = self.target.take();
            if let Some(target) = &made {
                self.target.set(made.clone());
                return Some(target.clone());
            }
            let (mut w, mut h) = (0, 0);
            unsafe {
                if !self.engine.HasVideo().as_bool() {
                    return None;
                }
                self.engine
                    .GetNativeVideoSize(Some(&mut w), Some(&mut h))
                    .ok()?;
            }
            if w == 0 || h == 0 {
                return None;
            }
            let (width, height) = fit(f64::from(w), f64::from(h));
            let texture = |usage, bind: u32, cpu: u32| -> Option<ID3D11Texture2D> {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: usage,
                    BindFlags: bind,
                    CPUAccessFlags: cpu,
                    MiscFlags: 0,
                };
                let mut texture = None;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture)) }.ok()?;
                texture
            };
            let target = Target {
                width,
                height,
                draw: texture(D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0 as u32, 0)?,
                read: texture(D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32)?,
            };
            self.target.set(Some(target.clone()));
            Some(target)
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            // Stops the sound and lets go of the file now.
            let _ = unsafe { self.engine.Shutdown() };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::video::ffmpeg::tests::{make_clip, tools_or_skip};

        /// Waits up to a few seconds for `ready`, checking every 20 ms.
        fn wait_for(mut ready: impl FnMut() -> bool) -> bool {
            for _ in 0..250 {
                if ready() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            false
        }

        #[tokio::test]
        async fn plays_frames_upright_and_seeks() {
            let Some(tools) = tools_or_skip() else { return };
            let dir = tempfile::tempdir().unwrap();
            let flat = dir.path().join("flat.mp4");
            let turned = dir.path().join("turned.mp4");
            make_clip(&tools, &flat, &["-c:v", "libx264", "-c:a", "aac"]).await;
            // Shown turned a quarter, as a phone held upright records.
            let status = tokio::process::Command::new(tools.ffmpeg())
                .args(["-v", "error", "-y", "-display_rotation", "90", "-i"])
                .arg(&flat)
                .args(["-c", "copy"])
                .arg(&turned)
                .status()
                .await
                .unwrap();
            assert!(status.success());

            for (path, size) in [(&flat, (320, 240)), (&turned, (240, 320))] {
                let player = Player::open(path).unwrap();
                assert!(
                    wait_for(|| player.duration().is_some()),
                    "{:?}",
                    player.error()
                );
                assert!((player.duration().unwrap() - 1.0).abs() < 0.1);
                let mut frame = None;
                assert!(wait_for(|| {
                    frame = player.frame();
                    frame.is_some()
                }));
                let frame = frame.unwrap();
                assert_eq!((frame.width, frame.height), size, "{}", path.display());
                // A picture, not a blank texture.
                assert!(
                    frame
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| p[0] > 64 || p[1] > 64)
                );

                player.play();
                assert!(player.is_playing());
                assert!(wait_for(|| player.position() > 0.2));
                player.pause();
                assert!(!player.is_playing());
                player.seek(0.5);
                assert!(wait_for(|| (player.position() - 0.5).abs() < 0.05));
                assert!(wait_for(|| player.frame().is_some()));
                assert_eq!(player.error(), None);
            }
        }

        #[test]
        fn says_what_it_cant_play() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("not a video.mp4");
            std::fs::write(&path, b"not a video at all").unwrap();
            let player = Player::open(&path).unwrap();
            assert!(wait_for(|| player.error().is_some()));
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod other {
    use std::path::Path;

    use super::Frame;

    /// No player on this system yet.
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
        pub fn seek(&self, _: f64) {}
        pub fn frame(&self) -> Option<Frame> {
            None
        }
    }
}

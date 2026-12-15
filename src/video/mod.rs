//! Converting videos to H.264/AAC MP4, and frames for thumbnails.
//! See DESIGN.md, "Converting videos → MP4".
//!
//! The system does it where it can: AVFoundation on macOS ([`apple`]),
//! Media Foundation on Windows ([`windows`]). Nothing to install, hardware
//! encoding. ffmpeg ([`ffmpeg`]) does it elsewhere, and for formats the
//! system can't read, when it's installed.

#[cfg(target_os = "macos")]
mod apple;
pub mod ffmpeg;
#[cfg(windows)]
mod mp4;
#[cfg(windows)]
pub(crate) mod windows;

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum VideoError {
    #[cfg_attr(
        windows,
        error(
            "{0} wasn't found. Install ffmpeg (with ffprobe, e.g. `winget install Gyan.FFmpeg`), \
             or put ffmpeg.exe and ffprobe.exe next to plakkard.exe."
        )
    )]
    #[cfg_attr(
        not(windows),
        error(
            "{0} wasn't found. Install ffmpeg (with ffprobe), or run the app from the project's \
             devbox environment."
        )
    )]
    ToolMissing(&'static str),
    /// The system can't read this video, and ffmpeg isn't installed to try.
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    #[cfg_attr(
        windows,
        error(
            "Windows can't read this video ({0}). Installing ffmpeg (`winget install \
             Gyan.FFmpeg`) lets Plakkard convert it."
        )
    )]
    #[cfg_attr(
        not(windows),
        error(
            "macOS can't read this video ({0}). Installing ffmpeg (`brew install ffmpeg`) lets \
             Plakkard convert it."
        )
    )]
    Unreadable(String),
    #[error("the video has no video stream")]
    NoVideoStream,
    #[error("ffprobe couldn't read the video: {0}")]
    Probe(String),
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    /// The system's conversion failed.
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    #[error("converting the video failed: {0}")]
    Export(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Converts `input` to an MP4 at `output` (which must not exist yet).
/// Returns a description of what was done, e.g. `"hevc→h264, HDR tone-mapped"`.
pub async fn convert(input: &Path, output: &Path) -> Result<String, VideoError> {
    #[cfg(target_os = "macos")]
    let system = apple::convert(input, output).await;
    #[cfg(windows)]
    let system = windows::convert(input, output).await;
    #[cfg(any(target_os = "macos", windows))]
    match system {
        Err(VideoError::Unreadable(why)) => match ffmpeg::Tools::find() {
            Ok(tools) => ffmpeg::convert(&tools, input, output).await,
            Err(_) => Err(VideoError::Unreadable(why)),
        },
        done => done,
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let tools = ffmpeg::Tools::find()?;
        ffmpeg::convert(&tools, input, output).await
    }
}

/// One representative frame of `input` as a JPEG, scaled so neither side is
/// larger than `max_side` (and never enlarged). For thumbnails.
pub async fn frame_jpeg(input: &Path, max_side: u32) -> Result<Vec<u8>, VideoError> {
    #[cfg(target_os = "macos")]
    let system = apple::frame_jpeg(input, max_side).await;
    #[cfg(windows)]
    let system = windows::frame_jpeg(input, max_side).await;
    #[cfg(any(target_os = "macos", windows))]
    match system {
        Err(VideoError::Unreadable(why)) => match ffmpeg::Tools::find() {
            Ok(tools) => ffmpeg::frame_jpeg(&tools, input, max_side).await,
            Err(_) => Err(VideoError::Unreadable(why)),
        },
        done => done,
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let tools = ffmpeg::Tools::find()?;
        ffmpeg::frame_jpeg(&tools, input, max_side).await
    }
}

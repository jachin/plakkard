//! Converting videos to H.264/AAC MP4 with ffmpeg: on Windows (and Linux),
//! and on macOS for formats the system can't read.
//! See DESIGN.md, "Converting videos → MP4".
//!
//! - Already H.264 (8-bit 4:2:0) with AAC or no audio: remux only, no quality loss.
//! - Otherwise: re-encode with x264 (CRF 20), audio to AAC unless already AAC.
//! - HDR (HLG or PQ, e.g. iPhone video): tone-mapped to SDR BT.709, so it
//!   doesn't look washed out as 8-bit H.264.
//! - Recording date and GPS location are kept.
//! - Rotation: ffmpeg applies it to the pixels when re-encoding, and keeps
//!   the rotation flag when remuxing.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::process::Command;

use super::VideoError;

/// Paths of the ffmpeg and ffprobe executables.
#[derive(Debug, Clone)]
pub struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    /// Looks for ffmpeg and ffprobe; see [`search_dirs`].
    pub fn find() -> Result<Self, VideoError> {
        let dirs = search_dirs();
        Ok(Self {
            ffmpeg: find_in(&dirs, "ffmpeg").ok_or(VideoError::ToolMissing("ffmpeg"))?,
            ffprobe: find_in(&dirs, "ffprobe").ok_or(VideoError::ToolMissing("ffprobe"))?,
        })
    }

    #[cfg(all(test, any(target_os = "macos", windows)))] // for the system conversions' test clips
    pub fn ffmpeg(&self) -> &Path {
        &self.ffmpeg
    }

    #[cfg(all(test, any(target_os = "macos", windows)))] // for the system conversions' test clips
    pub fn ffprobe(&self) -> &Path {
        &self.ffprobe
    }
}

/// Where to look for ffmpeg: next to the app's own executable (so one can be
/// put inside the app), then `PATH`, then (on macOS) where Homebrew and
/// MacPorts install it. An app opened from the Finder gets only a minimal
/// `PATH` (/usr/bin:/bin:…), without the shell's additions.
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
        .into_iter()
        .collect();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if cfg!(target_os = "macos") {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from));
    }
    dirs
}

/// A command for ffmpeg or ffprobe. On Windows the app has no console, so
/// each console program would open a window of its own; this keeps it hidden.
pub(crate) fn tool_command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn find_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    dirs.iter().map(|dir| dir.join(&exe)).find(|p| p.is_file())
}

/// What ffprobe tells us about a video.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub video_codec: String,
    pub pix_fmt: Option<String>,
    pub color_transfer: Option<String>,
    pub color_space: Option<String>,
    pub color_primaries: Option<String>,
    /// `None` if there's no audio stream.
    pub audio_codec: Option<String>,
    /// ISO 6709 location, e.g. `+37.7749-122.4194+010.000/`.
    pub location: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    #[serde(default)]
    format: FfprobeFormat,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    pix_fmt: Option<String>,
    color_transfer: Option<String>,
    color_space: Option<String>,
    color_primaries: Option<String>,
}

#[derive(Deserialize, Default)]
struct FfprobeFormat {
    #[serde(default)]
    tags: std::collections::HashMap<String, String>,
}

impl Probe {
    fn from_ffprobe_json(json: &[u8]) -> Result<Self, VideoError> {
        let out: FfprobeOutput =
            serde_json::from_slice(json).map_err(|e| VideoError::Probe(e.to_string()))?;
        let video = out
            .streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video"))
            .ok_or(VideoError::NoVideoStream)?;
        let audio = out
            .streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("audio"));
        let tags = &out.format.tags;
        let location = ["com.apple.quicktime.location.ISO6709", "location"]
            .iter()
            .find_map(|k| tags.get(*k))
            .cloned();
        Ok(Self {
            video_codec: video.codec_name.clone().unwrap_or_default(),
            pix_fmt: video.pix_fmt.clone(),
            color_transfer: video.color_transfer.clone(),
            color_space: video.color_space.clone(),
            color_primaries: video.color_primaries.clone(),
            audio_codec: audio.and_then(|a| a.codec_name.clone()),
            location,
        })
    }

    /// HLG or PQ transfer: needs tone mapping to look right as SDR.
    fn hdr_transfer(&self) -> Option<&str> {
        self.color_transfer
            .as_deref()
            .filter(|t| matches!(*t, "arib-std-b67" | "smpte2084"))
    }
}

/// How a video will be converted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Copy streams into an MP4 container as they are.
    Remux,
    Transcode {
        /// HDR transfer to tone-map from (`arib-std-b67` = HLG, `smpte2084` = PQ).
        tone_map_from: Option<String>,
        copy_audio: bool,
    },
}

impl Plan {
    pub fn for_probe(p: &Probe) -> Self {
        let audio_ok = matches!(p.audio_codec.as_deref(), None | Some("aac"));
        let video_ok = p.video_codec == "h264"
            && matches!(p.pix_fmt.as_deref(), Some("yuv420p" | "yuvj420p"))
            && p.hdr_transfer().is_none();
        if video_ok && audio_ok {
            Plan::Remux
        } else {
            Plan::Transcode {
                tone_map_from: p.hdr_transfer().map(str::to_string),
                copy_audio: p.audio_codec.as_deref() == Some("aac"),
            }
        }
    }

    /// Short description for gallery.json, e.g. `"hevc→h264, HDR tone-mapped"`.
    pub fn describe(&self, p: &Probe) -> String {
        match self {
            Plan::Remux => "remux".into(),
            Plan::Transcode { tone_map_from, .. } => {
                let mut s = format!("{}→h264", p.video_codec);
                if tone_map_from.is_some() {
                    s.push_str(", HDR tone-mapped");
                }
                s
            }
        }
    }
}

fn tone_map_filter(transfer: &str, p: &Probe) -> String {
    let matrix = p.color_space.as_deref().unwrap_or("bt2020nc");
    let primaries = p.color_primaries.as_deref().unwrap_or("bt2020");
    format!(
        "zscale=tin={transfer}:min={matrix}:pin={primaries}:t=linear:npl=100,format=gbrpf32le,\
         zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
    )
}

/// The ffmpeg arguments to turn `input` into `output` according to `plan`.
pub fn ffmpeg_args(input: &Path, output: &Path, plan: &Plan, probe: &Probe) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"]
        .map(String::from)
        .to_vec();
    a.push(input.display().to_string());
    // First video and (optional) first audio only: drops iPhone metadata tracks.
    a.extend(["-map", "0:v:0", "-map", "0:a:0?", "-map_metadata", "0"].map(String::from));
    match plan {
        Plan::Remux => a.extend(["-c", "copy"].map(String::from)),
        Plan::Transcode {
            tone_map_from,
            copy_audio,
        } => {
            let vf = match tone_map_from {
                Some(t) => tone_map_filter(t, probe),
                None => "format=yuv420p".into(),
            };
            a.extend(["-vf".into(), vf]);
            a.extend(
                [
                    "-c:v",
                    "libx264",
                    "-preset",
                    "medium",
                    "-crf",
                    "20",
                    "-profile:v",
                    "high",
                ]
                .map(String::from),
            );
            if tone_map_from.is_some() {
                a.extend(
                    [
                        "-color_primaries",
                        "bt709",
                        "-color_trc",
                        "bt709",
                        "-colorspace",
                        "bt709",
                    ]
                    .map(String::from),
                );
            }
            if *copy_audio {
                a.extend(["-c:a", "copy"].map(String::from));
            } else {
                a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
            }
        }
    }
    if let Some(loc) = &probe.location {
        a.extend(["-metadata".into(), format!("location={loc}")]);
    }
    a.extend(["-movflags", "+faststart", "-f", "mp4"].map(String::from));
    a.push(output.display().to_string());
    a
}

pub async fn probe(tools: &Tools, input: &Path) -> Result<Probe, VideoError> {
    let out = tool_command(&tools.ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
        ])
        .arg(input)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !out.status.success() {
        return Err(VideoError::Probe(stderr_tail(&out.stderr)));
    }
    Probe::from_ffprobe_json(&out.stdout)
}

/// Converts `input` to an MP4 at `output`. Returns a description of what was done.
pub async fn convert(tools: &Tools, input: &Path, output: &Path) -> Result<String, VideoError> {
    let probe = probe(tools, input).await?;
    let plan = Plan::for_probe(&probe);
    let out = tool_command(&tools.ffmpeg)
        .args(ffmpeg_args(input, output, &plan, &probe))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !out.status.success() {
        return Err(VideoError::Ffmpeg(stderr_tail(&out.stderr)));
    }
    Ok(plan.describe(&probe))
}

/// One representative frame of `input` as a JPEG, scaled so neither side is
/// larger than `max_side`. Used for thumbnails; expects SDR video (as imported).
pub async fn frame_jpeg(tools: &Tools, input: &Path, max_side: u32) -> Result<Vec<u8>, VideoError> {
    // `thumbnail` picks a typical frame from the first 50 instead of a black first frame.
    let filter = format!(
        "thumbnail=50,scale='min(iw,{max_side})':'min(ih,{max_side})':\
         force_original_aspect_ratio=decrease"
    );
    let out = tool_command(&tools.ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(input)
        .args(["-vf", &filter, "-frames:v", "1", "-q:v", "3"])
        .args(["-f", "image2pipe", "-c:v", "mjpeg", "-"])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(VideoError::Ffmpeg(stderr_tail(&out.stderr)));
    }
    Ok(out.stdout)
}

fn stderr_tail(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" / ")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn probe_of(video: &str, pix: &str, trc: Option<&str>, audio: Option<&str>) -> Probe {
        Probe {
            video_codec: video.into(),
            pix_fmt: Some(pix.into()),
            color_transfer: trc.map(Into::into),
            color_space: None,
            color_primaries: None,
            audio_codec: audio.map(Into::into),
            location: None,
        }
    }

    #[test]
    fn plans() {
        let p = probe_of("h264", "yuv420p", Some("bt709"), Some("aac"));
        assert_eq!(Plan::for_probe(&p), Plan::Remux);
        let p = probe_of("h264", "yuv420p", None, None);
        assert_eq!(Plan::for_probe(&p), Plan::Remux);

        // H.264 with PCM audio: re-encode audio (and video, keeping it simple).
        let p = probe_of("h264", "yuv420p", None, Some("pcm_s16le"));
        assert!(matches!(
            Plan::for_probe(&p),
            Plan::Transcode {
                copy_audio: false,
                tone_map_from: None
            }
        ));

        // iPhone HDR: HEVC 10-bit HLG.
        let p = probe_of("hevc", "yuv420p10le", Some("arib-std-b67"), Some("aac"));
        let plan = Plan::for_probe(&p);
        assert_eq!(
            plan,
            Plan::Transcode {
                tone_map_from: Some("arib-std-b67".into()),
                copy_audio: true
            }
        );
        assert_eq!(plan.describe(&p), "hevc→h264, HDR tone-mapped");

        // 10-bit H.264 isn't widely playable: transcode.
        let p = probe_of("h264", "yuv420p10le", None, Some("aac"));
        assert!(matches!(Plan::for_probe(&p), Plan::Transcode { .. }));
    }

    #[test]
    fn parses_ffprobe_json_with_apple_location() {
        let json = br#"{"streams":[
            {"codec_type":"video","codec_name":"hevc","pix_fmt":"yuv420p10le",
             "color_transfer":"arib-std-b67","color_space":"bt2020nc","color_primaries":"bt2020"},
            {"codec_type":"audio","codec_name":"aac"},
            {"codec_type":"data","codec_name":"none"}],
          "format":{"tags":{"com.apple.quicktime.location.ISO6709":"+37.7749-122.4194+010.000/",
                            "creation_time":"2026-07-04T18:30:00.000000Z"}}}"#;
        let p = Probe::from_ffprobe_json(json).unwrap();
        assert_eq!(p.video_codec, "hevc");
        assert_eq!(p.audio_codec.as_deref(), Some("aac"));
        assert_eq!(p.location.as_deref(), Some("+37.7749-122.4194+010.000/"));
        assert_eq!(p.hdr_transfer(), Some("arib-std-b67"));
    }

    #[test]
    fn no_video_stream_is_an_error() {
        let json = br#"{"streams":[{"codec_type":"audio","codec_name":"aac"}],"format":{}}"#;
        assert!(matches!(
            Probe::from_ffprobe_json(json),
            Err(VideoError::NoVideoStream)
        ));
    }

    /// Tools for tests that run ffmpeg; `None` (test skipped) if not installed.
    pub(crate) fn tools_or_skip() -> Option<Tools> {
        match Tools::find() {
            Ok(t) => Some(t),
            Err(_) => {
                eprintln!("ffmpeg/ffprobe not on PATH; skipping");
                None
            }
        }
    }

    /// Makes a 1-second test clip with ffmpeg's test sources.
    pub(crate) async fn make_clip(tools: &Tools, path: &Path, encode: &[&str]) {
        let status = Command::new(&tools.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=1",
            ])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args(encode)
            .args([
                "-metadata",
                "creation_time=2026-07-04T18:30:00Z",
                "-metadata",
                "location=+37.7749-122.4194+010.000/",
            ])
            .arg(path)
            .status()
            .await
            .unwrap();
        assert!(status.success(), "making test clip failed");
    }

    pub(crate) async fn format_tags(
        tools: &Tools,
        path: &Path,
    ) -> std::collections::HashMap<String, String> {
        let out = Command::new(&tools.ffprobe)
            .args(["-v", "error", "-print_format", "json", "-show_format"])
            .arg(path)
            .output()
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        serde_json::from_value(v["format"]["tags"].clone()).unwrap_or_default()
    }

    #[tokio::test]
    async fn remuxes_h264_aac() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.mov");
        let output = dir.path().join("out.mp4");
        make_clip(
            &tools,
            &input,
            &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"],
        )
        .await;

        let desc = convert(&tools, &input, &output).await.unwrap();
        assert_eq!(desc, "remux");
        let p = probe(&tools, &output).await.unwrap();
        assert_eq!(
            (p.video_codec.as_str(), p.audio_codec.as_deref()),
            ("h264", Some("aac"))
        );
        let tags = format_tags(&tools, &output).await;
        assert!(tags["creation_time"].starts_with("2026-07-04T18:30:00"));
        assert!(tags["location"].starts_with("+37.7749-122.4194"));
    }

    #[tokio::test]
    async fn tone_maps_hdr_hevc_to_sdr_h264() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("hdr.mov");
        let output = dir.path().join("out.mp4");
        make_clip(
            &tools,
            &input,
            &[
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-x265-params",
                "log-level=error:colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "arib-std-b67",
                "-colorspace",
                "bt2020nc",
                "-tag:v",
                "hvc1",
                "-c:a",
                "pcm_s16le",
            ],
        )
        .await;

        let desc = convert(&tools, &input, &output).await.unwrap();
        assert_eq!(desc, "hevc→h264, HDR tone-mapped");
        let p = probe(&tools, &output).await.unwrap();
        assert_eq!(p.video_codec, "h264");
        assert_eq!(p.pix_fmt.as_deref(), Some("yuv420p"));
        assert_eq!(p.color_transfer.as_deref(), Some("bt709"));
        assert_eq!(p.audio_codec.as_deref(), Some("aac"));
        let tags = format_tags(&tools, &output).await;
        assert!(tags["creation_time"].starts_with("2026-07-04T18:30:00"));
        assert!(tags["location"].starts_with("+37.7749-122.4194"));
    }
}

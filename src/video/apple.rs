//! Video conversion and frames with the system's AVFoundation (macOS).
//!
//! - Only the first video track and the first audio track are kept (iPhone
//!   videos carry extra metadata tracks), put into a composition with the
//!   video's rotation.
//! - H.264 that isn't HDR, with AAC or no audio: exported as is ("passthrough"),
//!   i.e. re-wrapped as MP4 with no quality loss.
//! - Anything else (HEVC, ProRes, HDR, other audio): exported with the H.264
//!   "highest quality" preset, on the hardware encoder, at the original size
//!   and frame rate, audio as AAC. H.264 presets are SDR, so HDR (HLG, PQ,
//!   Dolby Vision) is tone-mapped to SDR BT.709 on the way.
//! - The recording date and location are kept (see [`metadata_of`]). The
//!   file's own (`mvhd`) date becomes the time of the conversion.
//!
//! AVFoundation reports back on its own queues; each job runs on a blocking
//! thread that waits for it.

use std::path::Path;
use std::sync::mpsc;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_av_foundation::{
    AVAsset, AVAssetExportPresetHighestQuality, AVAssetExportPresetPassthrough,
    AVAssetExportSession, AVAssetExportSessionStatus, AVAssetImageGenerator, AVAssetTrack,
    AVFileType, AVFileTypeMPEG4, AVMediaCharacteristicContainsHDRVideo, AVMediaType,
    AVMediaTypeAudio, AVMediaTypeVideo, AVMetadataIdentifier,
    AVMetadataIdentifierQuickTimeMetadataLocationISO6709,
    AVMetadataIdentifierQuickTimeUserDataLocationISO6709,
    AVMetadataIdentifieriTunesMetadataReleaseDate, AVMetadataItem, AVMutableComposition,
    AVMutableMetadataItem, AVURLAsset,
};
use objc2_core_foundation::{CGSize, Type};
use objc2_core_graphics::CGImage;
use objc2_core_media::{CMFormatDescription, CMTime, kCMTimePositiveInfinity, kCMTimeZero};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSString, NSURL};

use super::VideoError;

/// `kCMPersistentTrackID_Invalid`: let the composition pick track ids.
const ANY_TRACK_ID: i32 = 0;

pub async fn convert(input: &Path, output: &Path) -> Result<String, VideoError> {
    let (input, output) = (input.to_path_buf(), output.to_path_buf());
    blocking(move || convert_now(&input, &output)).await
}

pub async fn frame_jpeg(input: &Path, max_side: u32) -> Result<Vec<u8>, VideoError> {
    let input = input.to_path_buf();
    blocking(move || frame_now(&input, max_side)).await
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, VideoError> + Send + 'static,
) -> Result<T, VideoError> {
    tokio::task::spawn_blocking(move || autoreleasepool(|_| job()))
        .await
        .map_err(|e| VideoError::Export(e.to_string()))?
}

/// What the original holds, as far as choosing how to convert it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The video codec's four-character code, e.g. `avc1`, `hvc1`.
    pub video: String,
    pub hdr: bool,
    /// The audio codec's four-character code (`aac ` is AAC), if there's audio.
    pub audio: Option<String>,
}

impl Probe {
    /// Copy the streams as they are (no re-encoding).
    pub fn passthrough(&self) -> bool {
        self.video == "avc1" && !self.hdr && matches!(self.audio.as_deref(), None | Some("aac "))
    }

    /// For gallery.json, in the same words as the ffmpeg path:
    /// `"remux"`, `"hevc→h264"`, `"hevc→h264, HDR tone-mapped"`.
    pub fn describe(&self) -> String {
        if self.passthrough() {
            return "remux".into();
        }
        let mut s = format!("{}→h264", codec_name(&self.video));
        if self.hdr {
            s.push_str(", HDR tone-mapped");
        }
        s
    }
}

/// A short name for a video four-character code.
fn codec_name(fourcc: &str) -> &str {
    match fourcc {
        "avc1" | "avc3" => "h264",
        "hvc1" | "hev1" | "dvh1" | "dvhe" => "hevc",
        "av01" => "av1",
        "vp09" => "vp9",
        "jpeg" | "mjpa" | "mjpb" => "mjpeg",
        "mp4v" => "mpeg4",
        "apch" | "apcn" | "apcs" | "apco" | "ap4h" | "ap4x" => "prores",
        other => other.trim(),
    }
}

fn convert_now(input: &Path, output: &Path) -> Result<String, VideoError> {
    let asset = open(input);
    let video = first_track(&asset, media_type(Kind::Video))?.ok_or(VideoError::NoVideoStream)?;
    let audio = first_track(&asset, media_type(Kind::Audio))?;
    let probe = Probe {
        video: fourcc(&video).unwrap_or_default(),
        hdr: unsafe {
            AVMediaCharacteristicContainsHDRVideo
                .is_some_and(|hdr| video.hasMediaCharacteristic(hdr))
        },
        audio: audio.as_ref().and_then(|a| fourcc(a)),
    };
    if !unsafe { video.isDecodable() } {
        return Err(VideoError::Unreadable(format!(
            "{} video",
            codec_name(&probe.video)
        )));
    }

    // Only the first video and audio tracks, with the video's rotation.
    let composition = unsafe { AVMutableComposition::composition() };
    for track in std::iter::once(&video).chain(audio.as_ref()) {
        let added = unsafe {
            composition
                .addMutableTrackWithMediaType_preferredTrackID(&track.mediaType(), ANY_TRACK_ID)
        }
        .ok_or_else(|| VideoError::Export("couldn't set up the conversion".into()))?;
        unsafe {
            added.insertTimeRange_ofTrack_atTime_error(track.timeRange(), track, kCMTimeZero)
        }
        .map_err(|e| VideoError::Export(describe(&e)))?;
        unsafe { added.setPreferredTransform(track.preferredTransform()) };
    }

    let preset = unsafe {
        if probe.passthrough() {
            AVAssetExportPresetPassthrough
        } else {
            AVAssetExportPresetHighestQuality
        }
    };
    let file_type = unsafe { AVFileTypeMPEG4 }.expect("AVFoundation defines MP4");
    export(
        &composition,
        preset,
        file_type,
        &metadata_of(&asset),
        output,
    )?;
    Ok(probe.describe())
}

/// Exports `asset` to `output` with `preset` (a composition has no metadata
/// of its own, so `metadata` is what goes in the file).
fn export(
    asset: &AVAsset,
    preset: &NSString,
    file_type: &AVFileType,
    metadata: &NSArray<AVMetadataItem>,
    output: &Path,
) -> Result<(), VideoError> {
    let session = unsafe {
        AVAssetExportSession::initWithAsset_presetName(AVAssetExportSession::alloc(), asset, preset)
    }
    .ok_or_else(|| VideoError::Export("this video can't be converted to MP4".into()))?;
    let _ = std::fs::remove_file(output);
    unsafe {
        session.setOutputURL(Some(&file_url(output)));
        session.setOutputFileType(Some(file_type));
        // Index at the front ("faststart"), for playing while downloading.
        session.setShouldOptimizeForNetworkUse(true);
        session.setMetadata(Some(metadata));
    }

    let (done, finished) = mpsc::channel();
    let handler = RcBlock::new(move || {
        let _ = done.send(());
    });
    unsafe { session.exportAsynchronouslyWithCompletionHandler(&handler) };
    let _ = finished.recv();
    match unsafe { session.status() } {
        AVAssetExportSessionStatus::Completed => Ok(()),
        _ => Err(VideoError::Export(
            unsafe { session.error() }
                .map(|e| describe(&e))
                .unwrap_or_else(|| "it stopped without saying why".into()),
        )),
    }
}

fn frame_now(input: &Path, max_side: u32) -> Result<Vec<u8>, VideoError> {
    let asset = open(input);
    let video = first_track(&asset, media_type(Kind::Video))?.ok_or(VideoError::NoVideoStream)?;
    if !unsafe { video.isDecodable() } {
        let codec = fourcc(&video).unwrap_or_default();
        return Err(VideoError::Unreadable(format!(
            "{} video",
            codec_name(&codec)
        )));
    }
    let generator = unsafe { AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset) };
    // A second in (or a quarter of a short clip) rather than a black first
    // frame; the nearest frame that decodes quickly will do.
    let seconds = unsafe { asset.duration().seconds() };
    let at = if seconds.is_finite() {
        (seconds / 4.0).min(1.0)
    } else {
        0.0
    };
    unsafe {
        generator.setAppliesPreferredTrackTransform(true);
        let (w, h) = natural_size(&video);
        if w > max_side as f64 || h > max_side as f64 {
            generator.setMaximumSize(CGSize::new(max_side as f64, max_side as f64));
        }
        generator.setRequestedTimeToleranceBefore(kCMTimePositiveInfinity);
        generator.setRequestedTimeToleranceAfter(kCMTimePositiveInfinity);
    }
    let (send, receive) = mpsc::channel();
    let handler = RcBlock::new(move |image: *mut CGImage, _: CMTime, error: *mut NSError| {
        let result = match unsafe { (image.as_ref(), error.as_ref()) } {
            // Retained here: the image is only lent to the handler.
            (Some(image), _) => Ok(image.retain()),
            (None, error) => Err(error.map(describe).unwrap_or_default()),
        };
        let _ = send.send(result);
    });
    unsafe {
        generator.generateCGImageAsynchronouslyForTime_completionHandler(
            CMTime::with_seconds(at, 600),
            &handler,
        )
    };
    let image = receive
        .recv()
        .map_err(|_| VideoError::Export("no frame came back".into()))?
        .map_err(VideoError::Export)?;
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
    let jpeg = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::JPEG, &NSDictionary::new())
    }
    .ok_or_else(|| VideoError::Export("couldn't make a JPEG of the frame".into()))?;
    Ok(jpeg.to_vec())
}

/// The original's metadata for the MP4. AVFoundation's MP4 writer keeps
/// only some kinds of metadata: not the QuickTime "mdta" items iPhones write
/// the recording date and location as. So the date goes in as the MP4 date
/// (`©day`, as ffmpeg writes it too) and the location as the user-data one
/// (`©xyz`), which it does keep.
fn metadata_of(asset: &AVAsset) -> Retained<NSArray<AVMetadataItem>> {
    let mut items = unsafe { asset.metadata() }.to_vec();
    let has = |items: &[Retained<AVMetadataItem>], id: Option<&AVMetadataIdentifier>| {
        items
            .iter()
            .any(|i| unsafe { i.identifier() }.is_some_and(|have| Some(&*have) == id))
    };
    let (date_key, place_key, iphone_place_key) = unsafe {
        (
            AVMetadataIdentifieriTunesMetadataReleaseDate,
            AVMetadataIdentifierQuickTimeUserDataLocationISO6709,
            AVMetadataIdentifierQuickTimeMetadataLocationISO6709,
        )
    };

    let date = unsafe { asset.creationDate() }
        .and_then(|d| unsafe { d.dateValue() })
        .map(|d| d.timeIntervalSince1970())
        .and_then(|secs| chrono::DateTime::from_timestamp(secs.floor() as i64, 0))
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    if let (false, Some(key), Some(date)) = (has(&items, date_key), date_key, date) {
        items.push(text_item(key, &date));
    }

    let iphone_place = items
        .iter()
        .find(|i| unsafe { i.identifier() }.is_some_and(|id| Some(&*id) == iphone_place_key))
        .and_then(|i| unsafe { i.stringValue() });
    if let (false, Some(key), Some(place)) = (has(&items, place_key), place_key, iphone_place) {
        items.push(text_item(key, &place.to_string()));
    }
    NSArray::from_retained_slice(&items)
}

fn text_item(key: &AVMetadataIdentifier, value: &str) -> Retained<AVMetadataItem> {
    let item = unsafe { AVMutableMetadataItem::metadataItem() };
    unsafe {
        item.setIdentifier(Some(key));
        item.setDataType(Some(&NSString::from_str(
            "com.apple.metadata.datatype.UTF-8",
        )));
        item.setExtendedLanguageTag(Some(&NSString::from_str("und")));
        item.setValue(Some(&NSString::from_str(value)));
    }
    Retained::into_super(item)
}

/// The video's size as shown (after rotation).
fn natural_size(video: &AVAssetTrack) -> (f64, f64) {
    let (size, t) = unsafe { (video.naturalSize(), video.preferredTransform()) };
    let w = (size.width * t.a + size.height * t.c).abs();
    let h = (size.width * t.b + size.height * t.d).abs();
    (w, h)
}

fn open(path: &Path) -> Retained<AVURLAsset> {
    unsafe { AVURLAsset::URLAssetWithURL_options(&file_url(path), None) }
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

enum Kind {
    Video,
    Audio,
}

fn media_type(kind: Kind) -> &'static AVMediaType {
    let t = unsafe {
        match kind {
            Kind::Video => AVMediaTypeVideo,
            Kind::Audio => AVMediaTypeAudio,
        }
    };
    t.expect("AVFoundation defines its media types")
}

/// The first track of `kind`, if any. An error means macOS can't read the
/// file at all (an unknown container, say).
fn first_track(
    asset: &AVAsset,
    kind: &AVMediaType,
) -> Result<Option<Retained<AVAssetTrack>>, VideoError> {
    let (send, receive) = mpsc::channel();
    let handler = RcBlock::new(
        move |tracks: *mut NSArray<AVAssetTrack>, error: *mut NSError| {
            let result = match unsafe { (tracks.as_ref(), error.as_ref()) } {
                (Some(tracks), _) => Ok(tracks.firstObject()),
                (None, error) => Err(error.map(describe).unwrap_or_default()),
            };
            let _ = send.send(result);
        },
    );
    unsafe { asset.loadTracksWithMediaType_completionHandler(kind, &handler) };
    receive
        .recv()
        .map_err(|_| VideoError::Unreadable("it didn't answer".into()))?
        .map_err(VideoError::Unreadable)
}

/// The codec of a track's (first) format, as its four-character code.
fn fourcc(track: &AVAssetTrack) -> Option<String> {
    let formats = unsafe { track.formatDescriptions() };
    let first = formats.firstObject()?;
    // The array holds CMFormatDescriptions (CF objects, bridged).
    let desc = unsafe { &*(Retained::as_ptr(&first) as *const CMFormatDescription) };
    let code = unsafe { desc.media_sub_type() };
    let bytes = code.to_be_bytes();
    Some(bytes.iter().map(|&b| b as char).collect())
}

fn describe(error: &NSError) -> String {
    error.localizedDescription().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::ffmpeg::tests::{format_tags, make_clip, tools_or_skip};
    use crate::video::ffmpeg::{self, Tools};

    fn probe(video: &str, hdr: bool, audio: Option<&str>) -> Probe {
        Probe {
            video: video.into(),
            hdr,
            audio: audio.map(Into::into),
        }
    }

    #[test]
    fn what_gets_copied_and_what_converted() {
        assert_eq!(probe("avc1", false, Some("aac ")).describe(), "remux");
        assert_eq!(probe("avc1", false, None).describe(), "remux");
        // Other audio, or HDR H.264, is converted.
        assert_eq!(probe("avc1", false, Some("lpcm")).describe(), "h264→h264");
        assert_eq!(
            probe("avc1", true, None).describe(),
            "h264→h264, HDR tone-mapped"
        );
        assert_eq!(
            probe("hvc1", true, Some("aac ")).describe(),
            "hevc→h264, HDR tone-mapped"
        );
        assert_eq!(probe("apcn", false, None).describe(), "prores→h264");
    }

    async fn ffprobe_json(tools: &Tools, path: &Path) -> serde_json::Value {
        let out = tokio::process::Command::new(tools.ffprobe())
            .args(["-v", "error", "-print_format", "json", "-show_streams"])
            .arg(path)
            .output()
            .await
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    #[tokio::test]
    async fn remuxes_h264_aac_keeping_date_and_place() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("in.mov"), dir.path().join("out.mp4"));
        make_clip(
            &tools,
            &input,
            &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"],
        )
        .await;

        assert_eq!(convert(&input, &output).await.unwrap(), "remux");
        let p = ffmpeg::probe(&tools, &output).await.unwrap();
        assert_eq!(
            (p.video_codec.as_str(), p.audio_codec.as_deref()),
            ("h264", Some("aac"))
        );
        assert_recorded(&tools, &output).await;
        assert!(p.location.unwrap().starts_with("+37.7749-122.4194"));
    }

    /// iPhones write the date and place as QuickTime "mdta" metadata, which
    /// AVFoundation's MP4 writer doesn't keep as such. (ffmpeg can't write
    /// it the way iPhones do: the test .MOV is written with AVFoundation.)
    #[tokio::test]
    async fn keeps_an_iphone_style_date_and_place() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.mov");
        let (input, output) = (dir.path().join("IMG.MOV"), dir.path().join("out.mp4"));
        make_clip(
            &tools,
            &plain,
            &["-c:v", "libx264", "-c:a", "aac", "-map_metadata", "-1"],
        )
        .await;
        let iphone = |key: &str, value: &str| {
            let item = unsafe { AVMutableMetadataItem::metadataItem() };
            unsafe {
                item.setIdentifier(Some(&NSString::from_str(key)));
                item.setDataType(Some(&NSString::from_str(
                    "com.apple.metadata.datatype.UTF-8",
                )));
                item.setValue(Some(&NSString::from_str(value)));
            }
            Retained::into_super(item)
        };
        let items = NSArray::from_retained_slice(&[
            iphone(
                "mdta/com.apple.quicktime.creationdate",
                "2026-07-04T11:30:00-0700",
            ),
            iphone(
                "mdta/com.apple.quicktime.location.ISO6709",
                "+52.3676+004.9041+001.000/",
            ),
        ]);
        let mov = unsafe { objc2_av_foundation::AVFileTypeQuickTimeMovie }.unwrap();
        let preset = unsafe { AVAssetExportPresetPassthrough };
        export(&open(&plain), preset, mov, &items, &input).unwrap();
        let tags = format_tags(&tools, &input).await;
        assert!(
            tags.contains_key("com.apple.quicktime.location.ISO6709"),
            "{tags:?}"
        );

        convert(&input, &output).await.unwrap();
        let p = ffmpeg::probe(&tools, &output).await.unwrap();
        assert!(p.location.unwrap().starts_with("+52.3676+004.9041"));
        let tags = format_tags(&tools, &output).await;
        // 11:30 at UTC−7.
        assert_eq!(
            tags.get("date").map(String::as_str),
            Some("2026-07-04T18:30:00Z"),
            "{tags:?}"
        );
    }

    #[tokio::test]
    async fn tone_maps_hdr_hevc_to_sdr_h264() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("hdr.mov"), dir.path().join("out.mp4"));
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

        assert_eq!(
            convert(&input, &output).await.unwrap(),
            "hevc→h264, HDR tone-mapped"
        );
        let p = ffmpeg::probe(&tools, &output).await.unwrap();
        assert_eq!(p.video_codec, "h264");
        assert_eq!(p.pix_fmt.as_deref(), Some("yuv420p"));
        assert_eq!(p.color_transfer.as_deref(), Some("bt709"));
        assert_eq!(p.color_primaries.as_deref(), Some("bt709"));
        assert_eq!(p.audio_codec.as_deref(), Some("aac"));
        assert_recorded(&tools, &output).await;
        assert!(p.location.unwrap().starts_with("+37.7749-122.4194"));
    }

    /// The recording date of the test clips is kept.
    async fn assert_recorded(tools: &Tools, output: &Path) {
        let tags = format_tags(tools, output).await;
        let date = tags.get("date").cloned().unwrap_or_default();
        assert!(date.starts_with("2026-07-04T18:30:00"), "{tags:?}");
    }

    #[tokio::test]
    async fn keeps_rotation_and_thumbnails_upright() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let flat = dir.path().join("flat.mov");
        let (input, output) = (dir.path().join("turned.mov"), dir.path().join("out.mp4"));
        // 320×240 recorded, shown turned a quarter: 240×320.
        make_clip(
            &tools,
            &flat,
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error",
                "-tag:v",
                "hvc1",
            ],
        )
        .await;
        let status = tokio::process::Command::new(tools.ffmpeg())
            .args(["-v", "error", "-display_rotation", "90", "-i"])
            .arg(&flat)
            .args(["-c", "copy"])
            .arg(&input)
            .status()
            .await
            .unwrap();
        assert!(status.success());

        convert(&input, &output).await.unwrap();
        // Shown upright: by turning the pixels, or with a rotation flag.
        let streams = ffprobe_json(&tools, &output).await;
        let video = streams["streams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["codec_type"] == "video")
            .unwrap();
        let (w, h) = (video["width"].as_i64(), video["height"].as_i64());
        let turned = video["side_data_list"][0]["rotation"]
            .as_i64()
            .is_some_and(|r| r.abs() == 90);
        let shown = if turned { (h, w) } else { (w, h) };
        assert_eq!(shown, (Some(240), Some(320)), "{video}");

        let jpeg = frame_jpeg(&output, 1000).await.unwrap();
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (240, 320));
        // Scaled down to fit, never up.
        let jpeg = frame_jpeg(&output, 160).await.unwrap();
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (120, 160));
    }

    #[tokio::test]
    async fn a_format_macos_cant_read_is_said_so() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("clip.mkv"), dir.path().join("out.mp4"));
        make_clip(&tools, &input, &["-c:v", "libvpx-vp9", "-c:a", "libopus"]).await;

        let err = convert(&input, &output).await.unwrap_err();
        assert!(matches!(err, VideoError::Unreadable(_)), "{err:?}");
        // With ffmpeg installed, the app falls back to it.
        assert_eq!(
            crate::video::convert(&input, &output).await.unwrap(),
            "vp9→h264"
        );
    }
}

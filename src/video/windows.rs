//! Video conversion and frames with Windows' own Media Foundation.
//!
//! - The original is read with a Source Reader: its codecs, size, frame
//!   rate, rotation and whether it's HDR ([`Probe`]).
//! - H.264 that isn't HDR, with AAC or no audio: copied as is into an MP4
//!   (Source Reader → Sink Writer, no decoding), with no quality loss.
//! - Anything else: converted by `Windows.Media.Transcoding.MediaTranscoder`
//!   to H.264/AAC, on the GPU's hardware encoder where there is one, at the
//!   original size and frame rate.
//! - Neither keeps the recording date and place, or always which way up the
//!   video goes; [`super::mp4`] puts those back, and the index first.
//! - What Windows can't read (no codec installed, e.g. HEVC without the
//!   HEVC Video Extension) is [`VideoError::Unreadable`], and the caller
//!   falls back to ffmpeg, as on macOS.
//!
//! Media Foundation is used from blocking threads (COM's multithreaded
//! apartment), one job each.

use std::path::Path;
use std::sync::OnceLock;

use image::{DynamicImage, RgbImage};
use windows::Media::MediaProperties::{MediaEncodingProfile, VideoEncodingQuality};
use windows::Media::Transcoding::{MediaTranscoder, TranscodeFailureReason};
use windows::Storage::{CreationCollisionOption, StorageFile, StorageFolder};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING};

use super::{VideoError, mp4};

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
    tokio::task::spawn_blocking(move || {
        start().map_err(export)?;
        job()
    })
    .await
    .map_err(|e| VideoError::Export(e.to_string()))?
}

/// Joins COM's multithreaded apartment on this thread (again is fine) and
/// starts Media Foundation (once for the app).
pub(crate) fn start() -> windows::core::Result<()> {
    // SAFETY: plain initialization; "already initialized" is not an error.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    static STARTED: OnceLock<windows::core::Result<()>> = OnceLock::new();
    STARTED
        .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) })
        .clone()
}

/// What the original holds, as far as choosing how to convert it goes.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// The video codec, as Media Foundation's subtype.
    pub video: GUID,
    /// HLG or PQ (HDR10, Dolby Vision's base layer).
    pub hdr: bool,
    /// H.264 in more than 8 bits, which few players play.
    pub high_bit_depth: bool,
    pub audio: Option<GUID>,
    pub width: u32,
    pub height: u32,
    /// Frames per second as a fraction; (0, 0) when unknown.
    pub frame_rate: (u32, u32),
    /// Degrees, as Media Foundation gives it.
    pub rotation: u32,
    pub audio_rate: u32,
    pub audio_channels: u32,
    pub seconds: f64,
}

impl Probe {
    /// Copy the streams as they are (no re-encoding).
    pub fn passthrough(&self) -> bool {
        self.video == MFVideoFormat_H264
            && !self.hdr
            && !self.high_bit_depth
            && self.audio.is_none_or(|a| a == MFAudioFormat_AAC)
    }

    /// For gallery.json, in the same words as the other conversions:
    /// `"remux"`, `"hevc→h264"`.
    /// (HDR is left to ffmpeg; see [`HDR`].)
    pub fn describe(&self) -> String {
        if self.passthrough() {
            return "remux".into();
        }
        format!("{}→h264", codec_name(&self.video))
    }

    /// The H.264 bitrate to ask for: about 0.15 bits per pixel per frame,
    /// clearly above what a web version will use (≈ 9 Mb/s at 1080p30,
    /// 37 Mb/s at 4K30), as the macOS encoder's "highest quality" is.
    fn bitrate(&self) -> u32 {
        let fps = match self.frame_rate {
            (n, d) if n > 0 && d > 0 => f64::from(n) / f64::from(d),
            _ => 30.0,
        };
        let bits = f64::from(self.width) * f64::from(self.height) * fps * 0.15;
        bits.clamp(2e6, 100e6) as u32
    }
}

/// A short name for a Media Foundation video subtype, whose first part is
/// the codec's four-character code.
fn codec_name(subtype: &GUID) -> String {
    let fourcc: String = subtype
        .data1
        .to_le_bytes()
        .iter()
        .map(|&b| b as char)
        .collect();
    match fourcc.to_ascii_lowercase().trim() {
        "h264" | "avc1" => "h264".into(),
        "hevc" | "h265" | "hvc1" => "hevc".into(),
        "vp90" => "vp9".into(),
        "vp80" => "vp8".into(),
        "av01" => "av1".into(),
        "mjpg" => "mjpeg".into(),
        "mp4v" | "m4s2" => "mpeg4".into(),
        "wvc1" => "vc1".into(),
        other => other.to_string(),
    }
}

/// Media Foundation converts HDR to SDR without tone-mapping it: too dark
/// and washed out. ffmpeg does it properly.
const HDR: &str = "it's HDR, and Windows doesn't convert HDR's colours";

fn convert_now(input: &Path, output: &Path) -> Result<String, VideoError> {
    let reader = source_reader(input, false)?;
    let streams = streams(&reader)?;
    let probe = probe(&reader, &streams)?;
    if probe.hdr {
        return Err(VideoError::Unreadable(HDR.into()));
    }
    // Date, place and which way up, from the original (MOV/MP4; nothing
    // from other containers).
    let mut carry = mp4::read_carry(input).unwrap_or_default();
    let _ = std::fs::remove_file(output);
    if probe.passthrough() {
        remux(&reader, &streams, output)?;
    } else {
        drop(reader);
        transcode(input, output, &probe)?;
        // If the encoder turned the pixels upright, the matrix would turn
        // them again.
        if let Ok(size) = video_size(output)
            && probe.width != probe.height
            && size == (probe.height, probe.width)
        {
            carry.matrix = None;
        }
    }
    mp4::finish(output, &carry)?;
    Ok(probe.describe())
}

fn export(e: windows::core::Error) -> VideoError {
    VideoError::Export(e.message().trim().to_string())
}

fn unreadable(e: windows::core::Error) -> VideoError {
    VideoError::Unreadable(e.message().trim().to_string())
}

fn attributes(count: u32) -> Result<IMFAttributes, VideoError> {
    let mut attributes = None;
    unsafe { MFCreateAttributes(&mut attributes, count) }.map_err(export)?;
    attributes.ok_or_else(|| VideoError::Export("no attributes".into()))
}

/// A Source Reader for `path`; with `process`, it also converts decoded
/// frames to the format asked for (RGB, for thumbnails).
fn source_reader(path: &Path, process: bool) -> Result<IMFSourceReader, VideoError> {
    let attributes = attributes(1)?;
    if process {
        unsafe { attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }
            .map_err(export)?;
    }
    unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path), &attributes) }.map_err(unreadable)
}

/// The first video stream and the first audio stream, with their types.
struct Streams {
    video: (u32, IMFMediaType),
    audio: Option<(u32, IMFMediaType)>,
}

fn streams(reader: &IMFSourceReader) -> Result<Streams, VideoError> {
    let (mut video, mut audio) = (None, None);
    for index in 0.. {
        let Ok(kind) = (unsafe { reader.GetNativeMediaType(index, 0) }) else {
            break;
        };
        let major = unsafe { kind.GetGUID(&MF_MT_MAJOR_TYPE) }.map_err(export)?;
        if major == MFMediaType_Video && video.is_none() {
            video = Some((index, kind));
        } else if major == MFMediaType_Audio && audio.is_none() {
            audio = Some((index, kind));
        }
    }
    Ok(Streams {
        // Windows lists only the streams it has a decoder for: ffmpeg may
        // still read it.
        video: video
            .ok_or_else(|| VideoError::Unreadable("no video stream Windows can decode".into()))?,
        audio,
    })
}

/// Two 32-bit numbers packed in one attribute (sizes, ratios).
fn pair(kind: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    let v = unsafe { kind.GetUINT64(key) }.ok()?;
    Some(((v >> 32) as u32, v as u32))
}

fn probe(reader: &IMFSourceReader, streams: &Streams) -> Result<Probe, VideoError> {
    let video = &streams.video.1;
    let u32_of = |kind: &IMFMediaType, key: &GUID| unsafe { kind.GetUINT32(key) }.ok();
    let transfer = u32_of(video, &MF_MT_TRANSFER_FUNCTION).unwrap_or(0) as i32;
    // H.264 profiles above 8 bits: High 10, High 4:2:2, High 4:4:4.
    let profile = u32_of(video, &MF_MT_MPEG2_PROFILE).unwrap_or(0);
    let (width, height) = pair(video, &MF_MT_FRAME_SIZE).unwrap_or((0, 0));
    let audio = streams.audio.as_ref().map(|(_, a)| a);
    let duration = unsafe {
        reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
    }
    .map(|v| unsafe { v.Anonymous.Anonymous.Anonymous.uhVal })
    .unwrap_or(0);
    Ok(Probe {
        video: unsafe { video.GetGUID(&MF_MT_SUBTYPE) }.map_err(export)?,
        hdr: transfer == MFVideoTransFunc_2084.0 || transfer == MFVideoTransFunc_HLG.0,
        high_bit_depth: matches!(profile, 110 | 122 | 244),
        audio: audio.and_then(|a| unsafe { a.GetGUID(&MF_MT_SUBTYPE) }.ok()),
        width,
        height,
        frame_rate: pair(video, &MF_MT_FRAME_RATE).unwrap_or((0, 0)),
        rotation: u32_of(video, &MF_MT_VIDEO_ROTATION).unwrap_or(0),
        audio_rate: audio
            .and_then(|a| u32_of(a, &MF_MT_AUDIO_SAMPLES_PER_SECOND))
            .unwrap_or(0),
        audio_channels: audio
            .and_then(|a| u32_of(a, &MF_MT_AUDIO_NUM_CHANNELS))
            .unwrap_or(0),
        seconds: duration as f64 / 1e7,
    })
}

/// Copies the video and audio streams into an MP4 without decoding them.
fn remux(reader: &IMFSourceReader, streams: &Streams, output: &Path) -> Result<(), VideoError> {
    let attributes = attributes(1)?;
    unsafe { attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1) }.map_err(export)?;
    let writer = unsafe { MFCreateSinkWriterFromURL(&HSTRING::from(output), None, &attributes) }
        .map_err(export)?;
    unsafe { reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false) }
        .map_err(export)?;
    let mut map = Vec::new();
    for (index, kind) in std::iter::once(&streams.video).chain(streams.audio.as_ref()) {
        unsafe {
            reader.SetStreamSelection(*index, true).map_err(export)?;
            let out = writer.AddStream(kind).map_err(export)?;
            writer.SetInputMediaType(out, kind, None).map_err(export)?;
            map.push((*index, out));
        }
    }
    unsafe { writer.BeginWriting() }.map_err(export)?;
    let mut ended = 0;
    while ended < map.len() {
        let (mut stream, mut flags, mut sample) = (0, 0, None);
        unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_ANY_STREAM.0 as u32,
                0,
                Some(&mut stream),
                Some(&mut flags),
                None,
                Some(&mut sample),
            )
        }
        .map_err(export)?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(VideoError::Export("reading the video failed".into()));
        }
        if let (Some(sample), Some((_, out))) = (sample, map.iter().find(|(i, _)| *i == stream)) {
            unsafe { writer.WriteSample(*out, &sample) }.map_err(export)?;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            ended += 1;
        }
    }
    unsafe { writer.Finalize() }.map_err(export)
}

/// Converts to H.264/AAC with the system's transcoder.
fn transcode(input: &Path, output: &Path, probe: &Probe) -> Result<(), VideoError> {
    let (Some(dir), Some(name)) = (output.parent(), output.file_name()) else {
        return Err(VideoError::Export("no folder to write to".into()));
    };
    let source = StorageFile::GetFileFromPathAsync(&HSTRING::from(input))
        .and_then(|op| op.join())
        .map_err(unreadable)?;
    let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(dir))
        .and_then(|op| op.join())
        .map_err(export)?;
    let target = folder
        .CreateFileAsync(
            &HSTRING::from(name),
            CreationCollisionOption::ReplaceExisting,
        )
        .and_then(|op| op.join())
        .map_err(export)?;

    let profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::Auto).map_err(export)?;
    let video = profile.Video().map_err(export)?;
    if probe.width > 0 && probe.height > 0 {
        video.SetWidth(probe.width).map_err(export)?;
        video.SetHeight(probe.height).map_err(export)?;
    }
    video.SetBitrate(probe.bitrate()).map_err(export)?;
    if let (n, d) = probe.frame_rate
        && n > 0
        && d > 0
    {
        let rate = video.FrameRate().map_err(export)?;
        rate.SetNumerator(n).map_err(export)?;
        rate.SetDenominator(d).map_err(export)?;
    }
    if probe.audio.is_some() {
        let audio = profile.Audio().map_err(export)?;
        // AAC takes 44.1 and 48 kHz, mono or stereo.
        let rate = match probe.audio_rate {
            44_100 => 44_100,
            _ => 48_000,
        };
        audio.SetSampleRate(rate).map_err(export)?;
        audio
            .SetChannelCount(probe.audio_channels.clamp(1, 2))
            .map_err(export)?;
        audio.SetBitrate(192_000).map_err(export)?;
    } else {
        profile.SetAudio(None).map_err(export)?;
    }

    let transcoder = MediaTranscoder::new().map_err(export)?;
    transcoder
        .SetHardwareAccelerationEnabled(true)
        .map_err(export)?;
    let prepared = transcoder
        .PrepareFileTranscodeAsync(&source, &target, &profile)
        .and_then(|op| op.join())
        .map_err(unreadable)?;
    if !prepared.CanTranscode().map_err(export)? {
        let why = match prepared.FailureReason().map_err(export)? {
            TranscodeFailureReason::CodecNotFound => format!(
                "no {} decoder is installed{}",
                codec_name(&probe.video),
                if codec_name(&probe.video) == "hevc" {
                    " (the HEVC Video Extension from the Microsoft Store adds one)"
                } else {
                    ""
                }
            ),
            TranscodeFailureReason::InvalidProfile => "the conversion settings were refused".into(),
            _ => "Windows can't convert it".into(),
        };
        return Err(VideoError::Unreadable(why));
    }
    prepared
        .TranscodeAsync()
        .and_then(|op| op.join())
        .map_err(export)
}

/// A converted video's frame size.
fn video_size(path: &Path) -> Result<(u32, u32), VideoError> {
    let reader = source_reader(path, false)?;
    let streams = streams(&reader)?;
    pair(&streams.video.1, &MF_MT_FRAME_SIZE).ok_or(VideoError::NoVideoStream)
}

fn frame_now(input: &Path, max_side: u32) -> Result<Vec<u8>, VideoError> {
    let reader = source_reader(input, true)?;
    let streams = streams(&reader)?;
    let probe = probe(&reader, &streams)?;
    // Washed out, but better than no picture when there's no ffmpeg.
    if probe.hdr && super::ffmpeg::Tools::find().is_ok() {
        return Err(VideoError::Unreadable(HDR.into()));
    }
    let index = streams.video.0;
    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(export)?;
        reader.SetStreamSelection(index, true).map_err(export)?;
        let rgb = MFCreateMediaType().map_err(export)?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(export)?;
        rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(export)?;
        reader
            .SetCurrentMediaType(index, None, &rgb)
            .map_err(unreadable)?;
    }
    // A second in (or a quarter of a short clip) rather than a black
    // first frame.
    let at = if probe.seconds > 0.0 {
        (probe.seconds / 4.0).min(1.0)
    } else {
        0.0
    };
    let sample = match read_frame_at(&reader, index, at)? {
        Some(sample) => sample,
        None => read_frame_at(&reader, index, 0.0)?
            .ok_or_else(|| VideoError::Export("the video has no frames".into()))?,
    };

    let kind = unsafe { reader.GetCurrentMediaType(index) }.map_err(export)?;
    let (width, height) = pair(&kind, &MF_MT_FRAME_SIZE).ok_or(VideoError::NoVideoStream)?;
    let stride = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|s| s as i32)
        .unwrap_or(width as i32 * 4);
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(export)?;
    let mut data = std::ptr::null_mut();
    let mut len = 0;
    unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }.map_err(export)?;
    // SAFETY: locked, `len` bytes long, until Unlock.
    let bytes = unsafe { std::slice::from_raw_parts(data, len as usize) };
    let row_len = stride.unsigned_abs() as usize;
    let mut rgb = RgbImage::new(width, height);
    if row_len >= width as usize * 4 && bytes.len() >= row_len * height as usize {
        for (y, out) in rgb.rows_mut().enumerate() {
            // A negative stride means the rows are stored bottom up.
            let row = if stride < 0 {
                height as usize - 1 - y
            } else {
                y
            };
            let src = &bytes[row * row_len..row * row_len + width as usize * 4];
            for (pixel, bgrx) in out.zip(src.as_chunks::<4>().0) {
                *pixel = image::Rgb([bgrx[2], bgrx[1], bgrx[0]]);
            }
        }
    }
    unsafe { buffer.Unlock() }.map_err(export)?;

    // The decoder may pad the picture (1088 lines for 1080p).
    let (show_w, show_h) = (probe.width.min(width), probe.height.min(height));
    let mut image = DynamicImage::ImageRgb8(rgb).crop_imm(0, 0, show_w.max(1), show_h.max(1));
    image = upright(image, probe.rotation);
    if image.width() > max_side || image.height() > max_side {
        image = image.resize(max_side, max_side, image::imageops::FilterType::Triangle);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&image.to_rgb8())
        .map_err(|e| VideoError::Export(e.to_string()))?;
    Ok(jpeg)
}

/// Turns a decoded frame the way it's meant to be shown.
/// `MF_MT_VIDEO_ROTATION` is how far the stored picture is turned
/// counter-clockwise from upright.
pub(crate) fn upright(image: DynamicImage, rotation: u32) -> DynamicImage {
    match rotation % 360 {
        90 => image.rotate90(),
        180 => image.rotate180(),
        270 => image.rotate270(),
        _ => image,
    }
}

/// The first frame at or after `seconds`; `None` if the stream ends first.
fn read_frame_at(
    reader: &IMFSourceReader,
    index: u32,
    seconds: f64,
) -> Result<Option<IMFSample>, VideoError> {
    let mut position = PROPVARIANT::default();
    // SAFETY: a 64-bit integer variant, set as one.
    unsafe {
        let inner = &mut *position.Anonymous.Anonymous;
        inner.vt = VT_I8;
        inner.Anonymous.hVal = (seconds * 1e7) as i64;
        reader
            .SetCurrentPosition(&GUID::zeroed(), &position)
            .map_err(export)?;
    }
    loop {
        let (mut flags, mut sample) = (0, None);
        unsafe { reader.ReadSample(index, 0, None, Some(&mut flags), None, Some(&mut sample)) }
            .map_err(unreadable)?;
        if sample.is_some() {
            return Ok(sample);
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::ffmpeg::tests::{format_tags, make_clip, tools_or_skip};
    use crate::video::ffmpeg::{self, Tools};

    fn probe(video: GUID, hdr: bool, audio: Option<GUID>) -> Probe {
        Probe {
            video,
            hdr,
            high_bit_depth: false,
            audio,
            width: 1920,
            height: 1080,
            frame_rate: (30, 1),
            rotation: 0,
            audio_rate: 48_000,
            audio_channels: 2,
            seconds: 1.0,
        }
    }

    #[test]
    fn what_gets_copied_and_what_converted() {
        let aac = Some(MFAudioFormat_AAC);
        assert_eq!(probe(MFVideoFormat_H264, false, aac).describe(), "remux");
        assert_eq!(probe(MFVideoFormat_H264, false, None).describe(), "remux");
        assert_eq!(
            probe(MFVideoFormat_H264, false, Some(MFAudioFormat_PCM)).describe(),
            "h264→h264"
        );
        assert_eq!(
            probe(MFVideoFormat_HEVC, false, aac).describe(),
            "hevc→h264"
        );
        assert!(!probe(MFVideoFormat_H264, true, aac).passthrough());
        assert_eq!(
            probe(MFVideoFormat_VP90, false, None).describe(),
            "vp9→h264"
        );
        // ≈ 9 Mb/s at 1080p30.
        assert_eq!(probe(MFVideoFormat_H264, false, aac).bitrate(), 9_331_200);
    }

    /// The recording date of the test clips is kept.
    async fn assert_recorded(tools: &Tools, output: &Path) {
        let tags = format_tags(tools, output).await;
        let date = tags.get("date").cloned().unwrap_or_default();
        assert!(date.starts_with("2026-07-04T18:30:00"), "{tags:?}");
        let p = ffmpeg::probe(tools, output).await.unwrap();
        assert!(
            p.location
                .as_deref()
                .unwrap_or("")
                .starts_with("+37.7749-122.4194"),
            "{tags:?}"
        );
    }

    /// The video starts with the sound, not two frames later.
    async fn assert_in_sync(tools: &Tools, path: &Path) {
        let out = tokio::process::Command::new(tools.ffprobe())
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,start_time",
            ])
            .args(["-of", "csv=p=0"])
            .arg(path)
            .output()
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let start: f64 = line.split(',').nth(1).unwrap().trim().parse().unwrap();
            assert!(start.abs() < 0.001, "{text}");
        }
    }

    /// The index comes before the media data.
    fn assert_faststart(path: &Path) {
        let bytes = std::fs::read(path).unwrap();
        let order: Vec<&[u8]> = crate::metadata::boxes(&bytes).map(|(k, _)| k).collect();
        let moov = order.iter().position(|k| *k == b"moov").unwrap();
        let mdat = order.iter().position(|k| *k == b"mdat").unwrap();
        assert!(moov < mdat, "{order:?}");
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
        assert_in_sync(&tools, &output).await;
        assert_faststart(&output);
    }

    #[tokio::test]
    async fn converts_and_thumbnails_a_generated_clip() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("in.mov"), dir.path().join("out.mp4"));
        make_clip(
            &tools,
            &input,
            &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-an"],
        )
        .await;

        assert_eq!(convert(&input, &output).await.unwrap(), "remux");
        for path in [&input, &output] {
            let jpeg = frame_jpeg(path, 160).await.unwrap();
            let image = image::load_from_memory(&jpeg).unwrap();
            assert!(image.width() > 0 && image.height() > 0);
            assert!(image.width() <= 160 && image.height() <= 160);
        }
    }

    #[tokio::test]
    async fn converts_hevc_with_pcm_audio() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("in.mov"), dir.path().join("out.mp4"));
        make_clip(
            &tools,
            &input,
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error",
                "-tag:v",
                "hvc1",
                "-c:a",
                "pcm_s16le",
            ],
        )
        .await;

        assert_eq!(convert(&input, &output).await.unwrap(), "hevc→h264");
        let p = ffmpeg::probe(&tools, &output).await.unwrap();
        assert_eq!(p.video_codec, "h264");
        assert_eq!(p.pix_fmt.as_deref(), Some("yuv420p"));
        assert_eq!(p.audio_codec.as_deref(), Some("aac"));
        assert_recorded(&tools, &output).await;
        assert_in_sync(&tools, &output).await;
        assert_faststart(&output);
    }

    /// Windows doesn't tone-map HDR, so it's ffmpeg's (which does).
    #[tokio::test]
    async fn leaves_hdr_to_ffmpeg() {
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
                "aac",
            ],
        )
        .await;

        let err = convert(&input, &output).await.unwrap_err();
        assert!(matches!(err, VideoError::Unreadable(_)), "{err:?}");
        assert!(matches!(
            frame_jpeg(&input, 160).await,
            Err(VideoError::Unreadable(_))
        ));
        assert_eq!(
            crate::video::convert(&input, &output).await.unwrap(),
            "hevc→h264, HDR tone-mapped"
        );
    }

    #[tokio::test]
    async fn keeps_rotation_and_thumbnails_upright() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let flat = dir.path().join("flat.mov");
        for codec in ["libx264", "libx265"] {
            let input = dir.path().join(format!("turned-{codec}.mov"));
            let output = dir.path().join(format!("out-{codec}.mp4"));
            // 320×240 recorded, shown turned a quarter: 240×320.
            make_clip(
                &tools,
                &flat,
                &[
                    "-c:v",
                    codec,
                    "-x265-params",
                    "log-level=error",
                    "-c:a",
                    "aac",
                ],
            )
            .await;
            let status = tokio::process::Command::new(tools.ffmpeg())
                .args(["-v", "error", "-y", "-display_rotation", "90", "-i"])
                .arg(&flat)
                .args(["-c", "copy"])
                .arg(&input)
                .status()
                .await
                .unwrap();
            assert!(status.success());

            convert(&input, &output).await.unwrap();
            // Shown upright, as ffmpeg shows the original.
            let ours = frame_jpeg(&output, 1000).await.unwrap();
            let theirs = ffmpeg::frame_jpeg(&tools, &input, 1000).await.unwrap();
            let ours = image::load_from_memory(&ours).unwrap();
            let theirs = image::load_from_memory(&theirs).unwrap();
            assert_eq!((ours.width(), ours.height()), (240, 320), "{codec}");
            let converted = ffmpeg::frame_jpeg(&tools, &output, 1000).await.unwrap();
            let converted = image::load_from_memory(&converted).unwrap();
            assert_eq!(
                (converted.width(), converted.height()),
                (240, 320),
                "{codec}"
            );
            assert!(
                similar(&converted, &theirs),
                "{codec}: the converted video shows the wrong way up"
            );
            // Our thumbnails of the original agree with ffmpeg's.
            let ours_of_original = frame_jpeg(&input, 1000).await.unwrap();
            let ours_of_original = image::load_from_memory(&ours_of_original).unwrap();
            assert!(
                similar(&ours_of_original, &theirs),
                "{codec}: thumbnail turned wrong"
            );
            assert!(
                similar(&ours, &theirs),
                "{codec}: thumbnail of the converted one"
            );
        }
        // Scaled down to fit, never up.
        let jpeg = frame_jpeg(&dir.path().join("out-libx264.mp4"), 160)
            .await
            .unwrap();
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (120, 160));
    }

    /// Two frames of the same picture: close on average (they may be
    /// slightly different moments, and differently compressed).
    fn similar(a: &DynamicImage, b: &DynamicImage) -> bool {
        let (a, b) = (a.to_luma8(), b.to_luma8());
        if a.dimensions() != b.dimensions() {
            return false;
        }
        let diff: u64 = a
            .pixels()
            .zip(b.pixels())
            .map(|(p, q)| u64::from(p.0[0].abs_diff(q.0[0])))
            .sum();
        diff / u64::from(a.width() * a.height()) < 20
    }

    #[tokio::test]
    async fn a_format_windows_cant_read_is_said_so() {
        let Some(tools) = tools_or_skip() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("clip.mkv"), dir.path().join("out.mp4"));
        make_clip(&tools, &input, &["-c:v", "ffv1", "-c:a", "flac"]).await;

        let err = convert(&input, &output).await.unwrap_err();
        assert!(matches!(err, VideoError::Unreadable(_)), "{err:?}");
        // With ffmpeg installed, the app falls back to it.
        assert_eq!(
            crate::video::convert(&input, &output).await.unwrap(),
            "ffv1→h264"
        );
    }
}

/// Converts named files in `PLAKKARD_CONVERT` (separated by `;`) next to
/// themselves as `<name>.win.mp4`, for checking quality by hand. Outputs
/// must not already exist:
/// `$env:PLAKKARD_CONVERT='a.mov;b.mov'; cargo test convert_by_hand -- --ignored --nocapture`
#[cfg(test)]
#[tokio::test]
#[ignore]
async fn convert_by_hand() {
    let paths = std::env::var("PLAKKARD_CONVERT")
        .expect("set PLAKKARD_CONVERT to one or more clip paths separated by semicolons");
    let clips: Vec<_> = paths
        .split(';')
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new)
        .collect();
    assert!(!clips.is_empty(), "PLAKKARD_CONVERT contains no clip paths");
    for input in clips {
        assert!(input.is_file(), "clip does not exist: {}", input.display());
        let output = input.with_extension("win.mp4");
        let thumbnail = input.with_extension("thumb.jpg");
        assert!(
            !output.exists(),
            "refusing to overwrite {}",
            output.display()
        );
        assert!(
            !thumbnail.exists(),
            "refusing to overwrite {}",
            thumbnail.display()
        );
        let started = std::time::Instant::now();
        let how = convert(input, &output).await.unwrap();
        eprintln!("{}: {how:?} in {:.1?}", input.display(), started.elapsed());
        let jpeg = frame_jpeg(input, 640).await.unwrap();
        std::fs::write(thumbnail, jpeg).unwrap();
    }
}

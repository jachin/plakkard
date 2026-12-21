# Video on Windows

On Windows, Plakkard converts, thumbnails and plays videos with the system's
Media Foundation, as it uses AVFoundation on macOS. ffmpeg is needed only for
HDR videos and for formats Windows can't read. This note describes how it
works and what was measured. It was written on a Windows 11 PC with Intel
Iris Xe graphics (Quick Sync) and the HEVC, VP9 and AV1 Store extensions
installed.

## Converting (`src/video/windows.rs`)

1. **Probe** with an `IMFSourceReader`: the video and audio codecs, size,
   frame rate, rotation (`MF_MT_VIDEO_ROTATION`), whether the video is HDR
   (`MF_MT_TRANSFER_FUNCTION` is PQ or HLG) and whether H.264 is above
   8 bits.
2. **H.264 (8-bit, not HDR) with AAC or no audio is remuxed.** The
   compressed samples go from the Source Reader to a Sink Writer without
   decoding. The frames come out bit-identical (their MD5s match).
3. **Anything else is transcoded** with WinRT's `MediaTranscoder`, using
   `MediaEncodingProfile::CreateMp4` set to the source's size and frame rate.
   The bitrate is about 0.15 bits per pixel per frame (≈ 9 Mb/s at 1080p30,
   37 Mb/s at 4K30), audio is 192 kb/s AAC, and hardware encoding is on. A
   4-second 1080p HEVC clip converts in 1.4 s and scores **SSIM 0.997**
   against the source, the same as the macOS path.
4. **Finishing (`src/video/mp4.rs`).** Media Foundation keeps none of the
   original's metadata, so after converting we edit the MP4's boxes
   ourselves:
   - The recording date is written as `©day` (UTC) and the place as `©xyz`
     (ISO 6709), in `moov/udta`, where the other conversions put them. They
     come from the original: iPhone `mdta` keys, `©day`/`©xyz`, else the
     `mvhd` time.
   - The display matrix (which way up) is copied from the original's video
     track, unless the encoder already turned the pixels.
   - An **edit list** is added to the video track. Media Foundation starts
     the video at its first composition offset (two frames with B-frames)
     and writes no edit list, so without this the picture runs 67 ms behind
     the sound.
   - The index (`moov`) is moved before the media data (faststart), with
     the chunk offsets adjusted (to 64-bit `co64` past 4 GB).

**The fallback to ffmpeg.** `VideoError::Unreadable` sends the conversion to
ffmpeg if it's installed, and otherwise reaches the user as "Windows can't
read this video … installing ffmpeg lets Plakkard convert it". This happens
when:

- **Windows has no decoder.** The Source Reader then lists no video stream,
  or `PrepareFileTranscodeAsync` says it can't transcode. Examples are
  FFV1, ProRes, and HEVC without the HEVC Video Extension. The extension is
  preinstalled on many PCs, otherwise it's a Store install. The fallback
  without the extension hasn't been tried on a PC that lacks it.
- **The video is HDR.** `MediaTranscoder` does not tone-map. An HLG clip came
  out far too dark (mean luma 68 where the SDR source has 126, SSIM 0.80),
  and the Source Reader's RGB frames are washed out. ffmpeg's zscale
  tone-mapping does it properly. Thumbnails of HDR video also go to ffmpeg
  when it's installed; without it, a washed-out thumbnail is better than
  none. A built-in path for HDR would mean decoding to P010 and tone-mapping
  in the D3D11 video processor (which can map HDR10 to SDR on Windows 11,
  but with HLG and quality depending on the driver) before encoding with a
  Sink Writer. That's a lot more code, so it's left for if bundling ffmpeg
  becomes a problem.

## Thumbnails

An `IMFSourceReader` with video processing on decodes one frame as RGB32. It
takes the frame at a quarter of the clip or 1 s, whichever is earlier, to
avoid a black first frame. The frame is cropped to the picture (decoders pad
1080 to 1088), turned upright by `MF_MT_VIDEO_ROTATION`, scaled down to fit
and saved as JPEG.

## Playing (`src/player.rs`)

`IMFMediaEngine` runs in frame-server mode on a D3D11 device of its own. It
decodes on the GPU, keeps time and plays the sound. On each draw,
`OnVideoStreamTick` says whether there's a new frame. If there is,
`TransferVideoFrame` scales it into a BGRA texture of at most 1920 px, which
is copied to a staging texture and read back for the image widget, as on
macOS. The engine applies the rotation itself. Errors arrive through an
`IMFMediaEngineNotify`.

## Tests

On Windows, these tests run with ffmpeg generating their clips:

```powershell
devbox run cargo test video::
devbox run cargo test player::
```

- remux of H.264/AAC, keeping the date and place;
- conversion and thumbnailing of a generated H.264 clip;
- HEVC with PCM audio converted to H.264/AAC;
- HDR left to ffmpeg, which tone-maps it;
- rotated H.264 and HEVC that are shown and thumbnailed upright, and that
  match ffmpeg's frames;
- the sound in sync and the index first;
- an FFV1/FLAC MKV that falls back to ffmpeg;
- the player: frame sizes (rotated too), play, pause, seek, and errors.

To check quality by hand on real clips:

This diagnostic is intentionally ignored by default; it requires named input
clips and will not overwrite existing output files. It can only test the
Media Foundation path when run on Windows.

```powershell
$env:PLAKKARD_CONVERT = 'C:\clips\a.mov;C:\clips\b.mov'
devbox run cargo test convert_by_hand -- --ignored --nocapture
```

This writes `a.win.mp4` and `a.thumb.jpg` next to each clip, but refuses to
overwrite either output. Compare a converted clip with ffmpeg's `ssim` filter.

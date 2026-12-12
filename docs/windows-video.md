# Video on Windows without ffmpeg: notes

On macOS, Plakkard converts videos with the system's AVFoundation
(`src/video/apple.rs`) and only falls back to ffmpeg for formats macOS can't
read. On Windows it still needs ffmpeg. These notes cover what Windows has
built in to do the same, for when we get to it. Nothing here has been tried
yet: points marked *(check)* are what I'd verify first on a Windows 11 machine.

## What we need

Not a web-ready file: a separate tool optimizes for the web later. Plakkard
only needs a good master copy:

- H.264 video + AAC audio in MP4, at the original size and frame rate, at a
  quality clearly above what the web version will use (on macOS: about
  9 Mb/s at 1080p and 25 Mb/s at 4K, SSIM ≈ 0.997 against the source).
- HDR (iPhone HLG / Dolby Vision, HDR10) turned into SDR BT.709 that doesn't
  look washed out.
- Upright (rotation applied or kept as a flag).
- Recording date and location kept.
- A frame for thumbnails.

## The building blocks

Everything is reachable from Rust through Microsoft's own `windows` crate
(features `Media_Transcoding`, `Media_MediaProperties`, `Media_Editing`,
`Storage` for WinRT; `Win32_Media_MediaFoundation` for Media Foundation).

### 1. `Windows.Media.Transcoding.MediaTranscoder` (WinRT): start here

The closest thing to AVFoundation's export session: give it a source file, a
destination file and an encoding profile, and it does the rest.

- `MediaEncodingProfile::CreateMp4(VideoEncodingQuality::…)` gives H.264 +
  AAC in MP4. The profile's `Video` properties can be changed: set the
  width, height and frame rate to the source's (read with
  `MediaEncodingProfile::CreateFromFileAsync`), and the bitrate. With
  `VideoEncodingQuality::Auto` it keeps the source's size *(check)*.
- Hardware encoding is on by default (`HardwareAccelerationEnabled`), through
  whatever the GPU driver provides (Intel Quick Sync, NVIDIA NVENC, AMD AMF),
  with Microsoft's software H.264 encoder otherwise.
- Bitrate: there's no "quality" knob, only a bitrate. Something like
  0.15 bits per pixel per frame (≈ 9 Mb/s at 1080p30, 37 Mb/s at 4K30) is
  comfortably above web quality. Measure SSIM against the source as was done
  for macOS.
- `PrepareFileTranscodeAsync` reports whether it can do it at all
  (`CanTranscode`, `FailureReason`): that's the signal to fall back to
  ffmpeg, like `VideoError::Unreadable` on macOS.
- Progress is reported, so a per-file progress bar comes free.

### 2. Media Foundation: `IMFSourceReader` → `IMFSinkWriter` (Win32)

The lower-level path, if the transcoder can't be made to do something (HDR,
or exact quality settings). Read decoded frames, write encoded ones:

- `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS` for hardware encode/decode.
- The H.264 encoder takes `CODECAPI_AVEncCommonRateControlMode` =
  quality-based VBR and `CODECAPI_AVEncCommonQuality` (0–100), a real
  quality setting like x264's CRF (support depends on the encoder *(check)*).
- Much more code: the pump loop, media types for each stream, audio
  re-encoding. Comparable to AVAssetReader/Writer, which we avoided on macOS.

### 3. Thumbnails

- Simplest: `Windows.Media.Editing.MediaClip::CreateFromFileAsync`, put in a
  `MediaComposition`, then `GetThumbnailAsync(time, width, height,
  VideoFramePrecision::NearestKeyFrame)` gives an image stream (JPEG can be
  asked for via `BitmapEncoder`).
- Or the Shell's `IShellItemImageFactory::GetImage` (what Explorer shows).
  Needs the codec installed, same as everything else here.

## What Windows can and can't read out of the box

| Format | Built in? |
|---|---|
| MP4 / MOV with H.264 + AAC | Yes |
| HEVC (iPhone, most Android since ~2018) | Only with **HEVC Video Extensions** from the Microsoft Store. Many PCs have the free "from device manufacturer" version preinstalled; otherwise it's a paid ($0.99) Store install. This is the big one: most phone videos are HEVC. |
| VP9, AV1 | Free Store extensions, usually preinstalled on Windows 11 *(check)* |
| MKV | Yes (container); codecs as above |
| AVI, WMV, MPEG-4 Part 2, MJPEG | Mostly yes |
| ProRes | No (Apple's own; rare in Immich anyway) |

So without the HEVC extension, iPhone videos can't be converted with the
built-in path. Either ask the user to install it (detect with
`CanTranscode` and link to the Store page), or fall back to ffmpeg.

## HDR → SDR: the weak spot

macOS tone-maps for free when exporting HDR to an H.264 preset. Windows is
less clear:

- The Media Foundation video processor (`CLSID_VideoProcessorMFT`, backed by
  the GPU's D3D11 video processor) converts colour spaces, and on Windows 11
  can map HDR10 (PQ) to SDR. How good it looks depends on the GPU driver
  *(check)*.
- HLG (iPhone's HDR format) and Dolby Vision are less well supported than
  HDR10. Dolby Vision profile 8.4 iPhone files carry an HLG-compatible base
  layer, so they'd be treated as HLG *(check)*.
- Whether `MediaTranscoder` tone-maps on its own when the profile is SDR
  H.264 is the first thing to test with a real iPhone HDR clip. If it only
  re-tags the colour without tone mapping, the result looks washed out.
  Then use ffmpeg for HDR sources (it's what the current Windows build does).

## Date and location

Neither WinRT nor Media Foundation copies the original's QuickTime metadata
(iPhones store the date and place as `mdta` items). Options:

- **Write the MP4 tags ourselves** (recommended): after converting, add
  `©day` (date) and `©xyz` (ISO 6709 location) to the MP4, the same keys
  the macOS path writes. The `mp4ameta` crate writes `©day` in the iTunes
  metadata (`ilst`). `©xyz` lives in `moov/udta`, which needs a small box
  writer of our own (MP4 boxes are simple). The values come from Immich's
  `exifInfo`, which we already have for every asset, so we don't even need
  to read them from the original. This works the same on every platform.
- Or the Windows Property System (`IPropertyStore` on the output file:
  `System.Media.DateEncoded`, the `System.GPS.*` properties). The MP4
  property handler's support for writing these is limited *(check)*.

## Rotation

Phone videos are stored sideways with a rotation in the track header. Media
Foundation exposes it as `MF_MT_VIDEO_ROTATION`. Whether the transcoder
rotates the pixels, keeps the flag, or drops it *(check)*. If it drops it,
apply the rotation with the video processor, or write the track matrix
afterwards along with the tags above.

## Suggested plan

1. `src/video/windows.rs` with `convert` and `frame_jpeg`, the same shape as
   `apple.rs`, using `MediaTranscoder` and `MediaComposition::GetThumbnailAsync`.
2. Return `VideoError::Unreadable` when Windows can't transcode the source
   (no HEVC extension, unknown format), so `video::convert` falls back to
   ffmpeg if it's installed, with a message pointing at the HEVC extension.
3. Use ffmpeg for HDR sources until the built-in tone mapping is checked.
4. Write date and location into the MP4 ourselves, from Immich's data.
5. Test on Windows 11 with real phone clips: iPhone HEVC SDR and HDR, an
   Android H.264 clip, a portrait video, a 4K clip. Compare SSIM and look at
   the HDR one on an SDR screen.

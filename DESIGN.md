# Plakkard — Design

A cross-platform desktop app for assembling **galleries** of photos and videos
pulled from [Immich](https://immich.app), adding a **caption** and a
**description** to each item, and exporting the result as a ZIP whose files
carry that text as standard metadata. The ZIP is consumed by an existing
script that turns it into a blog gallery.

## Why a standalone app, not an Immich plugin

Immich's v3 plugin system (Extism/WASM) only adds workflow triggers, filters
and actions. It can't add data models (galleries, nested folders), UI screens,
or custom exports. Immich also has a single `description` field per asset, no
caption, and no nested albums. So the app keeps its own data and uses Immich
only as a source of assets via its REST API.

## Decisions

| Topic | Decision |
|---|---|
| Form factor | Desktop app, cross-platform (macOS, Windows, Linux) |
| Language / UI | Rust, [Iced](https://iced.rs) frontend |
| Collaboration | Projects live on a shared network drive; picture-level edit locks and short project transactions |
| Project format | A plain directory (`Name.gallery/`) — **not** a zip. The zip is the export. |
| Folders | Gallery folders *are* filesystem folders inside the project |
| Assets | Downloaded from Immich **when added**, and **converted on import**: every photo becomes a JPEG, every video an MP4 |
| Photo conversion | JPEG originals copied as-is; everything else uses Immich's full-size JPEG rendition (server setting required) |
| Immich link | Each item records server URL, asset ID and checksum, for future write-back |
| Text per item | Caption **and** description, stored per gallery item |
| Order | Significant — for items within a folder and folders within a parent |
| Live Photos | Still image only; motion part is never downloaded |
| Motion photos (Android) | Embedded video trailer dropped during conversion |
| Photo metadata | Exif in the JPEG: caption → `Exif.Image.ImageDescription`, description → `Exif.Photo.UserComment` |
| Video metadata | XMP sidecar (+ embedded copy in the MP4), see below |
| Write-back to Immich | Not now; the stored link makes it possible later |

## Crates and external tools

| Need | Choice | Notes |
|---|---|---|
| GUI | `iced` | Elm-style architecture; async work via `Task` |
| Immich API | Hand-written client on `reqwest` + `serde` | No official Rust SDK; we need ~10 endpoints. Types checked against Immich's OpenAPI spec. |
| Async runtime | `tokio` | |
| Secrets | `keyring` | Immich API key in the OS keychain |
| Menu bar | `muda` (Tauri's) | macOS app menu bar; a menu bar in the window on Windows |
| Zip | `zip` | |
| JPEG Exif write | `little_exif` (to verify: `UserComment` charset prefix support) | Fallback: build the APP1 segment ourselves with `img-parts` |
| XMP (sidecars, MP4 embed) | `xmp_toolkit` (Adobe XMP Toolkit bindings) | Builds C++ from source; supports MP4/MOV embedding |
| Image decode/encode | `image` (JPEG only: rotation fix-ups, thumbnails) | Format conversion is done by Immich, see *Converting photos* |
| Video | macOS: AVFoundation via `objc2-av-foundation`. Elsewhere: `ffmpeg` binary, invoked as a subprocess | ffmpeg is found next to the executable, on `PATH`, or in Homebrew/MacPorts folders on macOS (a Finder-launched app has a minimal `PATH`) |

Licenses: `scripts/licenses.py` reads `cargo metadata` for the macOS and
Windows targets and writes `assets/licenses.json` — each crate linked into
the app (not dev-only ones), its SPDX expression, and the license files it
ships, with identical texts stored once. Crates without a license file get
the standard text of the license they declare (MIT preferred where offered,
with their authors as the copyright line) from `scripts/license-texts/`. The
About pane shows it; a test checks it against `Cargo.lock`. `build.rs`
stamps the git commit into the version shown in Settings and About.

## Project layout

```
Lake Trip 2026.gallery/        ← on the network drive
  gallery.json                 ← source of truth for text, order, Immich links
  .lock                        ← short-lived gallery / filesystem transaction
  .locks/                      ← one lease per picture open in Captions
  Day 1/
    IMG_0412.jpg
    IMG_0415.mp4
    Sunset/
      IMG_0420.jpg
  Day 2/
    ...
```

- Every media file in a project is a JPEG or an MP4.
- Files in the project are never modified after import. Text lives in
  `gallery.json` while editing and is written into files only at export.
- **Files are named after their captions** (a setting, on by default;
  `project/naming.rs`): the day it was taken, then the caption made safe for
  a URL — `2026-07-04-grandmas-cafe-and-the-lake.jpg`. ASCII only (accents
  and other scripts transliterated), lower case, `&` → "and", apostrophes
  dropped, anything else that isn't a letter or digit → one dash; at most
  60 characters of caption. Without a caption, the name it came with
  (Immich's original name, else the file's own). The same name twice in a
  folder is numbered `-2`, `-3`…, compared ignoring case; a name that is
  already right is kept, so reordering doesn't shuffle names, and a number
  goes once nothing else wants that name.
  - Renamed when saved. The autosave spares the picture whose caption is
    being typed; moving to another picture, Save, closing and quitting
    rename it. Pictures swapping names go through a temporary name; the
    gallery matches the files at every step.
  - Off: files keep their (converted) original names, and an import's name
    collision gets a suffix (`IMG_0412 2.jpg`).
  - Reordering never renames anything (except a numbered duplicate).

### `gallery.json` (sketch)

```jsonc
{
  "formatVersion": 1,
  "title": "Lake Trip 2026",
  "description": "…",
  "immich": { "serverUrl": "https://photos.example.com" },
  "folders": {
    // key = path relative to project root ("" = root)
    "":             { "order": ["Day 1", "Day 2"] },
    "Day 1":        { "order": ["IMG_0412.jpg", "IMG_0415.mp4", "Sunset"] },
    "Day 1/Sunset": { "order": ["IMG_0420.jpg"] }
  },
  "items": {
    // key = file path relative to project root
    "Day 1/IMG_0412.jpg": {
      "caption": "Morning on the dock",
      "description": "Longer text…",
      "immich": {
        "assetId": "6f1c…",
        "checksum": "sha1-base64…",       // of the Immich original
        "originalFileName": "IMG_0412.HEIC"
      },
      "conversion": "heic→jpeg",           // or "none"
      "addedBy": "jachin",
      "addedAt": "2026-12-11T21:30:00Z",
      // When it was taken, in the time zone it was taken in. From Immich
      // (Exif date in UTC + localDateTime gives the offset), else read
      // from the file: Exif in a JPEG, ©day or the mvhd time in an MP4.
      "takenAt": "2026-07-04T13:30:00-05:00"
    }
  }
}
```

Saved atomically: write `gallery.json.tmp`, sync it, then rename over the
original. On macOS a sync is a full sync (`F_FULLFSYNC`), which network
drives (SMB, NFS) refuse with "Operation not supported" (os error 45); there
the app falls back to a plain `fsync` (`project::sync`). The same goes for
the lock file and downloads. Project creation/save/open/lock coverage runs in
a temporary directory by default; `PLAKKARD_NETWORK_DIR=/Volumes/share
devbox run cargo test project::tests::creates_saves_reopens_project_and_lock
-- --nocapture` runs the same operations on a real share.

At startup the last project is reopened if its `gallery.json` answers within
a few seconds. If not (the drive isn't connected yet), the welcome screen
says so, with Try again and Forget it; it stays remembered until forgotten.

### Reconciling with the filesystem

Folders can be changed outside the app (Finder/Explorer). On open, the app
scans the project and:

1. Matches files to entries by relative path.
2. For unmatched entries, matches by a content hash of the project file
   (stored alongside the entry) and updates the entry's key.
3. Files with no entry appear with blank text, appended to their folder's order.
4. Entries with no file are shown as **missing** rather than silently dropped.

## Locking

- `.locks/<stable-key-hash>.lock` is created with exclusive-create semantics
  when a picture is open in Captions. Its key is the project-relative media
  path; the lease is kept until the picture closes or any save depending on it
  finishes. Different pictures can be edited in different app instances at
  the same time; the same picture remains exclusive.
- `.lock` is a short-lived project transaction lock. Picture-lock creation,
  gallery read/merge/write, filename changes, and filesystem organization
  acquire it so a transaction cannot race with a new picture lease. Imports
  hold it for the duration of their file writes after checking that no other
  editor has a picture open.
- Gallery saves reload `gallery.json` inside the transaction and merge only
  fields changed by that editor. A conflicting change to the same field is
  rejected rather than overwriting the other editor's work. Removing or
  reorganizing files is refused while another editor has a picture open.
- Lock files contain `{ user, host, pid, acquiredAt, heartbeatAt }`; holders
  refresh `heartbeatAt` about every 30 s. A lock whose heartbeat is older than
  a few minutes is **stale** and can be broken with confirmation when opening
  that picture. A lock left by this user's process on this machine is
  reclaimed silently; locks from other machines are never judged this way.
- Edits are saved about 2 s after the last change. Closing and quitting wait
  for pending saves; if saving fails, changes remain retryable and the picture
  lease stays held. The lease is released on tab switch or close once pending
  writes finish. On macOS an `atexit` handler releases leases if AppKit exits
  without Rust destructors; Windows closes the window properly.
- All collaborators must use a version that understands `.locks`. Older
  versions only honor `.lock` and can edit a picture despite its item lease.
- The last open project is remembered in the user's settings and reopened at
  startup; closing a project yourself forgets it. An unreachable project
  (drive not mounted) is reported and still remembered.

## Adding assets from Immich

- Each user stores their own Immich server URL and API key (key in keychain).
- The Immich tab (search, albums, recent) adds selected assets to a folder,
  chosen in its footer ("Add to"; it's the project's current folder, so
  the other tabs follow it). Thumbnails come from Immich's thumbnail
  endpoint. The tab's picker is owned by the app (it needs the
  connection), made the first time the tab shows, and kept while the
  project is open, so switching tabs keeps the album and selection. After
  an import the selection clears and the new ones are marked "In gallery".
- "Select all" takes everything in the album or search, not just what's
  loaded: it loads the remaining pages (60 at a time) first. Assets already
  in the gallery are left out. At most 1000 can be selected at once (picker
  `MAX_SELECTION`); going over shows an error and selects nothing more. An
  album's size is known up front, so a too-big album is refused without
  loading it; Recent and smart search load until they pass the limit.
- Each asset is downloaded, converted (below), and written into the folder.
  Import runs as a background job with per-item progress and errors, three
  at a time; more than two show a progress bar in the header.
- Live Photos: only the still asset is downloaded; `livePhotoVideoId` is ignored.
- Collaborators need Immich access only to *add* assets. Viewing, editing text,
  reordering and exporting work from the project alone.

### Converting photos → JPEG

- **JPEG originals are copied byte-for-byte** — no recompression.
- Everything else (HEIC, PNG, WebP, RAW, …) uses **Immich's full-size
  conversion** (`GET /assets/{id}/thumbnail?size=fullsize`). Immich already
  converts these with libvips, which handles HEIC and RAW far better than
  any Rust decoder. No image codecs are needed in the app.
- **Server requirement:** an Immich admin must enable full-size image
  generation and set its format to JPEG (Administration → Settings → Image
  Settings). Non-admin users can't read that setting, so the app checks each
  response instead:
  - `Content-Type` must be `image/jpeg` (rejects a WebP setting);
  - dimensions must match the original's `exifInfo.exifImageWidth/Height`
    (allowing for rotation), which catches a fallback to the smaller preview.
  - On failure the item is not added, and the error explains which server
    setting to change.
- Orientation: if the received JPEG still carries an `Orientation` other
  than 1, the pixels are rotated and `Orientation` set to 1.
- Immich's rendition carries little or no original metadata, so the app
  writes the capture date/time and offset into it (`DateTimeOriginal`,
  `CreateDate`, `OffsetTimeOriginal`) when it lacks them. GPS and camera
  are left for export.
- Every imported file's modification time is set to when it was taken, so
  Finder and Explorer sort it there too.
- Android motion photo trailers are not carried over.
- Default JPEG quality ~90; full resolution.

### Converting videos → MP4

- Target: **H.264 video + AAC audio in MP4**, index at the front
  ("faststart"), SDR, original resolution and frame rate. This is the master
  copy: a separate tool makes the web versions, so it only has to be clearly
  better than those.
- `src/video/mod.rs` picks how: AVFoundation on macOS, ffmpeg elsewhere and
  on macOS for formats the system can't read (if ffmpeg is installed; else
  an error saying so).

**macOS (`src/video/apple.rs`, AVFoundation):**

- The first video and audio tracks go into a composition (dropping iPhone
  metadata tracks), keeping the video's rotation.
- H.264 that isn't HDR, with AAC or no audio: passthrough export, no quality
  loss.
- Otherwise: the export session's H.264 "highest quality" preset, on the
  hardware encoder. HDR (HLG, PQ, Dolby Vision) is tone-mapped to SDR
  BT.709 by AVFoundation, since H.264 presets are SDR; rotation gets applied
  to the pixels. Measured on test clips against the source: SSIM 0.998 at
  1080p (≈ 9 Mb/s) and 0.996 at 4K (≈ 25 Mb/s), against x264 CRF 20's 0.998
  at a similar size, and 2–10× faster.
- Untagged colour (no colour primaries/transfer in the file) is assumed to
  be something other than BT.709 and shifted a little; phone videos are
  always tagged.
- Metadata: AVFoundation's MP4 writer drops QuickTime `mdta` items, which is
  how iPhones store the date and place. So the recording date is written as
  `©day` (ISO 8601, UTC) and an `mdta` location as `©xyz`, which it keeps.
  The `mvhd` date becomes the conversion time.
- Thumbnails: `AVAssetImageGenerator`, a frame a second in, upright.

**ffmpeg (`src/video/ffmpeg.rs`; Windows, Linux, fallback):**

- If the original is already H.264/AAC: **remux only** (`-c copy`), no quality loss.
- Otherwise (e.g. iPhone HEVC `.MOV`): re-encode with `ffmpeg` (x264, CRF 20,
  preset medium, original resolution and frame rate). Audio is copied if it's
  already AAC, else encoded to AAC 192k. Windows' built-in
  alternatives (Media Foundation, `MediaTranscoder`) are in
  [docs/windows-video.md](docs/windows-video.md).
- Only the first video and first audio stream are kept (iPhone metadata
  tracks are dropped).
- Work happens in a local temp folder; only the finished MP4 is copied to the
  (network) project folder.
- **HDR**: iPhone videos are often 10-bit HLG/Dolby Vision. Encoding those to
  8-bit H.264 without tone mapping gives washed-out colour, so HDR sources are
  tone-mapped to SDR (`zscale` + `tonemap`, which needs an ffmpeg built with zimg).
- Capture date and GPS (`creation_time`, `location`) are carried over; the
  location is read from `com.apple.quicktime.location.ISO6709` or `location`.

## Export

A background job with progress. It produces `<Gallery title>.zip`:

```
Lake Trip 2026/
  gallery.json
  01 - Day 1/
    001 - IMG_0412.jpg
    002 - IMG_0415.mp4
    002 - IMG_0415.mp4.xmp
    003 - Sunset/
      001 - IMG_0420.jpg
  02 - Day 2/
    ...
```

- Ordering is encoded as zero-padded number prefixes on files and folders.
  Prefixes can be switched off.
- Each file is copied to a temp location, metadata is written there, and it
  is added to the zip. Project files are untouched.

### Photos — embedded Exif

| Field | Tag (exiv2 naming) | Notes |
|---|---|---|
| Caption | `Exif.Image.ImageDescription` | Written as UTF-8 (spec says ASCII; UTF-8 is common practice) |
| Description | `Exif.Photo.UserComment` | 8-byte charset prefix set explicitly: `ASCII` if pure ASCII, else `UNICODE` |

### Videos — XMP

Each MP4 gets an **XMP sidecar** named with the full filename
(`IMG_0415.mp4.xmp`).

| Field | XMP properties |
|---|---|
| Caption | `Xmp.tiff.ImageDescription` (mirrors photo tag), `Xmp.dc.title` |
| Description | `Xmp.exif.UserComment` (mirrors photo tag), `Xmp.dc.description` |

The `tiff`/`exif` properties let the blog script read videos with the same
field names as photos (exiv2 reads `.xmp` files directly). The `dc` properties
are what Lightroom, digiKam and most photo managers show.

The same text is also embedded in the MP4 (on by default, can be switched
off): XMP in the file, plus QuickTime `title` / `description`. This is a
backup in case a video is separated from its sidecar.

### Verification

After writing, the export reads each file (or sidecar) back and checks that
the caption and description round-trip exactly, including non-ASCII text.
Mismatches are reported per file. Integration tests also read results with
exiv2 to confirm compatibility with the blog script.

## UI notes (Iced)

- Three tabs on the project screen (the third is Immich, above):
  - **Organize:** folder tree on the left; the folder's sub-folders and
    pictures as cards in gallery order (thumbnail, caption or "No caption yet",
    file name). Every card is the same size; the grid has as many columns as
    the window width allows. Click selects; double-click opens (a folder, or
    a picture in Captions); Earlier/Later in the toolbar reorder.
  - **Captions:** folder chooser and the folder's pictures on the left, the
    picture large in the middle, caption/description editor with
    Previous/Next on the right.
    A video plays there (Play/Pause or Space, a slider to seek, the time).
    On macOS AVPlayer decodes it and plays the sound; on each window frame
    the app takes the current frame from an `AVPlayerItemVideoOutput` (BGRA,
    at most 1920 px) and shows it as an image (`src/player.rs`). Window
    frames are only asked for while it plays or a frame is due, so a paused
    video costs nothing. It stops when another picture or tab is shown.
    Elsewhere the button opens the video in the system's player.
- Thumbnails (360 px) and previews (2048 px) are made from the gallery files
  (photos with the `image` crate, upright per Exif orientation; videos as one
  ffmpeg frame) and cached in the OS cache folder, keyed by path, size and
  modification time — never written to the shared project.
- The selection is shared by both tabs. Several cards can be selected:
  Shift+click or Shift+arrows select a range from the anchor, ⌘+click
  (Ctrl) adds or takes away one. One of them is the current card — the one
  the caption editor shows and the arrows move from.
- Keyboard (⌘ is Ctrl on Windows/Linux):
  - ⌘1 / ⌘2 / ⌘3: Organize / Captions / Immich — even while typing.
    On the Immich tab the gallery's selection isn't shown, so ⌫, ⌥←/→,
    ⇧⌘M and ⇧⌘D do nothing there. A wrapper widget (`app/shortcuts.rs`)
    takes these before text fields, which would otherwise insert the "1".
  - ⌘A selects all: the folder's cards (Organize), the list (Captions), or
    the picker's "Select all" (Immich). It isn't a menu item: on macOS the
    menu would take ⌘A before text fields, which use it to select their
    text. The app only hears keys no widget used, so a focused field keeps it.
  - ⇧⌘D (Pictures → Sort by Date Taken): the folder's pictures and videos
    from oldest to newest. Sub-folders keep their places; ones with no date
    go last.
  - ⌘E / ⌘D: cursor to the end of the selected picture's caption /
    description, switching to Captions if needed (a selected folder card
    means the folder's first picture). Also taken by the wrapper.
  - Tab / Shift+Tab: next / previous text field (the wrapper takes Tab
    too, so the description never gets a tab character).
  - Organize: arrows move the selection (↑/↓ by a row; with Shift they
    select more), Return opens.
  - Captions: ↑/↓ (and ←/→ outside a text field) previous/next picture —
    ↑/↓ also while typing a caption; Return in the caption field goes to the
    next picture; Esc leaves a text field.
  - Both: ⌥←/→ (Alt) moves the selected cards one place, together; ⌫ or
    Delete (also ⌘⌫, as in Finder) removes the selected pictures; ⇧⌘M
    opens the folder chooser (below).
  - Shortcuts only see keys no text field used, so typing is never hijacked.
- Renaming folders (⌘R, Pictures → Rename Folder…): renames the selected
  folder card, else the folder being shown; never the gallery itself. An
  in-app dialog shows why a name can't be used as it's typed, and Save
  (and Return) stay off until it can: empty, starting with a dot, a
  character Windows doesn't allow (/ \ : * ? " < > |), or a name already
  used in that folder by a folder, picture or other file, ignoring case as
  macOS and Windows do. Changing only the capitals of its own name is
  allowed. The folder keeps its place; everything in it keeps its text and
  order. gallery.json is saved at once, since the files moved.
- Removing pictures and folders: asks first, in an in-app dialog with “Don't ask
  again” (kept in the user's settings as `skipRemoveConfirmation`, and
  turned back on in Settings). The files move into the
  project's hidden `.removed/` folder (same relative path, " 2" added on a
  name clash) — reconcile skips dot-folders, so they stay out, but nothing
  is lost for good. gallery.json is saved at once, since the files moved.
  A folder goes with everything in it, sub-folders included (" 2" on a
  name clash there too). Folders are always asked about, saying how many
  pictures are inside, whatever “Don't ask again” says: that's only for
  pictures. The root can't be removed. `.removed/` is never cleaned up yet.
- Native menus (`app/menu.rs`, with `muda`): every item is a `Command`,
  and one function decides when each is available — the menu greys items
  out by it, and their keys check it too. On macOS the menu bar takes its
  ⌘-keys before the window does; on Windows the menu only shows them (muda
  needs a hook in the event loop to take them, which Iced doesn't offer),
  and the same keys reach the app as key presses, turned into the same
  commands. Moving and removing have no menu shortcuts: ⌥←/→ and ⌫ also
  edit text, and a menu shortcut would take them from the text fields.
  Quit is our own item, not the system one, so it saves and releases the
  lock first.
- Settings is a pane in the main window (Iced's single-window
  `application`; a separate window would need `iced::daemon`).
- Moving pictures and folders to another folder (`Project::move_items`):
  files and folders are renamed on disk into it (" 2"… on a name clash),
  and their entries — a folder's whole subtree — keep their text and
  Immich links under the new keys, at the end of the folder. A folder
  never goes into itself or anything inside it: the chooser leaves those
  out and a drag over them isn't a target. gallery.json is saved at once,
  as for removing.
  - Folder chooser (⇧⌘M, also Pictures › Move to Folder…): a dialog listing
    every other folder by path; typing filters it, ↑/↓/Return/Esc are taken
    by a `Shortcuts` wrapper so they work in the filter field.
  - Drag and drop: Iced has none, so it's done by hand. A press on a
    selected card in Organize arms a drag; the project view's outer
    `mouse_area` follows the pointer (only while armed) and becomes a drag
    after 5 px. Folder cards and sidebar folders report enter/exit, which
    gives the drop target; release over one moves the selection there. A
    badge follows the pointer. A plain press on one of several selected
    cards keeps them all selected (to drag them together) and becomes a
    plain click on release if no drag followed. Esc cancels a drag.
- Reordering within a folder is still Earlier/Later and ⌥+arrows; dragging
  to reorder could reuse the drag above later.
- Iced has no video player widget (the community one pulls in GStreamer).
  Videos show a poster frame; "Play" opens the file in the OS default player.

## Open questions

- **ffmpeg on Windows:** require it installed (with zimg for HDR tone
  mapping), bundle it (a GPL build with x264 has licensing obligations), or
  use Windows' own (docs/windows-video.md)? macOS no longer needs it.
- **Video size:** keep original resolution, or cap it (e.g. 1080p) for the blog?
- **Blog script library:** if it uses exiv2/pyexiv2/gexiv2, mirror its reads
  in the verification tests.

## Later

- Send descriptions (and captions) back to Immich using the stored asset IDs.
- Optionally mirror a gallery as a (flattened) Immich album.
- Built-in video conversion on Windows; drag-and-drop reordering.

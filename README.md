# Plakkard

A desktop app (Rust + Iced) for assembling photo/video galleries from Immich,
captioning them, and exporting a ZIP with the text embedded as metadata.
See [DESIGN.md](DESIGN.md).

The name is a silly spelling of *placard*, the little card on a gallery wall
that says what you are looking at.

## Development

The toolchain (Rust, ffmpeg with zimg, exiv2) comes from [devbox](https://www.jetify.com/devbox):

```bash
devbox run run      # build and launch the app
devbox run test     # unit tests
devbox run check    # fmt, clippy, tests
devbox run icons    # regenerate icon.png/.icns/.ico from assets/icon.svg
devbox run licenses # regenerate assets/licenses.json after changing dependencies
devbox run version-bump -- bug # test, bump, commit, tag vX.Y.Z, and push; requires clean worktree
devbox run bundle   # build target/bundle/Plakkard.app and Plakkard-<version>.dmg
```

Or `devbox shell` and use `cargo` directly.

### Windows

devbox needs Nix, which Windows doesn't have; install the toolchain with
winget instead (once):

```powershell
winget install -e --id Rustlang.Rustup
winget install -e --id Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install -e --id Git.Git
winget install -e --id Gyan.FFmpeg
winget install -e --id JRSoftware.InnoSetup   # for the installer
```

Rust's MSVC toolchain needs the Build Tools' C++ linker and Windows SDK
(the SDK's resource compiler also puts the icon into `plakkard.exe`).
ffmpeg (a full build, with libx264 and zimg) is for video import and the
video tests. Then, in a new terminal, `scripts\dev.ps1` does what the devbox
scripts do:

```powershell
.\scripts\dev.ps1 run       # build and launch the app
.\scripts\dev.ps1 test      # unit tests
.\scripts\dev.ps1 check     # fmt, clippy, tests
.\scripts\dev.ps1 licenses  # regenerate assets\licenses.json (needs Python 3.11+)
.\scripts\dev.ps1 bundle    # build target\bundle\Plakkard-<version>-windows-x64.zip and -setup.exe
```

If PowerShell refuses to run scripts, allow local ones once with
`Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`.

`cargo run` (a debug build) keeps a console window for the app's output; a
release build is a windowed app without one.

Videos: the system converts them, with AVFoundation on macOS and Media
Foundation on Windows ([docs/windows-video.md](docs/windows-video.md)).
ffmpeg is only needed for the odd format the system can't read (MKV, WebM,
AVI…) and, on Windows, for HDR video, which Windows doesn't tone-map. On
Linux, video import needs `ffmpeg` and `ffprobe` (an ffmpeg build with
libx264 and zimg; devbox provides one). The app looks next to its own
executable, on `PATH`, and on macOS in Homebrew's and MacPorts' folders.

### macOS app bundle

`devbox run bundle` makes a release `Plakkard.app` (bundle id
`app.plakkard.Plakkard`, version from `Cargo.toml`, build number = commit
count) and a `.dmg` with an Applications link, in `target/bundle/`.

- **macOS 14 or later.** The devbox Rust standard library is built for 14.
- **Apple Silicon only**, unless the `x86_64-apple-darwin` Rust target is
  installed (e.g. a rustup toolchain), in which case it's universal.
- The Nix toolchain links libiconv from `/nix/store`; the script points the
  app at the system's copy and fails if anything else outside the system is
  linked, so the app runs on Macs without devbox.
- **Signing:** with your Apple Development certificate if the keychain has
  one (free with an Apple ID: Xcode → Settings → Accounts), else ad hoc.
  Either runs on the Mac that built it. The certificate matters for the
  keychain: it remembers "Always Allow" for the Immich API key by the app's
  signature, and an ad-hoc signature is new in every build, so each build
  asks again. With the certificate it asks once. The first signing may ask
  to let `codesign` use the certificate's key ("Always Allow").
- For other Macs, set `PLAKKARD_SIGN_IDENTITY="Developer ID Application: …"`
  (hardened runtime, timestamped), then notarize the `.dmg` with
  `xcrun notarytool submit … --wait` and `xcrun stapler staple`. Otherwise
  Gatekeeper refuses the download, and people must right-click → Open.
  `PLAKKARD_SIGN_IDENTITY=-` forces ad hoc.
- Videos need nothing extra on macOS (AVFoundation); ffmpeg isn't bundled,
  and is only used, if installed, for formats macOS can't read.

### Windows build

`.\scripts\dev.ps1 bundle` makes a release `plakkard.exe` (icon and version
in its Properties, C runtime linked in, so it needs nothing installed), and
in `target\bundle\`:

- `Plakkard-<version>-windows-x64-setup.exe`, the installer
  ([scripts/plakkard.iss](scripts/plakkard.iss), built with Inno Setup when
  it's installed). It installs for the current user without admin rights
  (or for everyone, if chosen), adds Plakkard to the Start menu and an
  uninstaller to Settings → Apps. Run over an older version it updates it,
  closing a running Plakkard first (which saves) and reopening it after.
  Uninstalling leaves settings, the Immich key and galleries alone. For
  scripted installs: `/VERYSILENT /CURRENTUSER`.
- `Plakkard-<version>-windows-x64.zip`, to unzip and run anywhere.

ARM64 ones too when the `aarch64-pc-windows-msvc` Rust target is installed.

- Videos are converted and played with Windows' Media Foundation (HEVC
  needs the HEVC Video Extension, preinstalled on many PCs). **ffmpeg** is
  for HDR video and formats Windows can't read, and isn't in the zip or
  installer unless asked for: `.\scripts\dev.ps1 bundle
  -Ffmpeg path` copies the `ffmpeg.exe` and `ffprobe.exe` on `PATH` (or
  `-Ffmpeg <folder>`) next to `plakkard.exe`, where the app finds them, with
  ffmpeg's license. Gyan's full build is GPL (libx264), so a zip or
  installer with it is GPL-bound to hand out.
- **Signing:** set `PLAKKARD_SIGN_CERT` to a code-signing certificate's
  thumbprint (CurrentUser\My) to sign the app, installer and uninstaller
  with `signtool`. Unsigned builds run,
  but SmartScreen warns on other PCs ("More info" → "Run anyway").
- The Immich API key goes in Windows Credential Manager (under "plakkard"),
  settings in `%APPDATA%\Plakkard\config\settings.json`.

## Keyboard shortcuts

⌘ is Ctrl and ⌥ (Option) is Alt on Windows.

| Keys | Organize | Captions |
|---|---|---|
| ⌘1 / ⌘2 / ⌘3 | Organize / Captions / Immich tab (also while typing) | same |
| ⌘A | Select every card in the folder (on the Immich tab: Select all; in a text field: all its text) | Select every picture in the list |
| ⌘E / ⌘D | Write the selected picture's caption / description (switches to Captions) | Jump to the caption / description |
| Tab / Shift+Tab | Next / previous text field | same |
| Arrows | Move the selection (↑/↓ by a row) | Previous / next picture |
| Shift+arrows, Shift+click | Select more: a range | same |
| ⌘+click | Add a card to the selection, or take it out | same |
| ↑ / ↓ while typing a caption | — | Previous / next picture |
| Return | Open the folder, or write about the picture | Start typing the caption; in the caption, next picture |
| Space | — | Play / pause a video |
| ⌥← / ⌥→ | Move the selected pictures earlier / later | same |
| ⇧⌘M | Move the selected pictures and folders to a folder: type to filter, ↑/↓ to choose, Return to move | same |
| ⇧⌘D | Sort the folder's pictures and videos by when they were taken, oldest first | same |
| ⌘R | Rename the selected folder, or the one you're in (a name already used there is refused, with the reason) | same |
| Drag | Drag selected pictures or folders onto a folder card or a folder in the sidebar to move them there | — |
| ⌫ or Delete | Remove the selected pictures and folders (asks first; for pictures, not if you ticked “Don't ask again”) | Remove the selected pictures, when not typing |
| Esc | Leave a text field | same |

App-wide: ⌘N new project, ⌘O open project, ⌘W close project, ⌘, Settings,
⌘Q quit (saves first). Everything is also in the menu
bar (in the window on Windows, where Settings is under File, quitting is
File → Exit or Alt+F4, and Alt plus the underlined letter opens a menu).

**Settings** (⌘,): whether to ask before removing pictures, the Immich
connection, and the version.

**About Plakkard** (in the app menu; Help on Windows; or from Settings): the
version (with its git commit) and every open-source package in the app, with
its license text. The list comes from `assets/licenses.json`; a test fails
when it's out of date with `Cargo.lock` (`devbox run licenses`).

## Immich setup

- Each user creates an API key in Immich (Account Settings → API Keys) with
  `user.read`, `album.read`, `asset.read`, `asset.view`, `asset.download`.
- For non-JPEG photos (HEIC, RAW, …), an Immich admin must enable
  Administration → Settings → Image Settings → Full-size image, with format JPEG.

## Status

- [x] Project folders and `gallery.json` (create, open, atomic save, reconcile with disk)
- [x] Picture-level edit locks and short project transactions, with heartbeat
  and stale-lock recovery
- [x] Reopen the last project at startup (Try again when its drive isn't connected yet)
- [x] Projects on network drives (SMB/NFS)
- [x] UI: folder tree, ordered contents with move up/down, caption/description editor
- [x] Immich connection (server URL + API key in keychain, tested before saving)
- [x] Asset picker: recent, albums, smart search, thumbnails, multi-select,
  Select all (whole album or search, at most 1000 at once)
- [x] Photo import: JPEG originals as-is, others via Immich full-size JPEG (format and size checked)
- [x] Video import: remux H.264/AAC, otherwise x264 transcode with HDR → SDR tone mapping; date and location kept
- [x] Capture date kept: stored in the gallery, written into converted JPEGs, set as file time
- [ ] Carry GPS / camera into converted JPEGs
- [x] Files named after the date and caption, web-safe (a setting, on by default)
- [x] Sort a folder by date taken (⇧⌘D)
- [x] Rename folders (⌘R or Pictures → Rename Folder…; refuses a name already in use)
- [ ] Export: ZIP with Exif (photos) and XMP sidecars (videos), round-trip verification
- [x] Organize tab (thumbnail grid with captions) and Captions tab (large picture, previous/next)
- [x] Remove pictures, videos and folders (⌫ or Pictures → Remove…; the files go to a hidden folder in the project, not the trash)
- [x] Play videos in the Captions tab (macOS: AVPlayer, with sound; elsewhere: the system's player)
- [ ] Drag-and-drop reordering
- [x] macOS: video conversion and thumbnails with AVFoundation (hardware encoding, no ffmpeg)
- [x] Windows build: menu bar in the window, Ctrl shortcuts, icon in the .exe, zip bundle
- [x] Windows: video conversion, thumbnails and playback with Media Foundation (ffmpeg for HDR)
- [x] Windows: import progress on the taskbar button
- [x] Windows: installer (Inno Setup): per user, Start menu, updates and uninstalls cleanly
- [ ] Per-file progress for long video conversions

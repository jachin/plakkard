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
```

Or `devbox shell` and use `cargo` directly.

Video import runs `ffmpeg` and `ffprobe` from `PATH` (devbox provides them).
Outside devbox, install an ffmpeg build with libx264 and zimg.

## Keyboard shortcuts

⌘ is Ctrl and ⌥ (Option) is Alt on Windows.

| Keys | Organize | Captions |
|---|---|---|
| ⌘1 / ⌘2 | Organize / Captions tab (also while typing) | same |
| ⌘E / ⌘D | Write the selected picture's caption / description (switches to Captions) | Jump to the caption / description |
| Tab / Shift+Tab | Next / previous text field | same |
| Arrows | Move the selection (↑/↓ by a row) | Previous / next picture |
| Shift+arrows, Shift+click | Select more: a range | same |
| ⌘+click | Add a card to the selection, or take it out | same |
| ↑ / ↓ while typing a caption | — | Previous / next picture |
| Return | Open the folder, or write about the picture | Start typing the caption; in the caption, next picture |
| ⌥← / ⌥→ | Move the selected pictures earlier / later | same |
| ⇧⌘M | Move the selected pictures and folders to a folder: type to filter, ↑/↓ to choose, Return to move | same |
| Drag | Drag selected pictures or folders onto a folder card or a folder in the sidebar to move them there | — |
| ⌫ or Delete | Remove the selected pictures (asks first, unless you ticked “Don't ask again”) | same, when not typing |
| Esc | Leave a text field | same |

App-wide: ⌘N new project, ⌘O open project, ⌘W close project, ⌘, Settings,
⇧⌘I add from Immich, ⌘Q quit (saves first). Everything is also in the menu
bar (in the window on Windows, where Settings is under File).

**Settings** (⌘,): whether to ask before removing pictures, and the Immich
connection.

## Immich setup

- Each user creates an API key in Immich (Account Settings → API Keys) with
  `user.read`, `album.read`, `asset.read`, `asset.view`, `asset.download`.
- For non-JPEG photos (HEIC, RAW, …), an Immich admin must enable
  Administration → Settings → Image Settings → Full-size image, with format JPEG.

## Status

- [x] Project folders and `gallery.json` (create, open, atomic save, reconcile with disk)
- [x] Single-editor lock with heartbeat, read-only view, break stale lock
- [x] Reopen the last project at startup
- [x] UI: folder tree, ordered contents with move up/down, caption/description editor
- [x] Immich connection (server URL + API key in keychain, tested before saving)
- [x] Asset picker: recent, albums, smart search, thumbnails, multi-select,
  Select all (whole album or search, at most 1000 at once)
- [x] Photo import: JPEG originals as-is, others via Immich full-size JPEG (format and size checked)
- [x] Video import: remux H.264/AAC, otherwise x264 transcode with HDR → SDR tone mapping; date and location kept
- [ ] Carry capture date / GPS / camera into converted JPEGs
- [ ] Export: ZIP with Exif (photos) and XMP sidecars (videos), round-trip verification
- [x] Organize tab (thumbnail grid with captions) and Captions tab (large picture, previous/next)
- [ ] Drag-and-drop reordering
- [ ] Per-file progress for long video conversions; hardware encoding (VideoToolbox/NVENC/QSV)
- [ ] Remove an item from the gallery

# Agent guide

## Project

Plakkard is a cross-platform Rust/Iced desktop app for creating photo and video galleries from Immich, adding captions and descriptions, and preparing galleries for export. See `README.md` for user and developer setup, and `DESIGN.md` for the project format and design decisions.

## Toolchain and commands

On macOS and Linux, use Devbox for Rust and the external tools. Do not assume `cargo`, `rustc`, `ffmpeg`, or related tools are available outside that environment.

```sh
devbox run run       # build and launch the app
devbox run test      # run the full test suite
devbox run check     # formatting, clippy with warnings denied, and tests
devbox run version-bump -- bug # test, bump, commit, tag, push; requires a clean worktree
devbox run bundle    # package a macOS app and DMG (macOS only)
```

For a focused test, run it through Devbox, for example:

```sh
devbox run cargo test project::lock::tests -- --nocapture
```

You can also enter the environment with `devbox shell` and use Cargo directly. Devbox provides the project’s Rust toolchain and dependencies such as ffmpeg, exiv2, and resvg.

On Windows, Devbox/Nix is not the workflow. Use the documented PowerShell wrapper instead:

```powershell
.\scripts\dev.ps1 run
.\scripts\dev.ps1 test
.\scripts\dev.ps1 check
.\scripts\dev.ps1 bundle
```

See `README.md` for Windows prerequisites, platform-specific packaging details, and optional script arguments.

## Code map

- `src/app/`: Iced application, views, menus, shortcuts, session handling, and project editing UI.
- `src/project/`: project model and filesystem operations; `gallery.rs` defines persisted gallery data, `lock.rs` handles single-editor locks, and `naming.rs` handles media filenames.
- `src/immich/`: Immich API client and data types.
- `src/import.rs`, `src/metadata.rs`, `src/thumbs.rs`, `src/player.rs`, and `src/video/`: media import, metadata, thumbnails, playback, and platform-specific video handling.
- `src/settings.rs`: application settings and persistence.
- `assets/licenses.json`: generated dependency-license data; regenerate it with `devbox run licenses` after dependency changes.
- `scripts/`: development helpers and platform packaging.

## Project invariants

- A gallery is a directory; `gallery.json` is the source of truth for item text, ordering, and Immich references. Keep saves atomic and preserve the existing on-disk format unless a format change is intentional and handled compatibly.
- Imported media files are not modified during normal project editing. Keep captions and descriptions in gallery data; metadata embedding belongs to export-related work.
- Projects support shared/network drives. Be careful with filesystem semantics, syncing, and rename behavior; see the persistence and network-drive notes in `DESIGN.md`.
- Editing uses a `.lock` file and heartbeat. Preserve exclusive creation and ownership checks; never remove another editor’s lock as part of normal cleanup. Update or add tests in `src/project/lock.rs` when changing lock behavior.
- Keep platform-specific media and window/session behavior behind the existing platform-specific modules or `cfg` boundaries. macOS uses AVFoundation, Windows uses Media Foundation, and other platforms rely on ffmpeg where supported.
- Avoid committing generated build output under `target/`. Do not hand-edit generated license data when the `licenses` script can regenerate it.

## Working conventions

- Prefer focused changes that fit the existing module boundaries and patterns.
- Add or update regression tests for behavior changes. Run the narrowest relevant test first, then `devbox run check` or `devbox run test` as appropriate.
- Do not commit changes unless explicitly asked. Preserve unrelated user changes in the worktree.

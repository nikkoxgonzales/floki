# Changelog

Notable changes to Floki. Each release on [GitHub Releases](https://github.com/nikkoxgonzales/floki/releases) uses the section for its version as its release notes.

## v0.2.0 - 2026-12-18

- **Native setup wizard.** `Floki-<version>-setup.exe` is the Floki window binary with a built-in Rust setup wizard. There is no Inno Setup and no installer wrapper. It installs per user into `%LOCALAPPDATA%\Floki` and registers an uninstall entry in *Settings → Apps*.
- **In-app updates.** Floki checks for a newer release in the background and shows a small dot when one is available. Open it to update in place.
- **One-line installers.** `install.ps1` (PowerShell) and `install.cmd` (Command Prompt) install or update Floki from the latest release without the rate-limited GitHub API. They verify the SHA-256, add a Start menu entry, put `flk` on the user `PATH`, and support `-Version`, `-Dir`, `-Portable`, `-Uninstall` and `-WhatIf`.
- **Published releases with provenance.** Tagged builds are now published as real GitHub releases (no longer drafts) with the portable ZIP, the setup EXE, `SHA256SUMS.txt` and build provenance attestations for each file. The release refuses a tag that does not match the crate version.
- **Continuous integration.** Every push and pull request runs `cargo clippy -D warnings` and the full test suite on Windows.

## v0.1.5 - 2026-12-14

- Fixed flicker while dragging the window and a stale *Live* badge.
- Faster search, lower memory use, and a more responsive window.

## v0.1.4 - 2026-12-14

- Redesigned window with a neutral slate palette and three-corner geometry; the preview pane lines up with the results.
- Recaptured README screenshots.

## v0.1.3 - 2026-12-14

- Inline preview pane (`Alt+P`) for text and code files, folder contents and binary headers.
- Cancellable overlapped NTFS I/O, so stopping the indexer never waits on the disk.
- `flokid install` copies the indexer into `C:\Program Files\Floki` and locks the pipe to its user.
- Query syntax: type macros (`audio:`, `video:`, `doc:`, `pic:`, `zip:`, `exe:`), `parent:`, and drive filters.
- New *Start in the tray* setting, on by default.
- Clients no longer hang on a stuck indexer; the periodic index save no longer stalls the journal tails; the window no longer spawns `schtasks` at sign-out or hangs on exit.

## v0.1.2 - 2026-10-06

- Credits the author in the app, the executables and the README.
- Removed the author email address from the package metadata.

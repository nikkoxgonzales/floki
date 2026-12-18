<div align="center">
  <img src="docs/assets/logo.svg" alt="Floki logo" width="96" height="96" />
  <h1>Floki</h1>
  <p><strong>Instant, low-memory file-name search for Windows.</strong></p>
  <p>
    <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-0078D4?style=flat-square&logo=windows" alt="Windows 10/11" />
    <img src="https://img.shields.io/badge/rust-1.95%2B-orange?style=flat-square&logo=rust" alt="Rust 1.95+" />
    <img src="https://img.shields.io/badge/memory-64%20B%2Fentry-2E8555?style=flat-square" alt="64 B per entry" />
    <a href="https://github.com/nikkoxgonzales/floki/releases/latest"><img src="https://img.shields.io/github/v/release/nikkoxgonzales/floki?style=flat-square" alt="Latest Release" /></a>
    <a href="https://github.com/nikkoxgonzales/floki/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/nikkoxgonzales/floki/ci.yml?branch=main&style=flat-square&label=ci" alt="CI" /></a>
  </p>
</div>

Floki reads the NTFS Master File Table directly, stays live from the USN change journal, and stores every file name on every drive in **64 bytes per entry**—so results appear while you are still typing, without eating gigabytes of RAM or thrashing your disks.

Built in the spirit of [voidtools Everything](https://www.voidtools.com/) (with compatible query syntax) and a strict budget for memory, CPU, and clean kernel I/O. Floki is an independent, open-source project and is not affiliated with voidtools.

<p align="center">
  <img src="docs/assets/screenshot-dark.png" alt="Floki Dark theme search results" width="100%" />
</p>

<details>
  <summary>More screenshots (Light theme &amp; Start screen)</summary>
  <br />
  <p align="center">
    <img src="docs/assets/screenshot-light.png" alt="Floki Light theme search results" width="49%" />
    <img src="docs/assets/screenshot-start.png" alt="Floki Start screen with indexed drives and query chips" width="49%" />
  </p>
</details>

## Features

- **Sub-10 ms whole-drive search as you type.** Everything-style syntax across every NTFS and ReFS volume: boolean AND / OR / NOT, wildcards, `ext:`, `path:`, `parent:`, `folder:`, `file:`, `regex:`, `case:`, `wfn:`, and type macros (`audio:`, `video:`, `doc:`, `pic:`, `zip:`, `exe:`).
- **Quick-filter strip &amp; inline preview (`Alt+P`).** One-click filter pills (`All`, `Files`, `Folders`, `Docs`, `Code`, `Media`, `Case`, `Regex`) compose cleanly with your query, and an optional resizable preview pane inspects text/code files, folder contents, and binary headers without leaving the keyboard.
- **Zero directory walking on NTFS.** The initial index streams straight from the MFT (`FSCTL_ENUM_USN_DATA`); afterwards the USN change journal keeps it live and replays changes that happened while Floki was closed. ReFS / Dev Drives fall back to background-priority folder walking plus USN tailing.
- **Safe, cancellable I/O &amp; quiet background indexing.** NTFS volume handles use overlapped I/O (`FILE_FLAG_OVERLAPPED`) with `CancelIoEx` cancellation and full IRP draining on stop. Scanning runs at lowest priority with background I/O, never more than two concurrent searches, and caps disk-stat sorts so the UI never stalls.
- **Keyboard-first desktop UI.** Global toggle hotkey (`Ctrl+Alt+Space`), system tray, draggable column dividers, category-tinted icons, Dark &amp; Light themes, and lazy on-screen size/date loading.
- **CLI (`flk`) &amp; MCP server.** Scriptable command-line client plus a built-in [Model Context Protocol](https://modelcontextprotocol.io/) server (HTTP with bearer token, or stdio) so AI assistants can search your drives safely.

## Benchmarks

### Synthetic 1M-entry benchmark (`bench_1m`, release build)

Measured on **1,026,401 indexed entries** with **26,000 pending journal mutations** (`65,706,157` bytes total = **64.0 B/entry**):

| Query | Matches | Active (`search_ms`) | Quiet (`search_ms`) |
|---|---:|---:|---:|
| `path:program` | 83,335 | **0.5 ms** | **0.2 ms** |
| `k20` | 19,000 | **2.3 ms** | **1.9 ms** |
| `case:Windows` | 51,765 | **2.8 ms** | — |
| `mid100` | 100,000 | **4.0 ms** | — |
| `ext:rs` | 100,000 | **6.1 ms** | **2.8 ms** |
| `ext:dll,exe,log,md,rs,txt` | 600,000 | **8.3 ms** | **3.1 ms** |
| `*.log` | 100,000 | **8.9 ms** | **3.5 ms** |

### Multi-drive desktop footprint

Measured on a 16-core Windows 11 desktop across five drives (four NTFS, one ReFS Dev Drive):

| Metric | Value |
|---|---|
| Files indexed | 11.8 million |
| Indexer memory | 630 MB (≈ 54 MB per million files) |
| Idle CPU while following USN journals | ≈ 0.2% |
| Cold startup from `index.bin` (no rescan) | ≈ 2.5 s |

## Requirements

- **OS:** Windows 10 or Windows 11 (NTFS and/or ReFS volumes).
- **Privileges:** Administrator rights for `flokid.exe` (required by Windows to read the NTFS MFT and USN journal). `floki.exe` and `flk.exe` run as a standard user and talk to `flokid` over a named pipe.
- **Building from source:** Stable Rust 1.95+ with the MSVC toolchain.

## Install

Floki runs on **Windows 10 / 11 (x64)**. Every option below installs for your user account without admin rights, and an install updates an existing one in place.

### Quick install

Downloads the latest release, checks its SHA-256 against `SHA256SUMS.txt`, installs `floki.exe`, `flokid.exe`, and `flk.exe` into `%LOCALAPPDATA%\Floki`, adds a Start menu entry, puts `flk` on your user `PATH`, registers an entry in *Settings → Apps*, and starts Floki. If the installed version is already current, it does nothing.

**PowerShell (`pwsh` or Windows PowerShell):**

```powershell
irm https://raw.githubusercontent.com/nikkoxgonzales/floki/main/install.ps1 | iex
```

**Command Prompt (`cmd`):**

```cmd
curl -fsSL https://raw.githubusercontent.com/nikkoxgonzales/floki/main/install.cmd -o "%TEMP%\floki-install.cmd" && "%TEMP%\floki-install.cmd" && del "%TEMP%\floki-install.cmd"
```

<details>
  <summary>Installer options</summary>

Run a downloaded `install.ps1` (or `install.cmd`) with options, or set the matching environment variable before the `irm | iex` one-liner:

| Option | Environment variable | Effect |
|---|---|---|
| `-Version 0.2.0` | `FLOKI_VERSION` | Install a specific release instead of the latest |
| `-Dir D:\Tools\Floki` | `FLOKI_INSTALL_DIR` | Install somewhere other than `%LOCALAPPDATA%\Floki` |
| `-Force` | `FLOKI_FORCE=1` | Reinstall even when already up to date |
| `-NoPath` | `FLOKI_NO_PATH=1` | Leave your `PATH` alone |
| `-NoLaunch` | `FLOKI_NO_LAUNCH=1` | Do not start Floki afterwards |
| `-Portable` | `FLOKI_PORTABLE=1` | Copy the files only: no Start menu, `PATH`, or Apps entry |
| `-ZipPath <zip>` | | Install from a local `floki-<tag>-windows-x64.zip` (checked against a `SHA256SUMS.txt` beside it) |
| `-Uninstall` | `FLOKI_UNINSTALL=1` | Remove Floki (see [Uninstall](#uninstall)) |
| `-WhatIf` | | Download and verify, then print every change without making it |

</details>

### Setup EXE

Download `Floki-<version>-setup.exe` from [Releases](https://github.com/nikkoxgonzales/floki/releases/latest) and run it. The setup file is `floki.exe` itself, with a native Rust setup wizard built in: no Inno Setup, no installer wrapper, and nothing appended to the binary.

### Portable ZIP

Download `floki-v<version>-windows-x64.zip` from [Releases](https://github.com/nikkoxgonzales/floki/releases/latest), unzip it to a permanent folder, and run `floki.exe`. Keep `floki.exe`, `flokid.exe`, and `flk.exe` together (`floki.exe` finds `flokid.exe` beside itself).

### Updates

Floki checks GitHub for a newer release in the background. When one is available, a small dot appears in the window; open it to download and install the update in place. Running the quick-install one-liner again also updates an existing install.

If you registered the indexer to start at sign-in (`flokid install`), that copy lives in `C:\Program Files\Floki` and needs admin rights to replace: after an update, run `flokid install` once more from an elevated shell. The quick installer reminds you when that copy is older.

### Uninstall

Remove Floki from *Settings → Apps → Installed apps*, or run:

```powershell
& ([ScriptBlock]::Create((irm https://raw.githubusercontent.com/nikkoxgonzales/floki/main/install.ps1))) -Uninstall
```

This removes the program files, the Start menu entry, the `PATH` entry, and the Apps entry. Your index and settings (`index.bin`, `mcp.json`) stay in `%LOCALAPPDATA%\Floki` until you delete that folder. If you ran `flokid install`, run `flokid uninstall` from an elevated shell first.

### Verify a download

Release binaries are built by GitHub Actions from the tagged commit and are not code-signed yet, so Windows SmartScreen may prompt on first run (*More info* → *Run anyway*). Every release ships `SHA256SUMS.txt` covering the ZIP and the setup EXE, and each file carries a [build provenance attestation](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations):

```powershell
# Compare with the line for this file in SHA256SUMS.txt
Get-FileHash .\Floki-0.2.0-setup.exe -Algorithm SHA256

# Prove the file was built by this repository's release workflow
gh attestation verify Floki-0.2.0-setup.exe --repo nikkoxgonzales/floki
gh attestation verify floki-v0.2.0-windows-x64.zip --repo nikkoxgonzales/floki
```

## Build from source

```sh
git clone https://github.com/nikkoxgonzales/floki
cd floki
cargo build --release
```

Keep the three binaries in `target/release/` together in one folder (`floki.exe` locates `flokid.exe` beside itself):

| Binary | Role |
|---|---|
| `flokid.exe` | Elevated indexer daemon: scans MFT/ReFS, tails USN journals, answers pipe queries. |
| `floki.exe` | Desktop search window, tray icon, global hotkey, and optional MCP HTTP server. |
| `flk.exe` | Command-line client for scripts/pipelines and stdio MCP bridge. |

## Getting started

1. **Start the indexer.** Open `floki.exe` and click **Start indexer** (or **Start at sign-in**) on the welcome card, or run from an elevated terminal:
   ```sh
   flokid install   # start now and at every sign-in (copies to C:\Program Files\Floki)
   # or, for this session only:
   flokid run
   ```
2. **Search immediately.** Press `Ctrl+Alt+Space` from anywhere to toggle the window. Results stream in while the first MFT scan is still running.
3. **Configure startup.** In **Settings → General**, enable *Open Floki at sign-in*, *Start the indexer at sign-in*, and *Start in the tray*.

State is stored in `%LOCALAPPDATA%\Floki\`: `index.bin` (saved every 10 minutes and on exit), `flokid.log`, and `mcp.json`.

## Query syntax

Plain text matches anywhere in the **file or folder name**, case-insensitively.

| Query | Matches |
|---|---|
| `report 2024` | Names containing both words (AND) |
| `jpg\|png` | Either word (OR) |
| `!tmp` | Names excluding `tmp` (NOT) |
| `"program files"` | Exact phrase including spaces |
| `*.rs`, `rep?rt` | Whole-name wildcards (`*` any run, `?` one character) |
| `ext:jpg;png;gif` | By extension (comma or semicolon separated) |
| `path:projects\api` | Substring anywhere in the full path |
| `d:`, `c:\users\me` | Everything on a drive or under a folder |
| `parent:c:\projects` | Direct children of a folder only |
| `audio:` `video:` `doc:` `pic:` `zip:` `exe:` | File-type macros (stackable: `doc:invoice`) |
| `folder:node_modules` / `file:readme` | Restrict to folders or files |
| `regex:^IMG_\d+` | Regular expression on the name |
| `case:README` | Case-sensitive match (stackable: `case:regex:^A`) |
| `wfn:notepad.exe` | Exact whole file name |
| `(jpg\|png) holiday` | Parenthesized grouping |

Click a column header to sort (click again to reverse). Because the index stores names only for its 64 B/entry footprint, sorting by Modified date reads timestamps lazily from disk and asks you to narrow queries above 200,000 matches.

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+Space` | Show or hide Floki from anywhere |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Navigate results |
| `Enter` / double-click | Open selected item |
| `Ctrl+Enter` | Reveal in File Explorer |
| `Alt+P` | Toggle inline preview pane |
| `Ctrl+C` | Copy full path |
| `Del` | Move to Recycle Bin |
| `Shift+F10` / right-click | Context menu |
| `F2` / `Ctrl+L` | Focus search box |
| `Ctrl+,` | Open Settings |
| `F1` | Query syntax &amp; shortcuts help |
| `Esc` | Clear search, then hide to tray |

## Command line (`flk`)

```sh
flk report                      # full paths, one per line
flk -n 20 -s path "*.toml"      # 20 results sorted by path
flk -l -s newest "*.log"        # long listing: modified (UTC), size, path
flk --stats python              # results + match count and timings on stderr
flk --json "ext:pdf invoice"    # raw JSON response
flk status                      # files, drives, memory, state
flk rescan C                    # rescan one drive (omit letter for all)
flk shutdown                    # save the index and stop the indexer
```

Sorts: `name`, `path`, `modified`, `created` (prefix with `-` to reverse; `newest` and `oldest` are shortcuts). Exit codes: `0` matches found, `1` no matches, `2` indexer not running, `3` error.

## AI assistants (MCP)

Floki exposes two read-only MCP tools—`search_files` and `index_status`—using a compact folder-grouped text format that keeps token usage minimal. Assistants see names, paths, sizes, and timestamps, never file contents.

- **Over HTTP:** Enable *Serve MCP while Floki is open* in **Settings → MCP** (`http://127.0.0.1:7457/mcp`, secured by a 256-bit bearer token in `mcp.json`):
  ```sh
  claude mcp add --transport http floki http://127.0.0.1:7457/mcp \
    --header "Authorization: Bearer <token>"
  ```
- **Over stdio:** Local-only, no port or token needed:
  ```sh
  claude mcp add floki -- "C:\path\to\flk.exe" mcp
  ```

## Architecture

```text
crates/
├── floki-core      Compact 64 B/entry arena index, query parser, parallel Top-K search, persistence
├── floki-ntfs      Overlapped NTFS MFT enumeration, USN journal tailing, cancellable I/O
├── floki-proto     Named-pipe JSON-line protocol shared by daemon, UI, and CLI
├── floki-service   Elevated indexer daemon (flokid), ReFS walker, background persist & rescan
├── floki-ui        egui desktop window (floki), preview pane, tray icon, hotkey, MCP HTTP server
└── floki-cli       Command-line client (flk) and stdio MCP bridge
```

1. **Scan:** `FSCTL_ENUM_USN_DATA` streams MFT records in 1 MiB overlapped buffers in batches so results appear immediately; ReFS volumes walk folders at background priority.
2. **Follow:** One thread per volume tails the USN journal every 750 ms (journals grown to 256 MB) and applies creates, deletes, and renames under a short write lock.
3. **Store:** Each entry is 24 bytes (file ref, parent ref, name offset/len, flags) plus UTF-8 name bytes in a packed arena—no duplicated full paths.
4. **Search:** Parallel single-pass Top-K arena scanning on at most half the CPU cores with packed extension sets, block-level presence bitmaps, cached `path:` bitsets, and incremental narrowing as you type.

## Changelog

Release history is in [CHANGELOG.md](CHANGELOG.md).

## License

MIT — see [LICENSE](LICENSE).

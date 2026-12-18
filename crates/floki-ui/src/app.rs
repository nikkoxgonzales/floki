//! eframe/egui front end: query line, virtualized results list, status line.
//!
//! The UI thread never does pipe I/O; it talks to [`crate::client::Worker`]
//! over channels, and reads row sizes/dates through [`crate::meta`].
//! [`eframe::App::logic`] (which also runs while the window is hidden) pumps
//! worker/tray/hotkey events and fires timers; `ui` only renders.
//!
//! Layout: one oversized query line with the match count and a `⋯` menu at
//! its right edge; a quiet list (no stripes, a raised band plus an amber edge
//! for the selection); a thin status line. Rows are painted directly rather
//! than built from a table widget so every pixel of the row is ours.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, CentralPanel, FontId, Key, Modifiers, Panel, RichText, TextEdit, ViewportCommand,
};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use floki_proto::{pipe_name, HitRow, IndexState, Sort, VolumeStatus, PROTOCOL_VERSION};
use global_hotkey::hotkey::HotKey;

use crate::client::{
    FromWorker, StatusOutcome, ToWorker, Worker, MAX_LOADED_ROWS, PAGE_ROWS, TIME_SORT_ROWS,
};
use crate::meta::{MetaRequest, MetaWorker};
use crate::model::{self, RECONNECT_POLL, STATUS_POLL};
use crate::theme::{self, Palette};
use crate::{actions, menu, startup, tray, update};
use floki_mcp::{McpConfig, McpServer, PipeBackend};

/// Result row height.
const ROW_HEIGHT: f32 = 34.0;
/// Column header height.
const HEADER_HEIGHT: f32 = 32.0;
/// Left/right padding of the list, header, and query line.
const PAD: f32 = 14.0;
/// Keyboard page step until the list has been laid out once.
const PAGE_STEP: isize = 20;
/// Ask for the next page when the view is this many rows from the end.
const PAGE_AHEAD: usize = 200;
/// A pending search shows "Searching…" only after this long (no flicker on
/// the usual few-millisecond answer).
const SEARCHING_AFTER: Duration = Duration::from_millis(150);
/// eframe storage key for the theme choice.
const THEME_KEY: &str = "floki-theme";

/// [`FlokiApp::autostart`] values: sign-in task not queried yet / absent / present.
const AUTOSTART_UNKNOWN: u8 = 0;
const AUTOSTART_OFF: u8 = 1;
const AUTOSTART_ON: u8 = 2;

/// The global show/hide hotkey, as shown in menus and Settings (registered
/// in `main`).
const HOTKEY_TEXT: &str = "Ctrl+Alt+Space";

/// Menu → Sort by entries.
const SORTS: [(Sort, &str); 8] = [
    (Sort::NameAsc, "Name, A to Z"),
    (Sort::NameDesc, "Name, Z to A"),
    (Sort::PathAsc, "Folder, A to Z"),
    (Sort::PathDesc, "Folder, Z to A"),
    (Sort::ModifiedDesc, "Modified, newest first"),
    (Sort::ModifiedAsc, "Modified, oldest first"),
    (Sort::CreatedDesc, "Created, newest first"),
    (Sort::CreatedAsc, "Created, oldest first"),
];

/// Theme choices in menu order.
const THEMES: [theme::ThemeMode; 3] = [
    theme::ThemeMode::System,
    theme::ThemeMode::Light,
    theme::ThemeMode::Dark,
];

/// Clickable example queries on the empty screen.
const EXAMPLES: [(&str, &str); 5] = [
    ("report pdf", "names with both words, in any order"),
    ("*.pdf", "every PDF"),
    ("ext:jpg;png", "pictures, by extension"),
    ("folder: projects", "only folders"),
    (
        "path:downloads setup",
        "anything named setup under Downloads",
    ),
];

/// Help window: query syntax (see `floki_core::query`).
const SYNTAX_HELP: [(&str, &str); 11] = [
    ("report pdf", "both words, in any order"),
    ("report | invoice", "either word"),
    ("!draft", "leave out names containing draft"),
    ("\"annual report\"", "the exact phrase"),
    ("*.rs   report?.pdf", "wildcards match the whole name"),
    ("ext:jpg;png", "by extension"),
    ("path:projects\\floki", "anywhere in the full path"),
    ("folder:   file:", "only folders / only files"),
    ("wfn:readme.md", "the whole file name, exactly"),
    ("case:Readme", "case-sensitive"),
    ("regex:^v\\d+\\.log$", "a regular expression"),
];

/// Quick-filter preset in the strip below the query bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum QuickFilter {
    #[default]
    All,
    Files,
    Folders,
    Docs,
    Code,
    Media,
}

impl QuickFilter {
    const ALL: [QuickFilter; 6] = [
        QuickFilter::All,
        QuickFilter::Files,
        QuickFilter::Folders,
        QuickFilter::Docs,
        QuickFilter::Code,
        QuickFilter::Media,
    ];

    fn label(self) -> &'static str {
        match self {
            QuickFilter::All => "All",
            QuickFilter::Files => "Files",
            QuickFilter::Folders => "Folders",
            QuickFilter::Docs => "Docs",
            QuickFilter::Code => "Code",
            QuickFilter::Media => "Media",
        }
    }

    fn query_prefix(self) -> &'static str {
        match self {
            QuickFilter::All => "",
            QuickFilter::Files => "file:",
            QuickFilter::Folders => "folder:",
            QuickFilter::Docs => "ext:pdf;doc;docx;txt;md;xls;xlsx;ppt;pptx;csv;rtf",
            QuickFilter::Code => "ext:rs;ts;tsx;js;jsx;py;go;c;cpp;h;hpp;cs;java;toml;json;yaml;yml;html;css;sql;ps1;sh",
            QuickFilter::Media => "ext:png;jpg;jpeg;gif;webp;svg;mp4;mkv;mov;avi;mp3;wav;flac;ogg",
        }
    }
}

/// Compose the user's raw query with active quick-filter and modifier toggles.
fn compose_query(raw: &str, filter: QuickFilter, match_case: bool, use_regex: bool) -> String {
    let trimmed = raw.trim();
    let prefix = filter.query_prefix();
    if trimmed.is_empty() && prefix.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    if !prefix.is_empty() {
        parts.push(prefix.to_owned());
    }
    if !trimmed.is_empty() {
        if use_regex {
            let pfx = if match_case { "case:regex:" } else { "regex:" };
            if trimmed.starts_with("regex:") || trimmed.starts_with("case:regex:") {
                parts.push(trimmed.to_owned());
            } else {
                parts.push(format!("{pfx}{trimmed}"));
            }
        } else if match_case {
            for tok in trimmed.split_whitespace() {
                let lower = tok.to_ascii_lowercase();
                if lower.starts_with("case:")
                    || lower.starts_with("ext:")
                    || lower == "file:"
                    || lower == "folder:"
                    || tok == "|"
                {
                    parts.push(tok.to_owned());
                } else if let Some(rest) = tok.strip_prefix('!') {
                    parts.push(format!("!case:{rest}"));
                } else {
                    parts.push(format!("case:{tok}"));
                }
            }
        } else {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join(" ")
}

/// Cached content for the optional inline preview pane (`Alt+P`).
#[derive(Debug, Clone)]
enum PreviewBody {
    Loading,
    Text { content: String, truncated: bool },
    Directory { entries: Vec<(String, bool)>, total: usize },
    Binary { hex_preview: String, byte_len: u64 },
    Unavailable(String),
}

struct PreviewReq {
    seq: u64,
    path: String,
    is_dir: bool,
}

struct PreviewReply {
    seq: u64,
    path: String,
    body: PreviewBody,
    perm_chip: &'static str,
}

struct PreviewWorker {
    tx: mpsc::Sender<PreviewReq>,
    rx: mpsc::Receiver<PreviewReply>,
    latest: Arc<std::sync::atomic::AtomicU64>,
}

impl PreviewWorker {
    fn spawn(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<PreviewReq>();
        let (rep_tx, rep_rx) = mpsc::channel::<PreviewReply>();
        let latest = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let seen = Arc::clone(&latest);
        std::thread::Builder::new()
            .name("floki-preview".to_owned())
            .spawn(move || {
                while let Ok(first) = req_rx.recv() {
                    let mut req = first;
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    if req.seq != seen.load(Ordering::Relaxed) {
                        continue;
                    }
                    let body = load_preview(&req.path, req.is_dir);
                    let perm_chip = std::fs::metadata(&req.path)
                        .map(|m| if m.permissions().readonly() { "Read-Only" } else { "Read/Write" })
                        .unwrap_or("Local");
                    if rep_tx
                        .send(PreviewReply {
                            seq: req.seq,
                            path: req.path,
                            body,
                            perm_chip,
                        })
                        .is_err()
                    {
                        return;
                    }
                    wake();
                }
            })
            .expect("preview thread must spawn");
        Self {
            tx: req_tx,
            rx: rep_rx,
            latest,
        }
    }

    fn request(&self, seq: u64, path: String, is_dir: bool) {
        self.latest.store(seq, Ordering::Relaxed);
        let _ = self.tx.send(PreviewReq { seq, path, is_dir });
    }
}

fn load_preview(path: &str, is_dir: bool) -> PreviewBody {
    use std::io::Read;
    const MAX_TEXT: usize = 32 * 1024;
    const MAX_DIR_ITEMS: usize = 80;
    if is_dir {
        match std::fs::read_dir(path) {
            Ok(rd) => {
                let mut entries: Vec<(String, bool)> = Vec::new();
                let mut total = 0usize;
                for item in rd.flatten() {
                    total += 1;
                    if entries.len() < MAX_DIR_ITEMS {
                        let name = item.file_name().to_string_lossy().into_owned();
                        let dir = item.file_type().map(|t| t.is_dir()).unwrap_or(false);
                        entries.push((name, dir));
                    }
                }
                entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
                PreviewBody::Directory { entries, total }
            }
            Err(e) => PreviewBody::Unavailable(format!("Cannot read folder: {e}")),
        }
    } else {
        let meta_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) => return PreviewBody::Unavailable(format!("Preview unavailable: {e}")),
        };
        let mut buf = Vec::with_capacity(MAX_TEXT.min(meta_len as usize) + 1);
        if let Err(e) = file.by_ref().take((MAX_TEXT + 1) as u64).read_to_end(&mut buf) {
            return PreviewBody::Unavailable(format!("Cannot read file: {e}"));
        }
        let truncated = buf.len() > MAX_TEXT;
        if truncated {
            buf.truncate(MAX_TEXT);
        }
        // Treat as text if valid UTF-8 with no NUL bytes in the sampled prefix.
        let sample = &buf[..buf.len().min(4096)];
        if !sample.contains(&0) {
            if let Ok(s) = String::from_utf8(buf.clone()) {
                return PreviewBody::Text { content: s, truncated };
            }
        }
        // Compact hex + ASCII header preview for binary files.
        let mut hex = String::new();
        let head = &buf[..buf.len().min(192)];
        for (row, chunk) in head.chunks(16).enumerate() {
            use std::fmt::Write;
            let _ = write!(hex, "{:04x}  ", row * 16);
            for b in chunk {
                let _ = write!(hex, "{b:02x} ");
            }
            for _ in chunk.len()..16 {
                hex.push_str("   ");
            }
            hex.push(' ');
            for &b in chunk {
                let ch = if (0x20..=0x7e).contains(&b) { b as char } else { '.' };
                hex.push(ch);
            }
            hex.push('\n');
        }
        PreviewBody::Binary { hex_preview: hex, byte_len: meta_len }
    }
}

/// Help window: keyboard shortcuts.
const SHORTCUT_HELP: [(&str, &str); 12] = [
    (HOTKEY_TEXT, "show or hide Floki from anywhere"),
    ("Enter", "open the selected result"),
    ("Ctrl+Enter", "show it in Explorer"),
    ("Ctrl+C", "copy its full path"),
    ("Alt+P", "toggle the file preview pane"),
    ("Del", "move it to the Recycle Bin"),
    ("Shift+F10", "more actions for it"),
    ("Up, Down, PgUp, PgDn, Home, End", "move the selection"),
    ("F2 or Ctrl+L", "jump to the search box"),
    ("Esc", "clear the search, then hide the window"),
    ("Ctrl+,", "open Settings"),
    ("F1", "this window"),
];

/// Settings window tab. `General` holds startup, theme, and keyboard;
/// `Drives` manages indexed drives and the new-drive policy; `Mcp` the
/// server that lets AI assistants search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Drives,
    Mcp,
}

/// Pending in-app delete confirmation (Recycle Bin only, never permanent).
#[derive(Debug, Clone)]
struct DeleteTarget {
    path: String,
    name: String,
    idx: usize,
}

/// Which timestamp the date column shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateColumn {
    Modified,
    Created,
}

impl DateColumn {
    /// Created only while sorting by it; Modified otherwise.
    fn for_sort(sort: Sort) -> Self {
        if matches!(sort, Sort::CreatedAsc | Sort::CreatedDesc) {
            DateColumn::Created
        } else {
            DateColumn::Modified
        }
    }

    fn title(self) -> &'static str {
        match self {
            DateColumn::Modified => "Modified",
            DateColumn::Created => "Created",
        }
    }

    fn of(self, hit: &HitRow) -> Option<i64> {
        match self {
            DateColumn::Modified => hit.modified_ms,
            DateColumn::Created => hit.created_ms,
        }
    }

    /// (ascending, descending) sorts behind this column's header.
    fn sorts(self) -> (Sort, Sort) {
        match self {
            DateColumn::Modified => (Sort::ModifiedAsc, Sort::ModifiedDesc),
            DateColumn::Created => (Sort::CreatedAsc, Sort::CreatedDesc),
        }
    }
}

/// Sorts that need every match's timestamps (fetched in one request, never
/// paged; see [`TIME_SORT_ROWS`]).
fn is_time_sort(sort: Sort) -> bool {
    matches!(
        sort,
        Sort::ModifiedAsc | Sort::ModifiedDesc | Sort::CreatedAsc | Sort::CreatedDesc
    )
}

/// Header click: same column flips direction; a new column starts
/// A-to-Z for names and newest-first for dates.
fn header_click(cur: Sort, asc: Sort, desc: Sort) -> Sort {
    if cur == asc {
        desc
    } else if cur == desc {
        asc
    } else if is_time_sort(asc) {
        desc
    } else {
        asc
    }
}

/// Split a row into the Name, Folder, Size, and date column rects.
fn column_rects(row: egui::Rect, name_frac: f32, size_w: f32, date_w: f32) -> [egui::Rect; 4] {
    const GAP: f32 = 16.0;
    let inner = row.shrink2(egui::vec2(PAD, 0.0));
    let sw = size_w.clamp(56.0, 160.0);
    let dw = date_w.clamp(96.0, 210.0);
    let flexible = (inner.width() - sw - dw - 3.0 * GAP).max(0.0);
    let min_name = flexible.min(160.0);
    let max_name = (flexible - 120.0).max(min_name);
    let name_w = (flexible * name_frac.clamp(0.20, 0.72)).clamp(min_name, max_name);
    let folder_w = (flexible - name_w).max(0.0);
    let mut x = inner.left();
    let mut take = |w: f32| {
        let r = egui::Rect::from_x_y_ranges(x..=x + w, row.y_range());
        x += w + GAP;
        r
    };
    [take(name_w), take(folder_w), take(sw), take(dw)]
}

/// One line of text elided with `…` past `max_w`.
fn one_line(text: &str, size: f32, color: egui::Color32, max_w: f32) -> LayoutJob {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat::simple(FontId::proportional(size), color),
    );
    job.wrap = TextWrapping::truncate_at_width(max_w.max(0.0));
    job
}

/// Paint `job` vertically centred in `cell`, left- or right-aligned.
fn paint_text(painter: &egui::Painter, cell: egui::Rect, job: LayoutJob, right: bool) {
    let galley = painter.layout_job(job);
    let x = if right {
        cell.right() - galley.size().x
    } else {
        cell.left()
    };
    let pos = egui::pos2(x, cell.center().y - galley.size().y / 2.0);
    painter.galley(pos, galley, egui::Color32::PLACEHOLDER);
}

/// Selection / hover background: a raised band, plus a 2 px amber edge on
/// the selected item.
fn paint_band(
    painter: &egui::Painter,
    rect: egui::Rect,
    p: Palette,
    selected: bool,
    hovered: bool,
    _odd: bool,
) {
    if selected {
        let card = rect.shrink2(egui::vec2(6.0, 2.0));
        painter.rect_filled(card, egui::CornerRadius::same(4), p.band);
        painter.rect_stroke(card, egui::CornerRadius::same(4), egui::Stroke::new(1.0, p.edge), egui::StrokeKind::Inside);
        let edge = egui::Rect::from_min_size(
            egui::pos2(card.left(), card.top() + 3.0),
            egui::vec2(3.0, (card.height() - 6.0).max(4.0)),
        );
        painter.rect_filled(edge, egui::CornerRadius::same(2), p.lantern);
    } else {
        if hovered {
            let card = rect.shrink2(egui::vec2(6.0, 2.0));
            painter.rect_filled(card, egui::CornerRadius::same(4), p.raised);
        }
        painter.hline(
            (rect.left() + 8.0)..=(rect.right() - 8.0),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, p.rule.gamma_multiply(0.6)),
        );
    }
}

/// Whether a row still needs its size/dates read (the service sent none).
fn needs_meta(hit: &HitRow) -> bool {
    hit.size.is_none() && hit.modified_ms.is_none() && hit.created_ms.is_none()
}

pub struct FlokiApp {
    worker: Worker,
    meta: MetaWorker,
    client_id: u64,
    hotkey_id: u32,
    tray: Option<tray::TrayHandles>,

    query: String,
    last_edit: Option<Instant>,
    search_seq: u64,
    /// The newest search request and when it was sent, until it answers.
    pending_search: Option<Instant>,
    /// A further page is on its way.
    page_pending: bool,

    hits: Vec<HitRow>,
    /// Per row: metadata already requested from [`MetaWorker`].
    meta_asked: Vec<bool>,
    /// Search sequence the rows in `hits` came from.
    hits_seq: u64,
    total: u64,
    elapsed_us: u64,
    search_error: Option<String>,
    selected: Option<usize>,
    /// Requested order (header arrow, menu radio).
    sort: Sort,
    /// Order of the rows on screen; a failed date sort reverts `sort` to it.
    shown_sort: Sort,

    connected: bool,
    status: Option<StatusOutcome>,
    status_seq: u64,
    last_status_poll: Instant,
    /// Last `Status` failure text (pipe error); shown in the down panel so
    /// `ERROR_ACCESS_DENIED`/missing-pipe stops being a mystery.
    status_error: Option<String>,

    visible: bool,
    /// Tray start (`--minimized`): hide the window again on the first
    /// frame. eframe 0.36 ignores `with_visible(false)` on the root window
    /// and shows it after the first paint (`EpiIntegration::post_rendering`).
    hide_at_start: bool,
    /// The window `tray::cloak_own_window` cloaked for a tray start, so the
    /// forced first-frame show stays off screen. Uncloaked on first show.
    start_cloak: Option<isize>,
    focus_search: bool,
    /// `show_window` arms this; the next `logic()` frame sends `Focus`
    /// (sending it in the same batch as `Visible(true)` is a no-op while
    /// the window is still invisible).
    focus_pending: bool,
    /// Last observed viewport-focus state; a false→true flip re-arms
    /// `focus_search` so keystrokes land in the box after Show/Foreground.
    was_focused: bool,
    /// Service handshake result (`Request::Hello` after each connect).
    service_protocol: Option<u32>,
    service_version: Option<String>,
    elevate_error: Option<String>,
    /// True when this UI process launched the indexer (`--hidden`) and the
    /// pipe has answered since: Quit sends a graceful `Shutdown` so no
    /// console window is left behind. Set only once the worker's status
    /// poll connects after the launch (not on launch-accepted), so a child
    /// that exits 3 (AlreadyRunning) or dies on a stale flag can never
    /// make Quit shut down a foreign indexer.
    indexer_owned: bool,
    /// A launch was accepted but the pipe has not answered yet. While set,
    /// `indexer_owned` stays false; `logic()` promotes once connected.
    launch_pending: bool,
    /// When the pending launch was accepted; bounds the wait so a dead
    /// child surfaces as `elevate_error` instead of silent owned-dead state.
    launched_at: Option<Instant>,
    /// The pending launch went through the sign-in task: the indexer then
    /// belongs to the system and Quit never shuts it down.
    launch_via_task: bool,
    /// The last start or sign-in-task change was a declined UAC prompt:
    /// shown as a neutral note, never as an error.
    launch_declined: bool,
    /// Whether the sign-in task exists ([`AUTOSTART_UNKNOWN`] /
    /// [`AUTOSTART_OFF`] / [`AUTOSTART_ON`]), written by a background
    /// `schtasks` query so the window never waits on it.
    autostart: Arc<AtomicU8>,
    /// Re-query the sign-in task at this time (an elevated install or
    /// uninstall finishes a moment after its prompt is accepted).
    autostart_recheck_at: Option<Instant>,
    /// "Details" toggle on the indexer-down panel.
    show_down_details: bool,
    /// True once Quit/Exit was chosen; lets `logic()` tell a real quit
    /// apart from an X press (which hides to tray).
    quit_requested: bool,
    /// HKCU Run-key state (read from the registry at launch, the only
    /// source of truth), toggled from Settings.
    run_on_startup: bool,
    /// Sign-in launch starts in the tray (`--minimized` in the Run value).
    /// Kept while startup is off, so turning it back on restores it.
    start_in_tray: bool,
    /// Settings window open state (session-only, never persisted).
    settings_open: bool,
    /// Active Settings window tab (session-only, never persisted).
    settings_tab: SettingsTab,
    /// Global NTFS-targets policy, fetched when Settings opens.
    targets_config: Option<floki_proto::TargetsConfig>,
    /// Volume awaiting the inline "Remove from the index?" confirmation.
    confirm_remove: Option<char>,
    /// Local NTFS/ReFS drives (refreshed each time Settings opens); the
    /// Drives panel offers the ones that are not indexed for adding.
    local_drives: Vec<actions::LocalDrive>,
    /// "Search syntax and shortcuts" window.
    help_open: bool,
    /// "About Floki" window.
    about_open: bool,
    /// Letters the user asked to add; shown as "Adding…" until the
    /// indexer reports them.
    adding: HashSet<char>,
    /// One-shot auto-start guard (first seconds after launch only).
    auto_launch_tried: bool,
    created_at: Instant,
    /// Results of actions run off the UI thread (`schtasks`, the shell's
    /// recycle), drained in `logic()`.
    bg_tx: mpsc::Sender<BgDone>,
    bg_rx: mpsc::Receiver<BgDone>,
    /// An indexer start is running in the background.
    launch_in_flight: bool,

    theme: theme::ThemeMode,
    /// Store `theme` on save (false while a `--theme=` override is untouched).
    save_theme: bool,
    /// Set when Shift+F10 fires; consumed by the selected row's popup.
    open_menu_key: bool,
    /// Open state of the keyboard-opened context menu.
    context_open: bool,
    /// Bring this row into view on the next frame.
    scroll_target: Option<usize>,
    /// Search the window re-ran by itself (indexing finished): its results
    /// keep the selected row and scroll instead of jumping to the top.
    keep_place_seq: Option<u64>,
    /// Jump the list back to the top on the next frame (new result set).
    scroll_to_top: bool,
    /// List scroll offset and viewport height from the last frame.
    list_offset: f32,
    list_view_h: f32,
    delete_confirm: Option<DeleteTarget>,
    action_error: Option<String>,

    /// MCP server settings (`%LOCALAPPDATA%\Floki\mcp.json`, loaded by
    /// `main`; tests never touch the file).
    mcp: McpConfig,
    /// The running endpoint while `mcp.enabled` and the port bound.
    mcp_server: Option<McpServer>,
    /// Why the endpoint is not running (port taken, save failed).
    mcp_error: Option<String>,
    /// Show the start of the token in clear text.
    mcp_reveal: bool,
    /// Active quick-filter chip below the query bar.
    quick_filter: QuickFilter,
    /// Case-sensitive quick toggle.
    match_case: bool,
    /// Regex quick toggle.
    use_regex: bool,
    /// Draggable column widths (Name fraction of flexible width, Size px, Date px).
    name_col_frac: f32,
    size_col_w: f32,
    date_col_w: f32,
    /// Optional inline preview side pane (`Alt+P`).
    preview_open: bool,
    /// Cached preview `(full_path, body, perm_chip)` for the currently selected item.
    preview_cache: Option<(String, PreviewBody, &'static str)>,
    /// Async preview loader so arrow-keying never blocks the UI thread on disk I/O.
    preview_worker: PreviewWorker,
    preview_seq: u64,
    /// Update check, dot and prompt ([`crate::update`]).
    update: UpdateUi,
    /// Repaints the window from a background thread.
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl FlokiApp {
    pub fn new(
        ctx: egui::Context,
        hotkey: HotKey,
        tray: Option<tray::TrayHandles>,
        theme: theme::ThemeMode,
        visible: bool,
        startup: Option<bool>,
    ) -> Self {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        let worker = Worker::spawn_with_wake(Arc::clone(&wake));
        // Kick off a status probe immediately so a missing service shows the
        // "Indexer not running" panel on the first frame.
        let _ = worker.tx.send(ToWorker::Status { seq: 0 });
        let (bg_tx, bg_rx) = mpsc::channel();
        let meta = MetaWorker::spawn_with_wake(Arc::clone(&wake));
        let preview_worker = PreviewWorker::spawn(Arc::clone(&wake));
        Self {
            worker,
            meta,
            client_id: crate::client::make_client_id(),
            hotkey_id: hotkey.id(),
            tray,
            query: String::new(),
            last_edit: None,
            search_seq: 0,
            pending_search: None,
            page_pending: false,
            hits: Vec::new(),
            meta_asked: Vec::new(),
            hits_seq: 0,
            total: 0,
            elapsed_us: 0,
            search_error: None,
            selected: None,
            sort: Sort::NameAsc,
            shown_sort: Sort::NameAsc,
            connected: false,
            status: None,
            status_seq: 0,
            last_status_poll: Instant::now(),
            status_error: None,
            visible,
            hide_at_start: !visible,
            // `new` runs in eframe's creation callback: the window exists,
            // hidden, and its first paint has not happened yet.
            start_cloak: if visible {
                None
            } else {
                tray::cloak_own_window()
            },
            focus_search: true,
            focus_pending: false,
            was_focused: false,
            service_protocol: None,
            service_version: None,
            elevate_error: None,
            indexer_owned: false,
            launch_pending: false,
            launched_at: None,
            launch_via_task: false,
            launch_declined: false,
            autostart: Arc::new(AtomicU8::new(AUTOSTART_UNKNOWN)),
            // First frame queries whether the sign-in task exists.
            autostart_recheck_at: Some(Instant::now()),
            show_down_details: false,
            quit_requested: false,
            run_on_startup: startup.is_some(),
            start_in_tray: startup.unwrap_or(true),
            settings_open: false,
            settings_tab: SettingsTab::General,
            targets_config: None,
            confirm_remove: None,
            local_drives: Vec::new(),
            help_open: false,
            about_open: false,
            adding: HashSet::new(),
            auto_launch_tried: false,
            created_at: Instant::now(),
            bg_tx,
            bg_rx,
            launch_in_flight: false,
            theme,
            save_theme: true,
            open_menu_key: false,
            context_open: false,
            scroll_target: None,
            keep_place_seq: None,
            scroll_to_top: false,
            list_offset: 0.0,
            list_view_h: 0.0,
            delete_confirm: None,
            action_error: None,
            mcp: McpConfig::default(),
            mcp_server: None,
            mcp_error: None,
            mcp_reveal: false,
            quick_filter: QuickFilter::All,
            match_case: false,
            use_regex: false,
            name_col_frac: 0.42,
            size_col_w: 82.0,
            date_col_w: 132.0,
            preview_open: false,
            preview_cache: None,
            preview_worker,
            preview_seq: 0,
            update: UpdateUi::new(),
            wake,
        }
    }

    /// Effective query sent to the indexer (user query + quick-filter strip).
    pub fn set_preview_open(&mut self, open: bool) { self.preview_open = open; }

    fn effective_query(&self) -> String {
        compose_query(&self.query, self.quick_filter, self.match_case, self.use_regex)
    }

    /// True when either the query box or a category quick-filter is active.
    fn has_active_search(&self) -> bool {
        !self.effective_query().is_empty()
    }

    /// Adopt saved MCP settings at launch (starts the server when enabled).
    pub fn set_mcp_config(&mut self, config: McpConfig) {
        self.mcp = config;
        if self.mcp.enabled {
            self.restart_mcp();
        }
    }

    /// Save the MCP settings and (re)start or stop the endpoint to match.
    fn apply_mcp(&mut self) {
        self.mcp_error = self
            .mcp
            .save()
            .err()
            .map(|e| format!("Couldn't save the MCP settings: {e}"));
        self.restart_mcp();
    }

    fn restart_mcp(&mut self) {
        // Dropping the old server releases its port before the new bind.
        self.mcp_server = None;
        if !self.mcp.enabled {
            return;
        }
        match McpServer::start(&self.mcp, Arc::new(PipeBackend)) {
            Ok(server) => self.mcp_server = Some(server),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                self.mcp_error = Some(format!(
                    "Port {} is in use by another program. Pick another port.",
                    self.mcp.port
                ));
            }
            Err(e) => self.mcp_error = Some(format!("Couldn't start the MCP server: {e}")),
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        // `Focus` while invisible is a no-op (egui `ViewportCommand::Focus`
        // docs), so only unhide here and let the next `logic()` frame send
        // `Focus` via `focus_pending`.
        if let Some(hwnd) = self.start_cloak.take() {
            tray::uncloak(hwnd);
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        self.visible = true;
        self.focus_search = true;
        self.focus_pending = true;
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        self.visible = false;
        self.focus_pending = false;
    }

    fn toggle_window(&mut self, ctx: &egui::Context) {
        if self.visible {
            self.hide_window(ctx);
        } else {
            self.show_window(ctx);
        }
    }

    /// Start a new search for the current query and sort (first page).
    fn request_search(&mut self) {
        self.search_seq += 1;
        self.last_edit = None;
        self.page_pending = false;
        let effective = self.effective_query();
        if effective.is_empty() {
            // No query: show the start screen, not the last result set.
            self.hits.clear();
            self.meta_asked.clear();
            self.total = 0;
            self.elapsed_us = 0;
            self.search_error = None;
            self.selected = None;
            self.pending_search = None;
            self.shown_sort = self.sort;
            return;
        }
        let max_results = if is_time_sort(self.sort) {
            TIME_SORT_ROWS
        } else {
            PAGE_ROWS
        };
        self.pending_search = Some(Instant::now());
        let _ = self.worker.tx.send(ToWorker::Search {
            seq: self.search_seq,
            query: effective,
            sort: self.sort,
            client_id: self.client_id,
            offset: 0,
            max_results,
        });
    }

    /// Whether more rows can be fetched by paging the shown result set.
    fn can_page(&self) -> bool {
        !is_time_sort(self.shown_sort)
            && self.hits_seq == self.search_seq
            && (self.hits.len() as u64) < self.total
            && self.hits.len() < MAX_LOADED_ROWS
    }

    /// Fetch the page after the loaded rows (same search, same order).
    fn request_page(&mut self) {
        if self.page_pending || !self.can_page() {
            return;
        }
        self.page_pending = true;
        let _ = self.worker.tx.send(ToWorker::Search {
            seq: self.search_seq,
            query: self.effective_query(),
            sort: self.shown_sort,
            client_id: self.client_id,
            offset: u32::try_from(self.hits.len()).unwrap_or(u32::MAX),
            max_results: PAGE_ROWS,
        });
    }

    fn set_sort(&mut self, sort: Sort) {
        if sort != self.sort {
            self.sort = sort;
            self.request_search();
        }
    }

    /// A search is typed (debouncing) or sent and not yet answered.
    fn search_outstanding(&self) -> bool {
        self.last_edit.is_some() || self.pending_search.is_some()
    }

    /// A search has been out long enough to say so (sooner would flash
    /// "Searching…" on every keystroke).
    fn searching(&self) -> bool {
        self.pending_search
            .is_some_and(|t| t.elapsed() >= SEARCHING_AFTER)
    }

    fn rescan_volume(&mut self, volume: Option<char>) {
        self.action_error = None;
        let _ = self.worker.tx.send(ToWorker::Rescan { volume });
    }

    /// Quit path shared by tray Quit and the menu's Exit: stop a UI-owned
    /// indexer first (the scheduled-task install is never touched), then
    /// let `logic()` allow the close instead of hiding to tray.
    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.indexer_owned {
            let _ = self.worker.tx.send(ToWorker::Shutdown);
        }
        self.quit_requested = true;
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// Hidden elevated start (`--hidden`, no console); records a pending
    /// launch on accept so Quit stops it again only after `logic()`
    /// confirms the pipe answers. No-op while connected: launching again
    /// would UAC-prompt for a rival indexer (which `flokid` itself also
    /// refuses via its singleton mutex).
    fn start_owned_indexer(&mut self) {
        if self.connected {
            self.auto_launch_tried = true;
            self.elevate_error = None;
            return;
        }
        if self.launch_in_flight {
            return;
        }
        // `schtasks` or the UAC prompt can take a while: never on this thread.
        self.launch_in_flight = true;
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(BgDone::IndexerStart(actions::start_indexer_hidden()));
        });
    }

    /// Apply the outcome of a background [`start_owned_indexer`].
    fn indexer_start_done(&mut self, result: std::io::Result<actions::IndexerLaunch>) {
        self.launch_in_flight = false;
        match result {
            Ok(kind) => {
                self.launch_pending = true;
                self.launched_at = Some(Instant::now());
                self.launch_via_task = kind == actions::IndexerLaunch::Task;
                self.launch_declined = false;
                self.elevate_error = None;
            }
            Err(e) if actions::uac_declined(&e) => {
                self.launch_declined = true;
                self.elevate_error = None;
            }
            Err(e) => {
                self.launch_declined = false;
                self.elevate_error = Some(format!("Couldn't start the indexer: {e}"));
            }
        }
    }

    /// Sign-in task state: `None` until the background query answers.
    fn autostart_installed(&self) -> Option<bool> {
        match self.autostart.load(Ordering::Relaxed) {
            AUTOSTART_ON => Some(true),
            AUTOSTART_OFF => Some(false),
            _ => None,
        }
    }

    /// Re-read whether the sign-in task exists, off the UI thread
    /// (`schtasks` takes ~50 ms).
    fn refresh_autostart(&self) {
        let slot = Arc::clone(&self.autostart);
        std::thread::spawn(move || {
            let on = actions::indexer_autostart_installed();
            slot.store(
                if on { AUTOSTART_ON } else { AUTOSTART_OFF },
                Ordering::Relaxed,
            );
        });
    }

    /// Register or remove the sign-in task (one UAC prompt). Turning it on
    /// also starts the indexer, which from then on belongs to the system:
    /// Quit no longer stops it.
    fn set_indexer_autostart(&mut self, on: bool) {
        match actions::set_indexer_autostart(on) {
            Ok(()) => {
                self.launch_declined = false;
                self.elevate_error = None;
                self.autostart.store(
                    if on { AUTOSTART_ON } else { AUTOSTART_OFF },
                    Ordering::Relaxed,
                );
                self.autostart_recheck_at = Some(Instant::now() + Duration::from_secs(4));
                if on {
                    self.indexer_owned = false;
                    if !self.connected {
                        self.launch_pending = true;
                        self.launched_at = Some(Instant::now());
                        self.launch_via_task = true;
                    }
                }
            }
            Err(e) if actions::uac_declined(&e) => self.launch_declined = true,
            Err(e) => {
                self.elevate_error = Some(format!("Couldn't change the sign-in task: {e}"));
            }
        }
    }
    /// Run-on-startup write-through (Settings window General tab). Writes
    /// the HKCU Run key immediately; on failure the shown state is
    /// unchanged and `action_error` surfaces it.
    fn set_startup(&mut self, on: bool, in_tray: bool) {
        match startup::set_state(on.then_some(in_tray)) {
            Ok(()) => {
                self.run_on_startup = on;
                self.start_in_tray = in_tray;
            }
            Err(e) => {
                self.action_error = Some(format!("Startup toggle failed: {e}"));
            }
        }
    }
    /// Open Settings on `tab`, fetching the NTFS policy snapshot and the
    /// local drive list so the Drives panel is current the first frame.
    fn open_settings(&mut self, tab: SettingsTab) {
        self.settings_tab = tab;
        self.settings_open = true;
        self.confirm_remove = None;
        self.refresh_autostart();
        self.local_drives = actions::local_indexable_drives();
        let _ = self.worker.tx.send(ToWorker::TargetsConfigGet);
        self.refresh_status_now();
    }
    /// Make `logic()` poll status on its next frame (after a volume op).
    fn refresh_status_now(&mut self) {
        self.last_status_poll = Instant::now() - model::STATUS_POLL;
    }
    /// Apply `edit` to the cached status row of `letter` so a toggled
    /// checkbox shows its new state at once instead of snapping back until
    /// the next status poll confirms it.
    fn patch_volume(&mut self, letter: char, edit: impl FnOnce(&mut VolumeStatus)) {
        if let Some(v) = self
            .status
            .as_mut()
            .and_then(|s| s.volumes.iter_mut().find(|v| v.letter == letter))
        {
            edit(v);
        }
    }

    /// The `⋯` menu: actions on the selection, view options, the indexer,
    /// help, and leaving.
    fn main_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(230.0);
        let ctx = ui.ctx().clone();
        // The menu shows the update: the dot did its job.
        self.update.dot = false;
        if let Some(r) = &self.update.available {
            let text = RichText::new(format!("Update to Floki {}…", r.version)).color(theme::palette(&ctx).lantern);
            if ui.button(text).clicked() {
                self.update.dialog = Some(UpdateDialog::Available);
                ui.close();
            }
            ui.separator();
        }
        let has_selection = self.selected_hit().is_some();
        for item in [menu::Item::Open, menu::Item::Reveal, menu::Item::CopyPath] {
            let (label, shortcut) = item.label();
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(label).shortcut_text(shortcut),
                )
                .clicked()
            {
                self.apply_menu_item(item, &ctx);
                ui.close();
            }
        }
        ui.separator();
        ui.menu_button("Sort by", |ui| {
            for (sort, label) in SORTS {
                if ui.radio(self.sort == sort, label).clicked() {
                    self.set_sort(sort);
                    ui.close();
                }
            }
        });
        if ui
            .add(
                egui::Button::new(if self.preview_open {
                    "Hide preview pane"
                } else {
                    "Show preview pane"
                })
                .shortcut_text("Alt+P"),
            )
            .clicked()
        {
            self.preview_open = !self.preview_open;
            ui.close();
        }
        ui.menu_button("Theme", |ui| {
            for mode in THEMES {
                if ui.radio(self.theme == mode, mode.label()).clicked() {
                    self.set_theme(ui.ctx(), mode);
                    ui.close();
                }
            }
        });
        ui.separator();
        ui.label(RichText::new(self.indexer_summary()).small().weak());
        if !self.connected
            && ui
                .add_enabled(!self.launch_pending, egui::Button::new("Start the indexer"))
                .clicked()
        {
            self.start_owned_indexer();
            ui.close();
        }
        if ui
            .add_enabled(self.connected, egui::Button::new("Rescan all drives"))
            .on_hover_text("Re-read every indexed drive from scratch (takes a while)")
            .clicked()
        {
            self.rescan_volume(None);
            ui.close();
        }
        if ui.button("Drives…").clicked() {
            self.open_settings(SettingsTab::Drives);
            ui.close();
        }
        if ui
            .add(egui::Button::new("Settings…").shortcut_text("Ctrl+,"))
            .clicked()
        {
            self.open_settings(SettingsTab::General);
            ui.close();
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Search syntax and shortcuts").shortcut_text("F1"))
            .clicked()
        {
            self.help_open = true;
            ui.close();
        }
        let check_text = if self.update.checking { "Checking for updates…" } else { "Check for updates" };
        if ui.add_enabled(!self.update.checking, egui::Button::new(check_text)).clicked() {
            self.check_updates(true);
            ui.close();
        }
        if ui.button("About Floki").clicked() {
            self.about_open = true;
            ui.close();
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Hide to tray").shortcut_text(HOTKEY_TEXT))
            .clicked()
        {
            self.hide_window(&ctx);
            ui.close();
        }
        if ui
            .button("Exit")
            .on_hover_text("Close Floki. An indexer started by the sign-in task keeps running")
            .clicked()
        {
            self.request_quit(&ctx);
            ui.close();
        }
    }

    /// One-line indexer state for the menu.
    fn indexer_summary(&self) -> String {
        if !self.connected {
            return if self.launch_pending {
                "Indexer starting…"
            } else {
                "Indexer not running"
            }
            .to_owned();
        }
        match self.status.as_ref().map(|s| (&s.state, s.entries)) {
            None => "Connecting to the indexer…".to_owned(),
            Some((IndexState::Ready, entries)) => {
                format!("Indexer running, {} files", model::format_count(entries))
            }
            Some((IndexState::Loading, _)) => "Loading the index…".to_owned(),
            Some((IndexState::Scanning { volume, done }, _)) => format!(
                "Indexing {volume}: {} items so far",
                model::format_count(*done)
            ),
        }
    }

    /// `--theme=` chose this run's theme: don't store it over the user's.
    pub fn keep_stored_theme(&mut self) {
        self.save_theme = false;
    }

    fn set_theme(&mut self, ctx: &egui::Context, mode: theme::ThemeMode) {
        self.save_theme = true;
        self.theme = mode;
        theme::apply(ctx, mode);
    }

    /// Command-line extras from `main`: `--settings[=drives]` opens
    /// Settings, `--search=<text>` starts with that query.
    pub fn launch(&mut self, settings: Option<SettingsTab>, query: Option<String>) {
        if let Some(tab) = settings {
            self.open_settings(tab);
        }
        if let Some(q) = query {
            self.query = q;
            self.last_edit = Some(Instant::now());
        }
    }

    /// `--about`: open the About window at launch.
    pub fn open_about(&mut self) {
        self.about_open = true;
    }

    /// `--check-updates`: a check that ends in the update prompt.
    pub fn check_updates_now(&mut self) {
        self.update.auto_at = None;
        self.check_updates(true);
    }

    /// Asks GitHub (or the cache inside the cooldown) on a background
    /// thread. `manual`: the result opens the prompt.
    fn check_updates(&mut self, manual: bool) {
        self.update.want_dialog |= manual;
        if self.update.checking {
            return;
        }
        self.update.checking = true;
        let (tx, wake) = (self.bg_tx.clone(), Arc::clone(&self.wake));
        std::thread::spawn(move || {
            let outcome = update::check(manual);
            let _ = tx.send(BgDone::UpdateChecked(outcome));
            wake();
        });
    }

    /// A check answered. An automatic check only lights the dot; a check
    /// the user asked for opens the prompt.
    fn update_checked(&mut self, outcome: update::Outcome) {
        let u = &mut self.update;
        u.checking = false;
        let manual = std::mem::take(&mut u.want_dialog);
        match outcome {
            update::Outcome::Available(r) => {
                u.last = Some(format!("Floki {} is available.", r.version));
                u.available = Some(r);
                u.dot = !manual;
                u.dialog = manual.then_some(UpdateDialog::Available);
            }
            update::Outcome::UpToDate => {
                u.last = Some(format!("Floki {} is the latest version.", env!("CARGO_PKG_VERSION")));
                u.available = None;
                u.dot = false;
                u.dialog = manual.then_some(UpdateDialog::UpToDate);
            }
            update::Outcome::Failed(e) => {
                tracing::info!("update check: {e}");
                u.last = Some(format!("The last check failed: {e}"));
                u.dialog = manual.then_some(UpdateDialog::CheckFailed(e));
            }
        }
    }

    /// "Update now": download, check and stage on a background thread; the
    /// window closes once the updater runs.
    fn start_update(&mut self) {
        let Some(release) = self.update.available.clone() else { return };
        self.update.dialog = Some(UpdateDialog::Installing);
        let (tx, wake) = (self.bg_tx.clone(), Arc::clone(&self.wake));
        std::thread::spawn(move || {
            let result = update::start_update(&release);
            let _ = tx.send(BgDone::UpdateStarted(result));
            wake();
        });
    }

    /// The update prompt: current against latest, Update now, the release
    /// page; also the answer of a manual check.
    fn update_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.update.dialog.clone() else { return };
        let p = theme::palette(ctx);
        let current = env!("CARGO_PKG_VERSION");
        let latest = self.update.available.as_ref().map(|r| r.version.clone()).unwrap_or_default();
        let url = self.update.available.as_ref().map_or_else(crate::release::releases_page, |r| r.url.clone());
        let (mut close, mut start) = (false, false);
        let resp = egui::Modal::new(egui::Id::new("update-prompt")).show(ctx, |ui| {
            ui.set_width(430.0);
            let title = match &dialog {
                UpdateDialog::Available => "Update available",
                UpdateDialog::UpToDate => "Floki is up to date",
                UpdateDialog::CheckFailed(_) => "Could not check for updates",
                UpdateDialog::Installing => "Updating Floki",
                UpdateDialog::InstallFailed(_) => "The update did not finish",
            };
            ui.label(RichText::new(title).family(theme::semibold()).size(16.0));
            ui.add_space(6.0);
            match &dialog {
                UpdateDialog::Available => {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(RichText::new(format!("Floki {latest}")).color(p.lantern));
                        ui.label(format!("is available. You have {current}."));
                    });
                    ui.add_space(4.0);
                    caption(
                        ui,
                        "Update now downloads it from GitHub, checks its SHA-256, replaces \
                         floki.exe, flokid.exe and flk.exe, and starts Floki again. Search \
                         stops for a moment.",
                    );
                }
                UpdateDialog::UpToDate => {
                    ui.label(format!("You have the latest version, Floki {current}."));
                }
                UpdateDialog::CheckFailed(e) | UpdateDialog::InstallFailed(e) => {
                    ui.label(RichText::new(e).color(p.error));
                }
                UpdateDialog::Installing => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.label(format!("Downloading and checking Floki {latest}…"));
                    });
                }
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| match &dialog {
                UpdateDialog::Available => {
                    if ui.add(egui::Button::new(RichText::new("Update now").color(p.base)).fill(p.lantern)).clicked() {
                        start = true;
                    }
                    if ui.button("Release notes").clicked() {
                        let _ = actions::open_file(&url);
                    }
                    if ui.button("Later").clicked() {
                        close = true;
                    }
                }
                UpdateDialog::InstallFailed(_) => {
                    if ui.button("Open the releases page").clicked() {
                        let _ = actions::open_file(&url);
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                }
                UpdateDialog::Installing => {}
                UpdateDialog::UpToDate | UpdateDialog::CheckFailed(_) => {
                    if ui.button("OK").clicked() {
                        close = true;
                    }
                }
            });
        });
        if resp.should_close() && dialog != UpdateDialog::Installing {
            close = true;
        }
        if start {
            self.start_update();
        } else if close {
            self.update.dialog = None;
        }
    }

    /// Settings → General: the version, the update state, Check for updates.
    fn updates_section(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        section(ui, "Updates");
        ui.label(format!("Floki {}", env!("CARGO_PKG_VERSION")));
        if let Some(r) = &self.update.available {
            ui.label(RichText::new(format!("Floki {} is available.", r.version)).color(p.lantern));
        } else if let Some(t) = &self.update.last {
            caption(ui, t);
        }
        ui.horizontal(|ui| {
            if self.update.available.is_some()
                && ui.add(egui::Button::new(RichText::new("Update now…").color(p.base)).fill(p.lantern)).clicked()
            {
                self.update.dot = false;
                self.update.dialog = Some(UpdateDialog::Available);
            }
            if ui.add_enabled(!self.update.checking, egui::Button::new("Check for updates")).clicked() {
                self.check_updates(true);
            }
            if self.update.checking {
                ui.add(egui::Spinner::new());
            }
        });
        caption(
            ui,
            "Floki looks for a new version on GitHub once in 12 hours. Nothing changes \
             until you choose Update now.",
        );
    }

    /// Help windows: search syntax + shortcuts, and About.
    fn help_windows(&mut self, ctx: &egui::Context) {
        egui::Window::new("Search syntax and shortcuts")
            .open(&mut self.help_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                section(ui, "Search");
                caption(ui, "Plain words match anywhere in a name, ignoring case.");
                ui.add_space(4.0);
                help_grid(ui, "help-syntax", &SYNTAX_HELP);
                section(ui, "Keyboard");
                help_grid(ui, "help-keys", &SHORTCUT_HELP);
            });
        let service = match (&self.service_version, self.connected) {
            (Some(v), true) => format!("Indexer {v}"),
            _ => "Indexer not running".to_owned(),
        };
        egui::Window::new("About Floki")
            .open(&mut self.about_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Floki {}", env!("CARGO_PKG_VERSION")))
                        .family(theme::semibold())
                        .size(18.0),
                );
                ui.label("Instant file-name search for NTFS and ReFS drives.");
                ui.add_space(6.0);
                ui.label(format!("Made by {}", author_name()));
                let repo = env!("CARGO_PKG_REPOSITORY");
                ui.hyperlink_to(repo.trim_start_matches("https://"), repo);
                ui.add_space(6.0);
                caption(ui, &service);
            });
    }

    /// Settings window: tab list on the left, the tab's panel on the
    /// right, Close at the bottom. Changes apply immediately (no OK/Cancel).
    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        // Fixed body height (fits the 400 px minimum window; scrolls past
        // it): the vertical tab separator would otherwise stretch the window
        // to the screen and push Close out of view, and tabs would resize it.
        let body_h = (ctx.content_rect().height() - 150.0).clamp(200.0, 420.0);
        let p = theme::palette(ctx);
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    ui.set_height(body_h);
                    ui.vertical(|ui| {
                        ui.set_width(104.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (tab, label) in [
                            (SettingsTab::General, "General"),
                            (SettingsTab::Drives, "Drives"),
                            (SettingsTab::Mcp, "MCP"),
                        ] {
                            if nav_item(ui, label, self.settings_tab == tab, p) {
                                self.settings_tab = tab;
                            }
                        }
                    });
                    ui.add(egui::Separator::default().vertical().spacing(16.0));
                    egui::ScrollArea::vertical()
                        .id_salt("settings-body")
                        .max_height(body_h)
                        .auto_shrink([true, false])
                        .show(ui, |ui| {
                            // The row's horizontal layout would carry into
                            // the scroll area otherwise.
                            ui.vertical(|ui| {
                                ui.set_width(500.0);
                                match self.settings_tab {
                                    SettingsTab::General => self.general_panel(ui),
                                    SettingsTab::Drives => self.drives_panel(ui),
                                    SettingsTab::Mcp => self.mcp_panel(ui),
                                }
                            });
                        });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if let Some(e) = &self.action_error {
                        ui.add(egui::Label::new(RichText::new(e).color(p.error)).truncate());
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            self.settings_open = false;
                        }
                    });
                });
            });
        self.settings_open = open && self.settings_open;
    }

    /// General tab: startup, appearance, keyboard.
    fn general_panel(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        section(ui, "Startup");
        let mut on = self.run_on_startup;
        if ui.checkbox(&mut on, "Open Floki at sign-in").changed() {
            self.set_startup(on, self.start_in_tray);
        }
        let mut tray = self.start_in_tray;
        if ui
            .add_enabled(
                self.run_on_startup,
                egui::Checkbox::new(&mut tray, "Start in the tray"),
            )
            .changed()
        {
            self.set_startup(true, tray);
        }
        caption(
            ui,
            &format!(
                "In the tray, Floki stays out of the way until {HOTKEY_TEXT} shows it. \
                 Turn it off to open the window at sign-in."
            ),
        );
        ui.add_space(6.0);
        let task = self.autostart_installed();
        let mut task_on = task.unwrap_or(false);
        if ui
            .add_enabled(
                task.is_some(),
                egui::Checkbox::new(&mut task_on, "Start the indexer at sign-in"),
            )
            .changed()
        {
            self.set_indexer_autostart(task_on);
        }
        caption(
            ui,
            "Keeps search ready from sign-in, with no administrator prompt each time. \
             Turning this on or off asks for administrator permission once.",
        );
        if self.launch_declined {
            caption(
                ui,
                "Administrator permission was declined; nothing changed.",
            );
        }
        if let Some(e) = &self.elevate_error {
            ui.label(RichText::new(e).color(p.error));
        }

        section(ui, "Appearance");
        ui.horizontal(|ui| {
            for mode in THEMES {
                if ui.radio(self.theme == mode, mode.label()).clicked() {
                    self.set_theme(ui.ctx(), mode);
                }
            }
        });

        section(ui, "Keyboard");
        egui::Grid::new("settings-keys")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label("Show or hide Floki");
                ui.label(RichText::new(HOTKEY_TEXT).color(p.muted));
                ui.end_row();
                ui.label("Settings");
                ui.label(RichText::new("Ctrl+,").color(p.muted));
                ui.end_row();
            });
        ui.add_space(4.0);
        if ui.link("All shortcuts and search syntax").clicked() {
            self.help_open = true;
        }
        self.updates_section(ui);
    }

    /// Drives tab: indexed drives as a table (state, live updates, search
    /// visibility, Rescan / Remove), local drives that are not indexed (Add),
    /// and the new-drive policy. Toggles show their new state immediately;
    /// the next status poll confirms it.
    fn drives_panel(&mut self, ui: &mut egui::Ui) {
        let refs: Vec<char> = self
            .local_drives
            .iter()
            .filter(|d| d.refs)
            .map(|d| d.letter)
            .collect();
        let is_refs = |letter: char| refs.contains(&letter);
        let scanning = match self.status.as_ref().map(|s| &s.state) {
            Some(IndexState::Scanning { volume, done }) => Some((*volume, *done)),
            _ => None,
        };
        let volumes = self
            .status
            .as_ref()
            .map(|s| s.volumes.clone())
            .unwrap_or_default();
        self.adding
            .retain(|l| !volumes.iter().any(|v| v.letter == *l));

        section(ui, "Indexed drives");
        if self.status.is_none() {
            caption(ui, "Waiting for the indexer…");
        } else if volumes.is_empty() {
            caption(ui, "No drives are indexed yet. Add one below.");
        } else {
            // The Settings body scrolls, so the grid needs no scroll area.
            egui::Grid::new("drives-grid")
                .num_columns(6)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    for title in ["Drive", "Files", "State", "Live", "In results", ""] {
                        ui.label(RichText::new(title).small().weak());
                    }
                    ui.end_row();
                    for v in &volumes {
                        self.drive_row(ui, v, is_refs(v.letter), scanning);
                        ui.end_row();
                    }
                });
        }
        if let Some(letter) = self.confirm_remove {
            ui.add_space(6.0);
            ui.label(format!(
                "Remove {letter}: from the index? Its files leave search results and it \
                 is not added back automatically (Add below brings it back)."
            ));
            ui.horizontal(|ui| {
                if ui.button(format!("Remove {letter}:")).clicked() {
                    self.action_error = None;
                    let _ = self
                        .worker
                        .tx
                        .send(ToWorker::RemoveVolume { volume: letter });
                    if let Some(s) = self.status.as_mut() {
                        s.volumes.retain(|v| v.letter != letter);
                    }
                    self.confirm_remove = None;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_remove = None;
                }
            });
        }
        if volumes.len() > 1 {
            ui.add_space(6.0);
            if ui
                .button("Rescan all")
                .on_hover_text("Re-read every indexed drive from scratch (takes a while)")
                .clicked()
            {
                self.rescan_volume(None);
            }
        }

        let not_indexed: Vec<char> = self
            .local_drives
            .iter()
            .map(|d| d.letter)
            .filter(|l| !volumes.iter().any(|v| v.letter == *l))
            .collect();
        if self.status.is_some() && !not_indexed.is_empty() {
            section(ui, "Other drives on this PC");
            for letter in not_indexed {
                ui.horizontal(|ui| {
                    ui.label(format!("{letter}:"));
                    if is_refs(letter) {
                        ui.label(RichText::new("ReFS").small().weak());
                    }
                    let busy = self.adding.contains(&letter);
                    let text = if busy { "Adding…" } else { "Add" };
                    if ui
                        .add_enabled(!busy && self.connected, egui::Button::new(text))
                        .on_hover_text(if is_refs(letter) {
                            "Index this drive and keep it up to date. ReFS: turns on its \
                             change journal, and the first scan walks every folder, so it \
                             takes longer than on NTFS"
                        } else {
                            "Index this drive and keep it up to date"
                        })
                        .clicked()
                    {
                        self.adding.insert(letter);
                        self.rescan_volume(Some(letter));
                    }
                });
            }
        }

        section(ui, "New drives");
        if let Some(mut cfg) = self.targets_config {
            let mut changed = false;
            changed |= ui
                .checkbox(
                    &mut cfg.auto_include_fixed,
                    "Index new internal drives automatically",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut cfg.auto_include_removable,
                    "Index USB sticks and SD cards automatically",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut cfg.auto_remove_offline,
                    "Drop drives that stay disconnected (after 30 s)",
                )
                .changed();
            if changed {
                self.targets_config = Some(cfg);
                let _ = self.worker.tx.send(ToWorker::TargetsConfigSet {
                    auto_include_fixed: cfg.auto_include_fixed,
                    auto_include_removable: cfg.auto_include_removable,
                    auto_remove_offline: cfg.auto_remove_offline,
                });
            }
        } else {
            caption(ui, "Loading…");
        }
    }

    /// MCP tab: serve on/off, who can connect, port, token, and copyable
    /// client setups. Every change applies (and saves) at once.
    fn mcp_panel(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        section(ui, "MCP server");
        caption(
            ui,
            "Lets AI assistants that speak MCP (Claude, Cursor, and others) search your file \
             names through Floki. They see names, folders, sizes, and dates, never file \
             contents.",
        );
        ui.add_space(6.0);
        let mut changed = ui
            .checkbox(&mut self.mcp.enabled, "Serve MCP while Floki is open")
            .changed();

        section(ui, "Who can connect");
        changed |= ui
            .radio_value(&mut self.mcp.lan, false, "This PC only")
            .changed();
        changed |= ui
            .radio_value(&mut self.mcp.lan, true, "Other devices on my network too")
            .changed();
        if self.mcp.lan {
            ui.label(
                RichText::new(
                    "Anyone on your network who has the token can search your file names, \
                     and the connection is not encrypted. Use this on networks you trust. \
                     Windows may ask to let Floki through the firewall.",
                )
                .small()
                .color(p.lantern),
            );
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Port");
            let port = ui.add(egui::DragValue::new(&mut self.mcp.port).range(1024..=65535));
            if port.drag_stopped() || port.lost_focus() {
                changed = true;
            }
        });

        section(ui, "Token");
        caption(
            ui,
            "Clients send it as \"Authorization: Bearer <token>\". Treat it like a password.",
        );
        ui.horizontal(|ui| {
            let shown = if self.mcp_reveal {
                format!("{}…", self.mcp.token.get(..16).unwrap_or(""))
            } else {
                "•".repeat(16)
            };
            ui.label(RichText::new(shown).color(p.muted))
                .on_hover_text("The first 16 of 64 characters");
            let reveal = if self.mcp_reveal { "Hide" } else { "Show" };
            if ui.small_button(reveal).clicked() {
                self.mcp_reveal = !self.mcp_reveal;
            }
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(self.mcp.token.clone());
            }
            if ui
                .small_button("New token")
                .on_hover_text("Clients using the old token stop working")
                .clicked()
            {
                self.mcp.token = floki_mcp::config::new_token();
                changed = true;
            }
        });

        if changed {
            self.apply_mcp();
        }

        ui.add_space(8.0);
        if let Some(e) = &self.mcp_error {
            ui.label(RichText::new(e).color(p.error));
        } else if let Some(server) = &self.mcp_server {
            let url = self.mcp.local_url();
            let text = if self.mcp.lan {
                format!(
                    "Listening on port {} on every network. From this PC: {url}",
                    server.addr().port()
                )
            } else {
                format!("Listening at {url}")
            };
            ui.label(RichText::new(text).color(p.lantern));
        } else {
            caption(ui, "Off.");
        }

        section(ui, "Connect a client");
        let url = self.mcp.local_url();
        let token = self.mcp.token.clone();
        let flk = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("flk.exe")))
            .map_or_else(|| "flk.exe".to_owned(), |p| p.display().to_string());
        let json = serde_json::json!({
            "mcpServers": { "floki": {
                "type": "http",
                "url": url,
                "headers": { "Authorization": format!("Bearer {token}") }
            } }
        });
        let setups = [
            (
                "Copy Claude Code command",
                format!(
                    "claude mcp add --transport http floki {url} \
                     --header \"Authorization: Bearer {token}\""
                ),
            ),
            ("Copy JSON config", json.to_string()),
            (
                "Copy local command (no port, no token)",
                format!("claude mcp add floki -- \"{flk}\" mcp"),
            ),
        ];
        for (label, text) in setups {
            if ui.button(label).clicked() {
                ui.ctx().copy_text(text);
            }
        }
        ui.add_space(2.0);
        caption(
            ui,
            "The local command runs Floki's MCP over stdin/stdout for assistants on this PC; \
             it works even when the server above is off. Either way, the indexer must be running.",
        );
    }

    /// One indexed-drive row of the Drives grid (six cells).
    fn drive_row(
        &mut self,
        ui: &mut egui::Ui,
        v: &VolumeStatus,
        refs: bool,
        scanning: Option<(char, u64)>,
    ) {
        let p = theme::palette(ui.ctx());
        let letter = v.letter;
        ui.horizontal(|ui| {
            ui.label(format!("{letter}:"));
            if refs {
                ui.label(RichText::new("ReFS").small().weak());
            }
        });
        ui.label(model::format_count(v.entries));
        match scanning {
            Some((l, done)) if l == letter => {
                ui.label(RichText::new("indexing").color(p.lantern))
                    .on_hover_text(format!("{} items read so far", model::format_count(done)));
            }
            _ => {
                ui.label(volume_state(v));
            }
        }
        let mut monitor = v.monitor;
        if ui
            .checkbox(&mut monitor, "")
            .on_hover_text("Keep this drive up to date as files change. Off: scanned once")
            .changed()
        {
            self.patch_volume(letter, |v| v.monitor = monitor);
            let _ = self.worker.tx.send(ToWorker::SetVolumeMonitor {
                volume: letter,
                monitor,
            });
        }
        let mut enabled = v.enabled;
        if ui
            .checkbox(&mut enabled, "")
            .on_hover_text("Show this drive's files in search results")
            .changed()
        {
            self.patch_volume(letter, |v| v.enabled = enabled);
            let _ = self.worker.tx.send(ToWorker::SetVolumeEnabled {
                volume: letter,
                enabled,
            });
        }
        ui.horizontal(|ui| {
            if ui
                .small_button("Rescan")
                .on_hover_text("Re-read this drive from scratch")
                .clicked()
            {
                self.rescan_volume(Some(letter));
            }
            let remove = ui.add_enabled(scanning.is_none(), egui::Button::new("Remove…").small());
            let remove = if let Some((l, _)) = scanning {
                remove.on_disabled_hover_text(format!("Available once the scan of {l}: finishes"))
            } else {
                remove.on_hover_text("Drop this drive from the index")
            };
            if remove.clicked() {
                self.confirm_remove = Some(letter);
            }
        });
    }
    fn selected_hit(&self) -> Option<(usize, HitRow, String)> {
        let idx = self.selected?;
        let hit = self.hits.get(idx)?.clone();
        let full = model::join_path(&hit.path, &hit.name);
        Some((idx, hit, full))
    }

    fn open_selected(&self) {
        if let Some((_, _, path)) = self.selected_hit() {
            if let Err(e) = actions::open_file(&path) {
                tracing::warn!("open failed for {path}: {e}");
            }
        }
    }

    fn move_sel(&mut self, delta: isize) {
        self.selected = model::move_selection(self.selected, delta, self.hits.len());
        self.scroll_target = self.selected;
    }

    fn move_sel_to(&mut self, idx: usize) {
        if self.hits.is_empty() {
            self.selected = None;
        } else {
            self.selected = Some(idx.min(self.hits.len() - 1));
        }
        self.scroll_target = self.selected;
    }

    /// Rows that fit in the list (keyboard page step).
    fn page_step(&self) -> isize {
        let rows = (self.list_view_h / ROW_HEIGHT).floor() as isize;
        if rows > 1 {
            rows - 1
        } else {
            PAGE_STEP
        }
    }

    /// Apply a context-menu (or shortcut) action to the selected row.
    /// `copy` needs the egui context; everything else is plain Win32.
    /// The item→effect mapping itself is the pure [`menu::dispatch`].
    fn apply_menu_item(&mut self, item: menu::Item, ctx: &egui::Context) {
        let Some((idx, hit, path)) = self.selected_hit() else {
            return;
        };
        let action = menu::dispatch(item, &path, &hit.name, idx);
        self.action_error = None;
        match action {
            menu::Action::OpenFile(p) => {
                if let Err(e) = actions::open_file(&p) {
                    tracing::warn!("open failed for {p}: {e}");
                }
            }
            menu::Action::OpenWith(p) => {
                if let Err(e) = actions::open_with(&p) {
                    self.action_error = Some(format!("Open with failed: {e}"));
                }
            }
            menu::Action::Reveal(p) => {
                if let Err(e) = actions::open_containing_folder(&p) {
                    self.action_error = Some(format!("Reveal failed: {e}"));
                }
            }
            menu::Action::CopyText(text) => ctx.copy_text(text),
            menu::Action::RunAsAdmin(p) => {
                if let Err(e) = actions::run_as_admin(&p) {
                    self.action_error = Some(format!("Run as admin failed: {e}"));
                }
            }
            menu::Action::ShowProperties(p) => {
                if let Err(e) = actions::show_properties(&p) {
                    self.action_error = Some(format!("Properties failed: {e}"));
                }
            }
            menu::Action::RequestDelete { path, name, idx } => {
                self.delete_confirm = Some(DeleteTarget { path, name, idx });
            }
        }
    }

    /// Remove a recycled row locally (the indexer confirms via the journal).
    fn drop_row(&mut self, idx: usize, path: &str) {
        let at_idx = self
            .hits
            .get(idx)
            .is_some_and(|h| model::join_path(&h.path, &h.name) == path);
        let pos = if at_idx {
            idx
        } else if let Some(pos) = self
            .hits
            .iter()
            .position(|h| model::join_path(&h.path, &h.name) == path)
        {
            pos
        } else {
            return;
        };
        self.hits.remove(pos);
        if pos < self.meta_asked.len() {
            self.meta_asked.remove(pos);
        }
        self.total = self.total.saturating_sub(1);
        self.selected = if self.hits.is_empty() {
            None
        } else {
            Some(idx.min(self.hits.len() - 1))
        };
    }

    /// Install a search answer: offset 0 replaces the list, a later page
    /// appends when it lines up with the rows already loaded.
    fn apply_results(&mut self, seq: u64, o: crate::client::SearchOutcome) {
        self.total = o.total;
        self.elapsed_us = o.elapsed_us;
        self.search_error = None;
        if o.offset == 0 {
            let keep = self.keep_place_seq.take() == Some(seq);
            let prev = self
                .selected
                .filter(|_| keep)
                .and_then(|i| self.hits.get(i))
                .map(|h| (h.path.clone(), h.name.clone()));
            self.pending_search = None;
            self.page_pending = false;
            self.hits = o.hits;
            self.meta_asked = vec![false; self.hits.len()];
            self.hits_seq = seq;
            self.meta.set_current(seq);
            self.shown_sort = self.sort;
            let kept = prev.and_then(|(path, name)| {
                self.hits
                    .iter()
                    .position(|h| h.path == path && h.name == name)
            });
            if let Some(i) = kept {
                self.selected = Some(i);
                self.scroll_target = Some(i);
            } else {
                self.selected = if self.hits.is_empty() { None } else { Some(0) };
                self.scroll_target = None;
                self.scroll_to_top = true;
            }
        } else {
            self.page_pending = false;
            if o.offset as usize == self.hits.len() && seq == self.hits_seq {
                self.meta_asked
                    .resize(self.hits.len() + o.hits.len(), false);
                self.hits.extend(o.hits);
            }
        }
    }

    /// A search or page failed. The rows on screen stay; a refused date
    /// sort puts the header arrow back on their order.
    fn search_failed(&mut self, e: String) {
        self.pending_search = None;
        // `page_pending` stays set after a failed page: cleared, the list
        // re-requested the same page every frame while scrolled near the
        // end. The next `request_search` resets it.
        self.sort = self.shown_sort;
        self.search_error = Some(e);
    }

    fn drain_worker(&mut self) {
        while let Ok(ev) = self.worker.rx.try_recv() {
            match ev {
                FromWorker::ServiceUp => self.connected = true,
                FromWorker::ServiceDown => {
                    self.connected = false;
                    self.last_status_poll = Instant::now();
                }
                FromWorker::SearchDone { seq, result } => {
                    if model::is_stale(seq, self.search_seq) {
                        continue;
                    }
                    match result {
                        Ok(o) => self.apply_results(seq, o),
                        Err(e) => self.search_failed(e),
                    }
                }
                FromWorker::HelloDone {
                    protocol,
                    service_version,
                } => {
                    self.service_protocol = Some(protocol);
                    self.service_version = Some(service_version);
                }
                FromWorker::StatusDone { seq, result } => {
                    if seq != self.status_seq {
                        continue;
                    }
                    match result {
                        Ok(s) => {
                            self.connected = true;
                            let refresh = model::should_refresh_search(
                                self.status.as_ref().map(|p| &p.state),
                                &s.state,
                                !self.query.trim().is_empty(),
                                self.hits.is_empty(),
                            );
                            self.status = Some(s);
                            self.status_error = None;
                            if refresh {
                                self.request_search();
                                self.keep_place_seq = Some(self.search_seq);
                            }
                        }
                        Err(e) => {
                            self.connected = false;
                            self.status_error = Some(e);
                        }
                    }
                }
                FromWorker::RescanDone(result) => {
                    if result.is_err() {
                        self.adding.clear();
                    }
                    self.action_error = result.err().map(|e| format!("Rescan failed: {e}"));
                    self.refresh_status_now();
                }
                FromWorker::VolumeOpDone(result) => {
                    self.action_error = result.err().map(|e| format!("Volume update failed: {e}"));
                    self.refresh_status_now();
                }
                FromWorker::TargetsConfigDone(result) => match result {
                    Ok(cfg) => self.targets_config = Some(cfg),
                    Err(e) => {
                        self.action_error = Some(format!("Targets policy failed: {e}"));
                    }
                },
                FromWorker::ShutdownDone(result) => match result {
                    Ok(()) => self.indexer_owned = false,
                    Err(e) => {
                        self.action_error = Some(format!("Indexer shutdown failed: {e}"));
                    }
                },
            }
        }
    }

    /// Fill in sizes and dates read by the meta thread (rows are matched by
    /// path, so a row dropped in the meantime cannot get a neighbour's data).
    fn drain_meta(&mut self) {
        while let Ok(reply) = self.meta.rx.try_recv() {
            if reply.seq != self.hits_seq {
                continue;
            }
            let Some(meta) = reply.meta else { continue };
            if let Some(hit) = self.hits.get_mut(reply.idx) {
                if model::join_path(&hit.path, &hit.name) == reply.path {
                    hit.size = if hit.is_dir { None } else { meta.size };
                    hit.modified_ms = meta.modified_ms;
                    hit.created_ms = meta.created_ms;
                }
            }
        }
    }

    fn drain_external(&mut self, ctx: &egui::Context) {
        for action in tray::pump_tray(self.tray.as_ref()) {
            match action {
                tray::TrayAction::Show => self.show_window(ctx),
                tray::TrayAction::Settings => {
                    self.show_window(ctx);
                    self.open_settings(SettingsTab::General);
                }
                tray::TrayAction::Quit => self.request_quit(ctx),
            }
        }
        while let Ok(ev) = global_hotkey::GlobalHotKeyEvent::receiver().try_recv() {
            if ev.id() == self.hotkey_id && ev.state() == global_hotkey::HotKeyState::Pressed {
                self.toggle_window(ctx);
            }
        }
    }

    /// Indexed file count and service memory for the status line's right
    /// edge; `None` until the first status answer.
    fn index_text(&self) -> Option<(String, String)> {
        let s = self.status.as_ref()?;
        Some((
            format!("{} files indexed", model::format_count(s.entries)),
            model::format_rss_mb(s.rss_bytes),
        ))
    }

    /// "Indexing G: …" while the index is incomplete, `None` once ready.
    fn indexing_notice(&self) -> Option<String> {
        model::indexing_notice(&self.status.as_ref()?.state)
    }

    /// Note when the list holds fewer rows than matched and scrolling will
    /// not fetch the rest.
    fn truncation_note(&self) -> Option<String> {
        let loaded = self.hits.len() as u64;
        if self.hits.is_empty() || loaded >= self.total || self.can_page() {
            return None;
        }
        let by = if is_time_sort(self.shown_sort) {
            " by date"
        } else {
            ""
        };
        Some(format!(
            "Showing the first {}{by}. Narrow the search to reach the other {}.",
            model::format_count(loaded),
            model::format_count(self.total - loaded)
        ))
    }

    fn version_mismatch(&self) -> Option<String> {
        if let Some(p) = self.service_protocol {
            if p != PROTOCOL_VERSION {
                let svc = self.service_version.as_deref().unwrap_or("unknown");
                return Some(format!(
                    "The indexer speaks protocol {p} ({svc}) but this window expects \
                     {PROTOCOL_VERSION}. Restart the indexer after updating Floki."
                ));
            }
        }
        None
    }

    /// Shown instead of results while no indexer answers.
    fn down_panel(&mut self, ui: &mut egui::Ui, p: Palette) {
        let top = (ui.available_height() * 0.16).clamp(24.0, 120.0);
        ui.add_space(top);
        centered_column(ui, 490.0, |ui| {
            egui::Frame::new()
                .fill(p.raised)
                .stroke(egui::Stroke::new(1.0, p.rule))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(24))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 4.0, p.lantern);
                        ui.label(
                            RichText::new("INDEXER OFFLINE")
                                .size(11.0)
                                .family(theme::semibold())
                                .color(p.lantern),
                        );
                    });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("The Floki indexer isn't running")
                            .family(theme::semibold())
                            .size(20.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Floki reads each NTFS drive's Master File Table through a lightweight \
                             background service (64 B/file, sub-10 ms queries). Starting it needs \
                             administrator permission once.",
                        )
                        .color(p.muted),
                    );
                    ui.add_space(18.0);
                    let task = self.autostart_installed();
                    if self.launch_pending {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Starting the indexer…");
                        });
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            let start = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Start the indexer")
                                            .family(theme::semibold())
                                            .color(p.base),
                                    )
                                    .fill(p.lantern)
                                    .corner_radius(egui::CornerRadius::same(6))
                                    .min_size(egui::vec2(0.0, 34.0)),
                                )
                                .on_hover_text(if task == Some(true) {
                                    "Starts through the sign-in task, with no prompt"
                                } else {
                                    "Asks for administrator permission"
                                });
                            if start.clicked() {
                                self.start_owned_indexer();
                            }
                            if task == Some(false)
                                && ui
                                    .add(
                                        egui::Button::new("Install at sign-in")
                                            .corner_radius(egui::CornerRadius::same(6))
                                            .min_size(egui::vec2(0.0, 34.0)),
                                    )
                                    .on_hover_text(
                                        "Asks for administrator permission once; afterwards Floki starts with Windows with no UAC prompts",
                                    )
                                    .clicked()
                            {
                                self.set_indexer_autostart(true);
                            }
                        });
                        if task == Some(false) {
                            ui.add_space(6.0);
                            caption(
                                ui,
                                "Tip: Install at sign-in approves elevation once so future launches never show UAC.",
                            );
                        }
                    }
                    if self.launch_declined {
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(
                                "Administrator permission was declined, so the indexer didn't start.",
                            )
                            .color(p.muted),
                        );
                    }
                    if let Some(e) = &self.elevate_error {
                        ui.add_space(10.0);
                        ui.label(RichText::new(e).color(p.error));
                    }
                    ui.add_space(16.0);
                    let toggle = if self.show_down_details {
                        "Hide connection details"
                    } else {
                        "Connection details"
                    };
                    if ui
                        .link(RichText::new(toggle).small().color(p.lantern))
                        .clicked()
                    {
                        self.show_down_details = !self.show_down_details;
                    }
                    if self.show_down_details {
                        ui.add_space(4.0);
                        let detail = match &self.status_error {
                            Some(e) => format!("{}: {e}", pipe_name()),
                            None => format!("{}: did not answer", pipe_name()),
                        };
                        caption(ui, &detail);
                        caption(
                            ui,
                            &format!("Checking again every {}s.", RECONNECT_POLL.as_secs()),
                        );
                    }
                });
        });
    }

    /// Query bar: rounded pill input with focus ring, embedded search icon,
    /// match-count badge, clear button, plus preview toggle and `⋯` menu.
    fn query_line(&mut self, ui: &mut egui::Ui, p: Palette) -> egui::Id {
        let dark = ui.ctx().theme() == egui::Theme::Dark;
        let frame = egui::Frame::new()
            .fill(p.base)
            .inner_margin(egui::Margin { left: PAD as i8, right: PAD as i8, top: 14, bottom: 8 });
        let search_id_mem = ui.id().with("query-input");
        let was_focused = ui.ctx().memory(|m| m.has_focus(search_id_mem));
        Panel::top("query")
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                let mut resp_id = search_id_mem;
                let avail = ui.available_width();
                let bar_w = (avail - 32.0).clamp(280.0, 680.0);
                let side_pad = ((avail - bar_w) * 0.5).max(0.0);
                ui.horizontal(|ui| {
                    if side_pad > 0.0 { ui.add_space(side_pad); }
                    let border = if was_focused { egui::Stroke::new(1.5, p.lantern) } else { egui::Stroke::new(1.0, p.edge) };
                    egui::Frame::new()
                        .fill(p.raised)
                        .stroke(border)
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.set_width((bar_w - 26.0).max(200.0));
                            ui.set_min_height(28.0);
                            ui.horizontal(|ui| {
                                let (icon_rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 28.0), egui::Sense::hover());
                                theme::paint_search_icon(ui.painter(), icon_rect, if was_focused { p.lantern } else { p.muted });
                                let has_active = self.has_active_search();
                                let right_reserve = if has_active { 235.0 } else { 78.0 };
                                let edit_w = (ui.available_width() - right_reserve).max(100.0);
                                let edit = TextEdit::singleline(&mut self.query)
                                    .id(search_id_mem)
                                    .frame(egui::Frame::NONE)
                                    .font(FontId::new(theme::QUERY_SIZE, theme::semibold()))
                                    .hint_text(RichText::new("Search files, folders, or ext:rs path:src").size(15.0).color(p.muted))
                                    .margin(egui::Margin::ZERO)
                                    .desired_width(edit_w);
                                let resp = ui.add_sized(egui::vec2(edit_w, 28.0), edit);
                                resp_id = resp.id;
                                if self.focus_search { resp.request_focus(); self.focus_search = false; }
                                if resp.changed() { self.last_edit = Some(Instant::now()); }
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if (!self.query.is_empty() || self.quick_filter != QuickFilter::All)
                                        && ui.add(egui::Button::new(RichText::new("\u{00D7}").size(16.0).color(p.muted)).frame_when_inactive(false).min_size(egui::vec2(22.0, 22.0)))
                                            .on_hover_text("Clear search (Esc)")
                                            .clicked()
                                    {
                                        self.query.clear();
                                        self.quick_filter = QuickFilter::All;
                                        self.request_search();
                                        self.focus_search = true;
                                    }
                                    if !has_active && !was_focused {
                                        egui::Frame::new()
                                            .fill(p.band)
                                            .stroke(egui::Stroke::new(1.0, p.edge))
                                            .corner_radius(egui::CornerRadius::same(2))
                                            .inner_margin(egui::Margin::symmetric(6, 2))
                                            .show(ui, |ui| { ui.label(RichText::new("Ctrl + K").size(11.0).color(p.muted)); });
                                    }
                                    if has_active {
                                        let badge_text = if self.searching() {
                                            "Searching...".to_owned()
                                        } else {
                                            format!("{} found", model::match_count_text(self.total))
                                        };
                                        egui::Frame::new()
                                            .fill(theme::accent_soft(dark))
                                            .stroke(egui::Stroke::new(1.0, p.lantern.gamma_multiply(0.35)))
                                            .corner_radius(egui::CornerRadius::same(2))
                                            .inner_margin(egui::Margin::symmetric(7, 2))
                                            .show(ui, |ui| { ui.label(RichText::new(badge_text).size(11.5).color(p.lantern)); });
                                    }
                                });
                            });
                        });
                });
                resp_id
            })
            .inner
    }

    /// Centered quick-filter control strip below the search bar (strict 4px controls, 2px marks).
    fn filter_strip(&mut self, ui: &mut egui::Ui, p: Palette) {
        let dark = ui.ctx().theme() == egui::Theme::Dark;
        let frame = egui::Frame::new()
            .fill(p.base)
            .inner_margin(egui::Margin { left: PAD as i8, right: PAD as i8, top: 0, bottom: 12 });
        Panel::top("filters")
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                let mut changed = false;
                let avail = ui.available_width();
                let approx_bar_w = 590.0_f32;
                let left_pad = ((avail - approx_bar_w) * 0.5).max(0.0);
                ui.horizontal(|ui| {
                    if left_pad > 0.0 { ui.add_space(left_pad); }
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (idx, filter) in QuickFilter::ALL.into_iter().enumerate() {
                        let active = self.quick_filter == filter;
                        if icon_filter_btn(ui, filter.label(), idx, active, p, dark).clicked() && !active {
                            self.quick_filter = filter;
                            changed = true;
                        }
                    }
                    ui.add_space(2.0);
                    let (sep_r, _) = ui.allocate_exact_size(egui::vec2(1.0, 18.0), egui::Sense::hover());
                    ui.painter().vline(sep_r.center().x, sep_r.y_range(), egui::Stroke::new(1.0, p.rule));
                    ui.add_space(2.0);
                    if modifier_btn(ui, "Case", "Aa", self.match_case, p, dark).on_hover_text("Match case (case:)").clicked() {
                        self.match_case = !self.match_case;
                        changed = true;
                    }
                    if modifier_btn(ui, "Regex", ".*", self.use_regex, p, dark).on_hover_text("Regular expression (regex:)").clicked() {
                        self.use_regex = !self.use_regex;
                        changed = true;
                    }
                    let (menu_rect, menu_resp) = ui.allocate_exact_size(egui::vec2(28.0, 26.0), egui::Sense::click());
                    ui.painter().rect_filled(menu_rect, egui::CornerRadius::same(4), if menu_resp.hovered() { p.band } else { p.raised });
                    ui.painter().rect_stroke(menu_rect, egui::CornerRadius::same(4), egui::Stroke::new(1.0, p.edge), egui::StrokeKind::Inside);
                    theme::paint_sliders_icon(ui.painter(), menu_rect, if menu_resp.hovered() { p.text } else { p.muted });
                    if self.update.dot {
                        paint_update_dot(ui.painter(), menu_rect, p.lantern, if menu_resp.hovered() { p.band } else { p.raised });
                    }
                    let menu_tip = if self.update.dot { "Options, Theme & Settings (an update is available)" } else { "Options, Theme & Settings" };
                    let menu_resp = menu_resp.on_hover_text(menu_tip).on_hover_cursor(egui::CursorIcon::PointingHand);
                    egui::Popup::menu(&menu_resp).show(|ui| self.main_menu(ui));

                    let (prev_rect, prev_resp) = ui.allocate_exact_size(egui::vec2(28.0, 26.0), egui::Sense::click());
                    let prev_fill = if self.preview_open { theme::accent_soft(dark) } else if prev_resp.hovered() { p.band } else { p.raised };
                    let prev_stroke = if self.preview_open { p.lantern } else { p.edge };
                    ui.painter().rect_filled(prev_rect, egui::CornerRadius::same(4), prev_fill);
                    ui.painter().rect_stroke(prev_rect, egui::CornerRadius::same(4), egui::Stroke::new(1.0, prev_stroke), egui::StrokeKind::Inside);
                    theme::paint_preview_icon(ui.painter(), prev_rect, if self.preview_open { p.lantern } else if prev_resp.hovered() { p.text } else { p.muted }, self.preview_open);
                    if prev_resp.on_hover_text("Toggle preview pane (Alt+P)").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.preview_open = !self.preview_open;
                    }
                });
                let bottom_y = ui.max_rect().bottom() + 11.5;
                ui.painter().hline((ui.max_rect().left() - PAD)..=(ui.max_rect().right() + PAD), bottom_y, egui::Stroke::new(1.0, p.rule));
                if changed { self.request_search(); }
            });
    }
    /// Start screen: centered card with indexed drive pills and clickable query chips.
    fn start_screen(&mut self, ui: &mut egui::Ui, p: Palette) {
        let dark = ui.ctx().theme() == egui::Theme::Dark;
        let top = (ui.available_height() * 0.12).clamp(20.0, 90.0);
        ui.add_space(top);
        let mut picked: Option<String> = None;
        centered_column(ui, 560.0, |ui| {
            egui::Frame::new()
                .fill(p.raised)
                .stroke(egui::Stroke::new(1.0, p.rule))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(24))
                .show(ui, |ui| {
                    let heading = match &self.status {
                        Some(s) => format!(
                            "Search {} files instantly",
                            model::format_count(s.entries)
                        ),
                        None => "Connecting to the indexer…".to_owned(),
                    };
                    ui.label(
                        RichText::new(heading)
                            .family(theme::semibold())
                            .size(19.0),
                    );
                    if let Some(s) = &self.status {
                        if !s.volumes.is_empty() {
                            ui.add_space(12.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                                for v in &s.volumes {
                                    let dot_color = if v.enabled && v.live {
                                        theme::live_green(dark)
                                    } else if v.enabled {
                                        p.lantern
                                    } else {
                                        p.muted
                                    };
                                    let pill_text = format!(
                                        "{}:  {}",
                                        v.letter,
                                        model::format_count(v.entries)
                                    );
                                    let resp = egui::Frame::new()
                                        .fill(p.base)
                                        .stroke(egui::Stroke::new(1.0, p.rule))
                                        .corner_radius(egui::CornerRadius::same(12))
                                        .inner_margin(egui::Margin::symmetric(10, 4))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                let (dr, _) = ui.allocate_exact_size(
                                                    egui::vec2(7.0, 12.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().circle_filled(dr.center(), 3.2, dot_color);
                                                ui.label(
                                                    RichText::new(pill_text)
                                                        .size(theme::SMALL_SIZE)
                                                        .color(if v.enabled { p.text } else { p.muted }),
                                                );
                                            });
                                        })
                                        .response
                                        .interact(egui::Sense::click())
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(format!("Filter results to {}:\\", v.letter));
                                    if resp.clicked() {
                                        picked = Some(format!("path:{}:\\ ", v.letter));
                                    }
                                }
                            });
                        }
                    }
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("TRY A QUERY")
                            .size(11.0)
                            .family(theme::semibold())
                            .color(p.muted),
                    );
                    ui.add_space(8.0);
                    egui::Grid::new("examples")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            for (q, what) in EXAMPLES {
                                let chip = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(q)
                                                .size(theme::SMALL_SIZE + 0.5)
                                                .family(theme::semibold())
                                                .color(p.lantern),
                                        )
                                        .fill(p.base)
                                        .stroke(egui::Stroke::new(1.0, p.rule))
                                        .corner_radius(egui::CornerRadius::same(6)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if chip.clicked() {
                                    picked = Some(q.to_owned());
                                }
                                ui.label(RichText::new(what).size(theme::SMALL_SIZE + 0.5).color(p.muted));
                                ui.end_row();
                            }
                        });
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        if ui
                            .link(RichText::new("All syntax & shortcuts (F1)").size(theme::SMALL_SIZE).color(p.lantern))
                            .clicked()
                        {
                            self.help_open = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new("Alt+P preview  ·  Ctrl+Alt+Space toggle")
                                    .size(theme::SMALL_SIZE)
                                    .color(p.muted),
                            );
                        });
                    });
                });
        });
        if let Some(q) = picked {
            self.query = q;
            self.request_search();
            self.focus_search = true;
        }
    }

    /// Nothing to list: searching, an error, or no matches.
    fn empty_results(&self, ui: &mut egui::Ui, p: Palette) {
        ui.add_space(28.0);
        ui.horizontal(|ui| {
            ui.add_space(PAD);
            ui.vertical(|ui| {
                ui.set_max_width(560.0);
                if self.searching() {
                    ui.label(RichText::new("Searching…").size(18.0).color(p.muted));
                } else if self.search_outstanding() {
                    // The answer is moments away: show nothing rather than
                    // a "no matches" that is about to be wrong.
                } else if let Some(e) = &self.search_error {
                    ui.label(RichText::new(e).color(p.error));
                } else if self.indexing_notice().is_some() {
                    ui.label(RichText::new("No matches yet").size(18.0));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Floki is still indexing, so this search runs again by itself as \
                             files are found.",
                        )
                        .color(p.muted),
                    );
                } else {
                    ui.label(
                        RichText::new(format!(
                            "Nothing matches \u{201c}{}\u{201d}",
                            self.query.trim()
                        ))
                        .size(18.0),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Check the spelling, or search with fewer words.")
                            .color(p.muted),
                    );
                }
            });
        });
    }

    /// Column titles; sortable ones flip order on click.
    fn header_row(&mut self, ui: &mut egui::Ui, p: Palette) {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), HEADER_HEIGHT),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, p.raised);
        painter.hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, p.rule),
        );
        // Process column-divider drags FIRST so header and rows render with the
        // exact same column widths on the same frame (zero 1-frame drag flicker).
        let pre_cols = column_rects(rect, self.name_col_frac, self.size_col_w, self.date_col_w);
        let mut sep_states = [(false, false); 3];
        for sep_idx in 0..3 {
            let mid_x = (pre_cols[sep_idx].right() + pre_cols[sep_idx + 1].left()) * 0.5;
            let hit_rect = egui::Rect::from_center_size(
                egui::pos2(mid_x, rect.center().y),
                egui::vec2(10.0, rect.height()),
            );
            let resp = ui
                .interact(hit_rect, ui.id().with(("col-sep", sep_idx)), egui::Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            sep_states[sep_idx] = (resp.dragged(), resp.hovered());
            if resp.dragged() {
                let dx = resp.drag_delta().x;
                if dx != 0.0 {
                    let old_inner_w = (rect.width() - 2.0 * PAD - self.size_col_w - self.date_col_w - 48.0).max(1.0);
                    let old_name_w = old_inner_w * self.name_col_frac;
                    match sep_idx {
                        0 => self.name_col_frac = (self.name_col_frac + dx / old_inner_w).clamp(0.20, 0.72),
                        1 => {
                            self.size_col_w = (self.size_col_w - dx).clamp(56.0, 160.0);
                            let new_inner_w = (rect.width() - 2.0 * PAD - self.size_col_w - self.date_col_w - 48.0).max(1.0);
                            self.name_col_frac = (old_name_w / new_inner_w).clamp(0.20, 0.72);
                        }
                        2 => {
                            self.date_col_w = (self.date_col_w - dx).clamp(96.0, 210.0);
                            let new_inner_w = (rect.width() - 2.0 * PAD - self.size_col_w - self.date_col_w - 48.0).max(1.0);
                            self.name_col_frac = (old_name_w / new_inner_w).clamp(0.20, 0.72);
                        }
                        _ => {}
                    }
                    ui.ctx().request_repaint();
                }
            }
        }
        let cols = column_rects(rect, self.name_col_frac, self.size_col_w, self.date_col_w);
        let date = DateColumn::for_sort(self.sort);
        let (date_asc, date_desc) = date.sorts();
        let headers = [
            ("Name", Some((Sort::NameAsc, Sort::NameDesc)), false),
            ("Location / Folder", Some((Sort::PathAsc, Sort::PathDesc)), false),
            ("Size", None, true),
            (date.title(), Some((date_asc, date_desc)), false),
        ];
        for (i, (title, sorts, right)) in headers.into_iter().enumerate() {
            let cell = cols[i];
            let active = sorts.is_some_and(|(a, d)| self.sort == a || self.sort == d);
            let mut color = if active { p.text } else { p.muted };
            if let Some((asc, desc)) = sorts {
                let resp = ui
                    .interact(cell, ui.id().with(("header", i)), egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() {
                    color = p.text;
                }
                if resp.clicked() {
                    self.set_sort(header_click(self.sort, asc, desc));
                }
            }
            let mut job = one_line(title, theme::SMALL_SIZE, color, cell.width() - 12.0);
            if active {
                if let Some(sec) = job.sections.first_mut() {
                    sec.format.font_id = FontId::new(theme::SMALL_SIZE, theme::semibold());
                }
            }
            let galley = painter.layout_job(job);
            let w = galley.size().x;
            let x = if right { cell.right() - w } else { cell.left() };
            let y = cell.center().y - galley.size().y / 2.0;
            painter.galley(egui::pos2(x, y), galley, color);
            if active {
                let desc = sorts.is_some_and(|(_, d)| self.sort == d);
                paint_sort_arrow(
                    &painter,
                    egui::pos2(x + w + 7.0, cell.center().y),
                    desc,
                    p.lantern,
                );
            }
        }
        for sep_idx in 0..3 {
            let mid_x = (cols[sep_idx].right() + cols[sep_idx + 1].left()) * 0.5;
            let (dragged, hovered) = sep_states[sep_idx];
            let line_color = if dragged {
                p.lantern
            } else if hovered {
                p.edge
            } else {
                p.rule
            };
            painter.vline(mid_x, (rect.top() + 5.0)..=(rect.bottom() - 5.0), egui::Stroke::new(1.0, line_color));
        }
    }

    /// The virtualized result list. Requests metadata for the rows it
    /// draws and the next page when the view nears the end.
    fn result_list(&mut self, ui: &mut egui::Ui, p: Palette) {
        let terms = model::plain_terms(&self.query).unwrap_or_default();
        let date = DateColumn::for_sort(self.shown_sort);
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("results")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_top) {
            scroll = scroll.vertical_scroll_offset(0.0);
        } else if let Some(target) = self.scroll_target.take() {
            if let Some(off) =
                model::scroll_offset_for(target, self.list_offset, self.list_view_h, ROW_HEIGHT)
            {
                scroll = scroll.vertical_scroll_offset(off);
            }
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut clicked: Option<(usize, bool)> = None;
        let mut pending_item: Option<menu::Item> = None;
        let mut want_meta: Vec<usize> = Vec::new();
        let mut near_end = false;
        let out = scroll.show_rows(ui, ROW_HEIGHT, self.hits.len(), |ui, range| {
            near_end = range.end + PAGE_AHEAD >= self.hits.len();
            for idx in range {
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), ROW_HEIGHT),
                    egui::Sense::click(),
                );
                let hit = &self.hits[idx];
                if needs_meta(hit) && !self.meta_asked.get(idx).copied().unwrap_or(true) {
                    want_meta.push(idx);
                }
                let sel = Some(idx) == self.selected;
                let painter = ui.painter_at(rect);
                paint_band(&painter, rect, p, sel, resp.hovered(), idx % 2 == 1);
                let dark = ui.ctx().theme() == egui::Theme::Dark;
                let cols = column_rects(rect, self.name_col_frac, self.size_col_w, self.date_col_w);
                let icon = egui::Rect::from_center_size(
                    egui::pos2(cols[0].left() + 8.0, rect.center().y),
                    egui::vec2(15.0, 15.0),
                );
                let kind = model::icon_kind(hit.is_dir, &hit.name);
                let icon_color = theme::icon_color_for_name(hit.is_dir, &hit.name, p, dark);
                theme::paint_icon(&painter, icon, kind, icon_color);
                let name_cell = cols[0].with_min_x(cols[0].left() + 25.0);
                let mut name_job = if terms.is_empty() {
                    one_line(&hit.name, theme::BODY_SIZE, p.text, 0.0)
                } else {
                    let ranges = model::find_match_ranges(&hit.name, &terms);
                    theme::highlight_job(&hit.name, &ranges, p, theme::BODY_SIZE)
                };
                name_job.wrap = TextWrapping::truncate_at_width(name_cell.width());
                paint_text(&painter, name_cell, name_job, false);
                paint_text(
                    &painter,
                    cols[1],
                    theme::breadcrumb_job(&hit.path, p, theme::SMALL_SIZE + 0.5, cols[1].width()),
                    false,
                );
                let size = if hit.is_dir {
                    String::new()
                } else {
                    hit.size.map(model::format_size).unwrap_or_default()
                };
                paint_text(
                    &painter,
                    cols[2],
                    one_line(&size, theme::SMALL_SIZE, p.muted, cols[2].width()),
                    true,
                );
                let when = date
                    .of(hit)
                    .map(|ms| model::format_time_ms(Some(ms)))
                    .unwrap_or_default();
                paint_text(
                    &painter,
                    cols[3],
                    one_line(&when, theme::SMALL_SIZE, p.muted, cols[3].width()),
                    false,
                );

                if resp.double_clicked() {
                    clicked = Some((idx, true));
                } else if resp.clicked() || resp.secondary_clicked() {
                    // Right-click selects first, then the menu opens.
                    clicked = Some((idx, false));
                }
                let full = model::join_path(&hit.path, &hit.name);
                let items = menu::menu_items(hit.is_dir, &full);
                if self.open_menu_key && sel {
                    let mut open_state = self.context_open;
                    let out = egui::Popup::menu(&resp)
                        .open_bool(&mut open_state)
                        .show(|ui| menu::show_menu(ui, &items));
                    self.context_open = open_state;
                    if let Some(picked) = out.and_then(|r| r.inner) {
                        pending_item = Some(picked);
                        self.context_open = false;
                    }
                } else {
                    // `Response::context_menu` takes a `()` closure, so
                    // capture the pick in a local.
                    let mut picked_here = None;
                    resp.context_menu(|ui| {
                        picked_here = menu::show_menu(ui, &items);
                    });
                    if picked_here.is_some() {
                        pending_item = picked_here;
                    }
                }
            }
        });
        self.list_offset = out.state.offset.y;
        self.list_view_h = out.inner_rect.height();
        self.open_menu_key = false;
        for idx in want_meta {
            if let (Some(asked), Some(hit)) = (self.meta_asked.get_mut(idx), self.hits.get(idx)) {
                *asked = true;
                self.meta.request(MetaRequest {
                    seq: self.hits_seq,
                    idx,
                    path: model::join_path(&hit.path, &hit.name),
                });
            }
        }
        if near_end {
            self.request_page();
        }
        if let Some((idx, open)) = clicked {
            self.selected = Some(idx);
            if open {
                self.open_selected();
            }
        }
        if let Some(item) = pending_item {
            let ctx = ui.ctx().clone();
            self.apply_menu_item(item, &ctx);
        }
    }

    /// Optional inline preview side pane (`Alt+P`).
    fn preview_pane(&mut self, ui: &mut egui::Ui, p: Palette) {
        if !self.preview_open { return; }
        let Some((_, hit, full_path)) = self.selected_hit() else { return; };
        let needs_load = self.preview_cache.as_ref().is_none_or(|(cached_path, _, _)| cached_path != &full_path);
        if needs_load {
            self.preview_seq += 1;
            self.preview_worker.request(self.preview_seq, full_path.clone(), hit.is_dir);
            self.preview_cache = Some((full_path.clone(), PreviewBody::Loading, "Local"));
        }
        let dark = ui.ctx().theme() == egui::Theme::Dark;
        let ctx = ui.ctx().clone();
        let frame = egui::Frame::new().fill(p.base).inner_margin(egui::Margin::ZERO);
        Panel::right("preview")
            .resizable(true)
            .default_size(340.0)
            .min_size(260.0)
            .max_size(540.0)
            .frame(frame)
            .show(ui, |ui| {
                let (hdr_rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEADER_HEIGHT), egui::Sense::hover());
                let hp = ui.painter_at(hdr_rect);
                hp.rect_filled(hdr_rect, 0.0, p.raised);
                hp.hline(hdr_rect.x_range(), hdr_rect.bottom() - 0.5, egui::Stroke::new(1.0, p.rule));
                ui.scope_builder(egui::UiBuilder::new().max_rect(hdr_rect.shrink2(egui::vec2(14.0, 0.0))), |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(RichText::new("PREVIEW:").size(theme::SMALL_SIZE).color(p.muted));
                        ui.add(egui::Label::new(RichText::new(&hit.name).family(theme::semibold()).size(theme::SMALL_SIZE + 0.5).color(p.text)).truncate());
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(egui::Button::new(RichText::new("\u{00D7}").size(15.0).color(p.muted)).frame_when_inactive(false)).on_hover_text("Close preview (Alt+P)").clicked() {
                                self.preview_open = false;
                            }
                        });
                    });
                });
                egui::Frame::new().inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                    egui::Frame::new()
                        .fill(p.raised)
                        .stroke(egui::Stroke::new(1.0, p.rule))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) = ui.allocate_exact_size(egui::vec2(30.0, 32.0), egui::Sense::hover());
                                let kind = model::icon_kind(hit.is_dir, &hit.name);
                                let col = theme::icon_color_for_name(hit.is_dir, &hit.name, p, dark);
                                theme::paint_large_icon(ui.painter(), ir, kind, col);
                                ui.add_space(6.0);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.add(egui::Label::new(RichText::new(&hit.name).family(theme::semibold()).size(15.0).color(p.text)).truncate());
                                    ui.add(egui::Label::new(RichText::new(&full_path).size(11.5).color(p.muted)).truncate());
                                });
                            });
                            ui.add_space(8.0);
                            let mut meta_parts: Vec<String> = Vec::new();
                            if hit.is_dir { meta_parts.push("Folder".to_owned()); } else if let Some(sz) = hit.size { meta_parts.push(model::format_size(sz)); }
                            if let Some(ms) = hit.modified_ms { meta_parts.push(format!("Modified: {}", model::format_time_ms(Some(ms)))); }
                            if !meta_parts.is_empty() { ui.label(RichText::new(meta_parts.join("   ")).size(11.5).color(p.muted)); }
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if preview_action_btn(ui, "Open File", 0, p).clicked() { self.open_selected(); }
                                if preview_action_btn(ui, "Open Folder", 1, p).clicked() { self.apply_menu_item(menu::Item::Reveal, &ctx); }
                                if preview_action_btn(ui, "Copy Path", 2, p).clicked() { self.apply_menu_item(menu::Item::CopyPath, &ctx); }
                            });
                        });
                    ui.add_space(10.0);
                    egui::Frame::new()
                        .fill(theme::code_bg(dark))
                        .stroke(egui::Stroke::new(1.0, p.rule))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let content_h = (ui.available_height() - 34.0).max(80.0);
                            egui::ScrollArea::both()
                                .id_salt("preview-scroll")
                                .max_height(content_h)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    if let Some((_, body, _)) = &self.preview_cache {
                                        match body {
                                            PreviewBody::Loading => {
                                                caption(ui, "Loading preview...");
                                            }
                                            PreviewBody::Text { content, truncated } => {
                                                ui.label(theme::syntax_preview_job(content, p, dark, 12.0));
                                                if *truncated { ui.add_space(6.0); caption(ui, "Showing first 32 KB."); }
                                            }
                                            PreviewBody::Directory { entries, total } => {
                                                caption(ui, &format!("{total} items"));
                                                ui.add_space(4.0);
                                                for (name, is_dir) in entries {
                                                    let prefix = if *is_dir { "[dir] " } else { "" };
                                                    ui.label(RichText::new(format!("{prefix}{name}")).size(theme::SMALL_SIZE + 0.5).color(if *is_dir { p.lantern } else { p.text }));
                                                }
                                                if *total > entries.len() { ui.add_space(4.0); caption(ui, &format!("... and {} more", total - entries.len())); }
                                            }
                                            PreviewBody::Binary { hex_preview, byte_len } => {
                                                caption(ui, &format!("Binary file ({})", model::format_size(*byte_len)));
                                                ui.add_space(6.0);
                                                if !hex_preview.is_empty() { ui.label(RichText::new(hex_preview).monospace().size(11.0).color(p.muted)); }
                                            }
                                            PreviewBody::Unavailable(msg) => caption(ui, msg),
                                        }
                                    }
                                });
                            ui.add_space(8.0);
                            let ext_chip = if hit.is_dir { "Directory".to_owned() } else { hit.name.rsplit_once('.').map(|(_, e)| format!("{} File", e.to_ascii_uppercase())).unwrap_or_else(|| "File".to_owned()) };
                            let kind_chip = match self.preview_cache.as_ref().map(|(_, b, _)| b) {
                                Some(PreviewBody::Text { .. }) => "Plain Text",
                                Some(PreviewBody::Directory { .. }) => "Folder",
                                Some(PreviewBody::Binary { .. }) => "Binary",
                                Some(PreviewBody::Loading) => "Loading",
                                _ => "Metadata",
                            };
                            let perm_chip = self.preview_cache.as_ref().map_or("Local", |(_, _, perm)| *perm);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                for chip_txt in [ext_chip.as_str(), kind_chip, "UTF-8", perm_chip] {
                                    egui::Frame::new()
                                        .fill(p.raised)
                                        .stroke(egui::Stroke::new(1.0, p.edge))
                                        .corner_radius(egui::CornerRadius::same(2))
                                        .inner_margin(egui::Margin::symmetric(6, 2))
                                        .show(ui, |ui| { ui.label(RichText::new(chip_txt).size(10.5).color(p.muted)); });
                                }
                            });
                        });
                });
            });
    }

    /// Status bar: selected path on left; crisp 2px badges on right.
    fn status_line(&mut self, ui: &mut egui::Ui, p: Palette) {
        let dark = ui.ctx().theme() == egui::Theme::Dark;
        let frame = egui::Frame::new().fill(p.raised).stroke(egui::Stroke::new(1.0, p.rule)).inner_margin(egui::Margin::symmetric(PAD as i8, 6));
        Panel::bottom("status").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                let selected_path = self.selected_hit().map(|(_, _, path)| path);
                let (text, color, hover) = if let Some(m) = self.version_mismatch() {
                    (m, p.error, None)
                } else if let Some(e) = &self.search_error {
                    (e.clone(), p.error, None)
                } else if let Some(e) = &self.action_error {
                    (e.clone(), p.error, None)
                } else if let Some(n) = self.indexing_notice() {
                    (n, p.lantern, Some("Floki is still reading this drive. Files it hasn't reached yet are missing from results; the results refresh when it finishes."))
                } else if let Some(path) = selected_path {
                    (path, p.text.lerp_to_gamma(p.muted, 0.2), None)
                } else if let Some(n) = self.truncation_note() {
                    (n, p.muted, None)
                } else {
                    ("Enter Open  \u{00B7}  Ctrl+Enter Reveal  \u{00B7}  Ctrl+C Copy  \u{00B7}  Alt+P Preview".to_owned(), p.muted, None)
                };
                let right_w = 370.0;
                ui.allocate_ui(egui::vec2((ui.available_width() - right_w).max(100.0), 20.0), |ui| {
                    let hover_full = text.clone();
                    let label = ui.add(egui::Label::new(RichText::new(text).size(theme::SMALL_SIZE).color(color)).truncate());
                    if let Some(h) = hover { label.on_hover_text(h); } else if !hover_full.is_empty() { label.on_hover_text(hover_full); }
                });
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some((files, mem)) = self.index_text() {
                        status_badge(ui, &format!("{mem} used"), p.muted, p.band, p.edge).on_hover_text("Memory used by the indexer");
                        status_badge(ui, &files, p.muted, p.band, p.edge);
                    }
                    if self.has_active_search() && (self.total > 0 || !self.hits.is_empty()) {
                        status_badge(ui, &model::format_ms(self.elapsed_us), p.muted, p.band, p.edge).on_hover_text("Indexer search time");
                    }
                    if let Some(s) = &self.status {
                        let live = s.volumes.iter().any(|v| v.enabled && v.live);
                        let scanning = matches!(s.state, floki_proto::IndexState::Scanning { .. });
                        let (dot_col, lbl) = if scanning { (p.lantern, "Scanning") } else if live { (theme::live_green(dark), "Live") } else { (p.muted, "Idle") };
                        let bg = if live && !scanning { theme::success_soft(dark) } else { p.band };
                        let br = if live && !scanning { dot_col.gamma_multiply(0.30) } else { p.edge };
                        // Stay in the parent right_to_left layout (label first, then dot)
                        // so the badge hugs its content tightly instead of stretching across
                        // the remaining status-bar width.
                        egui::Frame::new()
                            .fill(bg)
                            .stroke(egui::Stroke::new(1.0, br))
                            .corner_radius(egui::CornerRadius::same(2))
                            .inner_margin(egui::Margin::symmetric(7, 2))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(RichText::new(lbl).size(11.5).color(dot_col));
                                let (dr, _) = ui.allocate_exact_size(egui::vec2(6.0, 12.0), egui::Sense::hover());
                                ui.painter().circle_filled(dr.center(), 2.8, dot_col);
                            });
                    }
                });
            });
        });
    }
}

fn status_badge(ui: &mut egui::Ui, text: &str, fg: egui::Color32, fill: egui::Color32, border: egui::Color32) -> egui::Response {
    egui::Frame::new().fill(fill).stroke(egui::Stroke::new(1.0, border)).corner_radius(egui::CornerRadius::same(2)).inner_margin(egui::Margin::symmetric(7, 2)).show(ui, |ui| { ui.label(RichText::new(text).size(11.5).color(fg)); }).response
}

fn icon_filter_btn(ui: &mut egui::Ui, label: &str, icon_idx: usize, active: bool, p: Palette, dark: bool) -> egui::Response {
    let fg = if active { p.lantern } else { p.text.lerp_to_gamma(p.muted, 0.25) };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), FontId::new(12.0, if active { theme::semibold() } else { egui::FontFamily::Proportional }), fg);
    let w = galley.size().x + 34.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::click());
    let fill = if active { theme::accent_soft(dark) } else if resp.hovered() { p.band } else { p.raised };
    let stroke = if active { p.lantern } else if resp.hovered() { p.muted } else { p.edge };
    ui.painter().rect_filled(rect, egui::CornerRadius::same(4), fill);
    ui.painter().rect_stroke(rect, egui::CornerRadius::same(4), egui::Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    let icon_rect = egui::Rect::from_center_size(egui::pos2(rect.left() + 14.0, rect.center().y), egui::vec2(12.0, 12.0));
    theme::paint_filter_icon(ui.painter(), icon_rect, icon_idx, if active { p.lantern } else if resp.hovered() { p.text } else { p.muted });
    ui.painter().galley(egui::pos2(rect.left() + 25.0, rect.center().y - galley.size().y * 0.5), galley, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn modifier_btn(ui: &mut egui::Ui, label: &str, badge: &str, active: bool, p: Palette, dark: bool) -> egui::Response {
    let fg = if active { p.lantern } else { p.text.lerp_to_gamma(p.muted, 0.25) };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), FontId::proportional(12.0), fg);
    let badge_galley = ui.painter().layout_no_wrap(badge.to_owned(), FontId::monospace(10.5), if active { p.lantern } else { p.muted });
    let badge_w = badge_galley.size().x + 8.0;
    let w = galley.size().x + badge_w + 22.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::click());
    let fill = if active { theme::accent_soft(dark) } else if resp.hovered() { p.band } else { p.raised };
    let stroke = if active { p.lantern } else if resp.hovered() { p.muted } else { p.edge };
    ui.painter().rect_filled(rect, egui::CornerRadius::same(4), fill);
    ui.painter().rect_stroke(rect, egui::CornerRadius::same(4), egui::Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    ui.painter().galley(egui::pos2(rect.left() + 9.0, rect.center().y - galley.size().y * 0.5), galley, fg);
    let b_rect = egui::Rect::from_min_size(egui::pos2(rect.right() - badge_w - 5.0, rect.center().y - 8.5), egui::vec2(badge_w, 17.0));
    ui.painter().rect_filled(b_rect, egui::CornerRadius::same(2), p.base.lerp_to_gamma(p.band, 0.5));
    ui.painter().rect_stroke(b_rect, egui::CornerRadius::same(2), egui::Stroke::new(1.0, p.edge), egui::StrokeKind::Inside);
    ui.painter().galley(egui::pos2(b_rect.center().x - badge_galley.size().x * 0.5, b_rect.center().y - badge_galley.size().y * 0.5), badge_galley, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn preview_action_btn(ui: &mut egui::Ui, label: &str, icon_idx: usize, p: Palette) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(label.to_owned(), FontId::proportional(11.5), p.text);
    let w = galley.size().x + 30.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 27.0), egui::Sense::click());
    let fill = if resp.hovered() { p.band } else { p.base.lerp_to_gamma(p.raised, 0.5) };
    let stroke = if resp.hovered() { p.muted } else { p.edge };
    ui.painter().rect_filled(rect, egui::CornerRadius::same(4), fill);
    ui.painter().rect_stroke(rect, egui::CornerRadius::same(4), egui::Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    let icon_rect = egui::Rect::from_center_size(egui::pos2(rect.left() + 13.0, rect.center().y), egui::vec2(12.0, 12.0));
    theme::paint_action_icon(ui.painter(), icon_rect, icon_idx, if resp.hovered() { p.text } else { p.muted });
    ui.painter().galley(egui::pos2(rect.left() + 23.0, rect.center().y - galley.size().y * 0.5), galley, p.text);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
/// Settings section title with breathing room above it.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).family(theme::semibold()).size(15.0));
    ui.add_space(4.0);
}

/// The author's name from `Cargo.toml` (`"Name <email>"` → `"Name"`).
fn author_name() -> &'static str {
    let authors = env!("CARGO_PKG_AUTHORS");
    authors.split('<').next().unwrap_or(authors).trim()
}

/// Small muted explanation line under a setting.
fn caption(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().weak());
}

/// Two-column help table.
fn help_grid(ui: &mut egui::Ui, id: &str, rows: &[(&str, &str)]) {
    let lantern = theme::palette(ui.ctx()).lantern;
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([20.0, 6.0])
        .show(ui, |ui| {
            for (key, what) in rows {
                ui.label(RichText::new(*key).color(lantern));
                ui.label(RichText::new(*what).weak());
                ui.end_row();
            }
        });
}

/// Settings tab entry, drawn like a selected result row (band + amber
/// edge). Returns true when clicked.
fn nav_item(ui: &mut egui::Ui, label: &str, selected: bool, p: Palette) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    paint_band(&painter, rect, p, selected, resp.hovered(), false);
    let color = if selected { p.text } else { p.muted };
    paint_text(
        &painter,
        rect.shrink2(egui::vec2(12.0, 0.0)),
        one_line(label, theme::BODY_SIZE, color, rect.width() - 24.0),
        false,
    );
    resp.clicked()
}

/// The `⋯` menu button, painted (Segoe UI has no midline-ellipsis glyph).
fn menu_dots(ui: &mut egui::Ui, p: Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    if resp.hovered() || open {
        ui.painter().rect_filled(rect, 4.0, p.band);
    }
    let color = if resp.hovered() || open {
        p.text
    } else {
        p.muted
    };
    for dx in [-6.0, 0.0, 6.0] {
        ui.painter()
            .circle_filled(rect.center() + egui::vec2(dx, 0.0), 1.8, color);
    }
    resp.on_hover_text("Menu")
}

/// Lay `add` out in a column at most `width` wide, centred horizontally.
fn centered_column(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    let w = width.min(ui.available_width() - 2.0 * PAD);
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - w) / 2.0).max(PAD));
        ui.vertical(|ui| {
            ui.set_width(w);
            add(ui);
        });
    });
}

/// Short state for one volume row in Settings→Drives.
fn volume_state(v: &VolumeStatus) -> &'static str {
    if !v.enabled {
        "hidden from search"
    } else if !v.monitor {
        "scan only"
    } else if v.live {
        "live"
    } else {
        "offline"
    }
}

/// Whether the `TextEdit` with `id` currently holds a non-empty text
/// selection (egui 0.36: persisted `TextEditState`, `cursor.char_range()` is
/// `Some` with distinct ends only when text is selected).
fn text_edit_has_selection(ctx: &egui::Context, id: egui::Id) -> bool {
    egui::TextEdit::load_state(ctx, id)
        .and_then(|s| s.cursor.char_range())
        .is_some_and(|r| r.single().is_none())
}

/// Paint a 7 px sort-direction triangle centred on `c` (pointing up for
/// ascending).
fn paint_sort_arrow(
    painter: &egui::Painter,
    c: egui::Pos2,
    descending: bool,
    color: egui::Color32,
) {
    let (tip, base) = if descending { (3.0, -3.0) } else { (-3.0, 3.0) };
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(c.x - 3.5, c.y + base),
            egui::pos2(c.x + 3.5, c.y + base),
            egui::pos2(c.x, c.y + tip),
        ],
        color,
        egui::Stroke::NONE,
    ));
}

/// A background action's outcome, sent back to the UI thread.
enum BgDone {
    IndexerStart(std::io::Result<actions::IndexerLaunch>),
    Recycled {
        idx: usize,
        path: String,
        result: std::io::Result<()>,
    },
    UpdateChecked(update::Outcome),
    /// Ok: the updater runs and waits for this window to close.
    UpdateStarted(Result<(), String>),
}

/// Update state of the window.
struct UpdateUi {
    /// The newer release the last check found.
    available: Option<update::Release>,
    /// The accent dot on the menu button: a newer release that the menu
    /// has not shown yet.
    dot: bool,
    checking: bool,
    /// A check the user asked for runs: its answer opens the prompt.
    want_dialog: bool,
    /// The automatic check of this start runs at this time (the cooldown
    /// across starts is in [`update::check`]).
    auto_at: Option<Instant>,
    /// The answer of the last check, for Settings.
    last: Option<String>,
    dialog: Option<UpdateDialog>,
}

impl UpdateUi {
    fn new() -> Self {
        let delay = if update::forced_version().is_some() { Duration::ZERO } else { update::AUTO_DELAY };
        Self {
            available: None,
            dot: false,
            checking: false,
            want_dialog: false,
            auto_at: Some(Instant::now() + delay),
            last: None,
            dialog: None,
        }
    }
}

/// What the update prompt shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateDialog {
    Available,
    UpToDate,
    CheckFailed(String),
    Installing,
    InstallFailed(String),
}

/// The update dot: a small Lantern circle at the top-right corner of a
/// button, ringed in the button's fill so it stays crisp on any background.
fn paint_update_dot(painter: &egui::Painter, rect: egui::Rect, accent: egui::Color32, ring: egui::Color32) {
    painter.circle(egui::pos2(rect.right() - 5.0, rect.top() + 5.0), 3.5, accent, egui::Stroke::new(1.5, ring));
}

impl eframe::App for FlokiApp {
    /// Non-rendering work; also runs while the window is hidden, so tray,
    /// hotkey, debounce, and polling keep working from the tray.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {

        // eframe applies this frame's commands after its forced first-frame
        // show, so the window is hidden again before the event loop pumps.
        if std::mem::take(&mut self.hide_at_start) && !self.visible {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }

        // X hides to tray; only an explicit Quit/Exit sets `quit_requested`
        // and is allowed to close. eframe 0.36 has no `on_close_event`;
        // `logic()` runs even while hidden, so it sees the request.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_requested {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }

        // Second half of `show_window`: the window is visible by now, so
        // `Focus` actually takes effect. Runs before `drain_external` so a
        // Show on this frame re-arms for the next one.
        if self.focus_pending {
            self.focus_pending = false;
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.focus_search = true;
        }

        self.drain_worker();
        self.drain_meta();
        while let Ok(rep) = self.preview_worker.rx.try_recv() {
            if rep.seq == self.preview_seq {
                self.preview_cache = Some((rep.path, rep.body, rep.perm_chip));
            }
        }
        while let Ok(done) = self.bg_rx.try_recv() {
            match done {
                BgDone::IndexerStart(result) => self.indexer_start_done(result),
                BgDone::Recycled { idx, path, result } => match result {
                    Ok(()) => self.drop_row(idx, &path),
                    Err(e) => self.action_error = Some(format!("Delete failed: {e}")),
                },
                BgDone::UpdateChecked(outcome) => self.update_checked(outcome),
                BgDone::UpdateStarted(Ok(())) => self.request_quit(ctx),
                BgDone::UpdateStarted(Err(e)) => self.update.dialog = Some(UpdateDialog::InstallFailed(e)),
            }
        }
        self.drain_external(ctx);

        let now = Instant::now();
        // One auto-start shortly after launch when the worker's status poll
        // has failed to reach an indexer AND no custom pipe is set: covers
        // startup/`--minimized` and the first-run case. Bounded by
        // `auto_launch_due` so an indexer lost later (sign-out) is never
        // relaunched into the dying session. Never probes the
        // pipe on this thread (a busy indexer would freeze the window); a
        // live pipe (even mid-scan) keeps `connected` true, and `flokid`'s
        // singleton mutex refuses a rival anyway.
        if !self.auto_launch_tried
            && !self.connected
            && self.status_error.is_some()
            && model::auto_launch_due(now.duration_since(self.created_at))
            && std::env::var_os("FLOKI_PIPE").is_none()
        {
            self.auto_launch_tried = true;
            self.start_owned_indexer();
        }
        // Confirm a pending launch: the child may have exited 3
        // (AlreadyRunning) or died on a stale flag, so `indexer_owned`
        // is set only once the pipe actually answers. After 30 s with
        // no answer, surface a visible error instead of silent owned-dead.
        if self.launch_pending {
            if self.connected {
                self.launch_pending = false;
                self.launched_at = None;
                self.indexer_owned = !self.launch_via_task;
                self.elevate_error = None;
            } else if self
                .launched_at
                .is_some_and(|t| now.duration_since(t) > Duration::from_secs(30))
            {
                self.launch_pending = false;
                self.launched_at = None;
                self.elevate_error = Some(
                    "The indexer didn't come up within 30 seconds. Its log is in \
                     %LOCALAPPDATA%\\Floki\\flokid.log."
                        .to_owned(),
                );
            }
        }
        if self.autostart_recheck_at.is_some_and(|t| now >= t) {
            self.autostart_recheck_at = None;
            self.refresh_autostart();
        }
        if self.update.auto_at.is_some_and(|t| now >= t) {
            self.update.auto_at = None;
            self.check_updates(false);
        }
        if self.last_edit.is_some_and(|t| model::debounce_due(t, now)) {
            self.request_search();
        }

        let poll_interval = if self.connected {
            STATUS_POLL
        } else {
            RECONNECT_POLL
        };
        if now.duration_since(self.last_status_poll) >= poll_interval {
            self.last_status_poll = now;
            self.status_seq += 1;
            let _ = self.worker.tx.send(ToWorker::Status {
                seq: self.status_seq,
            });
        }

        // Event-driven wakeups: worker/meta/preview threads call ctx.request_repaint()
        // immediately on reply; here we only schedule the exact next timer due so
        // idle frames stay quiet (no 10Hz GPU churn during window drag/resize).
        let next_wake = if let Some(edit_at) = self.last_edit {
            model::DEBOUNCE
                .saturating_sub(now.duration_since(edit_at))
                .max(Duration::from_millis(4))
        } else if self.launch_pending || self.autostart_recheck_at.is_some() {
            Duration::from_millis(200)
        } else if self.visible {
            let until_poll = poll_interval.saturating_sub(now.duration_since(self.last_status_poll));
            until_poll.min(Duration::from_millis(350))
        } else {
            Duration::from_millis(250)
        };
        if !ctx.input(|i| i.pointer.any_down()) {
            ctx.request_repaint_after(next_wake);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.save_theme {
            storage.set_string(THEME_KEY, self.theme.as_str().to_owned());
        }
    }

    fn on_exit(&mut self) {
        #[cfg(windows)]
        {
            if self.indexer_owned {
                // Wait up to 1 s: `main` returns right after this, and a
                // detached thread dies with the process before the
                // Shutdown is sent, which leaves the indexer running.
                let t = std::thread::spawn(|| {
                    if let Ok(mut c) = floki_proto::Client::connect() {
                        let _ = c.call(&floki_proto::Request::Shutdown {});
                    }
                });
                let deadline = Instant::now() + Duration::from_secs(1);
                while !t.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = theme::palette(&ctx);
        if self.settings_open {
            self.settings_window(&ctx);
        }
        self.help_windows(&ctx);
        self.update_dialog(&ctx);
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            self.help_open = !self.help_open;
        }
        if !self.connected {
            // Keep the menu reachable (Settings, Exit) while the indexer is down.
            Panel::top("down-bar")
                .frame(
                    egui::Frame::new()
                        .fill(p.base)
                        .inner_margin(egui::Margin::symmetric(PAD as i8, 8)),
                )
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let dots = menu_dots(ui, p);
                        if self.update.dot {
                            paint_update_dot(ui.painter(), dots.rect, p.lantern, if dots.hovered() { p.band } else { p.base });
                        }
                        egui::Popup::menu(&dots).show(|ui| self.main_menu(ui));
                    });
                });
            CentralPanel::default()
                .frame(egui::Frame::new().fill(p.base))
                .show(ui, |ui| self.down_panel(ui, p));
            return;
        }

        // Window just became visible/focused (hotkey/tray-Show, or a
        // SetForegroundWindow from outside): arm the search-box focus so the
        // next keystrokes land in it. `show_window` also arms `focus_search`
        // directly; this flip catches the cases it cannot see.
        let focused_now = ctx.input(|i| i.focused);
        if focused_now && !self.was_focused {
            self.focus_search = true;
        }
        self.was_focused = focused_now;

        // Query line first: the TextEdit must see keys before the global
        // shortcuts below decide what is left over (egui 0.36 consumes handled
        // keys during `ui.add`, so a later `consume_key` only fires when the
        // box did not use the key itself).
        let search_id = self.query_line(ui, p);
        self.filter_strip(ui, p);
        // ---- keyboard shortcuts that don't need the search box focused ----
        let mut reveal = false;
        let mut copy = false;
        let mut hide = false;
        let mut open = false;
        let mut menu_key = false;
        let mut focus_box = false;
        let mut esc = false;
        let mut settings = false;
        // While "Move to the Recycle Bin?" is up, only Esc reaches the list:
        // Enter here would open (or run) the selected file instead.
        let modal = self.delete_confirm.is_some();
        ui.input_mut(|i| {
            if modal {
                esc = i.consume_key(Modifiers::NONE, Key::Escape);
            } else if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                self.move_sel(1);
            } else if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                self.move_sel(-1);
            } else if i.consume_key(Modifiers::CTRL, Key::Enter) {
                reveal = true;
            } else if i.consume_key(Modifiers::NONE, Key::Enter) {
                open = true;
            } else if i.consume_key(Modifiers::NONE, Key::Escape) {
                esc = true;
            } else if i.consume_key(Modifiers::NONE, Key::F2)
                || i.consume_key(Modifiers::CTRL, Key::L) || i.consume_key(Modifiers::CTRL, Key::K)
            {
                focus_box = true;
            } else if i.consume_key(Modifiers::SHIFT, Key::F10) {
                menu_key = true;
            } else if i.consume_key(Modifiers::ALT, Key::P) {
                self.preview_open = !self.preview_open;
            } else if i.consume_key(Modifiers::CTRL, Key::Comma) {
                settings = true;
            }
        });
        if settings {
            self.open_settings(SettingsTab::General);
        }
        // Home/End/PageUp/PageDown/Del edit the query when the box is
        // focused, so they only move/recycle the selection otherwise.
        let search_focused = ctx.memory(|m| m.has_focus(search_id));
        if !search_focused && !modal {
            let step = self.page_step();
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::Delete) {
                    if let Some((_, hit, path)) = self.selected_hit() {
                        self.delete_confirm = Some(DeleteTarget {
                            path,
                            name: hit.name,
                            idx: self.selected.unwrap_or(0),
                        });
                    }
                } else if i.consume_key(Modifiers::NONE, Key::PageDown) {
                    self.move_sel(step);
                } else if i.consume_key(Modifiers::NONE, Key::PageUp) {
                    self.move_sel(-step);
                } else if i.consume_key(Modifiers::NONE, Key::Home) {
                    self.move_sel_to(0);
                } else if i.consume_key(Modifiers::NONE, Key::End) {
                    self.move_sel_to(usize::MAX);
                }
            });
        }
        // Ctrl+C copies the selected result's path ONLY when the search box
        // must not keep it: unfocused, or focused with no text selection
        // (in which case the TextEdit left the key unconsumed for us).
        if model::should_copy_path(search_focused, text_edit_has_selection(&ctx, search_id)) {
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::CTRL, Key::C) {
                    copy = true;
                }
            });
        }
        if esc {
            if self.delete_confirm.is_some() {
                self.delete_confirm = None;
            } else if !self.query.is_empty() || self.quick_filter != QuickFilter::All {
                // First Esc clears the query and quick filter; the second hides to tray.
                self.query.clear();
                self.quick_filter = QuickFilter::All;
                self.request_search();
            } else {
                hide = true;
            }
        }
        if focus_box {
            self.focus_search = true;
        }
        if menu_key && self.selected.is_some() {
            self.open_menu_key = true;
            self.context_open = true;
        }
        if reveal {
            self.apply_menu_item(menu::Item::Reveal, &ctx);
        }
        if open {
            self.open_selected();
        }
        if copy {
            if let Some((_, _, path)) = self.selected_hit() {
                ctx.copy_text(path);
            }
        }
        if hide {
            self.hide_window(&ctx);
        }

        self.status_line(ui, p);
        if self.has_active_search() && !self.hits.is_empty() {
            self.preview_pane(ui, p);
        }

        CentralPanel::default()
            .frame(egui::Frame::new().fill(p.base))
            .show(ui, |ui| {
                // Rows click-select anywhere: selectable labels would eat
                // clicks and show an I-beam cursor.
                ui.style_mut().interaction.selectable_labels = false;
                if !self.has_active_search() {
                    self.start_screen(ui, p);
                    return;
                }
                self.header_row(ui, p);
                if self.hits.is_empty() {
                    self.empty_results(ui, p);
                    return;
                }
                self.result_list(ui, p);
            });

        // Recycle-Bin confirmation modal (in-app; the shell itself stays silent).
        if let Some(target) = self.delete_confirm.clone() {
            let mut confirm = false;
            let mut cancel = false;
            egui::Modal::new(egui::Id::new("delete-confirm")).show(&ctx, |ui| {
                ui.set_width(380.0);
                ui.label(
                    RichText::new("Move to the Recycle Bin?")
                        .family(theme::semibold())
                        .size(16.0),
                );
                ui.add_space(6.0);
                ui.label(RichText::new(&target.name).color(p.muted));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Move to Recycle Bin").color(p.base))
                                .fill(p.lantern),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
            if confirm {
                // A large folder takes the shell a long time: recycle off
                // this thread and drop the row when it reports back.
                self.delete_confirm = None;
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let result = actions::recycle_to_bin(&target.path);
                    let _ = tx.send(BgDone::Recycled {
                        idx: target.idx,
                        path: target.path,
                        result,
                    });
                });
            } else if cancel {
                self.delete_confirm = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::{Code, Modifiers as HotkeyModifiers};

    fn test_app() -> FlokiApp {
        FlokiApp::new(
            egui::Context::default(),
            HotKey::new(
                Some(HotkeyModifiers::CONTROL | HotkeyModifiers::ALT),
                Code::Space,
            ),
            None,
            theme::ThemeMode::Dark,
            true,
            None,
        )
    }

    fn row(name: &str) -> HitRow {
        HitRow {
            name: name.to_owned(),
            path: r"C:\d".to_owned(),
            is_dir: false,
            size: None,
            modified_ms: None,
            created_ms: None,
        }
    }

    fn outcome(offset: u32, total: u64, names: &[&str]) -> crate::client::SearchOutcome {
        crate::client::SearchOutcome {
            offset,
            total,
            hits: names.iter().map(|n| row(n)).collect(),
            elapsed_us: 10,
        }
    }

    #[test]
    fn index_text_waits_for_status() {
        let app = test_app();
        assert_eq!(app.index_text(), None);
    }

    #[test]
    fn drop_row_removes_by_position_then_path() {
        let mut app = test_app();
        app.hits = vec![row("a.txt"), row("b.txt")];
        app.meta_asked = vec![true, false];
        app.total = 2;
        app.selected = Some(0);
        app.drop_row(0, r"C:\d\a.txt");
        assert_eq!(app.hits.len(), 1);
        assert_eq!(app.meta_asked, [false]);
        assert_eq!(app.total, 1);
        assert_eq!(app.selected, Some(0));
        // Unknown path: no-op.
        app.drop_row(0, r"C:\d\missing.txt");
        assert_eq!(app.hits.len(), 1);
    }

    #[test]
    fn a_page_appends_only_when_it_lines_up() {
        let mut app = test_app();
        app.search_seq = 3;
        app.apply_results(3, outcome(0, 5, &["a", "b"]));
        assert_eq!(app.hits.len(), 2);
        assert!(app.can_page());
        app.apply_results(3, outcome(2, 5, &["c", "d"]));
        assert_eq!(app.hits.len(), 4);
        assert_eq!(app.meta_asked.len(), 4);
        // A duplicate of the same page (offset no longer the end) is ignored.
        app.apply_results(3, outcome(2, 5, &["c", "d"]));
        assert_eq!(app.hits.len(), 4);
    }

    #[test]
    fn date_sorts_never_page() {
        let mut app = test_app();
        app.search_seq = 1;
        app.sort = Sort::ModifiedDesc;
        app.apply_results(1, outcome(0, 50_000, &["a"]));
        assert!(!app.can_page());
        assert!(app.truncation_note().is_some_and(|n| n.contains("by date")));
    }

    #[test]
    fn header_click_flips_and_dates_start_newest() {
        assert_eq!(
            header_click(Sort::NameAsc, Sort::NameAsc, Sort::NameDesc),
            Sort::NameDesc
        );
        assert_eq!(
            header_click(Sort::NameDesc, Sort::NameAsc, Sort::NameDesc),
            Sort::NameAsc
        );
        assert_eq!(
            header_click(Sort::NameAsc, Sort::PathAsc, Sort::PathDesc),
            Sort::PathAsc
        );
        assert_eq!(
            header_click(Sort::NameAsc, Sort::ModifiedAsc, Sort::ModifiedDesc),
            Sort::ModifiedDesc
        );
        assert_eq!(
            header_click(Sort::ModifiedDesc, Sort::ModifiedAsc, Sort::ModifiedDesc),
            Sort::ModifiedAsc
        );
    }

    #[test]
    fn column_rects_stay_inside_the_row_without_overlap() {
        for width in [480.0, 960.0, 2400.0] {
            let row = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, ROW_HEIGHT));
            let cols = column_rects(row, 0.42, 82.0, 132.0);
            for pair in cols.windows(2) {
                assert!(pair[0].right() <= pair[1].left(), "{width}: {cols:?}");
            }
            assert!(
                cols[3].right() <= row.right() - PAD + 0.01,
                "{width}: {cols:?}"
            );
            assert!(cols[0].left() >= row.left() + PAD);
        }
    }

    #[test]
    fn a_failed_date_sort_restores_the_shown_order() {
        let mut app = test_app();
        app.query = "x".to_owned();
        app.request_search();
        let seq = app.search_seq;
        app.apply_results(seq, outcome(0, 2, &["a", "b"]));
        app.set_sort(Sort::ModifiedDesc);
        assert!(app.searching() || app.pending_search.is_some());
        app.search_failed("Too many matches to sort by date".to_owned());
        assert_eq!(app.sort, Sort::NameAsc);
        assert_eq!(app.hits.len(), 2);
        assert!(app.pending_search.is_none());
    }

    #[test]
    fn compose_query_combines_quick_filters_and_modifiers() {
        assert_eq!(compose_query("", QuickFilter::All, false, false), "");
        assert_eq!(compose_query("", QuickFilter::Folders, false, false), "folder:");
        assert_eq!(
            compose_query("cargo", QuickFilter::Files, false, false),
            "file: cargo"
        );
        assert_eq!(
            compose_query("Main !Test", QuickFilter::All, true, false),
            "case:Main !case:Test"
        );
        assert_eq!(
            compose_query("^file_\\d+", QuickFilter::Code, true, true),
            format!("{} case:regex:^file_\\d+", QuickFilter::Code.query_prefix())
        );
    }

    #[test]
    fn volume_state_names_the_actual_mode() {
        let v = |live, enabled, monitor| VolumeStatus {
            letter: 'C',
            entries: 1,
            next_usn: 0,
            live,
            enabled,
            monitor,
        };
        assert_eq!(volume_state(&v(true, true, true)), "live");
        assert_eq!(volume_state(&v(false, true, true)), "offline");
        // A scan-only volume has no tail, but it is not "offline".
        assert_eq!(volume_state(&v(false, true, false)), "scan only");
        assert_eq!(volume_state(&v(true, false, true)), "hidden from search");
    }

    #[test]
    fn an_automatic_check_lights_only_the_dot() {
        let mut app = test_app();
        let r = update::Release { version: "9.9.9".into(), url: crate::release::releases_page() };
        app.update.checking = true;
        app.update_checked(update::Outcome::Available(r.clone()));
        assert!(app.update.dot);
        assert_eq!(app.update.dialog, None);
        assert_eq!(app.update.available, Some(r));
        assert!(!app.update.checking);
    }

    #[test]
    fn a_manual_check_opens_the_prompt_instead_of_the_dot() {
        let mut app = test_app();
        app.update.want_dialog = true;
        let r = update::Release { version: "9.9.9".into(), url: crate::release::releases_page() };
        app.update_checked(update::Outcome::Available(r));
        assert!(!app.update.dot);
        assert_eq!(app.update.dialog, Some(UpdateDialog::Available));
        app.update.want_dialog = true;
        app.update_checked(update::Outcome::UpToDate);
        assert_eq!(app.update.dialog, Some(UpdateDialog::UpToDate));
        assert_eq!(app.update.available, None);
    }

    #[test]
    fn a_failed_automatic_check_stays_quiet_and_keeps_the_release() {
        let mut app = test_app();
        let r = update::Release { version: "9.9.9".into(), url: crate::release::releases_page() };
        app.update_checked(update::Outcome::Available(r));
        app.update_checked(update::Outcome::Failed("offline".into()));
        assert_eq!(app.update.dialog, None);
        assert!(app.update.available.is_some());
        assert!(app.update.last.as_deref().is_some_and(|t| t.contains("offline")));
    }
}

//! The Setup and Uninstall windows: egui, with Floki's own palettes, fonts
//! and icon, and the theme the user chose in Floki (eframe storage
//! `floki-theme`, else the Windows setting). The work runs on a background
//! thread (`setup::execute_install` / `execute_uninstall`); the window
//! shows each step.

use crate::setup::{self, Options, Plan, Scope, SetupError};
use crate::{icon_art, theme};
use eframe::egui::{self, Align, Layout, Panel, RichText, ViewportCommand};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{mpsc, Arc, Mutex};

const WIDTH: f32 = 540.0;
const INSTALL_TITLE: &str = "Floki Setup";
const UNINSTALL_TITLE: &str = "Uninstall Floki";

/// `FLOKI_SETUP_GHOST=1`: see-through, click-through, never active.
fn ghost() -> bool {
    std::env::var("FLOKI_SETUP_GHOST").is_ok_and(|v| v == "1")
}

/// This thread's top-level window with `title`.
fn own_window(title: &str) -> Option<isize> {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetWindowTextW};
    struct Find {
        title: Vec<u16>,
        found: HWND,
    }
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        // SAFETY: `out` is the `&mut Find` given to EnumThreadWindows below.
        let find = unsafe { &mut *(out as *mut Find) };
        let mut buf = [0u16; 64];
        // SAFETY: the buffer length is passed.
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if buf[..n.max(0) as usize] == find.title[..] {
            find.found = hwnd;
            return 0;
        }
        1
    }
    let mut find = Find {
        title: title.encode_utf16().collect(),
        found: std::ptr::null_mut(),
    };
    // SAFETY: `each` writes only through the pointer to `find`, which
    // outlives the synchronous enumeration.
    unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(each), (&raw mut find) as LPARAM) };
    (!find.found.is_null()).then_some(find.found as isize)
}

/// See-through (alpha 1), click-through, no taskbar button: PrintWindow
/// still renders it for the UI tests.
fn make_ghost(title: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };
    let Some(hwnd) = own_window(title) else {
        return;
    };
    let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
    // SAFETY: a live window of this thread.
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32
            | WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOOLWINDOW;
        SetWindowLongW(hwnd, GWL_EXSTYLE, ex as i32);
        SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
    }
}

/// A folder picker on its own thread (it is modal and needs COM).
fn browse_folder(owner: Option<isize>, ctx: egui::Context) -> mpsc::Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED,
        };
        use windows_sys::Win32::UI::Shell::{
            SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
            BROWSEINFOW,
        };
        let title = setup::wide("Choose the folder for Floki");
        let mut path = [0u16; 1024];
        // SAFETY: COM for this thread; zeroed struct with buffers that outlive
        // the modal call; the returned item list is freed once.
        let picked = unsafe {
            CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            let mut bi: BROWSEINFOW = std::mem::zeroed();
            bi.hwndOwner = owner.unwrap_or(0) as _;
            bi.lpszTitle = title.as_ptr();
            bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            let list = SHBrowseForFolderW(&bi);
            let ok = !list.is_null() && SHGetPathFromIDListW(list, path.as_mut_ptr()) != 0;
            if !list.is_null() {
                CoTaskMemFree(list as *const _);
            }
            ok
        };
        let out = picked.then(|| {
            let n = path.iter().position(|&c| c == 0).unwrap_or(0);
            PathBuf::from(String::from_utf16_lossy(&path[..n]))
        });
        let _ = tx.send(out);
        ctx.request_repaint();
    });
    rx
}

/// Shared look: Floki's fonts and palettes, the user's theme.
fn style(cc: &eframe::CreationContext<'_>) {
    let mode = cc
        .storage
        .and_then(|s| s.get_string("floki-theme"))
        .map_or(theme::ThemeMode::System, |s| theme::ThemeMode::from_str(&s));
    theme::install_fonts(&cc.egui_ctx);
    theme::apply(&cc.egui_ctx, mode);
}

fn icon_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &icon_art::render(64));
    ctx.load_texture("floki-icon", img, egui::TextureOptions::LINEAR)
}

/// eframe restores the stored `window` geometry of the "Floki" storage even
/// with `persist_window: false` (that flag only stops the save), so Setup
/// would open at the size, position and maximized state of the main window.
/// This hook runs after the restore and the centering: it puts back the
/// fixed size and keeps the window centered on the same point.
fn own_geometry(mut vb: egui::ViewportBuilder, size: egui::Vec2) -> egui::ViewportBuilder {
    if let (Some(pos), Some(restored)) = (vb.position, vb.inner_size) {
        vb.position = Some(pos + (restored - size) / 2.0);
    }
    vb.with_inner_size(size)
        .with_maximized(false)
        .with_fullscreen(false)
}

/// Opens a window and returns the exit code the app leaves in `code`.
fn run_window(
    title: &'static str,
    height: f32,
    make: impl FnOnce(&eframe::CreationContext<'_>, Arc<AtomicI32>) -> Box<dyn eframe::App> + 'static,
) -> i32 {
    let code = Arc::new(AtomicI32::new(setup::EXIT_CANCELLED));
    let shown = !ghost();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([WIDTH, height])
            .with_resizable(false)
            .with_maximize_button(false)
            .with_active(shown)
            .with_taskbar(shown)
            .with_icon(Arc::new(egui::IconData {
                rgba: icon_art::render(64),
                width: 64,
                height: 64,
            })),
        // Floki's storage, read only: the theme. Nothing of Setup is saved.
        persist_window: false,
        centered: true,
        window_builder: Some(Box::new(move |vb| {
            own_geometry(vb, egui::vec2(WIDTH, height))
        })),
        ..Default::default()
    };
    let app_code = Arc::clone(&code);
    let result = eframe::run_native(
        "Floki",
        options,
        Box::new(move |cc| {
            style(cc);
            Ok(make(cc, app_code))
        }),
    );
    if let Err(e) = result {
        tracing::warn!("setup window: {e}");
        return setup::EXIT_FAILED;
    }
    code.load(Ordering::SeqCst)
}

/// Title row: the icon, a heading and one muted line.
fn header(ui: &mut egui::Ui, icon: &egui::TextureHandle, title: &str, sub: &str) {
    let p = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(44.0, 44.0)));
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.add_space(2.0);
            ui.label(RichText::new(title).family(theme::semibold()).size(20.0));
            ui.label(RichText::new(sub).color(p.muted));
        });
    });
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).family(theme::semibold()).size(15.0));
    ui.add_space(2.0);
}

fn caption(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().weak());
}

/// The accent button (Install, Uninstall, Close).
fn primary(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let p = theme::palette(ui.ctx());
    let b = egui::Button::new(RichText::new(text).color(p.base))
        .fill(p.lantern)
        .min_size(egui::vec2(96.0, 30.0));
    ui.add_enabled(enabled, b).clicked()
}

fn secondary(ui: &mut egui::Ui, text: &str) -> bool {
    ui.add(egui::Button::new(text).min_size(egui::vec2(84.0, 30.0)))
        .clicked()
}

/// A centred spinner with the current step.
fn working(ui: &mut egui::Ui, text: &str) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Spinner::new().size(28.0));
        ui.add_space(12.0);
        ui.label(text);
    });
}

fn panel_frame(p: theme::Palette) -> egui::Frame {
    egui::Frame::new().fill(p.base).inner_margin(egui::Margin {
        left: 24,
        right: 24,
        top: 20,
        bottom: 12,
    })
}

fn button_bar(p: theme::Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.raised)
        .inner_margin(egui::Margin::symmetric(24, 12))
}

enum Page {
    Form,
    Working,
    Done,
    Failed(String),
}

// ---------------------------------------------------------------- install

struct InstallApp {
    o: Options,
    plan: Plan,
    dir_text: String,
    /// The folder each scope suggests, to follow a scope change.
    dirs: [String; 2],
    elevated: bool,
    page: Page,
    status: Arc<Mutex<String>>,
    done: Option<mpsc::Receiver<Result<(), SetupError>>>,
    browse: Option<mpsc::Receiver<Option<PathBuf>>>,
    note: Option<String>,
    code: Arc<AtomicI32>,
    icon: egui::TextureHandle,
    ghost_pending: bool,
}

fn scope_index(s: Scope) -> usize {
    usize::from(s == Scope::AllUsers)
}

impl InstallApp {
    fn suggested(scope: Scope, plan: &Plan) -> String {
        if scope == plan.scope {
            return plan.dir.to_string_lossy().into_owned();
        }
        setup::installed_dir(scope)
            .unwrap_or_else(|| setup::default_dir(scope))
            .to_string_lossy()
            .into_owned()
    }

    fn set_scope(&mut self, scope: Scope) {
        let (now, before) = (scope_index(scope), scope_index(self.plan.scope));
        if now != before
            && setup::norm(Path::new(self.dir_text.trim()))
                == setup::norm(Path::new(&self.dirs[before]))
        {
            self.dir_text = self.dirs[now].clone();
        }
        self.plan.scope = scope;
    }

    fn start(&mut self, ctx: &egui::Context) {
        let dir = self
            .dir_text
            .trim()
            .trim_matches('"')
            .trim_end_matches('\\')
            .to_string();
        let path = PathBuf::from(&dir);
        if dir.is_empty() || !path.is_absolute() {
            self.note = Some("Type a full folder path, for example C:\\Tools\\Floki.".into());
            return;
        }
        self.plan.dir = path;
        self.note = None;
        self.page = Page::Working;
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = "Starting…".into();
        let (tx, rx) = mpsc::channel();
        self.done = Some(rx);
        let (plan, o, status, ctx) = (
            self.plan.clone(),
            self.o.clone(),
            Arc::clone(&self.status),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let say = |s: &str| {
                *status.lock().unwrap_or_else(|e| e.into_inner()) = s.to_string();
                ctx.request_repaint();
            };
            let _ = tx.send(setup::execute_install(&plan, &o, &say));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(Ok(picked)) = self.browse.as_ref().map(mpsc::Receiver::try_recv) {
            self.browse = None;
            if let Some(p) = picked {
                let p = if p
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case(setup::APP_NAME))
                {
                    p
                } else {
                    p.join(setup::APP_NAME)
                };
                self.dir_text = p.to_string_lossy().into_owned();
            }
        }
        let Some(Ok(result)) = self.done.as_ref().map(mpsc::Receiver::try_recv) else {
            return;
        };
        self.done = None;
        match result {
            Ok(()) => {
                self.code.store(setup::EXIT_OK, Ordering::SeqCst);
                if self.plan.launch {
                    setup::shell_open(&self.plan.dir.join("floki.exe"));
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                self.page = Page::Done;
            }
            Err(SetupError::Cancelled) => {
                self.page = Page::Form;
                self.note = Some(
                    "Administrator permission was declined. Choose \"Only me\", or try again."
                        .into(),
                );
            }
            Err(SetupError::Failed(e)) => {
                self.code.store(setup::EXIT_FAILED, Ordering::SeqCst);
                self.page = Page::Failed(e);
            }
        }
    }

    fn form(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        section(ui, "Install for");
        let mut scope = self.plan.scope;
        ui.radio_value(&mut scope, Scope::CurrentUser, "Only me");
        ui.horizontal(|ui| {
            ui.add_space(26.0);
            caption(ui, "No administrator permission needed.");
        });
        ui.radio_value(&mut scope, Scope::AllUsers, "All users of this PC");
        ui.horizontal(|ui| {
            ui.add_space(26.0);
            caption(
                ui,
                if self.elevated {
                    "Setup runs as administrator."
                } else {
                    "Asks for administrator permission."
                },
            );
        });
        if scope != self.plan.scope {
            self.set_scope(scope);
        }

        section(ui, "Folder");
        ui.horizontal(|ui| {
            let browse_w = 92.0;
            let edit = egui::TextEdit::singleline(&mut self.dir_text)
                .desired_width(ui.available_width() - browse_w - 8.0);
            ui.add(edit);
            if ui
                .add_enabled(
                    self.browse.is_none(),
                    egui::Button::new("Browse…").min_size(egui::vec2(browse_w, 26.0)),
                )
                .clicked()
            {
                self.browse = Some(browse_folder(own_window(INSTALL_TITLE), ui.ctx().clone()));
            }
        });

        section(ui, "Options");
        let t = &mut self.plan.tasks;
        ui.checkbox(&mut t.start_menu, "Start menu shortcut");
        ui.checkbox(&mut t.desktop, "Desktop shortcut");
        ui.checkbox(&mut t.path, "Add flk.exe to PATH (search from a terminal)");
        ui.checkbox(&mut self.plan.launch, "Start Floki when Setup finishes");
        if let Some(n) = &self.note {
            ui.add_space(8.0);
            ui.label(RichText::new(n).color(p.error));
        }
    }
}

impl eframe::App for InstallApp {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if std::mem::take(&mut self.ghost_pending) {
            make_ghost(INSTALL_TITLE);
        }
        self.poll(&ctx);
        let busy = matches!(self.page, Page::Working);
        if busy && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        let p = theme::palette(&ctx);
        Panel::bottom("setup-buttons")
            .frame(button_bar(p))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match &self.page {
                        Page::Form => {
                            if secondary(ui, "Cancel") {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                            let label = if self.plan.scope == Scope::AllUsers && !self.elevated {
                                "Install as administrator"
                            } else {
                                "Install"
                            };
                            if primary(ui, label, self.browse.is_none()) {
                                self.start(&ctx);
                            }
                        }
                        Page::Working => {
                            primary(ui, "Install", false);
                        }
                        Page::Done => {
                            if primary(ui, "Close", true) {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                        }
                        Page::Failed(_) => {
                            if secondary(ui, "Close") {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                            if primary(ui, "Back", true) {
                                self.page = Page::Form;
                            }
                        }
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(panel_frame(p))
            .show(ui, |ui| {
                let title = format!("Install Floki {}", crate::release::current());
                header(
                    ui,
                    &self.icon,
                    &title,
                    "Instant file-name search for NTFS and ReFS drives.",
                );
                ui.add_space(4.0);
                match &self.page {
                    Page::Form => self.form(ui),
                    Page::Working => {
                        let s = self
                            .status
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        working(ui, &s);
                    }
                    Page::Done => {
                        section(ui, "Floki is installed");
                        ui.label(self.plan.dir.to_string_lossy());
                        caption(
                            ui,
                            "Open it from the Start menu, or press Ctrl+Alt+Space after it starts.",
                        );
                    }
                    Page::Failed(e) => {
                        section(ui, "Setup could not finish");
                        ui.label(RichText::new(e).color(p.error));
                        caption(
                            ui,
                            "Nothing that worked before was removed. Go back to try again.",
                        );
                    }
                }
            });
    }
}

/// The Setup window. Returns the exit code.
pub fn run_install(o: Options, plan: Plan) -> i32 {
    let dirs = [
        InstallApp::suggested(Scope::CurrentUser, &plan),
        InstallApp::suggested(Scope::AllUsers, &plan),
    ];
    // Fits the form with the launch box and one error line above the buttons.
    let height = 590.0;
    run_window(INSTALL_TITLE, height, move |cc, code| {
        Box::new(InstallApp {
            dir_text: plan.dir.to_string_lossy().into_owned(),
            o,
            plan,
            dirs,
            elevated: setup::is_elevated(),
            page: Page::Form,
            status: Arc::new(Mutex::new(String::new())),
            done: None,
            browse: None,
            note: None,
            code,
            icon: icon_texture(&cc.egui_ctx),
            ghost_pending: ghost(),
        })
    })
}

// ---------------------------------------------------------------- uninstall

struct UninstallApp {
    o: Options,
    scope: Scope,
    dir: PathBuf,
    page: Page,
    done: Option<mpsc::Receiver<Result<(), SetupError>>>,
    note: Option<String>,
    code: Arc<AtomicI32>,
    icon: egui::TextureHandle,
    ghost_pending: bool,
}

impl UninstallApp {
    fn start(&mut self, ctx: &egui::Context) {
        self.page = Page::Working;
        self.note = None;
        let (tx, rx) = mpsc::channel();
        self.done = Some(rx);
        let (scope, dir, o, ctx) = (self.scope, self.dir.clone(), self.o.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(setup::execute_uninstall(scope, &dir, &o));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        let Some(Ok(result)) = self.done.as_ref().map(mpsc::Receiver::try_recv) else {
            return;
        };
        self.done = None;
        match result {
            Ok(()) => {
                self.code.store(setup::EXIT_OK, Ordering::SeqCst);
                self.page = Page::Done;
            }
            Err(SetupError::Cancelled) => {
                self.page = Page::Form;
                self.note =
                    Some("Administrator permission was declined. Nothing was removed.".into());
            }
            Err(SetupError::Failed(e)) => {
                self.code.store(setup::EXIT_FAILED, Ordering::SeqCst);
                self.page = Page::Failed(e);
            }
        }
    }
}

impl eframe::App for UninstallApp {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if std::mem::take(&mut self.ghost_pending) {
            make_ghost(UNINSTALL_TITLE);
        }
        self.poll();
        if matches!(self.page, Page::Working) && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        let p = theme::palette(&ctx);
        Panel::bottom("uninstall-buttons")
            .frame(button_bar(p))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match &self.page {
                        Page::Form => {
                            if secondary(ui, "Cancel") {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                            if primary(ui, "Uninstall", true) {
                                self.start(&ctx);
                            }
                        }
                        Page::Working => {
                            primary(ui, "Uninstall", false);
                        }
                        Page::Done | Page::Failed(_) => {
                            if primary(ui, "Close", true) {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                        }
                    }
                });
            });
        egui::CentralPanel::default().frame(panel_frame(p)).show(ui, |ui| {
            header(ui, &self.icon, "Uninstall Floki", &format!("Floki {}", crate::release::current()));
            ui.add_space(4.0);
            match &self.page {
                Page::Form => {
                    section(ui, "Floki will be removed from");
                    ui.label(self.dir.to_string_lossy());
                    ui.add_space(6.0);
                    caption(ui, "The programs, the shortcuts, the PATH entry and the Add or Remove Programs entry go.");
                    caption(ui, "Your index and settings stay on this PC.");
                    if self.scope == Scope::AllUsers && !setup::is_elevated() {
                        caption(ui, "This install is for all users: Windows asks for administrator permission.");
                    }
                    if let Some(n) = &self.note {
                        ui.add_space(8.0);
                        ui.label(RichText::new(n).color(p.error));
                    }
                }
                Page::Working => working(ui, "Removing Floki…"),
                Page::Done => {
                    section(ui, "Floki was removed");
                    caption(ui, "Thank you for using Floki.");
                }
                Page::Failed(e) => {
                    section(ui, "Uninstall could not finish");
                    ui.label(RichText::new(e).color(p.error));
                }
            }
        });
    }
}

/// The Uninstall window. Returns the exit code.
pub fn run_uninstall(o: Options, scope: Scope, dir: PathBuf) -> i32 {
    run_window(UNINSTALL_TITLE, 330.0, move |cc, code| {
        Box::new(UninstallApp {
            o,
            scope,
            dir,
            page: Page::Form,
            done: None,
            note: None,
            code,
            icon: icon_texture(&cc.egui_ctx),
            ghost_pending: ghost(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_main_window_geometry_never_sizes_setup() {
        // What eframe builds from the main window's stored geometry:
        // 976x679 centered at (472, 200), maximized.
        let restored = egui::ViewportBuilder::default()
            .with_inner_size([976.0, 679.0])
            .with_position([472.0, 200.0])
            .with_maximized(true);
        let vb = own_geometry(restored, egui::vec2(WIDTH, 440.0));
        assert_eq!(vb.inner_size, Some(egui::vec2(WIDTH, 440.0)));
        assert_eq!(vb.maximized, Some(false));
        assert_eq!(vb.fullscreen, Some(false));
        // Same center: (472 + 976/2, 200 + 679/2).
        let center = vb.position.unwrap() + egui::vec2(WIDTH, 440.0) / 2.0;
        assert_eq!(center, egui::pos2(960.0, 539.5));
    }
}

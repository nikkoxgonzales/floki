//! Visual tokens, fonts, painted row icons, and match-highlight text jobs.
//!
//! One accent, Lantern amber, carries everything that means "this is what
//! you're looking for": matched characters, the selection edge, focus,
//! links. Everything else is neutral slate (dark) or paper (light). Text is
//! Segoe UI, Windows' own face, loaded from `C:\Windows\Fonts` (egui's
//! bundled Ubuntu Light read as foreign on Windows); egui's fonts stay as
//! fallbacks.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, CornerRadius, Stroke, TextStyle};

use crate::model::IconKind;

/// Colors for one theme variant. Read the active one with [`palette`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window background.
    pub base: Color32,
    /// Raised areas: header row, status line, popups, inputs.
    pub raised: Color32,
    /// Hover and selected-row band.
    pub band: Color32,
    /// Hairlines between regions.
    pub rule: Color32,
    /// Outline of controls (checkboxes, buttons, fields).
    pub edge: Color32,
    pub text: Color32,
    /// Paths, captions, counts.
    pub muted: Color32,
    /// The single accent (matches, selection edge, focus, links).
    pub lantern: Color32,
    /// Matched-character text color inside names.
    pub match_fg: Color32,
    /// Matched-character background (transparent in dark mode).
    pub match_bg: Color32,
    /// Error text.
    pub error: Color32,
}

pub const DARK: Palette = Palette {
    base: Color32::from_rgb(0x15, 0x15, 0x17),
    raised: Color32::from_rgb(0x23, 0x23, 0x24),
    band: Color32::from_rgb(0x2c, 0x2c, 0x2e),
    rule: Color32::from_rgb(0x31, 0x31, 0x33),
    edge: Color32::from_rgb(0x3c, 0x3d, 0x41),
    text: Color32::from_rgb(0xf9, 0xfa, 0xfb),
    muted: Color32::from_rgb(0xad, 0xb2, 0xb8),
    lantern: Color32::from_rgb(0x6e, 0xa0, 0xff),
    match_fg: Color32::from_rgb(0x6e, 0xa0, 0xff),
    match_bg: Color32::TRANSPARENT,
    error: Color32::from_rgb(0xf2, 0x5a, 0x5a),
};

pub const LIGHT: Palette = Palette {
    base: Color32::from_rgb(0xee, 0xf2, 0xf7),
    raised: Color32::from_rgb(0xff, 0xff, 0xff),
    band: Color32::from_rgb(0xe3, 0xe9, 0xf2),
    rule: Color32::from_rgb(0xd9, 0xe0, 0xe9),
    edge: Color32::from_rgb(0xd5, 0xdd, 0xe8),
    text: Color32::from_rgb(0x0f, 0x11, 0x15),
    muted: Color32::from_rgb(0x5f, 0x6a, 0x76),
    lantern: Color32::from_rgb(0x2f, 0x5f, 0xcc),
    match_fg: Color32::from_rgb(0x2f, 0x5f, 0xcc),
    match_bg: Color32::from_rgb(0xe4, 0xed, 0xfd),
    error: Color32::from_rgb(0xc0, 0x26, 0x26),
};

/// Soft accent surface for active controls and selection tints.
#[must_use]
pub fn accent_soft(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(0x25, 0x33, 0x4d) } else { Color32::from_rgb(0xe4, 0xed, 0xfd) }
}

/// Soft success surface for live status badges.
#[must_use]
pub fn success_soft(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(0x1e, 0x36, 0x29) } else { Color32::from_rgb(0xe6, 0xfa, 0xed) }
}

/// Recessed code / sidebar surface.
#[must_use]
pub fn code_bg(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(0x1b, 0x1b, 0x1c) } else { Color32::from_rgb(0xf3, 0xf6, 0xfa) }
}
/// Palette of the theme egui is currently showing.
#[must_use]
pub fn palette(ctx: &egui::Context) -> Palette {
    if ctx.theme() == egui::Theme::Dark {
        DARK
    } else {
        LIGHT
    }
}

/// Query-line text size.
pub const QUERY_SIZE: f32 = 16.0;
/// Body text size (rows, settings).
pub const BODY_SIZE: f32 = 14.0;
/// Captions, header row, status line.
pub const SMALL_SIZE: f32 = 12.0;

/// Font family for the semibold face (query line only).
pub fn semibold() -> egui::FontFamily {
    egui::FontFamily::Name("semibold".into())
}

/// Theme choice persisted via eframe storage (`"floki-theme"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    Dark,
    Light,
    #[default]
    System,
}

impl ThemeMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
            ThemeMode::System => "system",
        }
    }

    #[must_use]
    pub fn from_str(s: &str) -> Self {
        match s {
            "dark" => ThemeMode::Dark,
            "light" => ThemeMode::Light,
            _ => ThemeMode::System,
        }
    }

    /// Menu / Settings label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
            ThemeMode::System => "Same as Windows",
        }
    }
}

/// Load Segoe UI (regular + semibold) from the Windows font folder ahead of
/// egui's bundled fonts. Missing files keep egui's defaults.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::env::var_os("WINDIR")
        .map_or_else(|| std::path::PathBuf::from(r"C:\Windows"), Into::into)
        .join("Fonts");
    let load = |file: &str| std::fs::read(dir.join(file)).ok();
    if let Some(bytes) = load("segoeui.ttf") {
        fonts
            .font_data
            .insert("segoe".into(), egui::FontData::from_owned(bytes).into());
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "segoe".into());
        }
    }
    let mut bold = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(bytes) = load("seguisb.ttf") {
        fonts
            .font_data
            .insert("segoe-sb".into(), egui::FontData::from_owned(bytes).into());
        bold.insert(0, "segoe-sb".into());
    }
    fonts.families.insert(semibold(), bold);
    ctx.set_fonts(fonts);
}

/// egui visuals for one palette: flat, 4 px corners, hairline borders, no
/// shadows; selection and focus in Lantern.
#[must_use]
pub fn visuals(p: Palette, dark: bool) -> egui::Visuals {
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.dark_mode = dark;
    v.panel_fill = p.base;
    v.window_fill = p.raised;
    v.extreme_bg_color = p.raised;
    v.faint_bg_color = p.raised;
    v.code_bg_color = p.raised;
    v.text_edit_bg_color = Some(p.raised);
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.muted);
    v.hyperlink_color = p.lantern;
    v.error_fg_color = p.error;
    v.warn_fg_color = p.lantern;
    v.selection = egui::style::Selection {
        bg_fill: p.lantern.gamma_multiply(0.35),
        stroke: Stroke::new(1.5, p.lantern),
    };
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.window_stroke = Stroke::new(1.0, p.rule);
    let fills = [
        (&mut v.widgets.noninteractive, p.base),
        (&mut v.widgets.inactive, p.raised),
        (&mut v.widgets.hovered, p.band),
        (&mut v.widgets.active, p.band),
        (&mut v.widgets.open, p.band),
    ];
    for (w, fill) in fills {
        w.corner_radius = CornerRadius::same(4);
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.fg_stroke = Stroke::new(1.0, p.text);
        w.bg_stroke = Stroke::NONE;
        w.expansion = 0.0;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.rule);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.muted);
    // Checkbox/radio interiors use `bg_fill`, buttons `weak_bg_fill`: the
    // boxes get the band so they read on raised window backgrounds.
    v.widgets.inactive.bg_fill = p.band;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.edge);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.muted);
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.lantern);
    v
}

/// Install both variants, the type scale, and select the active one.
pub fn apply(ctx: &egui::Context, mode: ThemeMode) {
    ctx.set_visuals_of(egui::Theme::Dark, visuals(DARK, true));
    ctx.set_visuals_of(egui::Theme::Light, visuals(LIGHT, false));
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            let sizes = [
                (TextStyle::Body, BODY_SIZE),
                (TextStyle::Button, BODY_SIZE),
                (TextStyle::Small, SMALL_SIZE),
                (TextStyle::Heading, 18.0),
            ];
            for (text_style, size) in sizes {
                style
                    .text_styles
                    .insert(text_style, egui::FontId::proportional(size));
            }
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 4.0);
            style.spacing.menu_margin = egui::Margin::same(6);
            style.spacing.interact_size.y = 26.0;
        });
    }
    ctx.set_theme(match mode {
        ThemeMode::Dark => egui::ThemePreference::Dark,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::System => egui::ThemePreference::System,
    });
}

/// Subtle live-status green tuned for dark and light backgrounds.
#[must_use]
pub fn live_green(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(0x34, 0xd3, 0x99)
    } else {
        Color32::from_rgb(0x04, 0x78, 0x57)
    }
}

/// Category-tinted icon color for a file/folder kind.
#[must_use]
pub fn icon_color(kind: IconKind, p: Palette, dark: bool) -> Color32 {
    match kind {
        IconKind::Folder => {
            if dark {
                Color32::from_rgb(0xe8, 0xb0, 0x4b)
            } else {
                Color32::from_rgb(0xc2, 0x7d, 0x0e)
            }
        }
        IconKind::Document => {
            if dark {
                Color32::from_rgb(0x6c, 0xb6, 0xff)
            } else {
                Color32::from_rgb(0x1f, 0x6f, 0xc4)
            }
        }
        IconKind::Image => {
            if dark {
                Color32::from_rgb(0xf4, 0x70, 0x67)
            } else {
                Color32::from_rgb(0xc7, 0x3e, 0x3a)
            }
        }
        IconKind::Executable => live_green(dark),
        IconKind::Archive => {
            if dark {
                Color32::from_rgb(0xb0, 0x83, 0xf0)
            } else {
                Color32::from_rgb(0x76, 0x43, 0xc4)
            }
        }
        IconKind::File => p.muted,
    }
}

/// Paint the 14 px row icon for `kind` centred in `rect`: a filled folder,
/// or an outlined page with a folded corner and subtle category mark.
pub fn paint_icon(painter: &egui::Painter, rect: egui::Rect, kind: IconKind, color: Color32) {
    let c = rect.center();
    if kind == IconKind::Folder {
        let body = egui::Rect::from_center_size(c + egui::vec2(0.0, 1.0), egui::vec2(14.0, 9.5));
        let tab = egui::Rect::from_min_size(body.min - egui::vec2(0.0, 2.5), egui::vec2(6.0, 3.0));
        painter.rect_filled(tab, CornerRadius::same(1), color);
        painter.rect_filled(body, CornerRadius::same(2), color);
        return;
    }
    let w = 10.5;
    let h = 13.0;
    let fold = 3.5;
    let min = c - egui::vec2(w / 2.0, h / 2.0);
    let pts = vec![
        min,
        min + egui::vec2(w - fold, 0.0),
        min + egui::vec2(w, fold),
        min + egui::vec2(w, h),
        min + egui::vec2(0.0, h),
    ];
    let stroke = Stroke::new(1.25, color);
    painter.add(egui::Shape::closed_line(pts, stroke));
    painter.line_segment(
        [
            min + egui::vec2(w - fold, 0.0),
            min + egui::vec2(w - fold, fold),
        ],
        stroke,
    );
    painter.line_segment(
        [min + egui::vec2(w - fold, fold), min + egui::vec2(w, fold)],
        stroke,
    );
    // Category-specific interior mark for fast visual scanning.
    match kind {
        IconKind::Document => {
            let y1 = min.y + 7.0;
            let y2 = min.y + 9.5;
            painter.line_segment([egui::pos2(min.x + 2.5, y1), egui::pos2(min.x + 8.0, y1)], Stroke::new(1.1, color));
            painter.line_segment([egui::pos2(min.x + 2.5, y2), egui::pos2(min.x + 6.5, y2)], Stroke::new(1.1, color));
        }
        IconKind::Image => {
            painter.circle_filled(egui::pos2(min.x + 3.5, min.y + 6.5), 1.3, color);
            painter.line_segment([egui::pos2(min.x + 2.0, min.y + 11.0), egui::pos2(min.x + 5.5, min.y + 8.0)], Stroke::new(1.1, color));
            painter.line_segment([egui::pos2(min.x + 5.5, min.y + 8.0), egui::pos2(min.x + 8.5, min.y + 11.0)], Stroke::new(1.1, color));
        }
        IconKind::Executable => {
            painter.line_segment([egui::pos2(min.x + 2.8, min.y + 6.5), egui::pos2(min.x + 5.2, min.y + 8.5)], Stroke::new(1.2, color));
            painter.line_segment([egui::pos2(min.x + 5.2, min.y + 8.5), egui::pos2(min.x + 2.8, min.y + 10.5)], Stroke::new(1.2, color));
        }
        IconKind::Archive => {
            for dy in [5.5, 7.8, 10.1] {
                painter.line_segment([egui::pos2(min.x + 3.5, min.y + dy), egui::pos2(min.x + 6.5, min.y + dy)], Stroke::new(1.2, color));
            }
        }
        _ => {}
    }
}

/// Paint a sidebar-preview toggle icon centred in `rect`.
pub fn paint_preview_icon(painter: &egui::Painter, rect: egui::Rect, color: Color32, active: bool) {
    let box_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 11.0));
    let stroke = Stroke::new(1.3, color);
    painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
    let split_x = box_rect.right() - 5.0;
    if active {
        let pane = egui::Rect::from_min_max(egui::pos2(split_x, box_rect.top()), box_rect.max);
        painter.rect_filled(pane, CornerRadius::same(1), color.gamma_multiply(0.35));
    }
    painter.line_segment([egui::pos2(split_x, box_rect.top()), egui::pos2(split_x, box_rect.bottom())], stroke);
}

/// Paint a crisp vector magnifying-glass icon centred in `rect`.
pub fn paint_search_icon(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let c = rect.center() - egui::vec2(1.5, 1.5);
    let r = 6.0;
    let stroke = Stroke::new(1.75, color);
    painter.circle_stroke(c, r, stroke);
    let start = c + egui::vec2(r * 0.72, r * 0.72);
    let end = start + egui::vec2(4.2, 4.2);
    painter.line_segment([start, end], stroke);
}

/// Name text with matched substrings lit in the accent.
pub fn highlight_job(name: &str, ranges: &[(usize, usize)], p: Palette, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let base_fmt = TextFormat {
        font_id: egui::FontId::proportional(size),
        color: p.text,
        ..Default::default()
    };
    let hit_fmt = TextFormat {
        font_id: egui::FontId::new(size, semibold()),
        color: p.match_fg,
        background: p.match_bg,
        ..Default::default()
    };
    let mut pos = 0;
    for &(s, e) in ranges {
        if s > name.len() || e > name.len() || s >= e || s < pos {
            continue;
        }
        if !name.is_char_boundary(s) || !name.is_char_boundary(e) {
            continue;
        }
        if s > pos {
            job.append(&name[pos..s], 0.0, base_fmt.clone());
        }
        job.append(&name[s..e], 0.0, hit_fmt.clone());
        pos = e;
    }
    if pos < name.len() {
        job.append(&name[pos..], 0.0, base_fmt);
    } else if pos == 0 {
        job.append(name, 0.0, base_fmt);
    }
    job
}

/// Extension-aware category color for file/folder icons.
#[must_use]
pub fn icon_color_for_name(is_dir: bool, name: &str, p: Palette, dark: bool) -> Color32 {
    if is_dir { return icon_color(IconKind::Folder, p, dark); }
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "txt" | "rtf" => if dark { Color32::from_rgb(0xfb, 0xbf, 0x24) } else { Color32::from_rgb(0xc2, 0x7d, 0x0e) },
        "rs" => if dark { Color32::from_rgb(0xfb, 0x92, 0x3c) } else { Color32::from_rgb(0xc2, 0x41, 0x0c) },
        "md" | "mdx" => if dark { Color32::from_rgb(0x9a, 0x8c, 0xf7) } else { Color32::from_rgb(0x43, 0x38, 0xca) },
        "toml" | "json" | "yaml" | "yml" | "xml" | "ini" | "cfg" => if dark { Color32::from_rgb(0x6e, 0xa0, 0xff) } else { Color32::from_rgb(0x2f, 0x5f, 0xcc) },
        "exe" | "dll" | "msi" | "bat" | "cmd" | "ps1" | "sh" => live_green(dark),
        "log" => p.muted,
        _ => icon_color(crate::model::icon_kind(false, name), p, dark),
    }
}

/// Paint a larger 26 px document/folder icon for the preview header card.
pub fn paint_large_icon(painter: &egui::Painter, rect: egui::Rect, kind: IconKind, color: Color32) {
    let c = rect.center();
    if kind == IconKind::Folder {
        let body = egui::Rect::from_center_size(c + egui::vec2(0.0, 2.0), egui::vec2(24.0, 16.5));
        let tab = egui::Rect::from_min_size(body.min - egui::vec2(0.0, 4.0), egui::vec2(10.0, 5.0));
        painter.rect_filled(tab, CornerRadius::same(2), color);
        painter.rect_filled(body, CornerRadius::same(2), color);
        return;
    }
    let w = 18.0; let h = 23.0; let fold = 6.0;
    let min = c - egui::vec2(w / 2.0, h / 2.0);
    let pts = vec![min, min + egui::vec2(w - fold, 0.0), min + egui::vec2(w, fold), min + egui::vec2(w, h), min + egui::vec2(0.0, h)];
    let stroke = Stroke::new(1.5, color);
    painter.add(egui::Shape::closed_line(pts, stroke));
    painter.line_segment([min + egui::vec2(w - fold, 0.0), min + egui::vec2(w - fold, fold)], stroke);
    painter.line_segment([min + egui::vec2(w - fold, fold), min + egui::vec2(w, fold)], stroke);
    for (dy, len) in [(11.5, 10.0), (15.5, 10.0), (19.0, 6.5)] {
        painter.line_segment([egui::pos2(min.x + 4.0, min.y + dy), egui::pos2(min.x + 4.0 + len, min.y + dy)], Stroke::new(1.25, color.gamma_multiply(0.8)));
    }
}

/// Paint a 12 px quick-filter mini-icon (0=All, 1=Files, 2=Folders, 3=Docs, 4=Code, 5=Media).
pub fn paint_filter_icon(painter: &egui::Painter, rect: egui::Rect, idx: usize, color: Color32) {
    let c = rect.center();
    let s = Stroke::new(1.25, color);
    match idx {
        0 => { painter.circle_stroke(c, 5.0, s); painter.circle_filled(c, 1.5, color); }
        1 => { let r = egui::Rect::from_center_size(c, egui::vec2(8.5, 10.5)); painter.rect_stroke(r, CornerRadius::same(1), s, egui::StrokeKind::Middle); }
        2 => {
            let body = egui::Rect::from_center_size(c + egui::vec2(0.0, 1.0), egui::vec2(11.0, 7.5));
            let tab = egui::Rect::from_min_size(body.min - egui::vec2(0.0, 2.0), egui::vec2(4.5, 2.5));
            painter.rect_stroke(tab, CornerRadius::same(1), s, egui::StrokeKind::Middle);
            painter.rect_stroke(body, CornerRadius::same(1), s, egui::StrokeKind::Middle);
        }
        3 => {
            let r = egui::Rect::from_center_size(c, egui::vec2(8.5, 10.5));
            painter.rect_stroke(r, CornerRadius::same(1), s, egui::StrokeKind::Middle);
            painter.line_segment([egui::pos2(r.left() + 2.0, c.y - 1.5), egui::pos2(r.right() - 2.0, c.y - 1.5)], Stroke::new(1.0, color));
            painter.line_segment([egui::pos2(r.left() + 2.0, c.y + 1.5), egui::pos2(r.right() - 3.0, c.y + 1.5)], Stroke::new(1.0, color));
        }
        4 => {
            painter.line_segment([c + egui::vec2(-2.2, -3.0), c + egui::vec2(-5.2, 0.0)], s);
            painter.line_segment([c + egui::vec2(-5.2, 0.0), c + egui::vec2(-2.2, 3.0)], s);
            painter.line_segment([c + egui::vec2(2.2, -3.0), c + egui::vec2(5.2, 0.0)], s);
            painter.line_segment([c + egui::vec2(5.2, 0.0), c + egui::vec2(2.2, 3.0)], s);
        }
        _ => {
            let r = egui::Rect::from_center_size(c, egui::vec2(11.0, 8.5));
            painter.rect_stroke(r, CornerRadius::same(2), s, egui::StrokeKind::Middle);
            let tri = vec![c + egui::vec2(-1.8, -2.3), c + egui::vec2(2.6, 0.0), c + egui::vec2(-1.8, 2.3)];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
    }
}

/// Paint a crisp 3-bar sliders icon centred in `rect`.
pub fn paint_sliders_icon(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let c = rect.center();
    let s = Stroke::new(1.25, color);
    for (dy, kx) in [(-4.0, -2.5), (0.0, 2.5), (4.0, -1.0)] {
        let y = c.y + dy;
        painter.line_segment([egui::pos2(c.x - 6.0, y), egui::pos2(c.x + 6.0, y)], s);
        painter.circle_filled(egui::pos2(c.x + kx, y), 1.8, color);
    }
}

/// Paint a 12 px preview action icon (0=Open File, 1=Open Folder, 2=Copy Path).
pub fn paint_action_icon(painter: &egui::Painter, rect: egui::Rect, idx: usize, color: Color32) {
    let c = rect.center();
    let s = Stroke::new(1.2, color);
    match idx {
        0 => {
            let r = egui::Rect::from_center_size(c + egui::vec2(-0.5, 0.5), egui::vec2(9.0, 9.0));
            painter.rect_stroke(r, CornerRadius::same(1), s, egui::StrokeKind::Middle);
            painter.line_segment([c + egui::vec2(-0.5, 0.5), c + egui::vec2(4.5, -4.5)], s);
            painter.line_segment([c + egui::vec2(1.5, -4.5), c + egui::vec2(4.5, -4.5)], s);
            painter.line_segment([c + egui::vec2(4.5, -4.5), c + egui::vec2(4.5, -1.5)], s);
        }
        1 => paint_filter_icon(painter, rect, 2, color),
        _ => {
            let back = egui::Rect::from_center_size(c + egui::vec2(-1.5, -1.5), egui::vec2(7.0, 8.5));
            let front = egui::Rect::from_center_size(c + egui::vec2(1.5, 1.5), egui::vec2(7.0, 8.5));
            painter.rect_stroke(back, CornerRadius::same(1), s, egui::StrokeKind::Middle);
            painter.rect_stroke(front, CornerRadius::same(1), s, egui::StrokeKind::Middle);
        }
    }
}

/// Format a Windows folder path as crisp breadcrumbs with muted ancestors and brighter leaf.
#[must_use]
pub fn breadcrumb_job(path: &str, p: Palette, size: f32, max_w: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let trimmed = path.trim_end_matches('\\');
    let parts: Vec<&str> = trimmed.split('\\').filter(|s| !s.is_empty()).collect();
    let display: &[&str] = if parts.len() > 1 && parts[0].ends_with(':') { &parts[1..] } else { &parts[..] };
    let muted_fmt = TextFormat { font_id: egui::FontId::proportional(size), color: p.muted, ..Default::default() };
    let sep_fmt = TextFormat { font_id: egui::FontId::proportional(size), color: p.edge, ..Default::default() };
    let leaf_fmt = TextFormat { font_id: egui::FontId::proportional(size), color: p.text.lerp_to_gamma(p.muted, 0.2), ..Default::default() };
    if display.is_empty() {
        job.append(path, 0.0, muted_fmt);
    } else {
        let last = display.len() - 1;
        for (i, seg) in display.iter().enumerate() {
            if i > 0 { job.append("  \u{203A}  ", 0.0, sep_fmt.clone()); }
            job.append(seg, 0.0, if i == last { leaf_fmt.clone() } else { muted_fmt.clone() });
        }
    }
    if max_w > 0.0 { job.wrap = egui::text::TextWrapping::truncate_at_width(max_w); }
    job
}

/// Lightweight monospace syntax-tinted LayoutJob for text/code previews.
#[must_use]
pub fn syntax_preview_job(text: &str, p: Palette, dark: bool, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let font = egui::FontId::monospace(size);
    let base_fmt = TextFormat { font_id: font.clone(), color: p.text, ..Default::default() };
    let comment_fmt = TextFormat { font_id: font.clone(), color: p.muted, ..Default::default() };
    let accent_fmt = TextFormat { font_id: font.clone(), color: if dark { Color32::from_rgb(0xff, 0xa9, 0x4d) } else { Color32::from_rgb(0xe8, 0x59, 0x0c) }, ..Default::default() };
    let string_fmt = TextFormat { font_id: font.clone(), color: if dark { Color32::from_rgb(0x69, 0xdb, 0x7c) } else { Color32::from_rgb(0x2f, 0x9e, 0x44) }, ..Default::default() };
    let key_fmt = TextFormat { font_id: font, color: if dark { Color32::from_rgb(0x4d, 0xab, 0xf7) } else { Color32::from_rgb(0x1c, 0x7e, 0xd6) }, ..Default::default() };
    for (line_idx, line) in text.lines().enumerate() {
        if line_idx > 0 { job.append("\n", 0.0, base_fmt.clone()); }
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with("--") {
            job.append(line, 0.0, comment_fmt.clone());
        } else if trimmed.starts_with('[') && trimmed.ends_with(']') {
            job.append(line, 0.0, accent_fmt.clone());
        } else if let Some((lhs, rhs)) = line.split_once('=') {
            job.append(lhs, 0.0, key_fmt.clone());
            job.append("=", 0.0, comment_fmt.clone());
            let rtrim = rhs.trim();
            if (rtrim.starts_with('"') && rtrim.ends_with('"')) || (rtrim.starts_with('\'') && rtrim.ends_with('\'')) {
                job.append(rhs, 0.0, string_fmt.clone());
            } else {
                job.append(rhs, 0.0, accent_fmt.clone());
            }
        } else {
            job.append(line, 0.0, base_fmt.clone());
        }
    }
    job
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_mode_round_trips() {
        assert_eq!(ThemeMode::from_str("dark"), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_str("light"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_str("system"), ThemeMode::System);
        assert_eq!(ThemeMode::from_str("bogus"), ThemeMode::System);
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            assert_eq!(ThemeMode::from_str(mode.as_str()), mode);
        }
        assert_eq!(ThemeMode::default(), ThemeMode::System);
    }

    #[test]
    fn visuals_use_the_palette_and_one_accent() {
        for (p, dark) in [(DARK, true), (LIGHT, false)] {
            let v = visuals(p, dark);
            assert_eq!(v.dark_mode, dark);
            assert_eq!(v.panel_fill, p.base);
            assert_eq!(v.hyperlink_color, p.lantern);
            assert_eq!(v.selection.stroke.color, p.lantern);
            assert_eq!(v.window_shadow, egui::Shadow::NONE);
            assert_eq!(v.override_text_color, Some(p.text));
        }
    }

    /// Text and muted text stay readable on the background (WCAG AA 4.5:1
    /// for body text) in both themes.
    #[test]
    fn text_contrast_meets_aa() {
        fn lum(c: Color32) -> f64 {
            let ch = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
        }
        let ratio = |a: Color32, b: Color32| {
            let (x, y) = (lum(a), lum(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        };
        for p in [DARK, LIGHT] {
            assert!(ratio(p.text, p.base) >= 4.5);
            assert!(
                ratio(p.muted, p.base) >= 4.5,
                "{:?}",
                ratio(p.muted, p.base)
            );
            assert!(ratio(p.text, p.band) >= 4.5);
        }
    }

    #[test]
    fn highlight_job_covers_the_whole_name() {
        let job = highlight_job("FlokiDesign", &[(0, 3)], DARK, 14.0);
        assert_eq!(job.text, "FlokiDesign");
        assert_eq!(job.sections.len(), 2);
        assert_eq!(job.sections[0].format.color, DARK.lantern);
        let plain = highlight_job("abc", &[], DARK, 14.0);
        assert_eq!(plain.text, "abc");
        assert_eq!(plain.sections.len(), 1);
    }
}

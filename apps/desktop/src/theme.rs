use eframe::egui::{self, Color32, FontFamily, FontId, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(245, 248, 251);
pub const PANEL: Color32 = Color32::WHITE;
pub const INK: Color32 = Color32::from_rgb(35, 49, 68);
pub const MUTED: Color32 = Color32::from_rgb(88, 106, 126);
pub const LINE: Color32 = Color32::from_rgb(220, 228, 237);
pub const ACCENT: Color32 = Color32::from_rgb(46, 96, 151);
pub const SOFT: Color32 = Color32::from_rgb(230, 241, 253);
pub const NAV: Color32 = Color32::from_rgb(240, 245, 251);
pub const HOVER_LINE: Color32 = Color32::from_rgb(149, 183, 218);
pub const AMBER: Color32 = Color32::from_rgb(137, 86, 27);
pub const DANGER: Color32 = Color32::from_rgb(170, 53, 70);

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

fn load_font(fonts: &mut egui::FontDefinitions, name: &str, path: &str, index: u32) -> bool {
    if let Ok(data) = std::fs::read(path) {
        let mut font = egui::FontData::from_owned(data);
        font.index = index;
        fonts.font_data.insert(name.into(), font);
        true
    } else {
        false
    }
}

pub fn setup(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    let mut fonts = egui::FontDefinitions::default();
    let mut regular = Vec::new();
    let mut emphasis = Vec::new();
    // Latin/numerals use Segoe UI; face 1 in the Windows CJK collection is YaHei UI.
    if load_font(&mut fonts, "latin", "C:/Windows/Fonts/segoeui.ttf", 0) {
        regular.push("latin".into());
    }
    if load_font(
        &mut fonts,
        "latin-medium",
        "C:/Windows/Fonts/seguisb.ttf",
        0,
    ) {
        emphasis.push("latin-medium".into());
    }
    for (path, index) in [
        ("C:/Windows/Fonts/msyh.ttc", 1),
        // Noto Sans CJK TTC face 2 uses Simplified Chinese glyphs.
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
        ("/System/Library/Fonts/PingFang.ttc", 0),
    ] {
        if load_font(&mut fonts, "cjk", path, index) {
            regular.push("cjk".into());
            break;
        }
    }
    if load_font(&mut fonts, "cjk-medium", "C:/Windows/Fonts/msyhbd.ttc", 1) {
        emphasis.push("cjk-medium".into());
    }
    regular.extend(fonts.families[&FontFamily::Proportional].clone());
    emphasis.extend(regular.clone());
    fonts.families.insert(FontFamily::Proportional, regular);
    fonts
        .families
        .insert(FontFamily::Name("medium".into()), emphasis);
    ctx.set_fonts(fonts);

    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::light();
    style.visuals.panel_fill = PANEL;
    style.visuals.window_fill = PANEL;
    style.visuals.extreme_bg_color = PANEL;
    style.visuals.faint_bg_color = BG;
    // Let selected controls use their white foreground on an accent selection.
    style.visuals.override_text_color = None;
    style.visuals.hyperlink_color = ACCENT;
    style.visuals.code_bg_color = SOFT;
    style.visuals.selection.bg_fill = ACCENT;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.noninteractive.bg_fill = PANEL;
    style.visuals.widgets.noninteractive.weak_bg_fill = PANEL;
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, INK);
    style.visuals.widgets.inactive.bg_fill = PANEL;
    style.visuals.widgets.inactive.weak_bg_fill = PANEL;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, INK);
    style.visuals.widgets.hovered.bg_fill = NAV;
    style.visuals.widgets.hovered.weak_bg_fill = NAV;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, HOVER_LINE);
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, INK);
    style.visuals.widgets.active.bg_fill = SOFT;
    style.visuals.widgets.active.weak_bg_fill = SOFT;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, ACCENT);
    style.visuals.widgets.open.bg_fill = SOFT;
    style.visuals.widgets.open.weak_bg_fill = SOFT;
    style.visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, HOVER_LINE);
    style.visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, ACCENT);
    for visuals in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
    ] {
        visuals.rounding = 7.0.into();
        visuals.expansion = 0.0;
    }
    style.visuals.window_rounding = 12.0.into();
    style.visuals.window_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.window_shadow = egui::epaint::Shadow {
        offset: [0.0, 4.0].into(),
        blur: 14.0,
        spread: 0.0,
        color: Color32::from_black_alpha(14),
    };
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size.y = 34.0;
    style.spacing.scroll.foreground_color = true;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating_width = 2.0;
    style.spacing.scroll.floating_allocated_width = 0.0;
    style.spacing.scroll.dormant_handle_opacity = 1.0;
    style.spacing.scroll.active_handle_opacity = 1.0;
    style.text_styles.insert(TextStyle::Heading, medium(22.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(13.0));
    ctx.set_style(style);
}

pub fn card() -> egui::Frame {
    egui::Frame::none()
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(12.0)
        .inner_margin(20.0)
}

/// A visible unfilled track on both the white list and the pale workspace.
pub(crate) fn task_progress(ui: &mut egui::Ui, width: f32, ratio: f32) -> egui::Response {
    let (track, response) = ui.allocate_exact_size(
        egui::vec2(width.max(1.0), 6.0),
        egui::Sense::hover(),
    );
    ui.painter().rect_filled(track, 3.0, LINE);
    let filled = track.width() * ratio.clamp(0.0, 1.0);
    if filled > 0.0 {
        let mut bar = track;
        bar.set_width(filled.max(2.0).min(track.width()));
        ui.painter().rect_filled(bar, 3.0, ACCENT);
    }
    response
}

/// Semantic status tokens independent of the application's default light theme.
/// Pair ink with its own opaque surface; avoid relying on tint alone for meaning.
#[derive(Clone, Copy)]
pub(crate) enum StatusTone {
    Quiet,
    Active,
    Attention,
    Failure,
    Success,
}

impl StatusTone {
    pub(crate) fn colors(self, dark: bool) -> (Color32, Color32) {
        let rgb = Color32::from_rgb;
        match (dark, self) {
            (false, Self::Quiet) => (rgb(74, 89, 111), rgb(240, 244, 249)),
            (false, Self::Active) => (ACCENT, SOFT),
            (false, Self::Attention) => (rgb(131, 82, 14), rgb(255, 246, 224)),
            (false, Self::Failure) => (rgb(179, 39, 55), rgb(255, 239, 241)),
            (false, Self::Success) => (rgb(23, 99, 88), rgb(229, 246, 242)),
            (true, Self::Quiet) => (rgb(197, 209, 224), rgb(45, 55, 71)),
            (true, Self::Active) => (rgb(161, 199, 255), rgb(29, 55, 93)),
            (true, Self::Attention) => (rgb(255, 212, 139), rgb(78, 57, 29)),
            (true, Self::Failure) => (rgb(255, 183, 190), rgb(86, 37, 48)),
            (true, Self::Success) => (rgb(147, 227, 195), rgb(25, 66, 56)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text_has_contrast_on_its_surface() {
        fn luminance(color: Color32) -> f32 {
            let linear = egui::Rgba::from(color);
            0.2126 * linear.r() + 0.7152 * linear.g() + 0.0722 * linear.b()
        }
        for ink in [INK, MUTED, ACCENT, AMBER, DANGER] {
            for fill in [PANEL, NAV, SOFT] {
                let contrast = (luminance(fill) + 0.05) / (luminance(ink) + 0.05);
                assert!(contrast >= 4.5, "{ink:?} on {fill:?}: {contrast}");
            }
        }
        for tone in [
            StatusTone::Quiet,
            StatusTone::Active,
            StatusTone::Attention,
            StatusTone::Failure,
            StatusTone::Success,
        ] {
            for dark in [false, true] {
                let (ink, fill) = tone.colors(dark);
                let (a, b) = (luminance(ink), luminance(fill));
                assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
            }
        }
    }
}

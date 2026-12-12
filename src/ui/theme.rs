use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Margin, RichText, Stroke,
};

/// Unified studio dark theme color palette for Amp-rs.
pub struct Palette;

impl Palette {
    // --- Backgrounds & Surfaces ---
    /// Deep obsidian canvas background.
    pub const BG_CANVAS: Color32 = Color32::from_rgb(14, 16, 21);
    /// Recessed trough / meter well / input field background.
    pub const BG_WELL: Color32 = Color32::from_rgb(10, 12, 16);
    /// Primary elevated rack card surface.
    pub const BG_CARD: Color32 = Color32::from_rgb(23, 26, 34);
    /// Secondary nested surface (e.g. pedal slot, collapsible drawer).
    pub const BG_SUBCARD: Color32 = Color32::from_rgb(18, 21, 28);
    /// Header / toolbar bar surface.
    pub const BG_HEADER: Color32 = Color32::from_rgb(20, 23, 30);
    /// Interactive button resting fill.
    pub const BG_CONTROL: Color32 = Color32::from_rgb(33, 38, 49);
    /// Interactive button hover fill.
    pub const BG_CONTROL_HOVER: Color32 = Color32::from_rgb(43, 50, 64);
    /// Interactive button active/pressed fill.
    pub const BG_CONTROL_ACTIVE: Color32 = Color32::from_rgb(52, 60, 77);

    // --- Borders & Highlights ---
    /// Standard subtle card border.
    pub const BORDER: Color32 = Color32::from_rgb(44, 50, 64);
    /// Stronger border for focused/selected elements.
    pub const BORDER_STRONG: Color32 = Color32::from_rgb(66, 75, 95);
    /// Subtle top-edge inner specular highlight for hardware depth.
    pub const BEVEL_TOP: Color32 = Color32::from_rgba_premultiplied(255, 255, 255, 14);

    // --- Typography ---
    /// Primary high-contrast text.
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 240, 247);
    /// Secondary body/label text.
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(162, 171, 189);
    /// Muted caption / metadata / section header text.
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(112, 122, 142);

    // --- Category Accents ---
    /// Warm tube amber/gold — NAM Amp, Input Gain, primary brand accent.
    pub const ACCENT_AMBER: Color32 = Color32::from_rgb(236, 168, 62);
    pub const ACCENT_AMBER_DIM: Color32 = Color32::from_rgb(84, 62, 28);
    /// Studio cyan — Cabinet IR, Delay, Reverb, Output Volume.
    pub const ACCENT_CYAN: Color32 = Color32::from_rgb(76, 194, 232);
    pub const ACCENT_CYAN_DIM: Color32 = Color32::from_rgb(26, 68, 84);
    /// Violet/indigo — Tone Stack EQ.
    pub const ACCENT_VIOLET: Color32 = Color32::from_rgb(156, 124, 244);
    /// Emerald LED — Active, Running, Pedals ON, In-Tune, Gate Open.
    pub const LED_GREEN: Color32 = Color32::from_rgb(56, 214, 124);
    pub const LED_GREEN_BG: Color32 = Color32::from_rgb(24, 72, 46);
    /// Warning amber — Gated, CPU medium, startup warnings.
    pub const LED_WARN: Color32 = Color32::from_rgb(242, 184, 64);
    pub const LED_WARN_BG: Color32 = Color32::from_rgb(72, 52, 20);
    /// Danger crimson — Clip, Limit, Stopped, Errors.
    pub const LED_RED: Color32 = Color32::from_rgb(238, 82, 82);
    pub const LED_RED_BG: Color32 = Color32::from_rgb(86, 28, 30);
    /// Unlit LED lens.
    pub const LED_OFF: Color32 = Color32::from_rgb(52, 58, 70);
}

/// Applies the custom dark studio visual theme and registers a Japanese-capable Windows system
/// font fallback so Japanese WASAPI device names and file paths render cleanly.
pub fn configure_visuals_and_fonts(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.panel_fill = Palette::BG_CANVAS;
    visuals.window_fill = Palette::BG_CARD;
    visuals.extreme_bg_color = Palette::BG_WELL;
    visuals.faint_bg_color = Palette::BG_SUBCARD;
    visuals.override_text_color = Some(Palette::TEXT_PRIMARY);
    visuals.hyperlink_color = Palette::ACCENT_CYAN;
    visuals.warn_fg_color = Palette::LED_WARN;
    visuals.error_fg_color = Palette::LED_RED;

    visuals.selection.bg_fill = Color32::from_rgb(44, 86, 130);
    visuals.selection.stroke = Stroke::new(1.0_f32, Palette::ACCENT_CYAN);

    // Noninteractive (labels, separators, group frames)
    visuals.widgets.noninteractive.bg_fill = Palette::BG_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = Palette::BG_SUBCARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Palette::BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    // Inactive interactive controls (buttons, combos)
    visuals.widgets.inactive.bg_fill = Palette::BG_CONTROL;
    visuals.widgets.inactive.weak_bg_fill = Palette::BG_CONTROL;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Palette::BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    // Hovered controls
    visuals.widgets.hovered.bg_fill = Palette::BG_CONTROL_HOVER;
    visuals.widgets.hovered.weak_bg_fill = Palette::BG_CONTROL_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Palette::BORDER_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.expansion = 0.0;

    // Active / pressed controls
    visuals.widgets.active.bg_fill = Palette::BG_CONTROL_ACTIVE;
    visuals.widgets.active.weak_bg_fill = Palette::BG_CONTROL_ACTIVE;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT_AMBER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.expansion = 0.0;

    // Open combo box
    visuals.widgets.open.bg_fill = Palette::BG_CONTROL_HOVER;
    visuals.widgets.open.weak_bg_fill = Palette::BG_CONTROL_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT_CYAN);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.open.corner_radius = CornerRadius::same(6);

    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.window_stroke = Stroke::new(1.0_f32, Palette::BORDER_STRONG);

    ctx.set_visuals(visuals);

    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 24.0;
        style.interaction.tooltip_delay = 0.35;
    });

    let mut fonts = FontDefinitions::default();
    let candidate_paths = [
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];

    for path in candidate_paths {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "jp_fallback".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
                prop.push("jp_fallback".to_owned());
            }
            if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
                mono.push("jp_fallback".to_owned());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}

/// Renders a studio rack card with layered surface, subtle border, and top-edge bevel highlight.
pub fn rack_card<R>(
    ui: &mut egui::Ui,
    accent_border: Option<Color32>,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let border_color = accent_border.unwrap_or(Palette::BORDER);
    let resp = egui::Frame::new()
        .fill(Palette::BG_CARD)
        .stroke(Stroke::new(1.0_f32, border_color))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, add_contents);

    // Subtle top specular highlight for 3D panel depth
    let rect = resp.response.rect;
    if rect.width() > 24.0 {
        ui.painter().line_segment(
            [
                egui::pos2(rect.min.x + 10.0, rect.min.y + 1.0),
                egui::pos2(rect.max.x - 10.0, rect.min.y + 1.0),
            ],
            Stroke::new(1.0_f32, Palette::BEVEL_TOP),
        );
    }

    resp
}

/// Renders a nested sub-card (e.g. pedal slot or inner module box).
pub fn sub_card<R>(
    ui: &mut egui::Ui,
    border_color: Color32,
    border_width: f32,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(Palette::BG_SUBCARD)
        .stroke(Stroke::new(border_width, border_color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, add_contents)
}

/// Styled uppercase section label (e.g. `NAM AMP MODEL`, `GAIN STAGING`).
pub fn section_title(text: &str) -> RichText {
    RichText::new(text)
        .strong()
        .size(11.5)
        .color(Palette::TEXT_SECONDARY)
}

/// Primary accent button style (e.g. `Load .nam...`, `Start Audio`).
pub fn accent_button(text: &str, fill: Color32, text_color: Color32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().size(12.0).color(text_color))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, fill.gamma_multiply(1.25)))
        .corner_radius(CornerRadius::same(6))
}

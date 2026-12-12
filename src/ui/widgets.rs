use std::f32::consts::PI;
use std::ops::RangeInclusive;

use eframe::egui::{
    self, Color32, CornerRadius, Pos2, Rect, Response, RichText, Sense, Stroke, Vec2,
};

use crate::ui::theme::Palette;

/// Paints a glowing hardware LED indicator (with soft outer halo when lit, recessed lens when off).
pub fn paint_led_dot(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    color: Color32,
    lit: bool,
) {
    if lit {
        let halo = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 48);
        let mid_halo = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 105);
        painter.circle_filled(center, radius * 2.0, halo);
        painter.circle_filled(center, radius * 1.4, mid_halo);
        painter.circle_filled(center, radius, color);
        // Tiny specular highlight dot
        let highlight = Pos2::new(center.x - radius * 0.28, center.y - radius * 0.28);
        painter.circle_filled(
            highlight,
            (radius * 0.35).max(1.0),
            Color32::from_rgba_unmultiplied(255, 255, 255, 190),
        );
    } else {
        painter.circle_filled(center, radius, Palette::LED_OFF);
        painter.circle_stroke(
            center,
            radius,
            Stroke::new(0.8_f32, Color32::from_rgb(28, 32, 40)),
        );
    }
}

/// Compact inline LED indicator widget.
pub fn led_indicator(ui: &mut egui::Ui, color: Color32, lit: bool, radius: f32) -> Response {
    let size = Vec2::splat(radius * 4.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    paint_led_dot(ui.painter(), rect.center(), radius, color, lit);
    response
}

/// Status badge pill with integrated glowing LED dot (e.g. `● RUNNING`, `● 2 ACTIVE`).
pub fn status_pill_led(
    ui: &mut egui::Ui,
    text: &str,
    led_color: Color32,
    bg_color: Color32,
    lit: bool,
) {
    egui::Frame::new()
        .fill(bg_color)
        .stroke(Stroke::new(
            1.0_f32,
            if lit {
                Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 140)
            } else {
                Palette::BORDER
            },
        ))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                led_indicator(ui, led_color, lit, 3.2);
                ui.label(RichText::new(text).strong().size(10.5).color(if lit {
                    Color32::WHITE
                } else {
                    Palette::TEXT_MUTED
                }));
            });
        });
}

/// Tactile stomp/rack power toggle button with an embedded glowing LED dot.
/// Returns `true` when clicked (and toggles `*active`).
pub fn power_toggle(
    ui: &mut egui::Ui,
    active: &mut bool,
    on_label: &str,
    off_label: &str,
    led_color: Color32,
) -> bool {
    let is_on = *active;
    let label = if is_on { on_label } else { off_label };

    let desired_width = (label.len() as f32 * 6.8 + 30.0).max(68.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(desired_width, 22.0), Sense::click());

    let clicked = response.clicked();
    if clicked {
        *active = !*active;
    }

    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let bg = if is_on {
            if hovered {
                Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 58)
            } else {
                Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 38)
            }
        } else if hovered {
            Palette::BG_CONTROL_HOVER
        } else {
            Palette::BG_CONTROL
        };

        let border = if is_on {
            Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 180)
        } else if hovered {
            Palette::BORDER_STRONG
        } else {
            Palette::BORDER
        };

        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(11), bg);
        p.rect_stroke(
            rect,
            CornerRadius::same(11),
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );

        let led_center = Pos2::new(rect.min.x + 12.0, rect.center().y);
        paint_led_dot(p, led_center, 3.3, led_color, is_on);

        let text_color = if is_on {
            Color32::WHITE
        } else {
            Palette::TEXT_MUTED
        };
        p.text(
            Pos2::new(rect.min.x + 22.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(10.5),
            text_color,
        );
    }

    clicked
}

/// Clickable signal-chain / status chip with an LED dot.
/// Used both in the Signal Flow strip and on the collapsed Optional FX bar.
pub fn status_chip(
    ui: &mut egui::Ui,
    label: &str,
    led_color: Color32,
    active: bool,
    selected: bool,
) -> Response {
    let text_galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(11.0),
        if active || selected {
            Palette::TEXT_PRIMARY
        } else {
            Palette::TEXT_MUTED
        },
    );
    let width = text_galley.size().x + 26.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let bg = if selected {
            Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 52)
        } else if active {
            if hovered {
                Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 40)
            } else {
                Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 24)
            }
        } else if hovered {
            Palette::BG_CONTROL_HOVER
        } else {
            Palette::BG_SUBCARD
        };

        let border = if selected {
            led_color
        } else if active {
            Color32::from_rgba_unmultiplied(led_color.r(), led_color.g(), led_color.b(), 140)
        } else if hovered {
            Palette::BORDER_STRONG
        } else {
            Palette::BORDER
        };

        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(6), bg);
        p.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );

        paint_led_dot(
            p,
            Pos2::new(rect.min.x + 10.5, rect.center().y),
            2.9,
            led_color,
            active,
        );

        let text_pos = Pos2::new(
            rect.min.x + 19.0,
            rect.center().y - text_galley.size().y * 0.5,
        );
        p.galley(text_pos, text_galley, Palette::TEXT_PRIMARY);
    }

    response
}

/// Configuration for a hardware-style rotary potentiometer knob.
pub struct KnobSpec<'a> {
    pub label: &'a str,
    pub unit: &'a str,
    pub decimals: usize,
    pub signed: bool,
    pub range: RangeInclusive<f32>,
    pub default_value: f32,
    pub accent: Color32,
    pub bipolar: bool,
    pub diameter: f32,
}

/// Formats a knob value with optional leading `+` sign, fixed decimals, and unit suffix.
pub fn format_knob_value(value: f32, decimals: usize, signed: bool, unit: &str) -> String {
    if signed {
        format!("{value:+.prec$}{unit}", prec = decimals)
    } else {
        format!("{value:.prec$}{unit}", prec = decimals)
    }
}

/// Renders a tactile hardware-style rotary knob with:
/// - Vertical drag interaction (hold Shift for 4x fine-tuning)
/// - Mouse-wheel adjustment when hovered
/// - Double-click to reset to `spec.default_value`
/// - Glowing value arc (unipolar from 7 o'clock, or bipolar from 12 o'clock)
///
/// Returns `true` if `*value` changed.
pub fn rotary_knob(ui: &mut egui::Ui, value: &mut f32, spec: KnobSpec<'_>) -> bool {
    let min = *spec.range.start();
    let max = *spec.range.end();
    let span = (max - min).max(1e-6);
    let mut changed = false;

    let enabled = ui.is_enabled();
    let col_width = (spec.diameter + 24.0).max(74.0);

    ui.allocate_ui_with_layout(
        Vec2::new(col_width, spec.diameter + 36.0),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;

            // Top label
            ui.label(
                RichText::new(spec.label)
                    .size(10.5)
                    .strong()
                    .color(if enabled {
                        Palette::TEXT_SECONDARY
                    } else {
                        Palette::TEXT_MUTED
                    }),
            );

            // Interactive circular dial area
            let (rect, response) = ui.allocate_exact_size(
                Vec2::splat(spec.diameter),
                if enabled {
                    Sense::click_and_drag()
                } else {
                    Sense::hover()
                },
            );

            if enabled {
                if response.double_clicked() {
                    let target = spec.default_value.clamp(min, max);
                    if (*value - target).abs() > 1e-6 {
                        *value = target;
                        changed = true;
                    }
                } else if response.dragged() {
                    let delta_y = -response.drag_delta().y;
                    let delta_x = response.drag_delta().x * 0.35;
                    let delta = delta_y + delta_x;
                    if delta.abs() > 0.0 {
                        let fine = ui.input(|i| i.modifiers.shift);
                        let sensitivity = if fine { 0.0012 } else { 0.0052 };
                        let next = (*value + delta * span * sensitivity).clamp(min, max);
                        if (next - *value).abs() > 1e-6 {
                            *value = next;
                            changed = true;
                        }
                    }
                }

                if response.hovered() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.1 {
                        let fine = ui.input(|i| i.modifiers.shift);
                        let step = if fine { 0.005 } else { 0.02 };
                        let dir = scroll.signum();
                        let next = (*value + dir * span * step).clamp(min, max);
                        if (next - *value).abs() > 1e-6 {
                            *value = next;
                            changed = true;
                        }
                    }
                }
            }

            if ui.is_rect_visible(rect) {
                let p = ui.painter();
                let center = rect.center();
                let outer_r = spec.diameter * 0.48;
                let arc_r = outer_r;
                let body_r = outer_r * 0.76;

                // Angles in screen coords (y down):
                // 7:30 o'clock = 135 deg = 0.75 * PI
                // Sweep 270 deg clockwise = 1.5 * PI -> ends at 405 deg = 2.25 * PI (4:30 o'clock)
                let start_angle = 0.75 * PI;
                let sweep = 1.5 * PI;
                let norm = ((*value - min) / span).clamp(0.0, 1.0);
                let value_angle = start_angle + norm * sweep;

                // 1. Background arc track
                paint_arc(
                    p,
                    center,
                    arc_r,
                    start_angle,
                    start_angle + sweep,
                    Stroke::new(3.2_f32, Color32::from_rgb(36, 42, 54)),
                    28,
                );

                // 2. Active value arc
                let accent = if enabled {
                    spec.accent
                } else {
                    Color32::from_rgb(76, 82, 96)
                };
                if spec.bipolar {
                    let zero_norm = ((0.0 - min) / span).clamp(0.0, 1.0);
                    let zero_angle = start_angle + zero_norm * sweep;
                    if (value_angle - zero_angle).abs() > 0.015 {
                        let (a0, a1) = if value_angle >= zero_angle {
                            (zero_angle, value_angle)
                        } else {
                            (value_angle, zero_angle)
                        };
                        paint_arc(p, center, arc_r, a0, a1, Stroke::new(3.4_f32, accent), 20);
                    }
                    // Tiny 12-o'clock center detent tick
                    let tick_in = angle_point(center, arc_r + 2.5, zero_angle);
                    let tick_out = angle_point(center, arc_r + 5.0, zero_angle);
                    p.line_segment(
                        [tick_in, tick_out],
                        Stroke::new(1.2_f32, Palette::TEXT_MUTED),
                    );
                } else if norm > 0.005 {
                    paint_arc(
                        p,
                        center,
                        arc_r,
                        start_angle,
                        value_angle,
                        Stroke::new(3.4_f32, accent),
                        24,
                    );
                }

                // 3. Recessed shadow ring around knob skirt
                p.circle_filled(
                    Pos2::new(center.x, center.y + 1.5),
                    body_r + 1.2,
                    Color32::from_rgba_unmultiplied(0, 0, 0, 120),
                );

                // 4. Metallic outer knob body
                let is_active = response.dragged();
                let is_hovered = response.hovered() && enabled;
                let body_fill = if is_active {
                    Color32::from_rgb(44, 50, 62)
                } else if is_hovered {
                    Color32::from_rgb(38, 43, 55)
                } else {
                    Color32::from_rgb(31, 35, 45)
                };
                p.circle_filled(center, body_r, body_fill);
                p.circle_stroke(
                    center,
                    body_r,
                    Stroke::new(
                        1.2_f32,
                        if is_active {
                            accent
                        } else if is_hovered {
                            Palette::BORDER_STRONG
                        } else {
                            Color32::from_rgb(54, 61, 76)
                        },
                    ),
                );

                // 5. Inner machined cap
                p.circle_filled(center, body_r * 0.72, Color32::from_rgb(23, 27, 35));
                p.circle_stroke(
                    center,
                    body_r * 0.72,
                    Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
                );

                // 6. Pointer indicator line
                let ptr_start = angle_point(center, body_r * 0.28, value_angle);
                let ptr_end = angle_point(center, body_r * 0.88, value_angle);
                p.line_segment(
                    [ptr_start, ptr_end],
                    Stroke::new(
                        2.4_f32,
                        if enabled {
                            Color32::WHITE
                        } else {
                            Palette::TEXT_MUTED
                        },
                    ),
                );
            }

            if enabled {
                response.on_hover_text(
                    "Drag vertically to adjust · Shift+Drag for fine control · Double-click to reset",
                );
            }

            // Bottom monospace value readout
            let value_text = format_knob_value(*value, spec.decimals, spec.signed, spec.unit);
            ui.label(
                RichText::new(value_text)
                    .monospace()
                    .size(11.0)
                    .color(if enabled {
                        Palette::TEXT_PRIMARY
                    } else {
                        Palette::TEXT_MUTED
                    }),
            );
        },
    );

    changed
}

fn angle_point(center: Pos2, radius: f32, angle: f32) -> Pos2 {
    Pos2::new(
        center.x + radius * angle.cos(),
        center.y + radius * angle.sin(),
    )
}

fn paint_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    stroke: Stroke,
    segments: usize,
) {
    let steps = segments.max(4);
    let mut points = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start_angle + (end_angle - start_angle) * t;
        points.push(angle_point(center, radius, a));
    }
    painter.add(egui::Shape::line(points, stroke));
}

/// Converts a linear amplitude (`0.0..=1.0+`) into dBFS clamped at `-60.0 dB`.
pub fn linear_to_dbfs(linear: f32) -> f32 {
    if linear <= 1e-4 {
        -60.0
    } else {
        (20.0 * linear.log10()).clamp(-60.0, 6.0)
    }
}

/// Normalizes a dBFS value in `[-60.0, 0.0]` to `[0.0, 1.0]` for meter bar rendering.
pub fn dbfs_to_norm(db: f32) -> f32 {
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Renders a high-contrast segmented studio LED level meter with peak-hold, dBFS readout,
/// and clickable glowing CLIP / LIMIT latch indicator.
/// Returns `true` if the user clicked the clip indicator to clear it.
pub fn segmented_level_meter(
    ui: &mut egui::Ui,
    label: &str,
    display_linear: f32,
    peak_hold_linear: f32,
    clipped: bool,
    clip_badge: &str,
) -> bool {
    let db = linear_to_dbfs(display_linear);
    let norm = dbfs_to_norm(db);
    let hold_norm = dbfs_to_norm(linear_to_dbfs(peak_hold_linear));
    let mut cleared = false;

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(label)
                    .size(11.5)
                    .strong()
                    .color(Palette::TEXT_SECONDARY),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Clickable glowing CLIP / LIMIT latch badge
                let (badge_bg, badge_fg, badge_border) = if clipped {
                    (
                        Palette::LED_RED,
                        Color32::WHITE,
                        Color32::from_rgb(255, 130, 130),
                    )
                } else {
                    (Palette::BG_SUBCARD, Palette::TEXT_MUTED, Palette::BORDER)
                };
                let btn =
                    egui::Button::new(RichText::new(clip_badge).strong().size(9.5).color(badge_fg))
                        .fill(badge_bg)
                        .stroke(Stroke::new(1.0_f32, badge_border))
                        .corner_radius(CornerRadius::same(4))
                        .min_size(Vec2::new(46.0, 17.0));
                if ui
                    .add(btn)
                    .on_hover_text("Click to clear clip/limit indicator")
                    .clicked()
                {
                    cleared = true;
                }

                // Numeric dBFS readout
                let db_text = if db <= -59.5 {
                    "-inf dB".to_string()
                } else {
                    format!("{db:+5.1} dB")
                };
                ui.label(
                    RichText::new(db_text)
                        .monospace()
                        .size(11.0)
                        .color(if clipped {
                            Palette::LED_RED
                        } else {
                            Palette::TEXT_PRIMARY
                        }),
                );
            });
        });

        // Segmented LED bar inside recessed trough
        let bar_w = ui.available_width().max(120.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, 16.0), Sense::hover());

        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(4), Palette::BG_WELL);
            p.rect_stroke(
                rect,
                CornerRadius::same(4),
                Stroke::new(1.0_f32, Palette::BORDER),
                egui::StrokeKind::Inside,
            );

            let inner = rect.shrink2(Vec2::new(3.0, 3.0));
            let seg_count: usize = 36;
            let gap = 1.5;
            let seg_w =
                ((inner.width() - gap * (seg_count as f32 - 1.0)) / seg_count as f32).max(1.5);
            let lit_segments = (norm * seg_count as f32).round() as usize;
            let hold_seg = if hold_norm > 0.01 {
                Some(
                    ((hold_norm * seg_count as f32).ceil() as usize)
                        .saturating_sub(1)
                        .min(seg_count - 1),
                )
            } else {
                None
            };

            for i in 0..seg_count {
                let x = inner.min.x + i as f32 * (seg_w + gap);
                let seg_rect = Rect::from_min_size(
                    Pos2::new(x, inner.min.y),
                    Vec2::new(seg_w, inner.height()),
                );
                let pos_norm = (i + 1) as f32 / seg_count as f32;
                let (on_col, off_col) = if pos_norm > 0.92 {
                    (Palette::LED_RED, Color32::from_rgb(44, 22, 24))
                } else if pos_norm > 0.78 {
                    (Palette::LED_WARN, Color32::from_rgb(44, 36, 20))
                } else {
                    (Palette::LED_GREEN, Color32::from_rgb(20, 36, 28))
                };

                let is_lit = i < lit_segments;
                let is_hold = hold_seg == Some(i);
                let color = if is_hold {
                    Color32::WHITE
                } else if is_lit {
                    on_col
                } else {
                    off_col
                };
                p.rect_filled(seg_rect, CornerRadius::same(1), color);
            }
        }
    });

    cleared
}

/// Paints a subtle dB scale ruler aligned with `segmented_level_meter` (`-60..0 dB`).
pub fn meter_db_scale(ui: &mut egui::Ui) {
    let w = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 11.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    let ticks: &[(f32, &str)] = &[
        (-48.0, "-48"),
        (-36.0, "-36"),
        (-24.0, "-24"),
        (-12.0, "-12"),
        (-6.0, "-6"),
        (0.0, "0 dB"),
    ];
    let inner_x0 = rect.min.x + 3.0;
    let inner_w = (rect.width() - 6.0).max(1.0);
    for &(db, label) in ticks {
        let x = inner_x0 + dbfs_to_norm(db) * inner_w;
        let align = if db >= -0.5 {
            egui::Align2::RIGHT_CENTER
        } else {
            egui::Align2::CENTER_CENTER
        };
        p.text(
            Pos2::new(x, rect.center().y),
            align,
            label,
            egui::FontId::monospace(9.0),
            Palette::TEXT_MUTED,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_to_dbfs_clamps_silence_and_unity() {
        assert_eq!(linear_to_dbfs(0.0), -60.0);
        assert_eq!(linear_to_dbfs(1e-5), -60.0);
        assert!((linear_to_dbfs(1.0) - 0.0).abs() < 1e-4);
        assert!((linear_to_dbfs(0.5) - (-6.0206)).abs() < 0.02);
    }

    #[test]
    fn dbfs_to_norm_maps_range() {
        assert_eq!(dbfs_to_norm(-60.0), 0.0);
        assert_eq!(dbfs_to_norm(-80.0), 0.0);
        assert!((dbfs_to_norm(-30.0) - 0.5).abs() < 1e-5);
        assert_eq!(dbfs_to_norm(0.0), 1.0);
        assert_eq!(dbfs_to_norm(6.0), 1.0);
    }

    #[test]
    fn format_knob_value_formats_signed_and_unsigned() {
        assert_eq!(format_knob_value(3.5, 1, true, " dB"), "+3.5 dB");
        assert_eq!(format_knob_value(-12.0, 1, true, " dB"), "-12.0 dB");
        assert_eq!(format_knob_value(350.0, 0, false, " ms"), "350 ms");
        assert_eq!(format_knob_value(50.0, 0, false, " %"), "50 %");
    }
}

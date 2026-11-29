use crate::battery::DeviceType;
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, Vec2};

pub struct DevicePainter;

impl DevicePainter {
    /// Draws a crisp, vector-rendered device icon
    pub fn paint_device_icon(
        painter: &egui::Painter,
        rect: Rect,
        device_type: DeviceType,
        color: Color32,
    ) {
        let center = rect.center();
        let size = rect.size();
        let stroke = Stroke::new(1.5_f32, color);

        match device_type {
            DeviceType::Headset => {
                // Headband arc
                let arc_radius = size.x * 0.35;
                let arc_center = Pos2::new(center.x, center.y - 1.0);
                let mut points = Vec::new();
                for i in 0..=12 {
                    let angle = std::f32::consts::PI + (std::f32::consts::PI * i as f32 / 12.0);
                    points.push(Pos2::new(
                        arc_center.x + arc_radius * angle.cos(),
                        arc_center.y + arc_radius * 0.7 * angle.sin(),
                    ));
                }
                painter.add(egui::Shape::line(points, stroke));

                // Left ear cup
                let cup_w = 3.5;
                let cup_h = 7.0;
                let left_cup = Rect::from_center_size(
                    Pos2::new(center.x - arc_radius, center.y + 1.0),
                    Vec2::new(cup_w, cup_h),
                );
                painter.rect_filled(left_cup, 2.0, color);

                // Right ear cup
                let right_cup = Rect::from_center_size(
                    Pos2::new(center.x + arc_radius, center.y + 1.0),
                    Vec2::new(cup_w, cup_h),
                );
                painter.rect_filled(right_cup, 2.0, color);
            }
            DeviceType::Mouse => {
                // Mouse body
                let mouse_rect = Rect::from_center_size(center, Vec2::new(10.0, 15.0));
                painter.rect_stroke(mouse_rect, 5.0, stroke, StrokeKind::Inside);

                // Mouse wheel / divider line
                painter.line_segment(
                    [
                        Pos2::new(center.x, center.y - 6.0),
                        Pos2::new(center.x, center.y - 1.0),
                    ],
                    Stroke::new(1.2_f32, color),
                );
            }
            DeviceType::Keyboard => {
                let kb_rect = Rect::from_center_size(center, Vec2::new(17.0, 11.0));
                painter.rect_stroke(kb_rect, 2.5, stroke, StrokeKind::Inside);

                // Key dots
                for dx in [-4.0, 0.0, 4.0] {
                    for dy in [-2.0, 2.0] {
                        painter.circle_filled(Pos2::new(center.x + dx, center.y + dy), 0.8, color);
                    }
                }
            }
            DeviceType::Gamepad => {
                // Gamepad body
                let pad_rect = Rect::from_center_size(center, Vec2::new(16.0, 11.0));
                painter.rect_stroke(pad_rect, 4.0, stroke, StrokeKind::Inside);

                // D-pad cross on left
                painter.circle_filled(Pos2::new(center.x - 4.5, center.y), 1.6, color);

                // Action buttons on right
                painter.circle_filled(Pos2::new(center.x + 4.5, center.y), 1.4, color);
            }
            DeviceType::VRHeadset => {
                // Visor shape
                let vr_rect = Rect::from_center_size(center, Vec2::new(16.0, 9.0));
                painter.rect_filled(vr_rect, 4.0, color);

                // Lens bridge cutout
                let bridge = Rect::from_center_size(
                    Pos2::new(center.x, center.y + 3.0),
                    Vec2::new(4.0, 3.0),
                );
                painter.rect_filled(bridge, 1.0, Color32::from_black_alpha(200));
            }
            DeviceType::Wheel => {
                // Steering wheel circle
                painter.circle_stroke(center, 7.0, stroke);
                // Center hub
                painter.circle_filled(center, 2.0, color);
                // Horizontal spokes
                painter.line_segment(
                    [
                        Pos2::new(center.x - 7.0, center.y),
                        Pos2::new(center.x + 7.0, center.y),
                    ],
                    stroke,
                );
            }
            DeviceType::Camera => {
                let body = Rect::from_center_size(center, Vec2::new(15.0, 10.0));
                painter.rect_stroke(body, 2.0, stroke, StrokeKind::Inside);
                painter.circle_stroke(center, 3.0, stroke);
            }
            DeviceType::Unknown => {
                let rect = Rect::from_center_size(center, Vec2::new(12.0, 12.0));
                painter.rect_stroke(rect, 3.0, stroke, StrokeKind::Inside);
                painter.circle_filled(center, 1.5, color);
            }
        }
    }

    /// Draws a modern, rounded battery bar with percentage fill and charging icon
    #[allow(dead_code)]
    pub fn paint_battery_meter(
        painter: &egui::Painter,
        rect: Rect,
        percentage: u8,
        is_charging: bool,
        low_threshold: u8,
        crit_threshold: u8,
        pulse_alpha: f32,
    ) {
        Self::paint_battery_meter_themed(
            painter,
            rect,
            percentage,
            is_charging,
            low_threshold,
            crit_threshold,
            pulse_alpha,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint_battery_meter_themed(
        painter: &egui::Painter,
        rect: Rect,
        percentage: u8,
        is_charging: bool,
        low_threshold: u8,
        crit_threshold: u8,
        pulse_alpha: f32,
        is_light: bool,
    ) {
        Self::paint_battery_meter_labeled(
            painter,
            rect,
            percentage,
            is_charging,
            low_threshold,
            crit_threshold,
            pulse_alpha,
            is_light,
            None,
        );
    }

    /// Like `paint_battery_meter_themed`, optionally with `label` (the percentage) centred on
    /// the battery. With a label the inner charging bolt is left out so the number stays clear.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_battery_meter_labeled(
        painter: &egui::Painter,
        rect: Rect,
        percentage: u8,
        is_charging: bool,
        low_threshold: u8,
        crit_threshold: u8,
        pulse_alpha: f32,
        is_light: bool,
        label: Option<&str>,
    ) {
        let pct = percentage.min(100);

        // Determine battery fill color
        let fill_color = if is_charging {
            if is_light {
                Color32::from_rgb(2, 132, 199)
            } else {
                Color32::from_rgb(56, 189, 248)
            }
        } else if pct <= crit_threshold {
            let alpha = (200.0 + 55.0 * pulse_alpha) as u8;
            Color32::from_rgba_premultiplied(239, 68, 68, alpha) // Red pulse
        } else if pct <= low_threshold {
            Color32::from_rgb(245, 158, 11) // Amber
        } else if pct > 50 {
            Color32::from_rgb(34, 197, 94) // Mint Emerald
        } else {
            Color32::from_rgb(132, 204, 22) // Lime
        };

        // Everything is snapped to whole physical pixels so the gap between the outline and
        // the fill is the same on every side, whatever the display scale.
        let ppp = painter.pixels_per_point().max(0.5);
        let snap = |v: f32| (v * ppp).round() / ppp;
        let px = |n: f32| n / ppp;

        // Battery outer shell
        let shell_rect = Rect::from_min_max(
            Pos2::new(snap(rect.min.x), snap(rect.min.y)),
            Pos2::new(snap(rect.max.x - 2.5), snap(rect.max.y)),
        );
        let stroke_px = ppp.round().max(1.0);
        let border_stroke = if is_light {
            Stroke::new(px(stroke_px), Color32::from_black_alpha(110))
        } else {
            Stroke::new(px(stroke_px), Color32::from_white_alpha(70))
        };
        let bg_fill = if is_light {
            Color32::from_black_alpha(18)
        } else {
            Color32::from_black_alpha(100)
        };
        painter.rect_filled(shell_rect, 2.5, bg_fill);
        painter.rect_stroke(shell_rect, 2.5, border_stroke, StrokeKind::Inside);

        // Battery terminal tip (+ side)
        // Same pixel parity as the shell, so the tip sits exactly on its centre line
        let shell_h_px = (shell_rect.height() * ppp).round();
        let mut tip_h_px = (5.0 * ppp).round();
        if (shell_h_px - tip_h_px) % 2.0 != 0.0 {
            tip_h_px += 1.0;
        }
        let tip_h = px(tip_h_px);
        let tip_top = shell_rect.min.y + px((shell_h_px - tip_h_px) / 2.0);
        let tip_rect = Rect::from_min_max(
            Pos2::new(shell_rect.max.x + px((0.5 * ppp).round()), tip_top),
            Pos2::new(snap(shell_rect.max.x + 2.0), tip_top + tip_h),
        );
        let tip_fill = if is_light {
            Color32::from_black_alpha(110)
        } else {
            Color32::from_white_alpha(90)
        };
        painter.rect_filled(tip_rect, 0.8, tip_fill);

        // Inner battery level fill
        // Outline plus at least one pixel of gap, as a whole number of pixels
        let padding = px((1.5 * ppp).round().max(stroke_px + 1.0));
        let max_fill_w = (shell_rect.width() - padding * 2.0).max(0.0);
        let fill_w = snap(max_fill_w * (pct as f32 / 100.0));

        if fill_w > 0.5 {
            let fill_rect = Rect::from_min_size(
                Pos2::new(shell_rect.min.x + padding, shell_rect.min.y + padding),
                Vec2::new(fill_w, shell_rect.height() - padding * 2.0),
            );
            painter.rect_filled(fill_rect, 1.0, fill_color);
        }

        if let Some(text) = label {
            Self::paint_meter_label(painter, shell_rect, padding, fill_w, text, is_light);
            return;
        }

        // Crisp vector lightning bolt icon inside meter if charging
        if is_charging {
            let center = shell_rect.center();
            let bolt_color = Color32::WHITE;
            let outline = Color32::from_black_alpha(150);
            Self::draw_bolt_triangles(painter, center, 2.6, 4.4, outline);
            Self::draw_bolt_triangles(painter, center, 2.0, 3.8, bolt_color);
        }
    }

    /// Text colours for a label drawn on the battery: `(over the fill, over the empty part)`.
    /// Every fill colour is bright, so near-black reads on all of them; the empty part shows the
    /// taskbar through it, so it uses the taskbar's own text colour.
    pub fn meter_label_colors(is_light: bool) -> (Color32, Color32) {
        let on_fill = Color32::from_rgb(8, 8, 8);
        let on_empty = if is_light {
            Color32::from_rgb(20, 20, 20)
        } else {
            Color32::from_rgb(245, 245, 245)
        };
        (on_fill, on_empty)
    }

    /// Draws `text` centred on the battery shell. The part over the fill and the part over the
    /// empty shell are clipped and coloured separately, so a digit straddling the fill edge
    /// stays readable on both sides. Centring uses the glyphs' ink bounds (not the line box,
    /// which has extra space above and below digits) and snaps to whole pixels.
    fn paint_meter_label(
        painter: &egui::Painter,
        shell_rect: Rect,
        padding: f32,
        fill_w: f32,
        text: &str,
        is_light: bool,
    ) {
        let font = egui::FontId::proportional((shell_rect.height() * 0.74).clamp(8.0, 12.0));
        let galley = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);

        let ink = galley
            .rows
            .iter()
            .flat_map(|row| row.glyphs.iter())
            .filter(|g| g.uv_rect.size.x > 0.0 && g.uv_rect.size.y > 0.0)
            .map(|g| Rect::from_min_size(g.pos + g.uv_rect.offset, g.uv_rect.size))
            .reduce(|a, b| a.union(b))
            .unwrap_or_else(|| Rect::from_min_size(Pos2::ZERO, galley.size()));

        let ppp = painter.pixels_per_point().max(0.5);
        let raw = shell_rect.center() - ink.center().to_vec2();
        let pos = Pos2::new((raw.x * ppp).round() / ppp, (raw.y * ppp).round() / ppp);

        let (on_fill, on_empty) = Self::meter_label_colors(is_light);
        let split_x = if fill_w > 0.5 {
            shell_rect.min.x + padding + fill_w
        } else {
            shell_rect.min.x
        };
        let fill_part = Rect::from_min_max(shell_rect.min, Pos2::new(split_x, shell_rect.max.y));
        let empty_part = Rect::from_min_max(Pos2::new(split_x, shell_rect.min.y), shell_rect.max);

        if fill_part.width() > 0.0 {
            painter
                .with_clip_rect(fill_part)
                .galley_with_override_text_color(pos, galley.clone(), on_fill);
        }
        if empty_part.width() > 0.0 {
            painter
                .with_clip_rect(empty_part)
                .galley_with_override_text_color(pos, galley, on_empty);
        }
    }

    fn draw_bolt_triangles(
        painter: &egui::Painter,
        center: Pos2,
        half_w: f32,
        half_h: f32,
        color: Color32,
    ) {
        let top_tri = vec![
            Pos2::new(center.x + half_w * 0.30, center.y - half_h),
            Pos2::new(center.x - half_w, center.y + half_h * 0.14),
            Pos2::new(center.x + half_w * 0.14, center.y + half_h * 0.14),
        ];
        let bot_tri = vec![
            Pos2::new(center.x + half_w, center.y - half_h * 0.14),
            Pos2::new(center.x - half_w * 0.14, center.y - half_h * 0.14),
            Pos2::new(center.x - half_w * 0.30, center.y + half_h),
        ];
        painter.add(egui::Shape::convex_polygon(top_tri, color, Stroke::NONE));
        painter.add(egui::Shape::convex_polygon(bot_tri, color, Stroke::NONE));
    }

    /// Draws an unmistakable external charging lightning badge next to a charging peripheral
    pub fn paint_charging_icon(painter: &egui::Painter, rect: Rect, pulse_alpha: f32) {
        let center = rect.center();
        let half_w = (rect.width() * 0.42).max(2.5);
        let half_h = (rect.height() * 0.46).max(4.0);
        let gold = Color32::from_rgb(250, (196.0 + 20.0 * pulse_alpha) as u8, 21);
        Self::draw_bolt_triangles(
            painter,
            center,
            half_w + 0.7,
            half_h + 0.7,
            Color32::from_black_alpha(180),
        );
        Self::draw_bolt_triangles(painter, center, half_w, half_h, gold);
    }

    /// Draws a clean vector settings gear button icon
    #[allow(dead_code)]
    pub fn paint_settings_gear(painter: &egui::Painter, rect: Rect, color: Color32) {
        let center = rect.center();
        let outer_r = (rect.width().min(rect.height()) * 0.42).max(3.5);
        let inner_r = outer_r * 0.62;
        let hole_r = outer_r * 0.28;

        for i in 0..6 {
            let angle = (i as f32) * std::f32::consts::FRAC_PI_3;
            let dx = angle.cos();
            let dy = angle.sin();
            painter.line_segment(
                [
                    Pos2::new(
                        center.x + dx * inner_r * 0.75,
                        center.y + dy * inner_r * 0.75,
                    ),
                    Pos2::new(center.x + dx * outer_r, center.y + dy * outer_r),
                ],
                Stroke::new(1.5_f32, color),
            );
        }
        painter.circle_stroke(center, inner_r, Stroke::new(1.4_f32, color));
        painter.circle_filled(
            center,
            hole_r,
            Color32::from_rgba_premultiplied(18, 20, 24, 215),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f64 {
        let lin = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// Blends `fg` with `alpha` over an opaque `bg`.
    fn over(fg: Color32, alpha: u8, bg: Color32) -> Color32 {
        let a = alpha as f32 / 255.0;
        let mix = |f: u8, b: u8| (f as f32 * a + b as f32 * (1.0 - a)).round() as u8;
        Color32::from_rgb(mix(fg.r(), bg.r()), mix(fg.g(), bg.g()), mix(fg.b(), bg.b()))
    }

    #[test]
    fn test_inside_label_meets_wcag_contrast_on_every_fill_and_empty_shell() {
        // Every fill colour the meter can draw (charging light/dark, critical, low, >50%, <=50%)
        let fills = [
            Color32::from_rgb(2, 132, 199),
            Color32::from_rgb(56, 189, 248),
            Color32::from_rgb(239, 68, 68),
            Color32::from_rgb(245, 158, 11),
            Color32::from_rgb(34, 197, 94),
            Color32::from_rgb(132, 204, 22),
        ];
        for is_light in [false, true] {
            let (on_fill, on_empty) = DevicePainter::meter_label_colors(is_light);
            for fill in fills {
                let ratio = contrast(on_fill, fill);
                assert!(ratio >= 4.5, "fill {fill:?}: contrast {ratio:.2} < 4.5");
            }

            // Empty shell: the meter's translucent background over a typical Windows 11 taskbar
            let (taskbar, shell_bg, shell_alpha) = if is_light {
                (Color32::from_rgb(238, 238, 238), Color32::BLACK, 18)
            } else {
                (Color32::from_rgb(32, 32, 32), Color32::BLACK, 100)
            };
            let empty = over(shell_bg, shell_alpha, taskbar);
            let ratio = contrast(on_empty, empty);
            assert!(ratio >= 4.5, "empty shell (light={is_light}): contrast {ratio:.2} < 4.5");
        }
    }

    #[test]
    fn test_meter_label_renders_centred_without_panicking() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                for pct in [0u8, 7, 50, 99, 100] {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(30.0, 15.0), egui::Sense::hover());
                    let label = pct.to_string();
                    DevicePainter::paint_battery_meter_labeled(
                        ui.painter(), rect, pct, pct == 50, 20, 10, 1.0, false, Some(&label),
                    );
                }
            });
        });
    }
}

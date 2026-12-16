use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Stroke, StrokeKind,
};

use crate::lyrics::lrc::LyricLine;

pub(crate) fn paint_apple_glass_backdrop(
    painter: &egui::Painter,
    rect: Rect,
    seed: &str,
    opacity: f32,
    hover_alpha: f32,
) {
    let r = 22.0f32;
    let radius = CornerRadius::same(r as u8);
    let base_a = (opacity.clamp(0.35, 0.95) * 255.0) as u8;

    // Subtle deterministic ambient hue per song (muted Apple Music mood tint).
    let (r_t, g_t, b_t) = mood_tint_from_seed(seed);
    let base_fill = Color32::from_rgba_unmultiplied(
        (16.0 + r_t * 22.0) as u8,
        (17.0 + g_t * 20.0) as u8,
        (22.0 + b_t * 28.0) as u8,
        base_a,
    );

    // Uniform translucent frosted glass base (no harsh outer halo over light backgrounds).
    painter.rect_filled(rect, radius, base_fill);

    // Seamless full-height vertical frosted glass gradient mesh clipped mathematically to rounded corners.
    paint_rounded_vertical_sheen(
        painter,
        rect,
        r,
        Color32::from_rgba_unmultiplied(
            (180.0 + r_t * 55.0) as u8,
            (185.0 + g_t * 50.0) as u8,
            (205.0 + b_t * 45.0) as u8,
            20,
        ),
        Color32::from_rgba_unmultiplied(0, 0, 0, 18),
    );

    // Crisp 1px Apple specular hairline border.
    let border_alpha = (34.0 + 36.0 * hover_alpha) as u8;
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(255, 255, 255, border_alpha),
        ),
        StrokeKind::Inside,
    );
}

fn paint_rounded_vertical_sheen(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    top_color: Color32,
    bottom_color: Color32,
) {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let steps = 28usize;
    let mut mesh = egui::Mesh::default();
    let uv = egui::epaint::WHITE_UV;

    let lerp_u8 = |a: u8, b: u8, t: f32| -> u8 {
        ((a as f32) + ((b as f32) - (a as f32)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };

    for i in 0..=steps {
        let t = (i as f32) / (steps as f32);
        let y = rect.top() + rect.height() * t;
        let inset = if y < rect.top() + r {
            let dy = (rect.top() + r) - y;
            r - (r * r - dy * dy).max(0.0).sqrt()
        } else if y > rect.bottom() - r {
            let dy = y - (rect.bottom() - r);
            r - (r * r - dy * dy).max(0.0).sqrt()
        } else {
            0.0
        };

        // Smooth ease-out curve for gentle top highlight dissolving seamlessly downward.
        let blend = t * t * (3.0 - 2.0 * t);
        let col = Color32::from_rgba_unmultiplied(
            lerp_u8(top_color.r(), bottom_color.r(), blend),
            lerp_u8(top_color.g(), bottom_color.g(), blend),
            lerp_u8(top_color.b(), bottom_color.b(), blend),
            lerp_u8(top_color.a(), bottom_color.a(), blend),
        );

        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(rect.left() + inset, y),
            uv,
            color: col,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(rect.right() - inset, y),
            uv,
            color: col,
        });

        if i > 0 {
            let base = ((i - 1) * 2) as u32;
            mesh.indices.extend_from_slice(&[
                base,
                base + 1,
                base + 2,
                base + 1,
                base + 3,
                base + 2,
            ]);
        }
    }

    painter.add(egui::Shape::mesh(mesh));
}

pub(crate) fn mood_tint_from_seed(seed: &str) -> (f32, f32, f32) {
    if seed.is_empty() {
        return (0.25, 0.30, 0.55);
    }
    let mut h: u64 = 0x517cc1b727220a95;
    for b in seed.as_bytes() {
        h = h.wrapping_mul(31).wrapping_add(*b as u64);
    }
    let palette: &[(f32, f32, f32)] = &[
        (0.65, 0.22, 0.35), // Deep Rose
        (0.22, 0.38, 0.72), // Midnight Cobalt
        (0.45, 0.24, 0.65), // Royal Plum
        (0.18, 0.52, 0.50), // Deep Teal
        (0.68, 0.38, 0.18), // Warm Amber
        (0.28, 0.44, 0.62), // Slate Blue
    ];
    palette[(h as usize) % palette.len()]
}

pub(crate) fn compute_edge_fade(y: f32, top: f32, bottom: f32) -> f32 {
    let fade_zone = ((bottom - top) * 0.18).clamp(24.0, 72.0);
    let top_f = ((y - top) / fade_zone).clamp(0.0, 1.0);
    let bot_f = ((bottom - y) / fade_zone).clamp(0.0, 1.0);
    // Smoothstep curve for graceful dissolve.
    let f = top_f.min(bot_f);
    f * f * (3.0 - 2.0 * f)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextShadowStyle {
    /// Light drop shadow for inactive lines inside the dark frosted glass card.
    GlassSubtle,
    /// Stronger drop shadow for active lines inside the dark frosted glass card.
    GlassStrong,
    /// Cinema-subtitle 1px circular micro-contour + two-layer soft drop shadow for Bare mode,
    /// ensuring crisp legibility over pure white (#FFFFFF), pure black, and mixed backgrounds.
    BareHalo,
}

const BARE_HALO_OFFSETS: [(f32, f32); 8] = [
    (-1.0, 0.0),
    (1.0, 0.0),
    (0.0, -1.0),
    (0.0, 1.0),
    (-0.75, -0.75),
    (0.75, -0.75),
    (-0.75, 0.75),
    (0.75, 0.75),
];

pub(crate) fn compute_line_base_alpha(
    glass_mode: bool,
    is_synced: bool,
    is_past: bool,
    focus: f32,
) -> f32 {
    let f = focus.clamp(0.0, 1.0);
    if !is_synced {
        return if glass_mode { 0.82 } else { 0.90 };
    }
    let (past_a, upcoming_a) = if glass_mode {
        (0.28, 0.46)
    } else {
        // Higher fill floor in Bare mode prevents the dark halo contour underneath from
        // bleeding through translucent letters and turning them muddy on white webpages,
        // while keeping a clear 3-tier hierarchy (past < upcoming < active).
        (0.65, 0.78)
    };
    let inactive_a = if is_past { past_a } else { upcoming_a };
    if f > 0.05 {
        inactive_a + (1.0 - inactive_a) * f
    } else {
        inactive_a
    }
}

pub(crate) fn paint_galley_with_shadow(
    painter: &egui::Painter,
    pos: Pos2,
    galley: Arc<egui::Galley>,
    fallback_color: Color32,
    alpha_scale: f32,
    style: TextShadowStyle,
) {
    let a = alpha_scale.clamp(0.0, 1.0);
    match style {
        TextShadowStyle::GlassSubtle | TextShadowStyle::GlassStrong => {
            let factor = if style == TextShadowStyle::GlassStrong {
                0.72
            } else {
                0.35
            };
            let shadow_alpha = (a * factor * 255.0).round() as u8;
            if shadow_alpha > 8 {
                painter.galley_with_override_text_color(
                    Pos2::new(pos.x, pos.y + 1.5),
                    Arc::clone(&galley),
                    Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha),
                );
            }
        }
        TextShadowStyle::BareHalo => {
            // 1. Two-step soft ambient drop shadow for floating depth.
            let far_a = (a * 0.22 * 255.0).round() as u8;
            if far_a > 6 {
                painter.galley_with_override_text_color(
                    Pos2::new(pos.x, pos.y + 2.6),
                    Arc::clone(&galley),
                    Color32::from_rgba_unmultiplied(0, 0, 0, far_a),
                );
            }
            let near_a = (a * 0.44 * 255.0).round() as u8;
            if near_a > 6 {
                painter.galley_with_override_text_color(
                    Pos2::new(pos.x, pos.y + 1.5),
                    Arc::clone(&galley),
                    Color32::from_rgba_unmultiplied(0, 0, 0, near_a),
                );
            }
            // 2. Smooth 8-point 1px circular micro-contour around every glyph edge.
            let ring_a = (a * 0.38 * 255.0).round() as u8;
            if ring_a > 4 {
                let ring_col = Color32::from_rgba_unmultiplied(0, 0, 0, ring_a);
                for (dx, dy) in BARE_HALO_OFFSETS {
                    painter.galley_with_override_text_color(
                        Pos2::new(pos.x + dx, pos.y + dy),
                        Arc::clone(&galley),
                        ring_col,
                    );
                }
            }
        }
    }
    painter.galley(pos, galley, fallback_color);
}

pub(crate) fn paint_shadowed_text(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
    style: TextShadowStyle,
) -> f32 {
    let galley = painter.layout(text.to_string(), font, color, max_width);
    let height = galley.size().y;
    let alpha_scale = (color.a() as f32) / 255.0;
    paint_galley_with_shadow(painter, pos, galley, color, alpha_scale, style);
    height
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_word_synced_line(
    painter: &egui::Painter,
    pos: Pos2,
    max_width: f32,
    line: &LyricLine,
    effective_ms: i64,
    font: FontId,
    edge_fade: f32,
    bare_mode: bool,
) -> f32 {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = max_width;
    let unsung_base = if bare_mode { 0.74 } else { 0.45 };

    for w in &line.words {
        let progress = if effective_ms >= w.end_ms {
            1.0
        } else if effective_ms <= w.start_ms {
            0.0
        } else {
            ((effective_ms - w.start_ms) as f32 / (w.end_ms - w.start_ms).max(1) as f32)
                .clamp(0.0, 1.0)
        };
        let alpha = ((unsung_base + (1.0 - unsung_base) * progress) * edge_fade * 255.0) as u8;
        job.append(
            &w.text,
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                ..Default::default()
            },
        );
    }

    let galley = painter.layout_job(job);
    let height = galley.size().y;
    let style = if bare_mode {
        TextShadowStyle::BareHalo
    } else {
        TextShadowStyle::GlassStrong
    };
    paint_galley_with_shadow(painter, pos, galley, Color32::WHITE, edge_fade, style);
    height
}

pub(crate) fn paint_breathing_dots(
    painter: &egui::Painter,
    center: Pos2,
    progress: f32,
    elapsed_secs: f32,
    opacity: f32,
    bare_mode: bool,
) {
    let phase = (elapsed_secs * 2.5).sin() * 0.15;
    let spacing = 14.0;
    let base_floor = if bare_mode { 0.55 } else { 0.25 };
    let lit_gain = if bare_mode { 0.45 } else { 0.70 };
    for idx in 0..3 {
        let x = center.x + (idx as f32 - 1.0) * spacing;
        let threshold = (idx as f32) / 3.0;
        let lit = ((progress - threshold) * 3.0).clamp(0.0, 1.0);
        let a_norm = (base_floor + lit_gain * lit + phase).clamp(0.20, 1.0) * opacity;
        let a = (a_norm.clamp(0.0, 1.0) * 255.0) as u8;
        let radius = 3.8 + 1.1 * lit;
        if bare_mode && a > 8 {
            let shadow_a = ((a as f32) * 0.45) as u8;
            let ring_a = ((a as f32) * 0.72) as u8;
            painter.circle_filled(
                Pos2::new(x, center.y + 1.4),
                radius + 1.0,
                Color32::from_rgba_unmultiplied(0, 0, 0, shadow_a),
            );
            painter.circle_filled(
                Pos2::new(x, center.y),
                radius + 1.0,
                Color32::from_rgba_unmultiplied(0, 0, 0, ring_a),
            );
        }
        painter.circle_filled(
            Pos2::new(x, center.y),
            radius,
            Color32::from_rgba_unmultiplied(255, 255, 255, a),
        );
    }
}

pub(crate) fn paint_centered_status(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    font_scale: f32,
    bare_mode: bool,
) {
    let alpha: u8 = if bare_mode { 232 } else { 185 };
    let color = Color32::from_rgba_unmultiplied(240, 243, 248, alpha);
    let galley = layout_centered_wrapped(
        painter,
        text,
        FontId::new(17.0 * font_scale, FontFamily::Proportional),
        color,
        (rect.width() - 24.0).max(120.0),
    );
    let pos = Pos2::new(rect.center().x, rect.center().y - galley.size().y * 0.5);
    let style = if bare_mode {
        TextShadowStyle::BareHalo
    } else {
        TextShadowStyle::GlassSubtle
    };
    paint_galley_with_shadow(painter, pos, galley, color, (alpha as f32) / 255.0, style);
}

pub(crate) fn layout_centered_wrapped(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_width);
    job.halign = egui::Align::Center;
    painter.layout_job(job)
}

pub(crate) fn paint_centered_line(
    painter: &egui::Painter,
    center: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
    bare_mode: bool,
) {
    let galley = layout_centered_wrapped(painter, text, font, color, max_width);
    let pos = Pos2::new(center.x, center.y - galley.size().y * 0.5);
    let style = if bare_mode {
        TextShadowStyle::BareHalo
    } else {
        TextShadowStyle::GlassStrong
    };
    paint_galley_with_shadow(
        painter,
        pos,
        galley,
        color,
        (color.a() as f32) / 255.0,
        style,
    );
}

/// Lay out a single line of text, ellipsizing dynamically at exact pixel width `max_width`.
pub(crate) fn layout_single_line_elided(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(16.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_line_base_alpha_glass_vs_bare_hierarchy() {
        // Glass mode preserves original translucent hierarchy.
        assert!((compute_line_base_alpha(true, true, true, 0.0) - 0.28).abs() < 1e-5);
        assert!((compute_line_base_alpha(true, true, false, 0.0) - 0.46).abs() < 1e-5);
        assert!((compute_line_base_alpha(true, true, false, 1.0) - 1.0).abs() < 1e-5);
        assert!((compute_line_base_alpha(true, false, false, 0.0) - 0.82).abs() < 1e-5);

        // Bare mode lifts inactive floor so white fills remain bright over the dark halo
        // while preserving strict past < upcoming < active hierarchy.
        let bare_past = compute_line_base_alpha(false, true, true, 0.0);
        let bare_upcoming = compute_line_base_alpha(false, true, false, 0.0);
        let bare_active = compute_line_base_alpha(false, true, false, 1.0);
        assert!(bare_past >= 0.60 && bare_past < bare_upcoming);
        assert!(bare_upcoming < bare_active);
        assert!((bare_active - 1.0).abs() < 1e-5);
    }

    #[test]
    fn test_bare_halo_compositing_contrast_on_pure_white_and_pure_black() {
        // Simulate alpha compositing of BareHalo over #FFFFFF (1.0) and #000000 (0.0)
        // for past, upcoming, and active lyric lines.
        let simulate_on_bg = |bg: f32, fg_alpha: f32| -> (f32, f32) {
            let ring_pass_a = fg_alpha * 0.38;
            // Outer 1px contour (~3 overlapping circular ring offsets, 0 foreground fill).
            let mut contour = bg;
            for _ in 0..3 {
                contour *= 1.0 - ring_pass_a;
            }
            // Glyph interior (8 ring offsets underneath + white foreground fill on top).
            let mut interior = bg;
            for _ in 0..BARE_HALO_OFFSETS.len() {
                interior *= 1.0 - ring_pass_a;
            }
            interior = fg_alpha * 1.0 + (1.0 - fg_alpha) * interior;
            (contour, interior)
        };

        let past_a = compute_line_base_alpha(false, true, true, 0.0);
        let upcoming_a = compute_line_base_alpha(false, true, false, 0.0);
        let active_a = compute_line_base_alpha(false, true, false, 1.0);

        // On pure white (#FFFFFF = 1.0): every line's outer contour must be dark enough to
        // separate from white, and every letter's interior must stay significantly brighter
        // than its own contour (never inverting into dark blobs).
        let (c_past_w, i_past_w) = simulate_on_bg(1.0, past_a);
        let (c_up_w, i_up_w) = simulate_on_bg(1.0, upcoming_a);
        let (c_act_w, i_act_w) = simulate_on_bg(1.0, active_a);

        assert!(c_past_w < 0.45 && i_past_w > c_past_w + 0.25);
        assert!(c_up_w < 0.38 && i_up_w > c_up_w + 0.40);
        assert!(c_act_w < 0.26 && (i_act_w - 1.0).abs() < 1e-5);
        assert!(i_past_w < i_up_w && i_up_w < i_act_w);

        // On pure black (#000000 = 0.0): clear 3-tier brightness hierarchy.
        let (_, i_past_b) = simulate_on_bg(0.0, past_a);
        let (_, i_up_b) = simulate_on_bg(0.0, upcoming_a);
        let (_, i_act_b) = simulate_on_bg(0.0, active_a);
        assert!(i_past_b < i_up_b && i_up_b < i_act_b);
    }
}

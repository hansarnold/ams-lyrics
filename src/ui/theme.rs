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

pub(crate) fn paint_shadowed_text(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
    strong_shadow: bool,
) -> f32 {
    let shadow_alpha = if strong_shadow {
        ((color.a() as f32) * 0.72) as u8
    } else {
        ((color.a() as f32) * 0.35) as u8
    };
    if shadow_alpha > 8 {
        let shadow_galley = painter.layout(
            text.to_string(),
            font.clone(),
            Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha),
            max_width,
        );
        painter.galley(Pos2::new(pos.x, pos.y + 1.5), shadow_galley, Color32::BLACK);
    }
    let galley = painter.layout(text.to_string(), font, color, max_width);
    let height = galley.size().y;
    painter.galley(pos, galley, color);
    height
}

pub(crate) fn paint_word_synced_line(
    painter: &egui::Painter,
    pos: Pos2,
    max_width: f32,
    line: &LyricLine,
    effective_ms: i64,
    font: FontId,
    edge_fade: f32,
) -> f32 {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = max_width;

    for w in &line.words {
        let progress = if effective_ms >= w.end_ms {
            1.0
        } else if effective_ms <= w.start_ms {
            0.0
        } else {
            ((effective_ms - w.start_ms) as f32 / (w.end_ms - w.start_ms).max(1) as f32)
                .clamp(0.0, 1.0)
        };
        let alpha = ((0.45 + 0.55 * progress) * edge_fade * 255.0) as u8;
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
    painter.galley(pos, galley, Color32::WHITE);
    height
}

pub(crate) fn paint_breathing_dots(
    painter: &egui::Painter,
    center: Pos2,
    progress: f32,
    elapsed_secs: f32,
    opacity: f32,
) {
    let phase = (elapsed_secs * 2.5).sin() * 0.15;
    let spacing = 14.0;
    for idx in 0..3 {
        let x = center.x + (idx as f32 - 1.0) * spacing;
        let threshold = (idx as f32) / 3.0;
        let lit = ((progress - threshold) * 3.0).clamp(0.0, 1.0);
        let a = ((0.25 + 0.70 * lit + phase).clamp(0.15, 1.0) * opacity * 255.0) as u8;
        let radius = 3.8 + 1.1 * lit;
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
) {
    let galley = painter.layout(
        text.to_string(),
        FontId::new(17.0 * font_scale, FontFamily::Proportional),
        Color32::from_rgba_unmultiplied(235, 238, 245, 185),
        (rect.width() - 24.0).max(120.0),
    );
    let pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    painter.galley(pos, galley, Color32::WHITE);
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
) {
    let shadow = painter.layout(
        text.to_string(),
        font.clone(),
        Color32::from_rgba_unmultiplied(0, 0, 0, ((color.a() as f32) * 0.75) as u8),
        max_width,
    );
    let galley = painter.layout(text.to_string(), font, color, max_width);
    let pos = Pos2::new(
        center.x - galley.size().x * 0.5,
        center.y - galley.size().y * 0.5,
    );
    painter.galley(Pos2::new(pos.x, pos.y + 1.5), shadow, Color32::BLACK);
    painter.galley(pos, galley, color);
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

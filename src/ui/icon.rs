//! Unified 4x4 supersampled SDF icon renderer for AMS Lyrics.
//!
//! Renders the Apple-style "Lyrics Quote Bubble" visual identity with zero extra
//! crate dependencies:
//! - [`app_window_icon`]: 64x64 RGBA window icon matching `packaging/icons/ams-lyrics.svg`
//! - [`tray_icon_pixmaps`]: 22x22 and 44x44 ARGB32 (network byte order) monochrome
//!   symbolic tray icons with a bottom-right status badge dot.

use eframe::egui;

use crate::ui::tray::ConnectionVisualState;

const SUPERSAMPLE: usize = 4;
const APP_ICON_SIZE: usize = 64;
const TRAY_ICON_SIZES: [i32; 2] = [22, 44];

/// Exact signed distance to an axis-aligned rounded rectangle centered at `(cx, cy)`.
#[inline]
fn sd_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

/// Exact signed distance to a rounded line segment (capsule) from `(ax, ay)` to `(bx, by)`.
#[inline]
fn sd_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let len_sq = bax * bax + bay * bay;
    let h = if len_sq > 1e-8 {
        ((pax * bax + pay * bay) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt() - r
}

/// Exact signed distance to a circle centered at `(cx, cy)` with radius `r`.
#[inline]
fn sd_circle(px: f32, py: f32, cx: f32, cy: f32, r: f32) -> f32 {
    let dx = px - cx;
    let dy = py - cy;
    (dx * dx + dy * dy).sqrt() - r
}

/// Exact signed distance to a triangle (negative inside, positive outside).
#[inline]
fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let e0 = (p1.0 - p0.0, p1.1 - p0.1);
    let e1 = (p2.0 - p1.0, p2.1 - p1.1);
    let e2 = (p0.0 - p2.0, p0.1 - p2.1);

    let v0 = (px - p0.0, py - p0.1);
    let v1 = (px - p1.0, py - p1.1);
    let v2 = (px - p2.0, py - p2.1);

    let dot = |a: (f32, f32), b: (f32, f32)| a.0 * b.0 + a.1 * b.1;

    let t0 = (dot(v0, e0) / dot(e0, e0)).clamp(0.0, 1.0);
    let pq0 = (v0.0 - e0.0 * t0, v0.1 - e0.1 * t0);

    let t1 = (dot(v1, e1) / dot(e1, e1)).clamp(0.0, 1.0);
    let pq1 = (v1.0 - e1.0 * t1, v1.1 - e1.1 * t1);

    let t2 = (dot(v2, e2) / dot(e2, e2)).clamp(0.0, 1.0);
    let pq2 = (v2.0 - e2.0 * t2, v2.1 - e2.1 * t2);

    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (dot(pq0, pq0), s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (dot(pq1, pq1), s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (dot(pq2, pq2), s * (v2.0 * e2.1 - v2.1 * e2.0));

    let min_dist_sq = d0.0.min(d1.0).min(d2.0);
    let min_sign = d0.1.min(d1.1).min(d2.1);
    -min_dist_sq.sqrt() * min_sign.signum()
}

/// Polynomial smooth minimum for seamless fillets between SDF primitives.
#[inline]
fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

/// Convert a signed distance into smooth coverage in `[0.0, 1.0]`.
#[inline]
fn sdf_coverage(d: f32, aa: f32) -> f32 {
    (0.5 - d / aa).clamp(0.0, 1.0)
}

/// Linearly interpolate between two RGB colors.
#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Porter-Duff "source over" compositing on straight-alpha colors, returning straight `[r, g, b, a]`.
#[inline]
fn blend_over(dst: [f32; 4], src_rgb: [f32; 3], src_a: f32) -> [f32; 4] {
    let sa = src_a.clamp(0.0, 1.0);
    if sa <= 1e-6 {
        return dst;
    }
    let da = dst[3];
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return [0.0; 4];
    }
    let inv_out = 1.0 / out_a;
    let out_r = (src_rgb[0] * sa + dst[0] * da * (1.0 - sa)) * inv_out;
    let out_g = (src_rgb[1] * sa + dst[1] * da * (1.0 - sa)) * inv_out;
    let out_b = (src_rgb[2] * sa + dst[2] * da * (1.0 - sa)) * inv_out;
    [out_r, out_g, out_b, out_a]
}

/// Evaluate the 512x512 master app icon at a point `(x, y)` in `[0.0, 512.0]^2`.
fn sample_app_icon(x: f32, y: f32, aa: f32) -> [f32; 4] {
    // 1. Apple-style continuous rounded-square tile (x=16..496, y=16..496, rx=112).
    let d_tile = sd_rounded_box(x, y, 256.0, 256.0, 240.0, 240.0, 112.0);
    let tile_cov = sdf_coverage(d_tile, aa);
    if tile_cov <= 1e-5 {
        return [0.0; 4];
    }

    // Apple Music coral-red to rose-pink gradient (#FF4F79 -> #FA2D48 -> #D91B42).
    let gx = 0.64_f32;
    let gy = 1.00_f32;
    let g_len_sq = gx * gx + gy * gy;
    let t = (((x / 512.0 - 0.18) * gx + (y / 512.0) * gy) / g_len_sq).clamp(0.0, 1.0);

    let c_top = [255.0_f32, 79.0, 121.0]; // #FF4F79
    let c_mid = [250.0_f32, 45.0, 72.0]; // #FA2D48
    let c_bot = [217.0_f32, 27.0, 66.0]; // #D91B42
    let mut rgb = if t < 0.48 {
        lerp_rgb(c_top, c_mid, t / 0.48)
    } else {
        lerp_rgb(c_mid, c_bot, (t - 0.48) / 0.52)
    };

    // Subtle translucent top specular glass sheen (matching SVG ellipse cx=256, cy=54, rx=290, ry=178).
    let ex = (x - 256.0) / 290.0;
    let ey = (y - 54.0) / 178.0;
    let e_dist_sq = ex * ex + ey * ey;
    if e_dist_sq < 1.0 {
        let vertical_fade = (1.0 - (y / 232.0).clamp(0.0, 1.0)).powf(1.5);
        let radial_fade = (1.0 - e_dist_sq).sqrt();
        let sheen_a = 0.25 * vertical_fade * radial_fade;
        rgb = lerp_rgb(rgb, [255.0, 255.0, 255.0], sheen_a);
    }

    // Crisp inner top specular rim.
    if d_tile > -5.0 && d_tile <= 0.0 {
        let rim_strength = (1.0 - (-d_tile / 5.0)).clamp(0.0, 1.0);
        let top_bias = (1.0 - (y / 320.0).clamp(0.0, 1.0)) * 0.26 + 0.04;
        rgb = lerp_rgb(rgb, [255.0, 255.0, 255.0], rim_strength * top_bias);
    }

    // 2. Centered white Lyrics Quote Bubble + subtle drop shadow.
    let bubble_sdf = |bx: f32, by: f32| -> f32 {
        let d_body = sd_rounded_box(bx, by, 256.0, 237.0, 148.0, 113.0, 54.0);
        let d_tail = sd_triangle(bx, by, (142.0, 326.0), (206.0, 340.0), (132.0, 384.0)) - 10.0;
        smin(d_body, d_tail, 14.0)
    };

    let d_shadow = bubble_sdf(x, y - 10.0);
    if d_shadow < 28.0 {
        let shadow_t = (1.0 - (d_shadow.max(0.0) / 28.0)).powi(2);
        rgb = lerp_rgb(rgb, [122.0, 11.0, 36.0], shadow_t * 0.22);
    }

    let d_bubble = bubble_sdf(x, y);
    let bubble_cov = sdf_coverage(d_bubble, aa);

    if bubble_cov > 1e-5 {
        let mut bubble_rgb = [255.0_f32, 255.0, 255.0];

        // 3 left-aligned rounded horizontal lyric bars in rose-coral tint.
        // Top bar (shorter, opacity ~0.42)
        let d_bar_top = sd_capsule(x, y, 166.0, 182.0, 268.0, 182.0, 12.0);
        let cov_top = sdf_coverage(d_bar_top, aa) * 0.42;
        if cov_top > 1e-5 {
            bubble_rgb = lerp_rgb(bubble_rgb, [250.0, 45.0, 72.0], cov_top);
        }

        // Middle bar (longest, boldest active line, opacity ~0.95)
        let d_bar_mid = sd_capsule(x, y, 169.0, 237.0, 343.0, 237.0, 15.0);
        let cov_mid = sdf_coverage(d_bar_mid, aa) * 0.95;
        if cov_mid > 1e-5 {
            let bar_t = ((x - 154.0) / 204.0).clamp(0.0, 1.0);
            let bar_color = lerp_rgb([255.0, 59.0, 107.0], [224.0, 30.0, 70.0], bar_t);
            bubble_rgb = lerp_rgb(bubble_rgb, bar_color, cov_mid);
        }

        // Bottom bar (medium length, opacity ~0.55)
        let d_bar_bot = sd_capsule(x, y, 166.0, 292.0, 304.0, 292.0, 12.0);
        let cov_bot = sdf_coverage(d_bar_bot, aa) * 0.55;
        if cov_bot > 1e-5 {
            bubble_rgb = lerp_rgb(bubble_rgb, [250.0, 45.0, 72.0], cov_bot);
        }

        rgb = lerp_rgb(rgb, bubble_rgb, bubble_cov);
    }

    [rgb[0], rgb[1], rgb[2], tile_cov]
}

/// Render the 64x64 RGBA application window icon matching `packaging/icons/ams-lyrics.svg`.
pub fn app_window_icon() -> egui::IconData {
    let size = APP_ICON_SIZE;
    let mut rgba = Vec::with_capacity(size * size * 4);
    let scale = 512.0 / size as f32;
    // Gentle sub-pixel anti-aliasing width in SVG units on top of 4x4 supersampling.
    let aa = 0.35 * scale;
    let inv_samples = 1.0 / (SUPERSAMPLE * SUPERSAMPLE) as f32;

    for y in 0..size {
        for x in 0..size {
            let mut sum_r = 0.0_f32;
            let mut sum_g = 0.0_f32;
            let mut sum_b = 0.0_f32;
            let mut sum_a = 0.0_f32;

            for sy in 0..SUPERSAMPLE {
                let fy = (y as f32 + (sy as f32 + 0.5) / SUPERSAMPLE as f32) * scale;
                for sx in 0..SUPERSAMPLE {
                    let fx = (x as f32 + (sx as f32 + 0.5) / SUPERSAMPLE as f32) * scale;
                    let s = sample_app_icon(fx, fy, aa);
                    sum_r += s[0] * s[3];
                    sum_g += s[1] * s[3];
                    sum_b += s[2] * s[3];
                    sum_a += s[3];
                }
            }

            let out_a = (sum_a * inv_samples).clamp(0.0, 1.0);
            if out_a <= 1e-5 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let r = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                let g = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                let b = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                let a = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                rgba.extend_from_slice(&[r, g, b, a]);
            }
        }
    }

    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

/// Evaluate the monochrome symbolic Lyrics Quote Bubble tray icon in normalized `[0.0, 1.0]^2`.
fn sample_tray_icon(u: f32, v: f32, aa: f32, state: ConnectionVisualState) -> [f32; 4] {
    let (bubble_alpha, dot_rgb, dot_alpha) = match state {
        ConnectionVisualState::ActiveMusic => (1.0_f32, [52.0_f32, 199.0, 89.0], 1.0_f32), // #34C759
        ConnectionVisualState::ConnectedIdleOrFiltered => {
            (0.90_f32, [255.0_f32, 204.0, 0.0], 1.0_f32) // #FFCC00
        }
        ConnectionVisualState::Disconnected => (0.45_f32, [142.0_f32, 142.0, 147.0], 0.95_f32), // #8E8E93
    };

    // Quote bubble silhouette (rounded body + smooth bottom-left speech tail).
    let d_body = sd_rounded_box(u, v, 0.49, 0.42, 0.42, 0.32, 0.155);
    let d_tail = sd_triangle(u, v, (0.165, 0.675), (0.355, 0.715), (0.155, 0.875)) - 0.028;
    let d_bubble = smin(d_body, d_tail, 0.04);

    // 3 transparent cutout horizontal lyric bars inside the bubble (middle bar thickest/longest).
    let d_bar_top = sd_capsule(u, v, 0.255, 0.255, 0.545, 0.255, 0.034);
    let d_bar_mid = sd_capsule(u, v, 0.260, 0.420, 0.720, 0.420, 0.043);
    let d_bar_bot = sd_capsule(u, v, 0.255, 0.585, 0.595, 0.585, 0.034);
    let d_bars = d_bar_top.min(d_bar_mid).min(d_bar_bot);

    // Bottom-right status badge dot (~28% diameter -> radius 0.14) + transparent cutout halo ring.
    let dot_cx = 0.80_f32;
    let dot_cy = 0.78_f32;
    let d_dot = sd_circle(u, v, dot_cx, dot_cy, 0.14);
    let d_cutout = sd_circle(u, v, dot_cx, dot_cy, 0.205);

    // Carve the 3 lyric bars and the status dot halo ring cleanly out of the white bubble.
    let d_bubble_carved = d_bubble.max(-d_bars).max(-d_cutout);
    let bubble_cov = sdf_coverage(d_bubble_carved, aa);
    let dot_cov = sdf_coverage(d_dot, aa);

    let mut out = [0.0_f32; 4];
    if bubble_cov > 1e-5 {
        out = blend_over(out, [255.0, 255.0, 255.0], bubble_cov * bubble_alpha);
    }
    if dot_cov > 1e-5 {
        out = blend_over(out, dot_rgb, dot_cov * dot_alpha);
    }
    out
}

/// Render a single square ARGB32 (big-endian network byte order: `[a, r, g, b]`) SNI tray icon.
fn render_tray_icon(size: i32, state: ConnectionVisualState) -> ksni::Icon {
    let dim = size as usize;
    let mut data = Vec::with_capacity(dim * dim * 4);
    let inv_dim = 1.0 / dim as f32;
    let aa = 0.30 * inv_dim;
    let inv_samples = 1.0 / (SUPERSAMPLE * SUPERSAMPLE) as f32;

    for y in 0..dim {
        for x in 0..dim {
            let mut sum_r = 0.0_f32;
            let mut sum_g = 0.0_f32;
            let mut sum_b = 0.0_f32;
            let mut sum_a = 0.0_f32;

            for sy in 0..SUPERSAMPLE {
                let v = (y as f32 + (sy as f32 + 0.5) / SUPERSAMPLE as f32) * inv_dim;
                for sx in 0..SUPERSAMPLE {
                    let u = (x as f32 + (sx as f32 + 0.5) / SUPERSAMPLE as f32) * inv_dim;
                    let s = sample_tray_icon(u, v, aa, state);
                    sum_r += s[0] * s[3];
                    sum_g += s[1] * s[3];
                    sum_b += s[2] * s[3];
                    sum_a += s[3];
                }
            }

            let out_a = (sum_a * inv_samples).clamp(0.0, 1.0);
            if out_a <= 1e-5 {
                data.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let a = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                let r = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                let g = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                let b = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                data.extend_from_slice(&[a, r, g, b]);
            }
        }
    }

    ksni::Icon {
        width: size,
        height: size,
        data,
    }
}

/// Generate both 22x22 and 44x44 ARGB32 tray icon pixmaps for standard and HiDPI panels.
pub fn tray_icon_pixmaps(state: ConnectionVisualState) -> Vec<ksni::Icon> {
    TRAY_ICON_SIZES
        .iter()
        .map(|&size| render_tray_icon(size, state))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_window_icon_valid_64x64() {
        let icon = app_window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);

        // Outer corner (0, 0) outside squircle must be transparent.
        assert_eq!(&icon.rgba[0..4], &[0, 0, 0, 0]);

        // Coral-red tile interior pixel (x=8, y=32 -> SVG x=64, y=256: inside tile, left of bubble).
        let tile_idx = (32 * 64 + 8) * 4;
        let tile_px = &icon.rgba[tile_idx..tile_idx + 4];
        assert_eq!(tile_px[3], 255, "tile pixel should be opaque: {tile_px:?}");
        assert!(
            tile_px[0] > 200 && tile_px[0] > tile_px[1] && tile_px[0] > tile_px[2],
            "tile pixel should be Apple coral-rose red: {tile_px:?}"
        );

        // White bubble pixel between top and middle bars (SVG x=320, y=206 -> 64px x=40, y=25).
        let bubble_idx = (25 * 64 + 40) * 4;
        let bubble_px = &icon.rgba[bubble_idx..bubble_idx + 4];
        assert_eq!(bubble_px[3], 255);
        assert!(
            bubble_px[0] > 240 && bubble_px[1] > 240 && bubble_px[2] > 240,
            "bubble pixel should be crisp white: {bubble_px:?}"
        );

        // Active middle rose lyric bar pixel (SVG x=256, y=237 -> 64px x=32, y=29).
        let bar_idx = (29 * 64 + 32) * 4;
        let bar_px = &icon.rgba[bar_idx..bar_idx + 4];
        assert_eq!(bar_px[3], 255);
        assert!(
            bar_px[0] > 220 && bar_px[1] < 90 && bar_px[2] < 120,
            "middle lyric bar should be vivid rose-coral: {bar_px:?}"
        );
    }

    #[test]
    fn test_tray_icon_pixmaps_sizes_cutouts_and_states() {
        let active = tray_icon_pixmaps(ConnectionVisualState::ActiveMusic);
        let idle = tray_icon_pixmaps(ConnectionVisualState::ConnectedIdleOrFiltered);
        let disc = tray_icon_pixmaps(ConnectionVisualState::Disconnected);

        for list in [&active, &idle, &disc] {
            assert_eq!(list.len(), 2);
            assert_eq!(list[0].width, 22);
            assert_eq!(list[0].height, 22);
            assert_eq!(list[0].data.len(), 22 * 22 * 4);
            assert_eq!(list[1].width, 44);
            assert_eq!(list[1].height, 44);
            assert_eq!(list[1].data.len(), 44 * 44 * 4);

            for icon in list {
                // Top-left corner (0, 0) must be fully transparent.
                assert_eq!(&icon.data[0..4], &[0, 0, 0, 0]);
                assert!(icon.data.iter().any(|&b| b != 0));
            }
        }

        // All 3 states must render distinct pixmaps at both 22x22 and 44x44.
        for i in 0..2 {
            assert_ne!(active[i].data, idle[i].data);
            assert_ne!(idle[i].data, disc[i].data);
            assert_ne!(active[i].data, disc[i].data);
        }

        // Inspect 44x44 icons for precise geometry verification:
        // 1) White bubble upper-right interior (u=0.75, v=0.22 -> x=33, y=9)
        let bubble_idx = (9 * 44 + 33) * 4;
        let a_bub = &active[1].data[bubble_idx..bubble_idx + 4];
        let i_bub = &idle[1].data[bubble_idx..bubble_idx + 4];
        let d_bub = &disc[1].data[bubble_idx..bubble_idx + 4];
        assert_eq!(a_bub[0], 255, "active bubble alpha: {a_bub:?}");
        assert!(
            (220..=238).contains(&i_bub[0]),
            "idle bubble alpha (~90%): {i_bub:?}"
        );
        assert!(
            (105..=125).contains(&d_bub[0]),
            "disconnected bubble alpha (~45%): {d_bub:?}"
        );
        for px in [a_bub, i_bub, d_bub] {
            assert_eq!(
                &px[1..4],
                &[255, 255, 255],
                "bubble must be monochrome white"
            );
        }

        // 2) Cutout middle lyric bar center (u=0.45, v=0.42 -> x=19, y=18) must be transparent.
        let bar_idx = (18 * 44 + 19) * 4;
        assert_eq!(
            active[1].data[bar_idx], 0,
            "middle lyric bar should be transparent cutout"
        );

        // 3) Cutout halo ring between bubble and dot (u=0.67, v=0.66 -> x=29, y=29) must be transparent.
        let ring_idx = (29 * 44 + 29) * 4;
        assert_eq!(
            active[1].data[ring_idx], 0,
            "halo ring around status dot should be transparent cutout"
        );

        // 4) Status badge dot center (u=0.80, v=0.78 -> x=35, y=34): green / amber / gray.
        let dot_idx = (34 * 44 + 35) * 4;
        let a_dot = &active[1].data[dot_idx..dot_idx + 4];
        let i_dot = &idle[1].data[dot_idx..dot_idx + 4];
        let d_dot = &disc[1].data[dot_idx..dot_idx + 4];

        // ActiveMusic: Apple green #34C759
        assert_eq!(a_dot[0], 255);
        assert!(
            a_dot[2] > a_dot[1] && a_dot[2] > a_dot[3],
            "green dot: {a_dot:?}"
        );

        // ConnectedIdleOrFiltered: Apple amber #FFCC00
        assert_eq!(i_dot[0], 255);
        assert!(
            i_dot[1] > 230 && i_dot[2] > 180 && i_dot[3] < 20,
            "amber dot: {i_dot:?}"
        );

        // Disconnected: muted gray #8E8E93
        assert!(d_dot[0] >= 230);
        assert!(
            (d_dot[1] as i16 - d_dot[2] as i16).abs() <= 10
                && (d_dot[2] as i16 - d_dot[3] as i16).abs() <= 10,
            "gray dot: {d_dot:?}"
        );
    }
}

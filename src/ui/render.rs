use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, Rect};

use crate::lyrics::lrc::LyricLine;
use crate::ui::app::AppleLyricsApp;
use crate::ui::fonts::BOLD_FAMILY;
use crate::ui::mpris_client::{LyricsLoadState, PlaybackSnapshot};
use crate::ui::theme::{
    compute_edge_fade, compute_line_base_alpha, layout_centered_wrapped, paint_breathing_dots,
    paint_centered_line, paint_centered_status, paint_galley_with_shadow, paint_shadowed_text,
    paint_word_synced_line, TextShadowStyle,
};

const INACTIVE_FONT_BASE: f32 = 19.5;
const ACTIVE_FONT_BASE: f32 = 24.5;
const TRANS_FONT_BASE: f32 = 14.5;
const LINE_GAP_BASE: f32 = 18.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct LayoutCacheKey {
    track_key: String,
    max_width_bucket: u32,
    font_scale_bucket: u32,
    lines_len: usize,
}

/// Caches wrapped lyric line heights per (track, width, font scale, line count) so 60 FPS
/// rendering skips re-laying out all 100+ lines on steady/idle frames.
#[derive(Default)]
pub(super) struct LineHeightCache {
    key: Option<LayoutCacheKey>,
    inactive_primary_heights: Vec<f32>,
    active_primary_heights: Vec<f32>,
    translation_heights: Vec<f32>,
}

impl LineHeightCache {
    pub(super) fn clear(&mut self) {
        self.key = None;
        self.inactive_primary_heights.clear();
        self.active_primary_heights.clear();
        self.translation_heights.clear();
    }

    fn ensure(
        &mut self,
        painter: &egui::Painter,
        track_key: &str,
        max_width: f32,
        font_scale: f32,
        lines: &[LyricLine],
    ) {
        let next_key = LayoutCacheKey {
            track_key: track_key.to_owned(),
            max_width_bucket: max_width.floor() as u32,
            font_scale_bucket: (font_scale * 100.0).round() as u32,
            lines_len: lines.len(),
        };
        if self.key.as_ref() == Some(&next_key) {
            return;
        }

        let inactive_font = FontId::new(INACTIVE_FONT_BASE * font_scale, FontFamily::Proportional);
        let active_font = FontId::new(
            ACTIVE_FONT_BASE * font_scale,
            FontFamily::Name(BOLD_FAMILY.into()),
        );
        let trans_font = FontId::new(TRANS_FONT_BASE * font_scale, FontFamily::Proportional);

        self.inactive_primary_heights.clear();
        self.active_primary_heights.clear();
        self.translation_heights.clear();
        self.inactive_primary_heights.reserve(lines.len());
        self.active_primary_heights.reserve(lines.len());
        self.translation_heights.reserve(lines.len());

        for line in lines {
            let inactive_h = painter
                .layout(
                    line.text.clone(),
                    inactive_font.clone(),
                    Color32::WHITE,
                    max_width,
                )
                .size()
                .y;
            let active_h = painter
                .layout(
                    line.text.clone(),
                    active_font.clone(),
                    Color32::WHITE,
                    max_width,
                )
                .size()
                .y;
            let tr_h = match &line.translation {
                Some(tr) => {
                    4.0 + painter
                        .layout(tr.clone(), trans_font.clone(), Color32::WHITE, max_width)
                        .size()
                        .y
                }
                None => 0.0,
            };

            self.inactive_primary_heights.push(inactive_h);
            self.active_primary_heights.push(active_h);
            self.translation_heights.push(tr_h);
        }

        self.key = Some(next_key);
    }

    fn line_height(&self, idx: usize, focus: f32) -> f32 {
        let primary = if focus <= 0.005 {
            self.inactive_primary_heights[idx]
        } else if focus >= 0.995 {
            self.active_primary_heights[idx]
        } else {
            let h0 = self.inactive_primary_heights[idx];
            let h1 = self.active_primary_heights[idx];
            h0 + (h1 - h0) * focus
        };
        primary + self.translation_heights[idx]
    }
}

impl AppleLyricsApp {
    pub(super) fn paint_apple_scroll_lyrics(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        snap: &PlaybackSnapshot,
        pos_ms: i64,
        dt: f32,
    ) {
        let elapsed_secs = self.started_at.elapsed().as_secs_f32();
        let bare_mode = !self.prefs.glass_mode;

        if !snap.connected || snap.title.is_empty() {
            let msg = if !snap.connected {
                "Waiting for iPhone Apple Music…\nStart `ams-mpris` and pair via Bluetooth"
            } else {
                "Play a song on iPhone Apple Music"
            };
            paint_centered_status(painter, rect, msg, self.prefs.font_scale, bare_mode);
            return;
        }

        let resolved = match &snap.lyrics {
            LyricsLoadState::Idle | LyricsLoadState::Loading => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{}\n{}", snap.title, snap.artist),
                    self.prefs.font_scale,
                    bare_mode,
                );
                paint_breathing_dots(
                    painter,
                    Pos2::new(rect.center().x, rect.center().y + 44.0),
                    0.5,
                    elapsed_secs,
                    0.75,
                    bare_mode,
                );
                return;
            }
            LyricsLoadState::NotFound => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{}\n{}\n\nNo lyrics found", snap.title, snap.artist),
                    self.prefs.font_scale,
                    bare_mode,
                );
                return;
            }
            LyricsLoadState::Ready(r) => r,
        };

        if resolved.instrumental {
            paint_centered_status(
                painter,
                rect,
                &format!("{}\n{}\n\n♪  Instrumental  ♪", snap.title, snap.artist),
                self.prefs.font_scale,
                bare_mode,
            );
            return;
        }

        let lines = &resolved.parsed.lines;
        if lines.is_empty() {
            paint_centered_status(
                painter,
                rect,
                "No lyrics available",
                self.prefs.font_scale,
                bare_mode,
            );
            return;
        }

        if self.line_focus.len() != lines.len() {
            self.line_focus = vec![0.0; lines.len()];
        }

        let active_idx = resolved
            .parsed
            .active_line_index(pos_ms, snap.user_offset_ms);

        // Animate per-line focus weight smoothly (Apple Music focus swell).
        let focus_rate = 1.0 - (-10.0 * dt).exp();
        for (i, f) in self.line_focus.iter_mut().enumerate() {
            let target = if active_idx == Some(i) { 1.0 } else { 0.0 };
            *f += (target - *f) * focus_rate;
            if (target - *f).abs() < 0.005 {
                *f = target;
            }
        }

        let max_width = (rect.width() - 8.0).max(120.0);
        let base_inactive_size = INACTIVE_FONT_BASE * self.prefs.font_scale;
        let base_active_size = ACTIVE_FONT_BASE * self.prefs.font_scale;
        let trans_size = TRANS_FONT_BASE * self.prefs.font_scale;
        let line_gap = LINE_GAP_BASE * self.prefs.font_scale;

        // Populate/reuse cached wrapped heights for all lyric lines.
        self.layout_cache.ensure(
            painter,
            &self.last_track_key,
            max_width,
            self.prefs.font_scale,
            lines,
        );

        let mut y_cursor = 0.0f32;
        let mut line_tops: Vec<f32> = Vec::with_capacity(lines.len());
        let mut line_heights: Vec<f32> = Vec::with_capacity(lines.len());

        // Optional intro breathing dots space at top.
        let intro_prog = resolved
            .parsed
            .intro_wait_progress(pos_ms, snap.user_offset_ms);
        if intro_prog.is_some() {
            y_cursor += 34.0;
        }

        for i in 0..lines.len() {
            line_tops.push(y_cursor);
            let h = self.layout_cache.line_height(i, self.line_focus[i]);
            line_heights.push(h);
            y_cursor += h + line_gap;
        }

        // Compute Apple Music golden-ratio anchor (~35% from top of lyrics viewport).
        let anchor_y = rect.height() * 0.35;
        let target_scroll = if !resolved.parsed.is_synced {
            // Plain unsynced lyrics: gently track overall song progress if duration known.
            if snap.duration_ms > 0 {
                let frac = (pos_ms as f32 / snap.duration_ms as f32).clamp(0.0, 1.0);
                (y_cursor - rect.height() * 0.6).max(0.0) * frac
            } else {
                0.0
            }
        } else if let Some(idx) = active_idx {
            let line_center = line_tops[idx] + line_heights[idx] * 0.5;
            (line_center - anchor_y).max(-anchor_y * 0.5)
        } else {
            -anchor_y * 0.35
        };

        if !self.scroll_initialized {
            self.scroll_y = target_scroll;
            self.scroll_initialized = true;
        } else if self.manual_scroll_until.is_none() {
            // Critically-damped spring feel.
            let alpha = 1.0 - (-7.5 * dt).exp();
            self.scroll_y += (target_scroll - self.scroll_y) * alpha;
        }

        let clipped = painter.with_clip_rect(rect);

        // Paint intro breathing dots if waiting before line 0.
        if let Some(p) = intro_prog {
            let dots_y = rect.top() + 14.0 - self.scroll_y;
            if dots_y >= rect.top() - 20.0 && dots_y <= rect.bottom() + 20.0 {
                paint_breathing_dots(
                    &clipped,
                    Pos2::new(rect.left() + 22.0, dots_y),
                    p,
                    elapsed_secs,
                    0.9,
                    bare_mode,
                );
            }
        }

        let effective_ms = pos_ms + resolved.parsed.offset_ms + snap.user_offset_ms;

        // Render visible lyric lines with smooth top/bottom viewport edge fading.
        for (i, line) in lines.iter().enumerate() {
            let y = rect.top() + line_tops[i] - self.scroll_y;
            let h = line_heights[i];
            if y + h < rect.top() - 24.0 || y > rect.bottom() + 24.0 {
                continue;
            }

            let center_y = y + h * 0.5;
            let edge_fade = compute_edge_fade(center_y, rect.top(), rect.bottom());
            if edge_fade <= 0.01 {
                continue;
            }

            let focus = self.line_focus[i];
            let is_past = active_idx.map(|a| i < a).unwrap_or(false);
            let base_alpha = compute_line_base_alpha(
                self.prefs.glass_mode,
                resolved.parsed.is_synced,
                is_past,
                focus,
            );

            let final_alpha = (base_alpha * edge_fade).clamp(0.0, 1.0);
            let font_size = base_inactive_size + (base_active_size - base_inactive_size) * focus;
            let family = if focus > 0.45 {
                FontFamily::Name(BOLD_FAMILY.into())
            } else {
                FontFamily::Proportional
            };

            let pos = Pos2::new(rect.left() + 2.0, y);
            let primary_style = if bare_mode {
                TextShadowStyle::BareHalo
            } else if focus > 0.5 {
                TextShadowStyle::GlassStrong
            } else {
                TextShadowStyle::GlassSubtle
            };

            // Word-by-word karaoke highlight if enhanced LRC word timings exist on the active line.
            let primary_h = if active_idx == Some(i) && !line.words.is_empty() {
                paint_word_synced_line(
                    &clipped,
                    pos,
                    max_width,
                    line,
                    effective_ms,
                    FontId::new(font_size, family),
                    edge_fade,
                    bare_mode,
                )
            } else {
                paint_shadowed_text(
                    &clipped,
                    pos,
                    &line.text,
                    FontId::new(font_size, family),
                    Color32::from_rgba_unmultiplied(255, 255, 255, (final_alpha * 255.0) as u8),
                    max_width,
                    primary_style,
                )
            };

            if let Some(tr) = &line.translation {
                let tr_pos = Pos2::new(pos.x, pos.y + primary_h + 4.0);
                let tr_factor = if bare_mode { 0.88 } else { 0.72 };
                let tr_alpha = (final_alpha * tr_factor).clamp(0.0, 1.0);
                let tr_style = if bare_mode {
                    TextShadowStyle::BareHalo
                } else {
                    TextShadowStyle::GlassSubtle
                };
                paint_shadowed_text(
                    &clipped,
                    tr_pos,
                    tr,
                    FontId::new(trans_size, FontFamily::Proportional),
                    Color32::from_rgba_unmultiplied(230, 235, 245, (tr_alpha * 255.0) as u8),
                    max_width,
                    tr_style,
                );
            }

            // Interlude breathing dots after active line if there's a long instrumental break.
            if active_idx == Some(i) {
                if let Some(p) = resolved
                    .parsed
                    .interlude_progress(i, pos_ms, snap.user_offset_ms)
                {
                    let dots_y = y + h + line_gap * 0.55;
                    paint_breathing_dots(
                        &clipped,
                        Pos2::new(rect.left() + 22.0, dots_y),
                        p,
                        elapsed_secs,
                        edge_fade * 0.85,
                        bare_mode,
                    );
                }
            }
        }
    }

    /// Compact 2-line Apple cinema subtitle bar mode.
    pub(super) fn paint_compact_lyrics(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        snap: &PlaybackSnapshot,
        pos_ms: i64,
    ) {
        let elapsed_secs = self.started_at.elapsed().as_secs_f32();
        let bare_mode = !self.prefs.glass_mode;

        if !snap.connected || snap.title.is_empty() {
            let msg = if !snap.connected {
                "Waiting for iPhone Apple Music…"
            } else {
                "Play a song on iPhone Apple Music"
            };
            paint_centered_status(painter, rect, msg, self.prefs.font_scale, bare_mode);
            return;
        }

        let resolved = match &snap.lyrics {
            LyricsLoadState::Ready(r) => r,
            LyricsLoadState::Loading | LyricsLoadState::Idle => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{} — {}", snap.title, snap.artist),
                    self.prefs.font_scale,
                    bare_mode,
                );
                return;
            }
            LyricsLoadState::NotFound => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{} — {}  (No lyrics)", snap.title, snap.artist),
                    self.prefs.font_scale,
                    bare_mode,
                );
                return;
            }
        };

        if resolved.instrumental {
            paint_centered_status(
                painter,
                rect,
                &format!("♪  {} — Instrumental  ♪", snap.title),
                self.prefs.font_scale,
                bare_mode,
            );
            return;
        }

        let active_idx = resolved
            .parsed
            .active_line_index(pos_ms, snap.user_offset_ms);
        let max_w = (rect.width() - 16.0).max(160.0);

        let (primary, secondary) = match active_idx {
            Some(i) => {
                let cur = &resolved.parsed.lines[i];
                let sub = cur
                    .translation
                    .clone()
                    .or_else(|| resolved.parsed.lines.get(i + 1).map(|l| l.text.clone()))
                    .unwrap_or_default();
                (cur.text.clone(), sub)
            }
            None => {
                if let Some(p) = resolved
                    .parsed
                    .intro_wait_progress(pos_ms, snap.user_offset_ms)
                {
                    paint_breathing_dots(
                        painter,
                        Pos2::new(rect.center().x, rect.center().y - 10.0),
                        p,
                        elapsed_secs,
                        0.9,
                        bare_mode,
                    );
                    let first = resolved
                        .parsed
                        .lines
                        .first()
                        .map(|l| l.text.as_str())
                        .unwrap_or("");
                    let intro_alpha = if bare_mode { 205 } else { 130 };
                    paint_centered_line(
                        painter,
                        Pos2::new(rect.center().x, rect.center().y + 18.0),
                        first,
                        FontId::new(15.5 * self.prefs.font_scale, FontFamily::Proportional),
                        Color32::from_rgba_unmultiplied(255, 255, 255, intro_alpha),
                        max_w,
                        bare_mode,
                    );
                    return;
                }
                (snap.title.clone(), snap.artist.clone())
            }
        };

        let primary_font = FontId::new(
            23.0 * self.prefs.font_scale,
            FontFamily::Name(BOLD_FAMILY.into()),
        );
        let secondary_font = FontId::new(15.5 * self.prefs.font_scale, FontFamily::Proportional);
        let secondary_alpha: u8 = if bare_mode { 212 } else { 145 };
        let secondary_color = Color32::from_rgba_unmultiplied(255, 255, 255, secondary_alpha);

        let clipped = painter.with_clip_rect(rect);
        let primary_galley =
            layout_centered_wrapped(&clipped, &primary, primary_font, Color32::WHITE, max_w);
        let secondary_galley = if secondary.is_empty() {
            None
        } else {
            Some(layout_centered_wrapped(
                &clipped,
                &secondary,
                secondary_font,
                secondary_color,
                max_w,
            ))
        };

        let gap = 10.0 * self.prefs.font_scale;
        let total_h = primary_galley.size().y
            + secondary_galley
                .as_ref()
                .map(|g| gap + g.size().y)
                .unwrap_or(0.0);
        let top_y = rect.center().y - total_h * 0.5;
        let center_x = rect.center().x;
        let primary_h = primary_galley.size().y;

        let primary_style = if bare_mode {
            TextShadowStyle::BareHalo
        } else {
            TextShadowStyle::GlassStrong
        };
        paint_galley_with_shadow(
            &clipped,
            Pos2::new(center_x, top_y),
            primary_galley,
            Color32::WHITE,
            1.0,
            primary_style,
        );

        if let Some(s_galley) = secondary_galley {
            let s_y = top_y + primary_h + gap;
            let secondary_style = if bare_mode {
                TextShadowStyle::BareHalo
            } else {
                TextShadowStyle::GlassSubtle
            };
            paint_galley_with_shadow(
                &clipped,
                Pos2::new(center_x, s_y),
                s_galley,
                secondary_color,
                (secondary_alpha as f32) / 255.0,
                secondary_style,
            );
        }
    }
}

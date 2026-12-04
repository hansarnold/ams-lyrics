pub mod fonts;
pub mod mpris_client;
pub mod x11_pin;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Vec2,
};
use tokio::sync::mpsc;

use crate::lyrics::cache::{LyricsCache, UiPrefs};
use crate::lyrics::lrc::LyricLine;
use crate::ui::fonts::BOLD_FAMILY;
use crate::ui::mpris_client::{LyricsLoadState, PlaybackSnapshot, UiCommand};

pub struct AppleLyricsApp {
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    cmd_tx: mpsc::UnboundedSender<UiCommand>,
    prefs: UiPrefs,
    cache: LyricsCache,

    // Smooth animation state
    scroll_y: f32,
    scroll_initialized: bool,
    manual_scroll_until: Option<Instant>,
    hover_alpha: f32,
    line_focus: Vec<f32>,
    last_track_key: String,
    last_frame: Instant,

    // Click-through lock state + external SIGUSR1 toggle flag
    click_through: bool,
    lock_toggle_flag: Arc<AtomicBool>,
    toast: Option<(String, Instant)>,

    // Re-apply AlwaysOnTop/EWMH floating state once window is mapped by Mutter/X11
    started_at: Instant,
    pin_applied_stage: u8,
}

impl AppleLyricsApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        snapshot: Arc<RwLock<PlaybackSnapshot>>,
        cmd_tx: mpsc::UnboundedSender<UiCommand>,
        lock_toggle_flag: Arc<AtomicBool>,
        start_compact: bool,
        start_bare: bool,
    ) -> Self {
        fonts::configure_fonts(&cc.egui_ctx);

        let mut visuals = egui::Visuals::dark();
        visuals.window_fill = Color32::TRANSPARENT;
        visuals.panel_fill = Color32::TRANSPARENT;
        visuals.window_shadow = egui::Shadow::NONE;
        cc.egui_ctx.set_visuals(visuals);

        let cache = LyricsCache::open();
        let mut prefs = cache.load_prefs();
        if start_compact {
            prefs.compact_mode = true;
        }
        if start_bare {
            prefs.glass_mode = false;
        }

        Self {
            snapshot,
            cmd_tx,
            prefs,
            cache,
            scroll_y: 0.0,
            scroll_initialized: false,
            manual_scroll_until: None,
            hover_alpha: 0.0,
            line_focus: Vec::new(),
            last_track_key: String::new(),
            last_frame: Instant::now(),
            click_through: false,
            lock_toggle_flag,
            toast: None,
            started_at: Instant::now(),
            pin_applied_stage: 0,
        }
    }

    fn toggle_click_through(&mut self, ctx: &egui::Context) {
        self.click_through = !self.click_through;
        ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(self.click_through));
        let msg = if self.click_through {
            "Click-through Locked · Run `ams-lyrics --toggle-lock` to unlock".to_string()
        } else {
            "Overlay Unlocked".to_string()
        };
        self.toast = Some((msg, Instant::now() + Duration::from_secs(4)));
    }

    fn toggle_compact(&mut self, ctx: &egui::Context) {
        self.prefs.compact_mode = !self.prefs.compact_mode;
        self.cache.save_prefs(&self.prefs);
        let size = if self.prefs.compact_mode {
            egui::vec2(640.0, 148.0)
        } else {
            egui::vec2(460.0, 560.0)
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
    }

    fn save_prefs(&self) {
        self.cache.save_prefs(&self.prefs);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Read all key states first and drop ctx's internal read lock before calling
        // any `ctx.send_viewport_cmd(...)` (which takes a write lock and would deadlock).
        let (play_pause, off_neg, off_pos, toggle_glass, toggle_compact, toggle_lock, font_up, font_down, close) =
            ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Space),
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                    i.key_pressed(egui::Key::G),
                    i.key_pressed(egui::Key::C),
                    i.key_pressed(egui::Key::L),
                    i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals),
                    i.key_pressed(egui::Key::Minus),
                    i.key_pressed(egui::Key::Escape),
                )
            });

        if play_pause {
            let _ = self.cmd_tx.send(UiCommand::PlayPause);
        }
        if off_neg {
            let _ = self.cmd_tx.send(UiCommand::AdjustOffsetMs(-200));
        }
        if off_pos {
            let _ = self.cmd_tx.send(UiCommand::AdjustOffsetMs(200));
        }
        if toggle_glass {
            self.prefs.glass_mode = !self.prefs.glass_mode;
            self.save_prefs();
        }
        if toggle_compact {
            self.toggle_compact(ctx);
        }
        if toggle_lock {
            self.toggle_click_through(ctx);
        }
        if font_up {
            self.prefs.font_scale = (self.prefs.font_scale + 0.08).clamp(0.75, 1.5);
            self.save_prefs();
        }
        if font_down {
            self.prefs.font_scale = (self.prefs.font_scale - 0.08).clamp(0.75, 1.5);
            self.save_prefs();
        }
        if close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for AppleLyricsApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.08);
        self.last_frame = now;

        // Mutter (GNOME X11) ignores pre-map AlwaysOnTop hints; re-apply post-map.
        let elapsed_ms = now.saturating_duration_since(self.started_at).as_millis();
        if self.pin_applied_stage == 0 && elapsed_ms >= 150 {
            self.pin_applied_stage = 1;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
            x11_pin::apply_x11_floating_state(frame, true);
        } else if self.pin_applied_stage == 1 && elapsed_ms >= 900 {
            self.pin_applied_stage = 2;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
            x11_pin::apply_x11_floating_state(frame, true);
        }

        if self.lock_toggle_flag.swap(false, Ordering::SeqCst) {
            self.toggle_click_through(ctx);
        }

        if !self.click_through {
            self.handle_shortcuts(ctx);
        }

        let snap = self.snapshot.read().unwrap().clone();
        let track_key = snap.current_query().identity_key();
        if track_key != self.last_track_key {
            self.last_track_key = track_key;
            self.scroll_initialized = false;
            self.manual_scroll_until = None;
            self.line_focus.clear();
        }

        // Smooth hover HUD fade.
        let hovered = !self.click_through
            && ctx.input(|i| i.pointer.hover_pos().is_some() || i.pointer.any_down());
        let hover_target = if hovered { 1.0 } else { 0.0 };
        let hover_speed = if hovered { 14.0 } else { 7.0 };
        self.hover_alpha += (hover_target - self.hover_alpha) * (1.0 - (-hover_speed * dt).exp());
        if (self.hover_alpha - hover_target).abs() < 0.005 {
            self.hover_alpha = hover_target;
        }

        // Expire toast if needed.
        if let Some((_, expires)) = &self.toast {
            if now >= *expires {
                self.toast = None;
            }
        }

        let pos_ms = snap.current_position_ms();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let full_rect = ui.max_rect().shrink(4.0);
                let painter = ui.painter().clone();

                // 1. Background card (Apple Music translucent frosted obsidian glass)
                if self.prefs.glass_mode {
                    paint_apple_glass_backdrop(
                        &painter,
                        full_rect,
                        &self.last_track_key,
                        self.prefs.glass_opacity,
                        self.hover_alpha,
                    );
                } else if self.hover_alpha > 0.02 {
                    // Bare floating text mode: show a subtle outline box only when hovering so user can drag/resize.
                    let bg = Color32::from_rgba_unmultiplied(16, 17, 22, (110.0 * self.hover_alpha) as u8);
                    let border = Color32::from_rgba_unmultiplied(255, 255, 255, (40.0 * self.hover_alpha) as u8);
                    painter.rect(
                        full_rect,
                        CornerRadius::same(18),
                        bg,
                        Stroke::new(1.0, border),
                        StrokeKind::Inside,
                    );
                }

                // 2. Dragging & scrolling interaction across the canvas
                let canvas_resp = ui.interact(
                    full_rect,
                    ui.id().with("lyrics_canvas"),
                    Sense::click_and_drag(),
                );
                if !self.click_through && canvas_resp.drag_started_by(egui::PointerButton::Primary)
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                let scroll_delta = if !self.click_through {
                    ctx.input(|i| i.smooth_scroll_delta.y)
                } else {
                    0.0
                };
                if scroll_delta.abs() > 0.5 && !self.prefs.compact_mode {
                    self.scroll_y -= scroll_delta;
                    self.manual_scroll_until = Some(now + Duration::from_secs(3));
                }
                if let Some(until) = self.manual_scroll_until {
                    if now >= until {
                        self.manual_scroll_until = None;
                    }
                }

                // 3. Main lyrics viewport
                let top_pad = if self.prefs.compact_mode { 18.0 } else { 52.0 };
                let bottom_pad = if self.prefs.compact_mode { 22.0 } else { 54.0 };
                let content_rect = Rect::from_min_max(
                    Pos2::new(full_rect.left() + 24.0, full_rect.top() + top_pad),
                    Pos2::new(full_rect.right() - 24.0, full_rect.bottom() - bottom_pad),
                );

                if self.prefs.compact_mode {
                    self.paint_compact_lyrics(&painter, content_rect, &snap, pos_ms, now);
                } else {
                    self.paint_apple_scroll_lyrics(&painter, content_rect, &snap, pos_ms, dt, now);
                }

                // 4. Subtle bottom progress hairline (always visible in glass mode)
                if snap.duration_ms > 0 && (self.prefs.glass_mode || self.hover_alpha > 0.05) {
                    let prog = (pos_ms as f32 / snap.duration_ms as f32).clamp(0.0, 1.0);
                    let bar_alpha = if self.prefs.glass_mode {
                        0.30 + 0.35 * self.hover_alpha
                    } else {
                        0.55 * self.hover_alpha
                    };
                    let y = full_rect.bottom() - 6.0;
                    let x0 = full_rect.left() + 22.0;
                    let x1 = full_rect.right() - 22.0;
                    painter.line_segment(
                        [Pos2::new(x0, y), Pos2::new(x1, y)],
                        Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * bar_alpha) as u8)),
                    );
                    painter.line_segment(
                        [Pos2::new(x0, y), Pos2::new(x0 + (x1 - x0) * prog, y)],
                        Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, (200.0 * bar_alpha) as u8)),
                    );
                }

                // 5. Hover-only Apple HUD (header + control pill + resize handle)
                if self.hover_alpha > 0.02 && !self.click_through {
                    self.paint_hover_hud(ui, ctx, full_rect, &snap);
                }

                // 6. Brief lock/unlock toast
                if let Some((msg, _)) = &self.toast {
                    paint_toast(&painter, full_rect, msg);
                }
            });

        // Request smooth 60fps repaint while playing or animating, low-power 150ms when paused/idle.
        let animating = snap.playing
            || self.hover_alpha > 0.01 && self.hover_alpha < 0.99
            || self.toast.is_some();
        if animating {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

impl AppleLyricsApp {
    fn paint_apple_scroll_lyrics(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        snap: &PlaybackSnapshot,
        pos_ms: i64,
        dt: f32,
        now: Instant,
    ) {
        if !snap.connected || snap.title.is_empty() {
            let msg = if !snap.connected {
                "Waiting for iPhone Apple Music…\nStart `ams-mpris` and pair via Bluetooth"
            } else {
                "Play a song on iPhone Apple Music"
            };
            paint_centered_status(painter, rect, msg, self.prefs.font_scale);
            return;
        }

        let resolved = match &snap.lyrics {
            LyricsLoadState::Idle | LyricsLoadState::Loading => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{}\n{}", snap.title, snap.artist),
                    self.prefs.font_scale,
                );
                paint_breathing_dots(
                    painter,
                    Pos2::new(rect.center().x, rect.center().y + 44.0),
                    0.5,
                    now,
                    0.75,
                );
                return;
            }
            LyricsLoadState::NotFound => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{}\n{}\n\nNo lyrics found", snap.title, snap.artist),
                    self.prefs.font_scale,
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
            );
            return;
        }

        let lines = &resolved.parsed.lines;
        if lines.is_empty() {
            paint_centered_status(painter, rect, "No lyrics available", self.prefs.font_scale);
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
        }

        let max_width = (rect.width() - 8.0).max(120.0);
        let base_inactive_size = 19.5 * self.prefs.font_scale;
        let base_active_size = 24.5 * self.prefs.font_scale;
        let trans_size = 14.5 * self.prefs.font_scale;
        let line_gap = 18.0 * self.prefs.font_scale;

        // Pre-measure all wrapped line heights to compute exact vertical layout & target scroll.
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

        for (i, line) in lines.iter().enumerate() {
            line_tops.push(y_cursor);
            let focus = self.line_focus[i];
            let font_size = base_inactive_size + (base_active_size - base_inactive_size) * focus;
            let family = if focus > 0.45 {
                FontFamily::Name(BOLD_FAMILY.into())
            } else {
                FontFamily::Proportional
            };
            let galley = painter.layout(
                line.text.clone(),
                FontId::new(font_size, family),
                Color32::WHITE,
                max_width,
            );
            let mut h = galley.size().y;
            if let Some(tr) = &line.translation {
                let tr_galley = painter.layout(
                    tr.clone(),
                    FontId::new(trans_size, FontFamily::Proportional),
                    Color32::WHITE,
                    max_width,
                );
                h += 4.0 + tr_galley.size().y;
            }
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
                paint_breathing_dots(&clipped, Pos2::new(rect.left() + 22.0, dots_y), p, now, 0.9);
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
            let base_alpha = if !resolved.parsed.is_synced {
                0.82
            } else if focus > 0.05 {
                let inactive_a = if is_past { 0.28 } else { 0.46 };
                inactive_a + (1.0 - inactive_a) * focus
            } else if is_past {
                0.28
            } else {
                0.46
            };

            let final_alpha = (base_alpha * edge_fade).clamp(0.0, 1.0);
            let font_size = base_inactive_size + (base_active_size - base_inactive_size) * focus;
            let family = if focus > 0.45 {
                FontFamily::Name(BOLD_FAMILY.into())
            } else {
                FontFamily::Proportional
            };

            let pos = Pos2::new(rect.left() + 2.0, y);

            // Word-by-word karaoke highlight if enhanced LRC word timings exist on the active line.
            if active_idx == Some(i) && !line.words.is_empty() {
                paint_word_synced_line(
                    &clipped,
                    pos,
                    max_width,
                    line,
                    effective_ms,
                    FontId::new(font_size, family.clone()),
                    edge_fade,
                );
            } else {
                paint_shadowed_text(
                    &clipped,
                    pos,
                    &line.text,
                    FontId::new(font_size, family.clone()),
                    Color32::from_rgba_unmultiplied(255, 255, 255, (final_alpha * 255.0) as u8),
                    max_width,
                    !self.prefs.glass_mode || focus > 0.5,
                );
            }

            if let Some(tr) = &line.translation {
                let primary_galley = clipped.layout(
                    line.text.clone(),
                    FontId::new(font_size, family.clone()),
                    Color32::WHITE,
                    max_width,
                );
                let tr_pos = Pos2::new(pos.x, pos.y + primary_galley.size().y + 4.0);
                let tr_alpha = (final_alpha * 0.72).clamp(0.0, 1.0);
                paint_shadowed_text(
                    &clipped,
                    tr_pos,
                    tr,
                    FontId::new(trans_size, FontFamily::Proportional),
                    Color32::from_rgba_unmultiplied(230, 235, 245, (tr_alpha * 255.0) as u8),
                    max_width,
                    !self.prefs.glass_mode,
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
                        now,
                        edge_fade * 0.85,
                    );
                }
            }
        }
    }

    /// Compact 2-line Apple cinema subtitle bar mode.
    fn paint_compact_lyrics(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        snap: &PlaybackSnapshot,
        pos_ms: i64,
        now: Instant,
    ) {
        if !snap.connected || snap.title.is_empty() {
            let msg = if !snap.connected {
                "Waiting for iPhone Apple Music…"
            } else {
                "Play a song on iPhone Apple Music"
            };
            paint_centered_status(painter, rect, msg, self.prefs.font_scale);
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
                );
                return;
            }
            LyricsLoadState::NotFound => {
                paint_centered_status(
                    painter,
                    rect,
                    &format!("{} — {}  (No lyrics)", snap.title, snap.artist),
                    self.prefs.font_scale,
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
                        now,
                        0.9,
                    );
                    let first = resolved
                        .parsed
                        .lines
                        .first()
                        .map(|l| l.text.as_str())
                        .unwrap_or("");
                    paint_centered_line(
                        painter,
                        Pos2::new(rect.center().x, rect.center().y + 18.0),
                        first,
                        FontId::new(15.5 * self.prefs.font_scale, FontFamily::Proportional),
                        Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                        max_w,
                    );
                    return;
                }
                (snap.title.clone(), snap.artist.clone())
            }
        };

        let primary_font = FontId::new(23.0 * self.prefs.font_scale, FontFamily::Name(BOLD_FAMILY.into()));
        let secondary_font = FontId::new(15.5 * self.prefs.font_scale, FontFamily::Proportional);
        let secondary_color = Color32::from_rgba_unmultiplied(255, 255, 255, 145);

        let clipped = painter.with_clip_rect(rect);
        let primary_galley = layout_centered_wrapped(&clipped, &primary, primary_font.clone(), Color32::WHITE, max_w);
        let secondary_galley = if secondary.is_empty() {
            None
        } else {
            Some(layout_centered_wrapped(
                &clipped,
                &secondary,
                secondary_font.clone(),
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

        let p_shadow = layout_centered_wrapped(
            &clipped,
            &primary,
            primary_font,
            Color32::from_rgba_unmultiplied(0, 0, 0, 190),
            max_w,
        );
        let center_x = rect.center().x;
        clipped.galley(Pos2::new(center_x, top_y + 1.5), p_shadow, Color32::BLACK);
        let primary_h = primary_galley.size().y;
        clipped.galley(Pos2::new(center_x, top_y), primary_galley, Color32::WHITE);

        if let Some(s_galley) = secondary_galley {
            let s_shadow = layout_centered_wrapped(
                &clipped,
                &secondary,
                secondary_font,
                Color32::from_rgba_unmultiplied(0, 0, 0, 110),
                max_w,
            );
            let s_y = top_y + primary_h + gap;
            clipped.galley(Pos2::new(center_x, s_y + 1.5), s_shadow, Color32::BLACK);
            clipped.galley(Pos2::new(center_x, s_y), s_galley, secondary_color);
        }
    }

    fn paint_hover_hud(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        full_rect: Rect,
        snap: &PlaybackSnapshot,
    ) {
        let a = self.hover_alpha;
        let painter = ui.painter().clone();

        // Top metadata bar
        let header_rect = Rect::from_min_max(
            Pos2::new(full_rect.left() + 18.0, full_rect.top() + 10.0),
            Pos2::new(full_rect.right() - 14.0, full_rect.top() + 42.0),
        );

        let title = if snap.title.is_empty() {
            "Apple Music Lyrics"
        } else {
            &snap.title
        };
        let subtitle = if snap.artist.is_empty() {
            if snap.connected {
                "iPhone Connected"
            } else {
                "Disconnected"
            }
        } else {
            &snap.artist
        };

        let source_label = match &snap.lyrics {
            LyricsLoadState::Ready(r) => r.source.as_str(),
            LyricsLoadState::Loading => "Searching…",
            LyricsLoadState::NotFound => "No lyrics",
            LyricsLoadState::Idle => "",
        };

        let header_text_max_w = (header_rect.width() - 120.0).max(80.0);
        let title_galley = painter.layout(
            truncate_chars(title, 34),
            FontId::new(13.0, FontFamily::Name(BOLD_FAMILY.into())),
            Color32::from_rgba_unmultiplied(255, 255, 255, (235.0 * a) as u8),
            header_text_max_w,
        );
        painter.galley(header_rect.left_top(), title_galley, Color32::WHITE);

        let sub_text = if source_label.is_empty() {
            truncate_chars(subtitle, 38)
        } else {
            format!("{}  ·  {}", truncate_chars(subtitle, 26), source_label)
        };
        let sub_galley = painter.layout(
            sub_text,
            FontId::new(11.0, FontFamily::Proportional),
            Color32::from_rgba_unmultiplied(210, 215, 228, (185.0 * a) as u8),
            header_text_max_w,
        );
        painter.galley(
            Pos2::new(header_rect.left(), header_rect.top() + 16.0),
            sub_galley,
            Color32::WHITE,
        );

        // Close button (top-right)
        let close_rect = Rect::from_center_size(
            Pos2::new(full_rect.right() - 22.0, full_rect.top() + 22.0),
            Vec2::splat(22.0),
        );
        if draw_pill_button(ui, close_rect, "×", a, false).clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // Bottom floating Apple glass control capsule
        let bar_h = 30.0;
        let bar_rect = Rect::from_min_max(
            Pos2::new(full_rect.left() + 14.0, full_rect.bottom() - bar_h - 14.0),
            Pos2::new(full_rect.right() - 26.0, full_rect.bottom() - 14.0),
        );

        painter.rect(
            bar_rect,
            CornerRadius::same(15),
            Color32::from_rgba_unmultiplied(28, 30, 38, (215.0 * a) as u8),
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(255, 255, 255, (35.0 * a) as u8),
            ),
            StrokeKind::Inside,
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(bar_rect.shrink2(Vec2::new(8.0, 2.0))), |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                if hud_chip(ui, "⏮", a, false).on_hover_text("Previous track").clicked() {
                    let _ = self.cmd_tx.send(UiCommand::Previous);
                }
                let play_icon = if snap.playing { "⏸" } else { "▶" };
                if hud_chip(ui, play_icon, a, snap.playing)
                    .on_hover_text("Play / Pause (Space)")
                    .clicked()
                {
                    let _ = self.cmd_tx.send(UiCommand::PlayPause);
                }
                if hud_chip(ui, "⏭", a, false).on_hover_text("Next track").clicked() {
                    let _ = self.cmd_tx.send(UiCommand::Next);
                }

                ui.add_space(4.0);

                // Timing offset controls
                if hud_chip(ui, "−", a, false)
                    .on_hover_text("Delay lyrics -0.2s (Left Arrow)")
                    .clicked()
                {
                    let _ = self.cmd_tx.send(UiCommand::AdjustOffsetMs(-200));
                }
                let off_label = format!("{:+.1}s", (snap.user_offset_ms as f64) / 1000.0);
                if hud_chip(ui, &off_label, a, snap.user_offset_ms != 0)
                    .on_hover_text("Click to reset timing offset")
                    .clicked()
                {
                    let _ = self.cmd_tx.send(UiCommand::ResetOffset);
                }
                if hud_chip(ui, "+", a, false)
                    .on_hover_text("Advance lyrics +0.2s (Right Arrow)")
                    .clicked()
                {
                    let _ = self.cmd_tx.send(UiCommand::AdjustOffsetMs(200));
                }

                ui.add_space(4.0);

                if hud_chip(ui, "↻", a, false)
                    .on_hover_text("Refetch lyrics from LRCLIB / NetEase")
                    .clicked()
                {
                    let _ = self.cmd_tx.send(UiCommand::RefreshLyrics);
                }

                let mode_label = if self.prefs.compact_mode { "Card" } else { "Bar" };
                if hud_chip(ui, mode_label, a, self.prefs.compact_mode)
                    .on_hover_text("Toggle Multi-line Card / 2-line Bar (C)")
                    .clicked()
                {
                    self.toggle_compact(ctx);
                }

                let style_label = if self.prefs.glass_mode { "Bare" } else { "Glass" };
                if hud_chip(ui, style_label, a, !self.prefs.glass_mode)
                    .on_hover_text("Toggle Frosted Glass / Floating Text (G)")
                    .clicked()
                {
                    self.prefs.glass_mode = !self.prefs.glass_mode;
                    self.save_prefs();
                }

                if hud_chip(ui, "A−", a, false)
                    .on_hover_text("Smaller font (-)")
                    .clicked()
                {
                    self.prefs.font_scale = (self.prefs.font_scale - 0.08).clamp(0.75, 1.5);
                    self.save_prefs();
                }
                if hud_chip(ui, "A+", a, false)
                    .on_hover_text("Larger font (+)")
                    .clicked()
                {
                    self.prefs.font_scale = (self.prefs.font_scale + 0.08).clamp(0.75, 1.5);
                    self.save_prefs();
                }

                if hud_chip(ui, "Lock", a, false)
                    .on_hover_text("Enable click-through lock (L). Unlock via `ams-lyrics --toggle-lock`")
                    .clicked()
                {
                    self.toggle_click_through(ctx);
                }
            });
        });

        // Subtle bottom-right resize grip
        let grip_rect = Rect::from_min_max(
            Pos2::new(full_rect.right() - 18.0, full_rect.bottom() - 18.0),
            full_rect.right_bottom(),
        );
        let grip_resp = ui.interact(grip_rect, ui.id().with("resize_grip"), Sense::drag());
        if grip_resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        }
        if grip_resp.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                egui::ResizeDirection::SouthEast,
            ));
        }
        let grip_col = Color32::from_rgba_unmultiplied(255, 255, 255, (90.0 * a) as u8);
        painter.line_segment(
            [
                Pos2::new(full_rect.right() - 12.0, full_rect.bottom() - 5.0),
                Pos2::new(full_rect.right() - 5.0, full_rect.bottom() - 12.0),
            ],
            Stroke::new(1.5, grip_col),
        );
    }
}

fn paint_apple_glass_backdrop(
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

    // Soft outer shadow
    painter.rect_filled(
        rect.expand(2.0),
        CornerRadius::same(24),
        Color32::from_rgba_unmultiplied(0, 0, 0, 58),
    );

    // Uniform translucent frosted glass base
    painter.rect_filled(rect, radius, base_fill);

    // Seamless full-height vertical frosted glass gradient mesh clipped mathematically to the rounded corners.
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

    // Crisp 1px Apple specular hairline border
    let border_alpha = (34.0 + 36.0 * hover_alpha) as u8;
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, border_alpha)),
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
        ((a as f32) + ((b as f32) - (a as f32)) * t).round().clamp(0.0, 255.0) as u8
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

fn mood_tint_from_seed(seed: &str) -> (f32, f32, f32) {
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

fn compute_edge_fade(y: f32, top: f32, bottom: f32) -> f32 {
    let fade_zone = ((bottom - top) * 0.18).clamp(24.0, 72.0);
    let top_f = ((y - top) / fade_zone).clamp(0.0, 1.0);
    let bot_f = ((bottom - y) / fade_zone).clamp(0.0, 1.0);
    // Smoothstep curve for graceful dissolve
    let f = top_f.min(bot_f);
    f * f * (3.0 - 2.0 * f)
}

fn paint_shadowed_text(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
    strong_shadow: bool,
) {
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
    painter.galley(pos, galley, color);
}

fn paint_word_synced_line(
    painter: &egui::Painter,
    pos: Pos2,
    max_width: f32,
    line: &LyricLine,
    effective_ms: i64,
    font: FontId,
    edge_fade: f32,
) {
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
    painter.galley(pos, galley, Color32::WHITE);
}

fn paint_breathing_dots(
    painter: &egui::Painter,
    center: Pos2,
    progress: f32,
    now: Instant,
    opacity: f32,
) {
    let phase = (now.elapsed().as_secs_f32() * 2.5).sin() * 0.15;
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

fn paint_centered_status(painter: &egui::Painter, rect: Rect, text: &str, font_scale: f32) {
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

fn layout_centered_wrapped(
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

fn paint_centered_line(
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

fn paint_toast(painter: &egui::Painter, rect: Rect, msg: &str) {
    let galley = painter.layout(
        msg.to_string(),
        FontId::new(12.0, FontFamily::Proportional),
        Color32::WHITE,
        (rect.width() - 48.0).max(160.0),
    );
    let pill = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top() + 30.0),
        galley.size() + Vec2::new(22.0, 12.0),
    );
    painter.rect(
        pill,
        CornerRadius::same(12),
        Color32::from_rgba_unmultiplied(15, 16, 22, 230),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 55)),
        StrokeKind::Inside,
    );
    painter.galley(
        Pos2::new(
            pill.center().x - galley.size().x * 0.5,
            pill.center().y - galley.size().y * 0.5,
        ),
        galley,
        Color32::WHITE,
    );
}

fn draw_pill_button(
    ui: &mut egui::Ui,
    rect: Rect,
    label: &str,
    alpha: f32,
    active: bool,
) -> Response {
    let resp = ui.interact(rect, ui.id().with(label), Sense::click());
    let bg_a = if resp.hovered() {
        110.0 * alpha
    } else if active {
        75.0 * alpha
    } else {
        38.0 * alpha
    };
    ui.painter().rect_filled(
        rect,
        CornerRadius::same((rect.height() * 0.5) as u8),
        Color32::from_rgba_unmultiplied(255, 255, 255, bg_a as u8),
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::new(13.0, FontFamily::Name(BOLD_FAMILY.into())),
        Color32::from_rgba_unmultiplied(255, 255, 255, (235.0 * alpha) as u8),
    );
    resp
}

fn hud_chip(ui: &mut egui::Ui, label: &str, alpha: f32, highlight: bool) -> Response {
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .size(11.5)
            .color(Color32::from_rgba_unmultiplied(
                255,
                255,
                255,
                (235.0 * alpha) as u8,
            )),
    )
    .fill(if highlight {
        Color32::from_rgba_unmultiplied(255, 255, 255, (48.0 * alpha) as u8)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, (14.0 * alpha) as u8)
    })
    .corner_radius(CornerRadius::same(10))
    .min_size(Vec2::new(22.0, 21.0));

    ui.add(btn)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind};
use tokio::sync::mpsc;

use crate::lyrics::cache::{LyricsCache, UiPrefs};
use crate::ui::control::ControlEvent;
use crate::ui::fonts;
use crate::ui::hud::paint_toast;
use crate::ui::mpris_client::{PlaybackSnapshot, UiCommand};
use crate::ui::render::LineHeightCache;
use crate::ui::theme::paint_apple_glass_backdrop;
use crate::ui::tray::TrayHandle;
use crate::ui::x11_pin;

/// Side effects produced by applying a [`ControlEvent`] to the overlay state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlAction {
    pub mouse_passthrough: Option<bool>,
    pub visible: Option<bool>,
    pub toast_message: Option<&'static str>,
    pub close_window: bool,
}

/// Apply a [`ControlEvent`] to `click_through` and `window_visible` and return the resulting
/// viewport/UI actions.
pub fn apply_control_event(
    click_through: &mut bool,
    window_visible: &mut bool,
    event: ControlEvent,
) -> ControlAction {
    match event {
        ControlEvent::ToggleLock => {
            *click_through = !*click_through;
            let msg = if *click_through {
                "Click-through Locked · Use tray icon, app icon, or `ams-lyrics --toggle-lock` to unlock"
            } else {
                "Overlay Unlocked"
            };
            ControlAction {
                mouse_passthrough: Some(*click_through),
                visible: None,
                toast_message: Some(msg),
                close_window: false,
            }
        }
        ControlEvent::Unlock => {
            if *click_through {
                *click_through = false;
                ControlAction {
                    mouse_passthrough: Some(false),
                    visible: None,
                    toast_message: Some("Overlay Unlocked"),
                    close_window: false,
                }
            } else {
                ControlAction {
                    mouse_passthrough: None,
                    visible: None,
                    toast_message: Some("Overlay Ready"),
                    close_window: false,
                }
            }
        }
        ControlEvent::ToggleVisible => {
            *window_visible = !*window_visible;
            ControlAction {
                mouse_passthrough: None,
                visible: Some(*window_visible),
                toast_message: if *window_visible {
                    Some("Lyrics Shown")
                } else {
                    None
                },
                close_window: false,
            }
        }
        ControlEvent::ShowAndUnlock => {
            let was_hidden = !*window_visible;
            let was_locked = *click_through;
            *window_visible = true;
            *click_through = false;
            let toast_message = match (was_hidden, was_locked) {
                (true, true) => Some("Lyrics Shown & Unlocked"),
                (true, false) => Some("Lyrics Shown"),
                (false, true) => Some("Overlay Unlocked"),
                (false, false) => Some("Overlay Ready"),
            };
            ControlAction {
                mouse_passthrough: was_locked.then_some(false),
                visible: Some(true),
                toast_message,
                close_window: false,
            }
        }
        ControlEvent::Quit => ControlAction {
            mouse_passthrough: None,
            visible: None,
            toast_message: None,
            close_window: true,
        },
    }
}

pub struct AppleLyricsApp {
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    pub(super) cmd_tx: mpsc::UnboundedSender<UiCommand>,
    pub(super) prefs: UiPrefs,
    cache: LyricsCache,

    // Smooth animation state
    pub(super) scroll_y: f32,
    pub(super) scroll_initialized: bool,
    pub(super) manual_scroll_until: Option<Instant>,
    pub(super) hover_alpha: f32,
    pub(super) line_focus: Vec<f32>,
    pub(super) last_track_key: String,
    last_frame: Instant,
    pub(super) layout_cache: LineHeightCache,

    // Click-through lock & visibility state + external D-Bus / tray / SIGUSR1 control receiver
    click_through: bool,
    window_visible: bool,
    control_rx: mpsc::UnboundedReceiver<ControlEvent>,
    tray_handle: TrayHandle,
    toast: Option<(String, Instant)>,

    // Re-apply AlwaysOnTop/EWMH floating state once window is mapped by Mutter/X11
    pub(super) started_at: Instant,
    pin_since: Instant,
    pin_applied_stage: u8,

    // Throttled window position & size persistence
    geometry_dirty_since: Option<Instant>,
    last_geometry_change: Option<Instant>,
    last_prefs_save: Instant,
    ignore_resize_until: Option<Instant>,
}

impl AppleLyricsApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        snapshot: Arc<RwLock<PlaybackSnapshot>>,
        cmd_tx: mpsc::UnboundedSender<UiCommand>,
        control_rx: mpsc::UnboundedReceiver<ControlEvent>,
        tray_handle: TrayHandle,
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

        tray_handle.update_ui_state(false, true);

        let now = Instant::now();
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
            last_frame: now,
            layout_cache: LineHeightCache::default(),
            click_through: false,
            window_visible: true,
            control_rx,
            tray_handle,
            toast: None,
            started_at: now,
            pin_since: now,
            pin_applied_stage: 0,
            geometry_dirty_since: None,
            last_geometry_change: None,
            last_prefs_save: now,
            ignore_resize_until: None,
        }
    }

    fn apply_control_action(&mut self, ctx: &egui::Context, action: ControlAction) {
        if let Some(visible) = action.visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
            if visible {
                // Re-apply AlwaysOnTop / X11 floating state after the window is mapped again.
                self.pin_applied_stage = 0;
                self.pin_since = Instant::now();
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
            }
        }
        if let Some(passthrough) = action.mouse_passthrough {
            ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(passthrough));
        }
        if let Some(msg) = action.toast_message {
            self.toast = Some((msg.to_string(), Instant::now() + Duration::from_secs(4)));
        }
        self.tray_handle
            .update_ui_state(self.click_through, self.window_visible);
        if action.close_window {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn drain_control_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.control_rx.try_recv() {
            let action =
                apply_control_event(&mut self.click_through, &mut self.window_visible, event);
            let should_close = action.close_window;
            self.apply_control_action(ctx, action);
            if should_close {
                break;
            }
        }
    }

    pub(super) fn toggle_click_through(&mut self, ctx: &egui::Context) {
        let action = apply_control_event(
            &mut self.click_through,
            &mut self.window_visible,
            ControlEvent::ToggleLock,
        );
        self.apply_control_action(ctx, action);
    }

    pub(super) fn toggle_compact(&mut self, ctx: &egui::Context) {
        self.prefs.compact_mode = !self.prefs.compact_mode;
        self.ignore_resize_until = Some(Instant::now() + Duration::from_millis(500));
        self.save_prefs();
        let [w, h] = self.prefs.active_window_size();
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
    }

    pub(super) fn save_prefs(&mut self) {
        self.cache.save_prefs(&self.prefs);
        self.geometry_dirty_since = None;
        self.last_geometry_change = None;
        self.last_prefs_save = Instant::now();
    }

    fn sync_window_geometry(&mut self, ctx: &egui::Context, now: Instant) {
        // Wait briefly after startup or re-show so the window manager finishes placement.
        if !self.window_visible
            || now.saturating_duration_since(self.pin_since) < Duration::from_millis(500)
        {
            return;
        }

        let (outer_rect, inner_rect) = ctx.input(|i| {
            let vp = i.viewport();
            (vp.outer_rect, vp.inner_rect)
        });

        let mut changed = false;

        if let Some(outer) = outer_rect {
            let pos = [outer.min.x.round(), outer.min.y.round()];
            if pos[0].is_finite()
                && pos[1].is_finite()
                && (-4000.0..=16000.0).contains(&pos[0])
                && (-4000.0..=16000.0).contains(&pos[1])
            {
                let differs = match self.prefs.window_pos {
                    Some([px, py]) => (px - pos[0]).abs() > 1.0 || (py - pos[1]).abs() > 1.0,
                    None => true,
                };
                if differs {
                    self.prefs.window_pos = Some(pos);
                    changed = true;
                }
            }
        }

        let allow_resize_record = self
            .ignore_resize_until
            .map(|until| now >= until)
            .unwrap_or(true);
        if allow_resize_record {
            self.ignore_resize_until = None;
            if let Some(inner) = inner_rect {
                let sz = [inner.width().round(), inner.height().round()];
                if sz[0].is_finite()
                    && sz[1].is_finite()
                    && (280.0..=3840.0).contains(&sz[0])
                    && (96.0..=2160.0).contains(&sz[1])
                {
                    let target = if self.prefs.compact_mode {
                        &mut self.prefs.bar_size
                    } else {
                        &mut self.prefs.card_size
                    };
                    if (target[0] - sz[0]).abs() > 1.0 || (target[1] - sz[1]).abs() > 1.0 {
                        *target = sz;
                        changed = true;
                    }
                }
            }
        }

        if changed {
            self.geometry_dirty_since.get_or_insert(now);
            self.last_geometry_change = Some(now);
        }

        if self.geometry_dirty_since.is_some() {
            let settled = self
                .last_geometry_change
                .map(|t| now.saturating_duration_since(t) >= Duration::from_millis(500))
                .unwrap_or(false);
            let throttle_due =
                now.saturating_duration_since(self.last_prefs_save) >= Duration::from_secs(2);
            if settled || throttle_due {
                self.save_prefs();
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Read all key states first and drop ctx's internal read lock before calling
        // any `ctx.send_viewport_cmd(...)` (which takes a write lock and would deadlock).
        let (
            play_pause,
            off_neg,
            off_pos,
            toggle_glass,
            toggle_compact,
            toggle_lock,
            font_up,
            font_down,
            close,
        ) = ctx.input(|i| {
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

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.geometry_dirty_since.is_some() {
            self.save_prefs();
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.08);
        self.last_frame = now;

        self.drain_control_events(ctx);

        // Mutter (GNOME X11) ignores pre-map AlwaysOnTop hints; re-apply post-map.
        if self.window_visible {
            let elapsed_ms = now.saturating_duration_since(self.pin_since).as_millis();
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
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }

        if !self.click_through {
            self.handle_shortcuts(ctx);
        }

        self.sync_window_geometry(ctx, now);

        let snap = self.snapshot.read().unwrap().clone();
        let track_key = snap.current_query().identity_key();
        if track_key != self.last_track_key {
            self.last_track_key = track_key;
            self.scroll_initialized = false;
            self.manual_scroll_until = None;
            self.line_focus.clear();
            self.layout_cache.clear();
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
                    // Bare floating text mode: show a temporary translucent dark scrim only when
                    // hovering so header metadata and HUD controls stay legible on white webpages.
                    let bg = Color32::from_rgba_unmultiplied(
                        16,
                        17,
                        22,
                        (168.0 * self.hover_alpha) as u8,
                    );
                    let border = Color32::from_rgba_unmultiplied(
                        255,
                        255,
                        255,
                        (48.0 * self.hover_alpha) as u8,
                    );
                    painter.rect(
                        full_rect,
                        CornerRadius::same(18),
                        bg,
                        Stroke::new(1.0_f32, border),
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
                    self.paint_compact_lyrics(&painter, content_rect, &snap, pos_ms);
                } else {
                    self.paint_apple_scroll_lyrics(&painter, content_rect, &snap, pos_ms, dt);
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
                        Stroke::new(
                            2.0_f32,
                            Color32::from_rgba_unmultiplied(
                                255,
                                255,
                                255,
                                (28.0 * bar_alpha) as u8,
                            ),
                        ),
                    );
                    painter.line_segment(
                        [Pos2::new(x0, y), Pos2::new(x0 + (x1 - x0) * prog, y)],
                        Stroke::new(
                            2.0_f32,
                            Color32::from_rgba_unmultiplied(
                                255,
                                255,
                                255,
                                (200.0 * bar_alpha) as u8,
                            ),
                        ),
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
            || (self.hover_alpha > 0.01 && self.hover_alpha < 0.99)
            || self.toast.is_some();
        if animating {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_apply_control_event_toggle_lock_roundtrip() {
        let mut locked = false;
        let mut visible = true;

        let lock_action = apply_control_event(&mut locked, &mut visible, ControlEvent::ToggleLock);
        assert!(locked);
        assert!(visible);
        assert_eq!(lock_action.mouse_passthrough, Some(true));
        assert_eq!(lock_action.visible, None);
        assert!(lock_action
            .toast_message
            .is_some_and(|m| m.contains("Locked")));
        assert!(!lock_action.close_window);

        let unlock_action =
            apply_control_event(&mut locked, &mut visible, ControlEvent::ToggleLock);
        assert!(!locked);
        assert!(visible);
        assert_eq!(unlock_action.mouse_passthrough, Some(false));
        assert_eq!(unlock_action.visible, None);
        assert_eq!(unlock_action.toast_message, Some("Overlay Unlocked"));
        assert!(!unlock_action.close_window);
    }

    #[test]
    fn test_apply_control_event_unlock_when_locked_vs_already_unlocked() {
        let mut locked = true;
        let mut visible = true;
        let unlocked = apply_control_event(&mut locked, &mut visible, ControlEvent::Unlock);
        assert!(!locked);
        assert!(visible);
        assert_eq!(unlocked.mouse_passthrough, Some(false));
        assert_eq!(unlocked.visible, None);
        assert_eq!(unlocked.toast_message, Some("Overlay Unlocked"));
        assert!(!unlocked.close_window);

        // Unlocking when already unlocked leaves passthrough untouched and shows "Overlay Ready".
        let ready = apply_control_event(&mut locked, &mut visible, ControlEvent::Unlock);
        assert!(!locked);
        assert_eq!(ready.mouse_passthrough, None);
        assert_eq!(ready.visible, None);
        assert_eq!(ready.toast_message, Some("Overlay Ready"));
        assert!(!ready.close_window);
    }

    #[test]
    fn test_apply_control_event_toggle_visible_and_show_and_unlock() {
        let mut locked = false;
        let mut visible = true;

        let hide = apply_control_event(&mut locked, &mut visible, ControlEvent::ToggleVisible);
        assert!(!visible);
        assert_eq!(hide.visible, Some(false));
        assert_eq!(hide.mouse_passthrough, None);
        assert_eq!(hide.toast_message, None);
        assert!(!hide.close_window);

        let show = apply_control_event(&mut locked, &mut visible, ControlEvent::ToggleVisible);
        assert!(visible);
        assert_eq!(show.visible, Some(true));
        assert_eq!(show.toast_message, Some("Lyrics Shown"));

        // Hidden + locked -> ShowAndUnlock restores BOTH visibility and unlocked state.
        locked = true;
        visible = false;
        let both = apply_control_event(&mut locked, &mut visible, ControlEvent::ShowAndUnlock);
        assert!(!locked);
        assert!(visible);
        assert_eq!(both.visible, Some(true));
        assert_eq!(both.mouse_passthrough, Some(false));
        assert_eq!(both.toast_message, Some("Lyrics Shown & Unlocked"));
        assert!(!both.close_window);

        // Already visible & unlocked -> keeps visible=Some(true), passthrough=None.
        let ready = apply_control_event(&mut locked, &mut visible, ControlEvent::ShowAndUnlock);
        assert!(!locked);
        assert!(visible);
        assert_eq!(ready.visible, Some(true));
        assert_eq!(ready.mouse_passthrough, None);
        assert_eq!(ready.toast_message, Some("Overlay Ready"));
    }

    #[test]
    fn test_apply_control_event_quit_requests_close() {
        let mut locked = true;
        let mut visible = true;
        let quit = apply_control_event(&mut locked, &mut visible, ControlEvent::Quit);
        assert!(quit.close_window);
        assert_eq!(quit.mouse_passthrough, None);
        assert_eq!(quit.visible, None);
        assert_eq!(quit.toast_message, None);
    }
}

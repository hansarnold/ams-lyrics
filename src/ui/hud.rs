use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Vec2,
};

use crate::ui::app::AppleLyricsApp;
use crate::ui::fonts::BOLD_FAMILY;
use crate::ui::mpris_client::{LyricsLoadState, PlaybackSnapshot, UiCommand};
use crate::ui::theme::layout_single_line_elided;
use crate::ui::tray::{classify_connection_state, ConnectionVisualState};

fn status_dot_rgb(state: ConnectionVisualState) -> (u8, u8, u8) {
    match state {
        ConnectionVisualState::ActiveMusic => (0x34, 0xC7, 0x59), // #34C759
        ConnectionVisualState::ConnectedIdleOrFiltered => (0xFF, 0xCC, 0x00), // #FFCC00
        ConnectionVisualState::Disconnected => (0xFF, 0x5A, 0x5F), // #FF5A5F
    }
}

pub(crate) fn format_status_tooltip(snap: &PlaybackSnapshot) -> String {
    let mut lines = Vec::with_capacity(5);

    if !snap.daemon_running {
        lines.push("Status: ams-mpris daemon offline".to_string());
    } else if !snap.ble_connected {
        lines.push("Status: iPhone disconnected (daemon running)".to_string());
        if !snap.last_error.trim().is_empty() {
            lines.push(format!("Error: {}", snap.last_error.trim()));
        }
    } else {
        let device = if snap.device_name.trim().is_empty() {
            "iPhone"
        } else {
            snap.device_name.trim()
        };
        if !snap.device_address.trim().is_empty() {
            lines.push(format!("Device: {device} ({})", snap.device_address.trim()));
        } else {
            lines.push(format!("Device: {device}"));
        }

        if !snap.ios_player_name.trim().is_empty() {
            lines.push(format!("iOS Player: {}", snap.ios_player_name.trim()));
        }
        if !snap.filtered_reason.trim().is_empty() {
            lines.push(format!("Filtered: {}", snap.filtered_reason.trim()));
        }
    }

    if snap.daemon_running {
        if snap.last_event_age_secs >= 0 {
            lines.push(format!("Last BLE event: {}s ago", snap.last_event_age_secs));
        } else {
            lines.push("Last BLE event: none".to_string());
        }
    }

    let lyrics_line = match &snap.lyrics {
        LyricsLoadState::Ready(r) => {
            let offset_secs = (snap.user_offset_ms as f64) / 1000.0;
            format!("Lyrics: {} ({offset_secs:+.1}s)", r.source)
        }
        LyricsLoadState::Loading => "Lyrics: Searching…".to_string(),
        LyricsLoadState::NotFound => "Lyrics: Not found".to_string(),
        LyricsLoadState::Idle => "Lyrics: Idle".to_string(),
    };
    lines.push(lyrics_line);

    lines.join("\n")
}

impl AppleLyricsApp {
    pub(super) fn paint_hover_hud(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        full_rect: Rect,
        snap: &PlaybackSnapshot,
    ) {
        let a = self.hover_alpha;
        let painter = ui.painter().clone();

        // Close button (top-right)
        let close_rect = Rect::from_center_size(
            Pos2::new(full_rect.right() - 22.0, full_rect.top() + 22.0),
            Vec2::splat(22.0),
        );
        if draw_close_button(ui, close_rect, a)
            .on_hover_text("Close (Esc)")
            .clicked()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // Top metadata bar filling all available horizontal width before the close button.
        let header_left = full_rect.left() + 18.0;
        let header_top = full_rect.top() + 10.0;

        // Minimal hover-only 7px status dot to the left of the song title.
        let dot_radius = 3.5_f32;
        let dot_center = Pos2::new(header_left + dot_radius, header_top + 7.5);
        let (dr, dg, db) = status_dot_rgb(classify_connection_state(snap));
        painter.circle_filled(
            dot_center,
            dot_radius + 1.5,
            Color32::from_rgba_unmultiplied(dr, dg, db, (42.0 * a) as u8),
        );
        painter.circle_filled(
            dot_center,
            dot_radius,
            Color32::from_rgba_unmultiplied(dr, dg, db, (245.0 * a) as u8),
        );
        let dot_hit_rect = Rect::from_center_size(dot_center, Vec2::splat(16.0));
        ui.interact(dot_hit_rect, ui.id().with("status_dot"), Sense::hover())
            .on_hover_text(format_status_tooltip(snap));

        let title_left = header_left + 13.0;
        let title_max_w = (close_rect.left() - 10.0 - title_left).max(50.0);
        let header_text_max_w = (close_rect.left() - 10.0 - header_left).max(60.0);

        let title = if snap.title.is_empty() {
            "Apple Music Lyrics"
        } else {
            &snap.title
        };
        let subtitle = if snap.artist.is_empty() {
            if snap.ble_connected {
                if !snap.filtered_reason.is_empty() {
                    snap.filtered_reason.as_str()
                } else if !snap.device_name.is_empty() {
                    snap.device_name.as_str()
                } else {
                    "iPhone Connected"
                }
            } else if snap.connected {
                "iPhone Connected"
            } else if snap.daemon_running {
                "iPhone Disconnected"
            } else {
                "Daemon Offline"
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

        let title_galley = layout_single_line_elided(
            &painter,
            title,
            FontId::new(13.0, FontFamily::Name(BOLD_FAMILY.into())),
            Color32::from_rgba_unmultiplied(255, 255, 255, (235.0 * a) as u8),
            title_max_w,
        );
        painter.galley(
            Pos2::new(title_left, header_top),
            title_galley,
            Color32::WHITE,
        );

        let sub_font = FontId::new(11.0, FontFamily::Proportional);
        let sub_color = Color32::from_rgba_unmultiplied(210, 215, 228, (185.0 * a) as u8);
        let sub_pos = Pos2::new(header_left, header_top + 16.0);

        if source_label.is_empty() {
            let sub_galley = layout_single_line_elided(
                &painter,
                subtitle,
                sub_font,
                sub_color,
                header_text_max_w,
            );
            painter.galley(sub_pos, sub_galley, Color32::WHITE);
        } else {
            let suffix = format!("  ·  {source_label}");
            let suffix_galley = painter.layout_no_wrap(suffix.clone(), sub_font.clone(), sub_color);
            let suffix_w = suffix_galley.size().x;
            if suffix_w + 48.0 <= header_text_max_w {
                let artist_max_w = header_text_max_w - suffix_w;
                let artist_galley = layout_single_line_elided(
                    &painter,
                    subtitle,
                    sub_font,
                    sub_color,
                    artist_max_w,
                );
                let artist_w = artist_galley.size().x;
                painter.galley(sub_pos, artist_galley, Color32::WHITE);
                painter.galley(
                    Pos2::new(sub_pos.x + artist_w, sub_pos.y),
                    suffix_galley,
                    Color32::WHITE,
                );
            } else {
                let combined = format!("{subtitle}{suffix}");
                let sub_galley = layout_single_line_elided(
                    &painter,
                    &combined,
                    sub_font,
                    sub_color,
                    header_text_max_w,
                );
                painter.galley(sub_pos, sub_galley, Color32::WHITE);
            }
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
                1.0_f32,
                Color32::from_rgba_unmultiplied(255, 255, 255, (35.0 * a) as u8),
            ),
            StrokeKind::Inside,
        );

        ui.scope_builder(
            egui::UiBuilder::new().max_rect(bar_rect.shrink2(Vec2::new(8.0, 2.0))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    if hud_chip(ui, "⏮", a, false)
                        .on_hover_text("Previous track")
                        .clicked()
                    {
                        let _ = self.cmd_tx.send(UiCommand::Previous);
                    }
                    let play_icon = if snap.playing { "⏸" } else { "▶" };
                    if hud_chip(ui, play_icon, a, snap.playing)
                        .on_hover_text("Play / Pause (Space)")
                        .clicked()
                    {
                        let _ = self.cmd_tx.send(UiCommand::PlayPause);
                    }
                    if hud_chip(ui, "⏭", a, false)
                        .on_hover_text("Next track")
                        .clicked()
                    {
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
                        self.layout_cache.clear();
                        let _ = self.cmd_tx.send(UiCommand::RefreshLyrics);
                    }

                    let mode_label = if self.prefs.compact_mode {
                        "Card"
                    } else {
                        "Bar"
                    };
                    if hud_chip(ui, mode_label, a, self.prefs.compact_mode)
                        .on_hover_text("Toggle Multi-line Card / 2-line Bar (C)")
                        .clicked()
                    {
                        self.toggle_compact(ctx);
                    }

                    let style_label = if self.prefs.glass_mode {
                        "Bare"
                    } else {
                        "Glass"
                    };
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
                        .on_hover_text(
                            "Enable click-through lock (L). Unlock by clicking app icon or `ams-lyrics --toggle-lock`",
                        )
                        .clicked()
                    {
                        self.toggle_click_through(ctx);
                    }
                });
            },
        );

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
            Stroke::new(1.5_f32, grip_col),
        );
    }
}

pub(crate) fn paint_toast(painter: &egui::Painter, rect: Rect, msg: &str) {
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
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 55)),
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

/// Crisp vector-drawn circular close button with mathematically centered `×`.
fn draw_close_button(ui: &mut egui::Ui, rect: Rect, alpha: f32) -> Response {
    let resp = ui.interact(rect, ui.id().with("close_btn"), Sense::click());
    let bg_a = if resp.hovered() {
        110.0 * alpha
    } else {
        38.0 * alpha
    };
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same((rect.height() * 0.5) as u8),
        Color32::from_rgba_unmultiplied(255, 255, 255, bg_a as u8),
    );

    let center = rect.center();
    let half = 3.8;
    let stroke = Stroke::new(
        1.6_f32,
        Color32::from_rgba_unmultiplied(255, 255, 255, (235.0 * alpha) as u8),
    );
    painter.line_segment(
        [
            Pos2::new(center.x - half, center.y - half),
            Pos2::new(center.x + half, center.y + half),
        ],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x + half, center.y - half),
            Pos2::new(center.x - half, center.y + half),
        ],
        stroke,
    );
    resp
}

fn hud_chip(ui: &mut egui::Ui, label: &str, alpha: f32, highlight: bool) -> Response {
    let btn = egui::Button::new(egui::RichText::new(label).size(11.5).color(
        Color32::from_rgba_unmultiplied(255, 255, 255, (235.0 * alpha) as u8),
    ))
    .fill(if highlight {
        Color32::from_rgba_unmultiplied(255, 255, 255, (48.0 * alpha) as u8)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, (14.0 * alpha) as u8)
    })
    .corner_radius(CornerRadius::same(10))
    .min_size(Vec2::new(22.0, 21.0));

    ui.add(btn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::lrc::ParsedLyrics;
    use crate::lyrics::ResolvedLyrics;

    #[test]
    fn test_status_dot_colors_match_spec() {
        assert_eq!(
            status_dot_rgb(ConnectionVisualState::ActiveMusic),
            (0x34, 0xC7, 0x59)
        );
        assert_eq!(
            status_dot_rgb(ConnectionVisualState::ConnectedIdleOrFiltered),
            (0xFF, 0xCC, 0x00)
        );
        assert_eq!(
            status_dot_rgb(ConnectionVisualState::Disconnected),
            (0xFF, 0x5A, 0x5F)
        );
    }

    #[test]
    fn test_format_status_tooltip_live_diagnostics() {
        let offline = PlaybackSnapshot::default();
        let tip_off = format_status_tooltip(&offline);
        assert!(tip_off.contains("daemon offline"));
        assert!(tip_off.contains("Lyrics: Idle"));
        assert!(!tip_off.contains("Error:"));

        let disconnected_err = PlaybackSnapshot {
            daemon_running: true,
            ble_connected: false,
            last_error: "Failed to subscribe to AMS Entity Update: Not connected (try restarting the bluetooth service if stuck)".to_string(),
            ..Default::default()
        };
        let tip_err = format_status_tooltip(&disconnected_err);
        assert!(tip_err.contains("Status: iPhone disconnected (daemon running)"));
        assert!(tip_err.contains(
            "Error: Failed to subscribe to AMS Entity Update: Not connected (try restarting the bluetooth service if stuck)"
        ));

        let connected = PlaybackSnapshot {
            daemon_running: true,
            ble_connected: true,
            device_name: "hans的iPhone".to_string(),
            device_address: "AA:BB:CC:DD:EE:FF".to_string(),
            ios_player_name: "Bilibili".to_string(),
            filtered_reason: "Video app filtered: Bilibili".to_string(),
            last_event_age_secs: 5,
            last_error: "stale error should be hidden when connected".to_string(),
            user_offset_ms: 200,
            lyrics: LyricsLoadState::Ready(ResolvedLyrics {
                parsed: ParsedLyrics {
                    lines: Vec::new(),
                    is_synced: true,
                    offset_ms: 0,
                },
                source: "LRCLIB · Cache".to_string(),
                instrumental: false,
            }),
            ..Default::default()
        };
        let tip = format_status_tooltip(&connected);
        assert!(tip.contains("Device: hans的iPhone (AA:BB:CC:DD:EE:FF)"));
        assert!(tip.contains("iOS Player: Bilibili"));
        assert!(tip.contains("Filtered: Video app filtered: Bilibili"));
        assert!(tip.contains("Last BLE event: 5s ago"));
        assert!(tip.contains("Lyrics: LRCLIB · Cache (+0.2s)"));
        assert!(!tip.contains("Error:"));
    }
}

use std::sync::{Arc, OnceLock};

use ksni::menu::{MenuItem, StandardItem};
use ksni::TrayMethods;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::ui::control::ControlEvent;
use crate::ui::mpris_client::{LyricsLoadState, PlaybackSnapshot, UiCommand};

const ICON_SIZE: i32 = 22;

/// High-level visual state shared by the system tray icon and hover status dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionVisualState {
    /// BLE connected and actively playing music (not filtered).
    ActiveMusic,
    /// BLE connected, but paused, idle, or filtered (e.g. video/browser app).
    ConnectedIdleOrFiltered,
    /// BLE disconnected or `ams-mpris` daemon offline.
    Disconnected,
}

/// Classify a [`PlaybackSnapshot`] into a [`ConnectionVisualState`].
pub fn classify_connection_state(snap: &PlaybackSnapshot) -> ConnectionVisualState {
    if !snap.daemon_running || !snap.ble_connected {
        ConnectionVisualState::Disconnected
    } else if snap.playing && snap.filtered_reason.is_empty() {
        ConnectionVisualState::ActiveMusic
    } else {
        ConnectionVisualState::ConnectedIdleOrFiltered
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TrayLyricsState {
    #[default]
    Idle,
    Loading,
    Ready(String),
    NotFound,
}

impl From<&LyricsLoadState> for TrayLyricsState {
    fn from(value: &LyricsLoadState) -> Self {
        match value {
            LyricsLoadState::Idle => Self::Idle,
            LyricsLoadState::Loading => Self::Loading,
            LyricsLoadState::Ready(r) => Self::Ready(r.source.clone()),
            LyricsLoadState::NotFound => Self::NotFound,
        }
    }
}

/// Display state rendered by the StatusNotifierItem tray icon and menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    pub daemon_running: bool,
    pub ble_connected: bool,
    pub device_name: String,
    pub ios_player_name: String,
    pub filtered_reason: String,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub lyrics: TrayLyricsState,
    pub user_offset_ms: i64,
    pub click_through: bool,
    pub window_visible: bool,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            daemon_running: false,
            ble_connected: false,
            device_name: String::new(),
            ios_player_name: String::new(),
            filtered_reason: String::new(),
            playing: false,
            title: String::new(),
            artist: String::new(),
            lyrics: TrayLyricsState::Idle,
            user_offset_ms: 0,
            click_through: false,
            window_visible: true,
        }
    }
}

impl TrayState {
    pub fn visual_state(&self) -> ConnectionVisualState {
        if !self.daemon_running || !self.ble_connected {
            ConnectionVisualState::Disconnected
        } else if self.playing && self.filtered_reason.is_empty() {
            ConnectionVisualState::ActiveMusic
        } else {
            ConnectionVisualState::ConnectedIdleOrFiltered
        }
    }

    fn apply_snapshot(&mut self, snap: &PlaybackSnapshot) -> bool {
        let next_lyrics = TrayLyricsState::from(&snap.lyrics);
        let changed = self.daemon_running != snap.daemon_running
            || self.ble_connected != snap.ble_connected
            || self.device_name != snap.device_name
            || self.ios_player_name != snap.ios_player_name
            || self.filtered_reason != snap.filtered_reason
            || self.playing != snap.playing
            || self.title != snap.title
            || self.artist != snap.artist
            || self.lyrics != next_lyrics
            || self.user_offset_ms != snap.user_offset_ms;

        if changed {
            self.daemon_running = snap.daemon_running;
            self.ble_connected = snap.ble_connected;
            self.device_name.clone_from(&snap.device_name);
            self.ios_player_name.clone_from(&snap.ios_player_name);
            self.filtered_reason.clone_from(&snap.filtered_reason);
            self.playing = snap.playing;
            self.title.clone_from(&snap.title);
            self.artist.clone_from(&snap.artist);
            self.lyrics = next_lyrics;
            self.user_offset_ms = snap.user_offset_ms;
        }
        changed
    }

    fn apply_ui_state(&mut self, click_through: bool, window_visible: bool) -> bool {
        let changed = self.click_through != click_through || self.window_visible != window_visible;
        if changed {
            self.click_through = click_through;
            self.window_visible = window_visible;
        }
        changed
    }
}

/// Non-blocking, cloneable handle for pushing state updates to the system tray service.
#[derive(Clone, Default)]
pub struct TrayHandle {
    tx: Option<watch::Sender<TrayState>>,
}

impl TrayHandle {
    /// Returns a no-op handle used when `--no-tray` is specified.
    pub fn disabled() -> Self {
        Self { tx: None }
    }

    /// Update playback, daemon, and lyrics metadata fields without touching UI lock/visibility flags.
    pub fn update_from_snapshot(&self, snap: &PlaybackSnapshot) {
        if let Some(tx) = &self.tx {
            tx.send_if_modified(|state| state.apply_snapshot(snap));
        }
    }

    /// Update click-through lock and window visibility state without touching playback fields.
    pub fn update_ui_state(&self, click_through: bool, window_visible: bool) {
        if let Some(tx) = &self.tx {
            tx.send_if_modified(|state| state.apply_ui_state(click_through, window_visible));
        }
    }
}

/// Format the connection status header line shown in the tray menu.
pub fn format_connection_label(state: &TrayState) -> String {
    if !state.daemon_running {
        return "ams-mpris Daemon Offline".to_string();
    }
    if !state.ble_connected {
        return "iPhone Disconnected (Daemon Running)".to_string();
    }

    let device = if state.device_name.trim().is_empty() {
        "iPhone"
    } else {
        state.device_name.trim()
    };

    if !state.filtered_reason.trim().is_empty() {
        let reason = state.filtered_reason.trim();
        if reason.starts_with("Video app filtered") {
            if !state.ios_player_name.trim().is_empty() {
                format!(
                    "Connected: {device} · Video Filtered ({})",
                    state.ios_player_name.trim()
                )
            } else {
                format!("Connected: {device} · Video Filtered")
            }
        } else {
            format!("Connected: {device} · {reason}")
        }
    } else if !state.ios_player_name.trim().is_empty() {
        format!("Connected: {device} ({})", state.ios_player_name.trim())
    } else {
        format!("Connected: {device}")
    }
}

/// Format the now-playing header line shown in the tray menu.
pub fn format_now_playing_label(state: &TrayState) -> String {
    let title = state.title.trim();
    if title.is_empty() {
        return "No active track".to_string();
    }
    let artist = state.artist.trim();
    if artist.is_empty() {
        format!("♪ {title}")
    } else {
        format!("♪ {title} — {artist}")
    }
}

/// Format the lyrics source & offset header line shown in the tray menu.
pub fn format_lyrics_label(state: &TrayState) -> String {
    match &state.lyrics {
        TrayLyricsState::Ready(source) => {
            let offset_secs = (state.user_offset_ms as f64) / 1000.0;
            format!("Lyrics: {source} ({offset_secs:+.1}s)")
        }
        TrayLyricsState::Loading => "Lyrics: Searching…".to_string(),
        TrayLyricsState::NotFound => "Lyrics: Not found".to_string(),
        TrayLyricsState::Idle => "Lyrics: Idle".to_string(),
    }
}

pub fn lock_menu_label(click_through: bool) -> &'static str {
    if click_through {
        "Unlock Click-Through"
    } else {
        "Lock Click-Through"
    }
}

pub fn visibility_menu_label(window_visible: bool) -> &'static str {
    if window_visible {
        "Hide Lyrics"
    } else {
        "Show Lyrics"
    }
}

/// Escape underscores for DBusMenu labels (single `_` denotes an access key mnemonic).
pub fn escape_menu_label(text: &str) -> String {
    text.replace('_', "__")
}

/// Distance from point `p` to line segment `a..=b`.
fn segment_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq > 1e-6 {
        (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

/// Signed distance to a slightly tilted elliptical note head.
fn note_head_sdf(px: f32, py: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
    // Rotate by -20 degrees for a classic musical note tilt.
    let dx = px - cx;
    let dy = py - cy;
    let cos_a = 0.9397_f32;
    let sin_a = -0.3420_f32;
    let u = dx * cos_a - dy * sin_a;
    let v = dx * sin_a + dy * cos_a;
    let k = ((u / rx).powi(2) + (v / ry).powi(2)).sqrt();
    (k - 1.0) * rx.min(ry)
}

/// Generate a crisp 22x22 ARGB32 (network byte order) circular badge icon with a beamed music note.
pub fn generate_tray_icon(state: ConnectionVisualState) -> ksni::Icon {
    let (base_r, base_g, base_b) = match state {
        ConnectionVisualState::ActiveMusic => (52.0_f32, 199.0_f32, 89.0_f32), // #34C759
        ConnectionVisualState::ConnectedIdleOrFiltered => (245.0_f32, 176.0_f32, 20.0_f32), // Amber
        ConnectionVisualState::Disconnected => (122.0_f32, 127.0_f32, 138.0_f32), // Slate gray
    };
    let (note_r, note_g, note_b) = match state {
        ConnectionVisualState::ActiveMusic => (255.0_f32, 255.0_f32, 255.0_f32),
        ConnectionVisualState::ConnectedIdleOrFiltered => (255.0_f32, 255.0_f32, 255.0_f32),
        ConnectionVisualState::Disconnected => (235.0_f32, 238.0_f32, 244.0_f32),
    };

    let size = ICON_SIZE as usize;
    let mut data = Vec::with_capacity(size * size * 4);
    let center = (ICON_SIZE as f32 - 1.0) * 0.5; // 10.5
    let radius = 9.5_f32;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32;
            let py = y as f32;

            let dist = ((px - center).powi(2) + (py - center).powi(2)).sqrt();
            let badge_alpha = (radius + 0.5 - dist).clamp(0.0, 1.0);

            if badge_alpha <= 0.001 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            // Subtle vertical depth shading and crisp rim highlight for dark & light panels.
            let shade = 1.06 - 0.14 * (py / (ICON_SIZE as f32 - 1.0));
            let rim = (1.0 - (dist - (radius - 0.9)).abs()).clamp(0.0, 1.0) * 0.14;
            let mut r = (base_r * shade + 255.0 * rim).clamp(0.0, 255.0);
            let mut g = (base_g * shade + 255.0 * rim).clamp(0.0, 255.0);
            let mut b = (base_b * shade + 255.0 * rim).clamp(0.0, 255.0);

            // Beamed eighth notes (♫) drawn with smooth SDF primitives.
            let d_head_l = note_head_sdf(px, py, 7.2, 14.3, 2.2, 1.55);
            let d_head_r = note_head_sdf(px, py, 13.3, 13.2, 2.2, 1.55);
            let d_stem_l = segment_dist(px, py, 8.85, 13.8, 8.85, 6.7) - 0.72;
            let d_stem_r = segment_dist(px, py, 14.95, 12.7, 14.95, 5.7) - 0.72;
            let d_beam = segment_dist(px, py, 8.85, 6.8, 14.95, 5.8) - 1.05;
            let note_sdf = d_head_l
                .min(d_head_r)
                .min(d_stem_l)
                .min(d_stem_r)
                .min(d_beam);
            let note_cov = (0.5 - note_sdf).clamp(0.0, 1.0);

            if note_cov > 0.0 {
                r = r * (1.0 - note_cov) + note_r * note_cov;
                g = g * (1.0 - note_cov) + note_g * note_cov;
                b = b * (1.0 - note_cov) + note_b * note_cov;
            }

            let a = (badge_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            data.push(a);
            data.push(r.round().clamp(0.0, 255.0) as u8);
            data.push(g.round().clamp(0.0, 255.0) as u8);
            data.push(b.round().clamp(0.0, 255.0) as u8);
        }
    }

    ksni::Icon {
        width: ICON_SIZE,
        height: ICON_SIZE,
        data,
    }
}

fn cached_tray_icon(state: ConnectionVisualState) -> ksni::Icon {
    static GREEN: OnceLock<ksni::Icon> = OnceLock::new();
    static AMBER: OnceLock<ksni::Icon> = OnceLock::new();
    static GRAY: OnceLock<ksni::Icon> = OnceLock::new();

    match state {
        ConnectionVisualState::ActiveMusic => GREEN
            .get_or_init(|| generate_tray_icon(ConnectionVisualState::ActiveMusic))
            .clone(),
        ConnectionVisualState::ConnectedIdleOrFiltered => AMBER
            .get_or_init(|| generate_tray_icon(ConnectionVisualState::ConnectedIdleOrFiltered))
            .clone(),
        ConnectionVisualState::Disconnected => GRAY
            .get_or_init(|| generate_tray_icon(ConnectionVisualState::Disconnected))
            .clone(),
    }
}

struct AmsLyricsTray {
    state: TrayState,
    cmd_tx: mpsc::UnboundedSender<UiCommand>,
    control_tx: mpsc::UnboundedSender<ControlEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
}

impl AmsLyricsTray {
    fn dispatch_control(&self, event: ControlEvent) {
        let _ = self.control_tx.send(event);
        (self.repaint_cb)();
    }

    fn dispatch_cmd(&self, cmd: UiCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl ksni::Tray for AmsLyricsTray {
    fn id(&self) -> String {
        "ams-lyrics".to_string()
    }

    fn title(&self) -> String {
        "Apple Music Lyrics".to_string()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![cached_tray_icon(self.state.visual_state())]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let conn = format_connection_label(&self.state);
        let track = format_now_playing_label(&self.state);
        ksni::ToolTip {
            title: "Apple Music Lyrics".to_string(),
            description: format!("{conn}\n{track}"),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.dispatch_control(ControlEvent::ShowAndUnlock);
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        warn!(
            "StatusNotifierWatcher offline ({reason:?}); tray will re-register if watcher returns"
        );
        true
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: escape_menu_label(&format_connection_label(&self.state)),
                enabled: false,
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: escape_menu_label(&format_now_playing_label(&self.state)),
                enabled: false,
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: escape_menu_label(&format_lyrics_label(&self.state)),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Play / Pause".to_string(),
                activate: Box::new(|tray: &mut Self| tray.dispatch_cmd(UiCommand::PlayPause)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Next Track".to_string(),
                activate: Box::new(|tray: &mut Self| tray.dispatch_cmd(UiCommand::Next)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Previous Track".to_string(),
                activate: Box::new(|tray: &mut Self| tray.dispatch_cmd(UiCommand::Previous)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: lock_menu_label(self.state.click_through).to_string(),
                activate: Box::new(|tray: &mut Self| {
                    tray.dispatch_control(ControlEvent::ToggleLock)
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: visibility_menu_label(self.state.window_visible).to_string(),
                activate: Box::new(|tray: &mut Self| {
                    tray.dispatch_control(ControlEvent::ToggleVisible)
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Reconnect BLE & Refresh".to_string(),
                activate: Box::new(|tray: &mut Self| tray.dispatch_cmd(UiCommand::ReconnectBle)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".to_string(),
                activate: Box::new(|tray: &mut Self| tray.dispatch_control(ControlEvent::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Spawn the background StatusNotifierItem system tray service.
///
/// If the desktop environment does not provide `org.kde.StatusNotifierWatcher`, a warning is
/// logged and the overlay continues running normally without a tray icon.
pub fn spawn_tray(
    cmd_tx: mpsc::UnboundedSender<UiCommand>,
    control_tx: mpsc::UnboundedSender<ControlEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) -> TrayHandle {
    let (state_tx, mut state_rx) = watch::channel(TrayState::default());

    if let Err(err) = std::thread::Builder::new()
        .name("ams-lyrics-tray".to_string())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                warn!("Failed to build Tokio runtime for system tray; continuing without tray");
                return;
            };

            rt.block_on(async move {
                let initial_state = state_rx.borrow_and_update().clone();
                let tray = AmsLyricsTray {
                    state: initial_state,
                    cmd_tx,
                    control_tx,
                    repaint_cb,
                };

                let handle = match tray.spawn().await {
                    Ok(h) => {
                        info!("System tray icon registered (StatusNotifierItem)");
                        h
                    }
                    Err(err) => {
                        warn!("System tray icon unavailable ({err}); continuing without tray icon");
                        return;
                    }
                };

                while state_rx.changed().await.is_ok() {
                    let next_state = state_rx.borrow_and_update().clone();
                    if handle
                        .update(|t| {
                            t.state = next_state;
                        })
                        .await
                        .is_none()
                    {
                        break;
                    }
                }

                handle.shutdown().await;
            });
        })
    {
        warn!("Failed to spawn system tray thread ({err}); continuing without tray icon");
        return TrayHandle::disabled();
    }

    TrayHandle { tx: Some(state_tx) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::lrc::ParsedLyrics;
    use crate::lyrics::ResolvedLyrics;

    fn sample_resolved(source: &str) -> ResolvedLyrics {
        ResolvedLyrics {
            parsed: ParsedLyrics {
                lines: Vec::new(),
                is_synced: true,
                offset_ms: 0,
            },
            source: source.to_string(),
            instrumental: false,
        }
    }

    #[test]
    fn test_classify_connection_state() {
        // Daemon offline -> Disconnected
        let mut snap = PlaybackSnapshot::default();
        assert_eq!(
            classify_connection_state(&snap),
            ConnectionVisualState::Disconnected
        );

        // Daemon running, BLE disconnected -> Disconnected
        snap.daemon_running = true;
        snap.ble_connected = false;
        assert_eq!(
            classify_connection_state(&snap),
            ConnectionVisualState::Disconnected
        );

        // BLE connected, paused -> ConnectedIdleOrFiltered
        snap.ble_connected = true;
        snap.playing = false;
        assert_eq!(
            classify_connection_state(&snap),
            ConnectionVisualState::ConnectedIdleOrFiltered
        );

        // BLE connected, playing music -> ActiveMusic
        snap.playing = true;
        snap.filtered_reason.clear();
        assert_eq!(
            classify_connection_state(&snap),
            ConnectionVisualState::ActiveMusic
        );

        // BLE connected, playing video app filtered -> ConnectedIdleOrFiltered
        snap.filtered_reason = "Video app filtered: Bilibili".to_string();
        assert_eq!(
            classify_connection_state(&snap),
            ConnectionVisualState::ConnectedIdleOrFiltered
        );
    }

    #[test]
    fn test_generate_tray_icon_dimensions_and_distinct_colors() {
        let green = generate_tray_icon(ConnectionVisualState::ActiveMusic);
        let amber = generate_tray_icon(ConnectionVisualState::ConnectedIdleOrFiltered);
        let gray = generate_tray_icon(ConnectionVisualState::Disconnected);

        for icon in [&green, &amber, &gray] {
            assert_eq!(icon.width, 22);
            assert_eq!(icon.height, 22);
            assert_eq!(icon.data.len(), 22 * 22 * 4);
            // Corner pixel (0, 0) must be fully transparent.
            assert_eq!(&icon.data[0..4], &[0, 0, 0, 0]);
        }

        // Sample an interior badge pixel (x=4, y=10 -> inside circle, outside note strokes).
        let idx = (10 * 22 + 4) * 4;
        let g_px = &green.data[idx..idx + 4];
        let a_px = &amber.data[idx..idx + 4];
        let z_px = &gray.data[idx..idx + 4];

        // All interior badge pixels should be opaque.
        assert_eq!(g_px[0], 255);
        assert_eq!(a_px[0], 255);
        assert_eq!(z_px[0], 255);

        // Green icon has dominant G channel; amber has high R & G and low B; gray has balanced RGB.
        assert!(g_px[2] > g_px[1] && g_px[2] > g_px[3], "green px: {g_px:?}");
        assert!(a_px[1] > a_px[3] && a_px[2] > a_px[3], "amber px: {a_px:?}");
        assert!(
            (z_px[1] as i16 - z_px[2] as i16).abs() <= 15
                && (z_px[2] as i16 - z_px[3] as i16).abs() <= 15,
            "gray px: {z_px:?}"
        );
    }

    #[test]
    fn test_format_connection_label() {
        let mut st = TrayState::default();
        assert_eq!(format_connection_label(&st), "ams-mpris Daemon Offline");

        st.daemon_running = true;
        assert_eq!(
            format_connection_label(&st),
            "iPhone Disconnected (Daemon Running)"
        );

        st.ble_connected = true;
        st.device_name = "hans的iPhone".to_string();
        st.ios_player_name = "Music".to_string();
        assert_eq!(
            format_connection_label(&st),
            "Connected: hans的iPhone (Music)"
        );

        st.ios_player_name = "Bilibili".to_string();
        st.filtered_reason = "Video app filtered: Bilibili".to_string();
        assert_eq!(
            format_connection_label(&st),
            "Connected: hans的iPhone · Video Filtered (Bilibili)"
        );

        st.ios_player_name.clear();
        st.filtered_reason = "Long non-music content (>20m) filtered".to_string();
        assert_eq!(
            format_connection_label(&st),
            "Connected: hans的iPhone · Long non-music content (>20m) filtered"
        );

        st.device_name.clear();
        st.filtered_reason.clear();
        assert_eq!(format_connection_label(&st), "Connected: iPhone");
    }

    #[test]
    fn test_format_now_playing_and_lyrics_labels() {
        let mut st = TrayState::default();
        assert_eq!(format_now_playing_label(&st), "No active track");
        assert_eq!(format_lyrics_label(&st), "Lyrics: Idle");

        st.title = "DOWN BY LAW".to_string();
        assert_eq!(format_now_playing_label(&st), "♪ DOWN BY LAW");

        st.artist = "Killer Mike".to_string();
        assert_eq!(format_now_playing_label(&st), "♪ DOWN BY LAW — Killer Mike");

        st.lyrics = TrayLyricsState::Loading;
        assert_eq!(format_lyrics_label(&st), "Lyrics: Searching…");

        st.lyrics = TrayLyricsState::NotFound;
        assert_eq!(format_lyrics_label(&st), "Lyrics: Not found");

        st.lyrics = TrayLyricsState::Ready("LRCLIB · Cache".to_string());
        st.user_offset_ms = 0;
        assert_eq!(format_lyrics_label(&st), "Lyrics: LRCLIB · Cache (+0.0s)");

        st.user_offset_ms = -400;
        assert_eq!(format_lyrics_label(&st), "Lyrics: LRCLIB · Cache (-0.4s)");
    }

    #[test]
    fn test_dynamic_menu_labels_and_escape() {
        assert_eq!(lock_menu_label(false), "Lock Click-Through");
        assert_eq!(lock_menu_label(true), "Unlock Click-Through");
        assert_eq!(visibility_menu_label(true), "Hide Lyrics");
        assert_eq!(visibility_menu_label(false), "Show Lyrics");
        assert_eq!(escape_menu_label("track_name_v2"), "track__name__v2");
    }

    #[test]
    fn test_tray_state_independent_updates_and_change_detection() {
        let mut st = TrayState::default();
        let snap = PlaybackSnapshot {
            daemon_running: true,
            ble_connected: true,
            device_name: "My iPhone".to_string(),
            ios_player_name: "Music".to_string(),
            playing: true,
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            lyrics: LyricsLoadState::Ready(sample_resolved("LRCLIB")),
            user_offset_ms: 200,
            ..Default::default()
        };

        assert!(st.apply_snapshot(&snap));
        // Applying identical snapshot reports no modification.
        assert!(!st.apply_snapshot(&snap));

        // Updating UI flags preserves snapshot fields.
        assert!(st.apply_ui_state(true, false));
        assert!(!st.apply_ui_state(true, false));
        assert_eq!(st.title, "Song");
        assert!(st.click_through);
        assert!(!st.window_visible);

        // Updating snapshot again preserves UI flags.
        let mut snap2 = snap.clone();
        snap2.playing = false;
        assert!(st.apply_snapshot(&snap2));
        assert!(st.click_through);
        assert!(!st.window_visible);
        assert!(!st.playing);
    }
}

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::time::interval;
use tracing::{debug, info, warn};
use zbus::zvariant::OwnedValue;
use zbus::{Connection, Proxy};

use crate::lyrics::cache::LyricsCache;
use crate::lyrics::{LyricsFetcher, ResolvedLyrics, TrackQuery};
use crate::mpris::{MPRIS_BUS_NAME, MPRIS_OBJECT_PATH};
use crate::ui::tray::TrayHandle;

pub const DAEMON_STATUS_BUS_NAME: &str = "io.github.hansarnold.AmsMpris";
pub const DAEMON_STATUS_OBJECT_PATH: &str = "/io/github/hansarnold/AmsMpris";
pub const DAEMON_STATUS_INTERFACE: &str = "io.github.hansarnold.AmsMpris";

const DAEMON_STATUS_POLL_EVERY_TICKS: u64 = 4;

#[derive(Debug, Clone)]
pub enum LyricsLoadState {
    Idle,
    Loading,
    Ready(ResolvedLyrics),
    NotFound,
}

#[derive(Debug, Clone)]
pub struct PlaybackSnapshot {
    pub connected: bool,
    pub player_bus: String,
    pub daemon_running: bool,
    pub ble_connected: bool,
    pub device_name: String,
    pub device_address: String,
    pub ios_player_name: String,
    pub filtered_reason: String,
    pub last_event_age_secs: i64,
    pub last_error: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
    pub playing: bool,
    pub rate: f64,
    pub anchor_position_ms: i64,
    pub anchor_instant: Instant,
    pub user_offset_ms: i64,
    pub lyrics: LyricsLoadState,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            connected: false,
            player_bus: String::new(),
            daemon_running: false,
            ble_connected: false,
            device_name: String::new(),
            device_address: String::new(),
            ios_player_name: String::new(),
            filtered_reason: String::new(),
            last_event_age_secs: -1,
            last_error: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            playing: false,
            rate: 1.0,
            anchor_position_ms: 0,
            anchor_instant: Instant::now(),
            user_offset_ms: 0,
            lyrics: LyricsLoadState::Idle,
        }
    }
}

impl PlaybackSnapshot {
    /// Smoothly interpolated live playback position in milliseconds.
    pub fn current_position_ms(&self) -> i64 {
        let raw = if self.playing {
            let dt_ms = (self.anchor_instant.elapsed().as_secs_f64() * self.rate.max(0.0) * 1000.0)
                .round() as i64;
            self.anchor_position_ms.saturating_add(dt_ms)
        } else {
            self.anchor_position_ms
        };
        let clamped = raw.max(0);
        if self.duration_ms > 0 {
            clamped.min(self.duration_ms)
        } else {
            clamped
        }
    }

    pub fn current_query(&self) -> TrackQuery {
        TrackQuery {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            duration_secs: (self.duration_ms as f64) / 1000.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum UiCommand {
    PlayPause,
    Next,
    Previous,
    AdjustOffsetMs(i64),
    ResetOffset,
    RefreshLyrics,
    ReconnectBle,
}

pub fn spawn_backend(
    preferred_player: Option<String>,
    allow_any_player: bool,
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
    tray_handle: TrayHandle,
) {
    std::thread::Builder::new()
        .name("ams-lyrics-backend".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Failed to create tokio runtime");
            rt.block_on(run_backend_loop(
                preferred_player,
                allow_any_player,
                snapshot,
                cmd_rx,
                repaint_cb,
                tray_handle,
            ));
        })
        .expect("Failed to spawn backend thread");
}

const TRACK_CHANGE_DEBOUNCE: Duration = Duration::from_millis(150);
const MAX_TRACK_DEBOUNCE: Duration = Duration::from_millis(600);

#[derive(Clone)]
struct LyricsFetchContext {
    fetcher: Arc<LyricsFetcher>,
    cache: Arc<Mutex<LyricsCache>>,
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
    tray_handle: TrayHandle,
    fetch_gen: Arc<AtomicU64>,
}

struct PendingLyricsFetch {
    query: TrackQuery,
    first_seen: tokio::time::Instant,
    deadline: tokio::time::Instant,
}

impl PendingLyricsFetch {
    fn new(query: TrackQuery, now: tokio::time::Instant) -> Self {
        Self {
            query,
            first_seen: now,
            deadline: now + TRACK_CHANGE_DEBOUNCE,
        }
    }

    /// Update the pending track query when metadata changes during the debounce window.
    /// Returns `true` if the debounce deadline was extended, or `false` if metadata is
    /// unchanged or the maximum debounce cap has elapsed.
    fn update(&mut self, next: TrackQuery, now: tokio::time::Instant) -> bool {
        if queries_match(&self.query, &next) {
            return false;
        }
        let identity_changed = self.query.identity_key() != next.identity_key();
        self.query = next;
        if identity_changed {
            self.first_seen = now;
            self.deadline = now + TRACK_CHANGE_DEBOUNCE;
            return true;
        }
        let cap = self.first_seen + MAX_TRACK_DEBOUNCE;
        if now < cap {
            self.deadline = (now + TRACK_CHANGE_DEBOUNCE).min(cap);
            true
        } else {
            false
        }
    }
}

fn queries_match(a: &TrackQuery, b: &TrackQuery) -> bool {
    a.title == b.title
        && a.artist == b.artist
        && a.album == b.album
        && (a.duration_secs - b.duration_secs).abs() < 0.5
}

fn apply_polled_snapshot(
    snap: &mut PlaybackSnapshot,
    bus: &str,
    polled: &PolledPlayer,
    track_changed: bool,
) {
    let prev_pos = snap.current_position_ms();
    let pos_jump = (polled.position_ms - prev_pos).abs();

    snap.connected = true;
    snap.player_bus = bus.to_string();
    snap.title = polled.title.clone();
    snap.artist = polled.artist.clone();
    snap.album = polled.album.clone();
    snap.duration_ms = polled.duration_ms;

    // Re-anchor smoothly when play state changes, track changes, or drift > 250ms.
    if track_changed
        || snap.playing != polled.playing
        || (snap.rate - polled.rate).abs() > 1e-3
        || pos_jump > 250
    {
        snap.anchor_position_ms = polled.position_ms;
        snap.anchor_instant = Instant::now();
    }
    snap.playing = polled.playing;
    snap.rate = polled.rate;
}

fn clear_disconnected_snapshot(snap: &mut PlaybackSnapshot) {
    snap.connected = false;
    snap.playing = false;
    snap.player_bus.clear();
    snap.title.clear();
    snap.artist.clear();
    snap.album.clear();
    snap.duration_ms = 0;
    snap.anchor_position_ms = 0;
    snap.anchor_instant = Instant::now();
    snap.lyrics = LyricsLoadState::Idle;
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonStatus {
    ble_connected: bool,
    device_name: String,
    device_address: String,
    ios_player_name: String,
    filtered_reason: String,
    last_event_age_secs: i64,
    last_error: String,
}

fn parse_daemon_status(map: &HashMap<String, OwnedValue>) -> DaemonStatus {
    DaemonStatus {
        ble_connected: extract_bool(map, "ble_connected").unwrap_or(false),
        device_name: extract_string(map, "device_name").unwrap_or_default(),
        device_address: extract_string(map, "device_address").unwrap_or_default(),
        ios_player_name: extract_string(map, "player_name").unwrap_or_default(),
        filtered_reason: extract_string(map, "filtered_reason").unwrap_or_default(),
        last_event_age_secs: extract_i64(map, "last_event_age_secs").unwrap_or(-1),
        last_error: extract_string(map, "last_error").unwrap_or_default(),
    }
}

/// Apply polled daemon status into `snap`, gracefully degrading when running against an older
/// `ams-mpris` binary that exposes MPRIS2 (`org.mpris.MediaPlayer2.iphone_ams`) without
/// `io.github.hansarnold.AmsMpris`.
fn apply_daemon_status(
    snap: &mut PlaybackSnapshot,
    polled: Option<&DaemonStatus>,
    active_bus: Option<&str>,
) -> bool {
    let prev = (
        snap.daemon_running,
        snap.ble_connected,
        snap.device_name.clone(),
        snap.device_address.clone(),
        snap.ios_player_name.clone(),
        snap.filtered_reason.clone(),
        snap.last_event_age_secs,
        snap.last_error.clone(),
    );

    if let Some(status) = polled {
        snap.daemon_running = true;
        snap.ble_connected = status.ble_connected;
        snap.device_name.clone_from(&status.device_name);
        snap.device_address.clone_from(&status.device_address);
        snap.ios_player_name.clone_from(&status.ios_player_name);
        snap.filtered_reason.clone_from(&status.filtered_reason);
        snap.last_event_age_secs = status.last_event_age_secs;
        snap.last_error.clone_from(&status.last_error);
    } else if active_bus == Some(MPRIS_BUS_NAME) {
        // Legacy ams-mpris without io.github.hansarnold.AmsMpris interface.
        snap.daemon_running = true;
        snap.ble_connected = snap.playing || !snap.title.is_empty();
        snap.device_name.clear();
        snap.device_address.clear();
        snap.ios_player_name.clear();
        snap.filtered_reason.clear();
        snap.last_event_age_secs = -1;
        snap.last_error.clear();
    } else {
        snap.daemon_running = false;
        snap.ble_connected = false;
        snap.device_name.clear();
        snap.device_address.clear();
        snap.ios_player_name.clear();
        snap.filtered_reason.clear();
        snap.last_event_age_secs = -1;
        snap.last_error.clear();
    }

    prev != (
        snap.daemon_running,
        snap.ble_connected,
        snap.device_name.clone(),
        snap.device_address.clone(),
        snap.ios_player_name.clone(),
        snap.filtered_reason.clone(),
        snap.last_event_age_secs,
        snap.last_error.clone(),
    )
}

async fn run_backend_loop(
    preferred_player: Option<String>,
    allow_any_player: bool,
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    mut cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
    tray_handle: TrayHandle,
) {
    let conn = match Connection::session().await {
        Ok(c) => c,
        Err(err) => {
            warn!("Failed to connect to Session D-Bus: {err}");
            return;
        }
    };

    let fetch_ctx = LyricsFetchContext {
        fetcher: Arc::new(LyricsFetcher::new()),
        cache: Arc::new(Mutex::new(LyricsCache::open())),
        snapshot: Arc::clone(&snapshot),
        repaint_cb: Arc::clone(&repaint_cb),
        tray_handle: tray_handle.clone(),
        fetch_gen: Arc::new(AtomicU64::new(0)),
    };

    let mut active_bus: Option<String> = None;
    let mut last_track_key = String::new();
    let mut pending_fetch: Option<PendingLyricsFetch> = None;
    let mut tick_count: u64 = 0;

    let mut tick = interval(Duration::from_millis(250));

    loop {
        tokio::select! {
            _ = tick.tick() => {
                let poll_daemon = tick_count.is_multiple_of(DAEMON_STATUS_POLL_EVERY_TICKS);
                tick_count = tick_count.wrapping_add(1);

                let target_bus = pick_mpris_bus(&conn, preferred_player.as_deref(), allow_any_player).await;
                if target_bus != active_bus {
                    if let Some(ref b) = target_bus {
                        info!("Attached lyrics overlay to MPRIS2 player: {b}");
                    } else if active_bus.is_some() {
                        info!("MPRIS2 player disconnected");
                    }
                    active_bus = target_bus.clone();
                }

                let daemon_status = if poll_daemon {
                    Some(poll_daemon_status(&conn).await)
                } else {
                    None
                };

                let Some(bus) = active_bus.as_deref() else {
                    if pending_fetch.take().is_some() {
                        fetch_ctx.fetch_gen.fetch_add(1, Ordering::AcqRel);
                    }
                    last_track_key.clear();
                    let mut snap = snapshot.write().unwrap();
                    let mut needs_repaint = false;
                    if snap.connected {
                        clear_disconnected_snapshot(&mut snap);
                        needs_repaint = true;
                    }
                    if let Some(ref maybe_status) = daemon_status {
                        if apply_daemon_status(&mut snap, maybe_status.as_ref(), None) {
                            needs_repaint = true;
                        }
                    }
                    tray_handle.update_from_snapshot(&snap);
                    drop(snap);
                    if needs_repaint {
                        repaint_cb();
                    }
                    continue;
                };

                match poll_player(&conn, bus).await {
                    Ok(polled) => {
                        let new_query = polled.to_query();
                        let track_key = new_query.identity_key();
                        let track_changed = new_query.is_valid() && track_key != last_track_key;

                        {
                            let mut snap = snapshot.write().unwrap();
                            apply_polled_snapshot(&mut snap, bus, &polled, track_changed);
                            if let Some(ref maybe_status) = daemon_status {
                                apply_daemon_status(&mut snap, maybe_status.as_ref(), Some(bus));
                            }

                            if !new_query.is_valid() {
                                snap.lyrics = LyricsLoadState::Idle;
                                last_track_key.clear();
                                pending_fetch = None;
                                fetch_ctx.fetch_gen.fetch_add(1, Ordering::AcqRel);
                            } else if track_changed {
                                last_track_key = track_key;
                                snap.user_offset_ms =
                                    fetch_ctx.cache.lock().unwrap().get_offset_ms(&new_query);
                                snap.lyrics = LyricsLoadState::Loading;
                                // Invalidate any in-flight fetch for the previous track and
                                // debounce ~150ms so split BLE AMS notifications settle first.
                                fetch_ctx.fetch_gen.fetch_add(1, Ordering::AcqRel);
                                pending_fetch = Some(PendingLyricsFetch::new(
                                    new_query,
                                    tokio::time::Instant::now(),
                                ));
                            } else if let Some(ref mut pending) = pending_fetch {
                                pending.update(new_query, tokio::time::Instant::now());
                            }
                            tray_handle.update_from_snapshot(&snap);
                        }

                        repaint_cb();
                    }
                    Err(err) => {
                        debug!("Failed polling MPRIS player '{bus}': {err}");
                        if let Some(ref maybe_status) = daemon_status {
                            let mut snap = snapshot.write().unwrap();
                            let changed =
                                apply_daemon_status(&mut snap, maybe_status.as_ref(), Some(bus));
                            tray_handle.update_from_snapshot(&snap);
                            drop(snap);
                            if changed {
                                repaint_cb();
                            }
                        }
                    }
                }
            }

            _ = async {
                match &pending_fetch {
                    Some(pending) => tokio::time::sleep_until(pending.deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(mut pending) = pending_fetch.take() else {
                    continue;
                };
                let Some(bus) = active_bus.as_deref() else {
                    continue;
                };

                // Re-poll MPRIS to ensure split BLE AMS attributes (Artist, Duration, Title)
                // have settled before issuing any HTTP lookup.
                if let Ok(polled) = poll_player(&conn, bus).await {
                    let latest_query = polled.to_query();
                    if !latest_query.is_valid() {
                        fetch_ctx.fetch_gen.fetch_add(1, Ordering::AcqRel);
                        let mut snap = snapshot.write().unwrap();
                        apply_polled_snapshot(&mut snap, bus, &polled, false);
                        snap.lyrics = LyricsLoadState::Idle;
                        last_track_key.clear();
                        tray_handle.update_from_snapshot(&snap);
                        drop(snap);
                        repaint_cb();
                        continue;
                    }

                    let latest_key = latest_query.identity_key();
                    let key_changed = latest_key != last_track_key;
                    let keep_waiting =
                        pending.update(latest_query.clone(), tokio::time::Instant::now());

                    if key_changed || keep_waiting {
                        let mut snap = snapshot.write().unwrap();
                        apply_polled_snapshot(&mut snap, bus, &polled, key_changed);
                        if key_changed {
                            last_track_key = latest_key;
                            snap.user_offset_ms =
                                fetch_ctx.cache.lock().unwrap().get_offset_ms(&latest_query);
                            snap.lyrics = LyricsLoadState::Loading;
                        }
                        tray_handle.update_from_snapshot(&snap);
                        drop(snap);
                        repaint_cb();
                    }

                    if keep_waiting {
                        pending_fetch = Some(pending);
                        continue;
                    }
                }

                trigger_lyrics_fetch(pending.query, false, fetch_ctx.clone());
            }

            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                match cmd {
                    UiCommand::PlayPause => {
                        if let Some(bus) = active_bus.as_deref() {
                            let _ = call_player_method(&conn, bus, "PlayPause").await;
                        }
                    }
                    UiCommand::Next => {
                        if let Some(bus) = active_bus.as_deref() {
                            let _ = call_player_method(&conn, bus, "Next").await;
                        }
                    }
                    UiCommand::Previous => {
                        if let Some(bus) = active_bus.as_deref() {
                            let _ = call_player_method(&conn, bus, "Previous").await;
                        }
                    }
                    UiCommand::AdjustOffsetMs(delta) => {
                        let query = {
                            let mut snap = snapshot.write().unwrap();
                            snap.user_offset_ms = (snap.user_offset_ms + delta).clamp(-30_000, 30_000);
                            tray_handle.update_from_snapshot(&snap);
                            (snap.current_query(), snap.user_offset_ms)
                        };
                        if query.0.is_valid() {
                            fetch_ctx.cache.lock().unwrap().set_offset_ms(&query.0, query.1);
                        }
                        repaint_cb();
                    }
                    UiCommand::ResetOffset => {
                        let query = {
                            let mut snap = snapshot.write().unwrap();
                            snap.user_offset_ms = 0;
                            tray_handle.update_from_snapshot(&snap);
                            snap.current_query()
                        };
                        if query.is_valid() {
                            fetch_ctx.cache.lock().unwrap().set_offset_ms(&query, 0);
                        }
                        repaint_cb();
                    }
                    UiCommand::RefreshLyrics => {
                        info!("Manual refresh requested: syncing iPhone AMS state, MPRIS2 session, and lyrics");
                        if should_refresh_daemon(
                            active_bus.as_deref(),
                            preferred_player.as_deref(),
                            allow_any_player,
                        ) {
                            match call_daemon_refresh(&conn).await {
                                Ok(()) => {
                                    // Give iPhone a brief window to push the refreshed AMS snapshot
                                    // into ams-mpris before polling MPRIS2 and querying lyrics.
                                    tokio::time::sleep(Duration::from_millis(250)).await;
                                }
                                Err(err) => {
                                    debug!(
                                        "Could not call {}.Refresh on session D-Bus: {err}",
                                        DAEMON_STATUS_INTERFACE
                                    );
                                }
                            }
                        }
                        refresh_mpris_and_lyrics(
                            &conn,
                            preferred_player.as_deref(),
                            allow_any_player,
                            &mut active_bus,
                            &mut last_track_key,
                            &mut pending_fetch,
                            &fetch_ctx,
                            true,
                        )
                        .await;
                    }
                    UiCommand::ReconnectBle => {
                        info!("BLE reconnect & full refresh requested");
                        if let Err(err) = call_daemon_reconnect(&conn).await {
                            warn!(
                                "Failed to call {}.Reconnect on session D-Bus: {err}",
                                DAEMON_STATUS_INTERFACE
                            );
                        }
                        refresh_mpris_and_lyrics(
                            &conn,
                            preferred_player.as_deref(),
                            allow_any_player,
                            &mut active_bus,
                            &mut last_track_key,
                            &mut pending_fetch,
                            &fetch_ctx,
                            true,
                        )
                        .await;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn refresh_mpris_and_lyrics(
    conn: &Connection,
    preferred_player: Option<&str>,
    allow_any_player: bool,
    active_bus: &mut Option<String>,
    last_track_key: &mut String,
    pending_fetch: &mut Option<PendingLyricsFetch>,
    fetch_ctx: &LyricsFetchContext,
    poll_daemon: bool,
) {
    let _ = active_bus.take();
    last_track_key.clear();
    *pending_fetch = None;
    fetch_ctx.fetch_gen.fetch_add(1, Ordering::AcqRel);

    *active_bus = pick_mpris_bus(conn, preferred_player, allow_any_player).await;
    let daemon_status = if poll_daemon {
        Some(poll_daemon_status(conn).await)
    } else {
        None
    };

    if let Some(bus) = active_bus.as_deref() {
        match poll_player(conn, bus).await {
            Ok(polled) => {
                let new_query = polled.to_query();
                let should_fetch = !polled.stopped && new_query.is_valid();
                {
                    let mut snap = fetch_ctx.snapshot.write().unwrap();
                    apply_polled_snapshot(&mut snap, bus, &polled, true);
                    if let Some(ref maybe_status) = daemon_status {
                        apply_daemon_status(&mut snap, maybe_status.as_ref(), Some(bus));
                    }
                    if should_fetch {
                        *last_track_key = new_query.identity_key();
                        snap.user_offset_ms =
                            fetch_ctx.cache.lock().unwrap().get_offset_ms(&new_query);
                        snap.lyrics = LyricsLoadState::Loading;
                    } else {
                        snap.lyrics = LyricsLoadState::Idle;
                    }
                    fetch_ctx.tray_handle.update_from_snapshot(&snap);
                }
                if should_fetch {
                    trigger_lyrics_fetch(new_query, true, fetch_ctx.clone());
                }
                (fetch_ctx.repaint_cb)();
            }
            Err(err) => {
                debug!("Refresh failed polling MPRIS player '{bus}': {err}");
                *active_bus = None;
                {
                    let mut snap = fetch_ctx.snapshot.write().unwrap();
                    clear_disconnected_snapshot(&mut snap);
                    if let Some(ref maybe_status) = daemon_status {
                        apply_daemon_status(&mut snap, maybe_status.as_ref(), None);
                    }
                    fetch_ctx.tray_handle.update_from_snapshot(&snap);
                }
                (fetch_ctx.repaint_cb)();
            }
        }
    } else {
        {
            let mut snap = fetch_ctx.snapshot.write().unwrap();
            clear_disconnected_snapshot(&mut snap);
            if let Some(ref maybe_status) = daemon_status {
                apply_daemon_status(&mut snap, maybe_status.as_ref(), None);
            }
            fetch_ctx.tray_handle.update_from_snapshot(&snap);
        }
        (fetch_ctx.repaint_cb)();
    }
}

fn trigger_lyrics_fetch(query: TrackQuery, force_refresh: bool, ctx: LyricsFetchContext) {
    let my_gen = ctx.fetch_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let expected_key = query.identity_key();
    tokio::spawn(async move {
        let resolved = ctx.fetcher.fetch(&query, &ctx.cache, force_refresh).await;

        // Ignore late responses if a newer fetch started or the track changed while fetching.
        if ctx.fetch_gen.load(Ordering::Acquire) != my_gen {
            return;
        }
        let mut snap = ctx.snapshot.write().unwrap();
        if ctx.fetch_gen.load(Ordering::Acquire) != my_gen
            || snap.current_query().identity_key() != expected_key
        {
            return;
        }
        snap.lyrics = match resolved {
            Some(r) => {
                info!(
                    "Loaded lyrics for '{} - {}' from {} (synced={}, lines={})",
                    query.artist,
                    query.title,
                    r.source,
                    r.parsed.is_synced,
                    r.parsed.lines.len()
                );
                LyricsLoadState::Ready(r)
            }
            None => {
                info!("No lyrics found for '{} - {}'", query.artist, query.title);
                LyricsLoadState::NotFound
            }
        };
        ctx.tray_handle.update_from_snapshot(&snap);
        drop(snap);
        (ctx.repaint_cb)();
    });
}

struct PolledPlayer {
    title: String,
    artist: String,
    album: String,
    duration_ms: i64,
    playing: bool,
    stopped: bool,
    rate: f64,
    position_ms: i64,
}

impl PolledPlayer {
    fn to_query(&self) -> TrackQuery {
        TrackQuery {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            duration_secs: (self.duration_ms as f64) / 1000.0,
        }
    }
}

const EXCLUDED_BROWSER_BUS_KEYWORDS: &[&str] = &[
    "chromium",
    "chrome",
    "firefox",
    "edge",
    "brave",
    "vivaldi",
    "opera",
    "zen",
    "mozilla",
    "plasma-browser-integration",
];

/// Returns `true` if the MPRIS2 bus name belongs to a desktop web browser.
pub fn is_browser_mpris_bus(bus_name: &str) -> bool {
    let suffix = bus_name
        .strip_prefix("org.mpris.MediaPlayer2.")
        .unwrap_or(bus_name)
        .to_ascii_lowercase();
    EXCLUDED_BROWSER_BUS_KEYWORDS
        .iter()
        .any(|kw| suffix.contains(kw))
}

fn candidate_mpris_buses(
    mpris_names: &[String],
    preferred: Option<&str>,
    allow_any_player: bool,
) -> Vec<String> {
    if let Some(pref) = preferred {
        let full = if pref.starts_with("org.mpris.MediaPlayer2.") {
            pref.to_string()
        } else {
            format!("org.mpris.MediaPlayer2.{pref}")
        };
        if let Some(exact) = mpris_names.iter().find(|n| *n == &full) {
            return vec![exact.clone()];
        }
        let instance_prefix = format!("{full}.");
        if let Some(prefixed) = mpris_names.iter().find(|n| n.starts_with(&instance_prefix)) {
            return vec![prefixed.clone()];
        }
        return Vec::new();
    }

    // Strict default: only attach to our iPhone AMS bridge so desktop browsers/apps
    // can never hijack the lyrics overlay.
    if !allow_any_player {
        return mpris_names
            .iter()
            .find(|n| n.as_str() == MPRIS_BUS_NAME)
            .cloned()
            .into_iter()
            .collect();
    }

    // Even with --any-player, exclude browser MPRIS2 buses unless explicitly named via --player.
    mpris_names
        .iter()
        .filter(|n| !is_browser_mpris_bus(n))
        .cloned()
        .collect()
}

async fn pick_mpris_bus(
    conn: &Connection,
    preferred: Option<&str>,
    allow_any_player: bool,
) -> Option<String> {
    let dbus_proxy = Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    .ok()?;

    let names: Vec<String> = dbus_proxy.call("ListNames", &()).await.ok()?;
    let mpris_names: Vec<String> = names
        .into_iter()
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .collect();

    let candidates = candidate_mpris_buses(&mpris_names, preferred, allow_any_player);
    if candidates.len() <= 1 {
        return candidates.into_iter().next();
    }

    // Prefer our iPhone AMS bridge whenever it is present and has a track or is active.
    if candidates.iter().any(|n| n == MPRIS_BUS_NAME) {
        if let Ok(polled) = poll_player(conn, MPRIS_BUS_NAME).await {
            if polled.playing || !polled.title.is_empty() {
                return Some(MPRIS_BUS_NAME.to_string());
            }
        }
    }

    // Otherwise prefer any actively playing non-browser MPRIS player.
    for bus in &candidates {
        if bus == MPRIS_BUS_NAME {
            continue;
        }
        if let Ok(polled) = poll_player(conn, bus).await {
            if polled.playing {
                return Some(bus.clone());
            }
        }
    }

    // Fallback to iphone_ams even if currently stopped, else first available player.
    if candidates.iter().any(|n| n == MPRIS_BUS_NAME) {
        return Some(MPRIS_BUS_NAME.to_string());
    }
    candidates.into_iter().next()
}

async fn poll_player(conn: &Connection, bus: &str) -> zbus::Result<PolledPlayer> {
    let proxy = Proxy::new(
        conn,
        bus,
        MPRIS_OBJECT_PATH,
        "org.mpris.MediaPlayer2.Player",
    )
    .await?;

    let status: String = proxy
        .get_property("PlaybackStatus")
        .await
        .unwrap_or_else(|_| "Stopped".to_string());
    let rate: f64 = proxy.get_property("Rate").await.unwrap_or(1.0);
    let position_us: i64 = proxy.get_property("Position").await.unwrap_or(0);
    let metadata: HashMap<String, OwnedValue> =
        proxy.get_property("Metadata").await.unwrap_or_default();

    let title = extract_string(&metadata, "xesam:title").unwrap_or_default();
    let album = extract_string(&metadata, "xesam:album").unwrap_or_default();
    let artist = extract_artist(&metadata).unwrap_or_default();
    let duration_us = extract_i64(&metadata, "mpris:length").unwrap_or(0);

    Ok(PolledPlayer {
        title,
        artist,
        album,
        duration_ms: (duration_us / 1000).max(0),
        playing: status == "Playing",
        stopped: status == "Stopped",
        rate: if rate > 0.0 { rate } else { 1.0 },
        position_ms: (position_us / 1000).max(0),
    })
}

async fn call_player_method(conn: &Connection, bus: &str, method: &str) -> zbus::Result<()> {
    let proxy = Proxy::new(
        conn,
        bus,
        MPRIS_OBJECT_PATH,
        "org.mpris.MediaPlayer2.Player",
    )
    .await?;
    let _: () = proxy.call(method, &()).await?;
    Ok(())
}

async fn poll_daemon_status(conn: &Connection) -> Option<DaemonStatus> {
    let proxy = Proxy::new(
        conn,
        DAEMON_STATUS_BUS_NAME,
        DAEMON_STATUS_OBJECT_PATH,
        DAEMON_STATUS_INTERFACE,
    )
    .await
    .ok()?;

    let map: HashMap<String, OwnedValue> = proxy.call("GetStatus", &()).await.ok()?;
    Some(parse_daemon_status(&map))
}

fn should_refresh_daemon(
    active_bus: Option<&str>,
    preferred_player: Option<&str>,
    allow_any_player: bool,
) -> bool {
    if let Some(pref) = preferred_player {
        let is_ams = pref == "iphone_ams" || pref == MPRIS_BUS_NAME;
        if !is_ams {
            return false;
        }
    }
    if allow_any_player {
        if let Some(bus) = active_bus {
            return bus == MPRIS_BUS_NAME;
        }
    }
    true
}

async fn call_daemon_refresh(conn: &Connection) -> zbus::Result<()> {
    let proxy = Proxy::new(
        conn,
        DAEMON_STATUS_BUS_NAME,
        DAEMON_STATUS_OBJECT_PATH,
        DAEMON_STATUS_INTERFACE,
    )
    .await?;
    let _: () = proxy.call("Refresh", &()).await?;
    Ok(())
}

async fn call_daemon_reconnect(conn: &Connection) -> zbus::Result<()> {
    let proxy = Proxy::new(
        conn,
        DAEMON_STATUS_BUS_NAME,
        DAEMON_STATUS_OBJECT_PATH,
        DAEMON_STATUS_INTERFACE,
    )
    .await?;
    let _: () = proxy.call("Reconnect", &()).await?;
    Ok(())
}

fn extract_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = map.get(key)?;
    bool::try_from(val.try_clone().ok()?).ok()
}

fn extract_string(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = map.get(key)?;
    String::try_from(val.try_clone().ok()?).ok()
}

fn extract_artist(map: &HashMap<String, OwnedValue>) -> Option<String> {
    let val = map.get("xesam:artist")?;
    if let Ok(list) = Vec::<String>::try_from(val.try_clone().ok()?) {
        let joined = list.join(", ");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    String::try_from(val.try_clone().ok()?).ok()
}

fn extract_i64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<i64> {
    let val = map.get(key)?;
    if let Ok(v) = i64::try_from(val.try_clone().ok()?) {
        return Some(v);
    }
    if let Ok(v) = u64::try_from(val.try_clone().ok()?) {
        return Some(v as i64);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_current_position_paused_does_not_interpolate_and_clamps() {
        let past = Instant::now() - Duration::from_secs(5);
        let mut snap = PlaybackSnapshot {
            playing: false,
            rate: 1.0,
            anchor_position_ms: 12_345,
            anchor_instant: past,
            duration_ms: 60_000,
            ..Default::default()
        };
        assert_eq!(snap.current_position_ms(), 12_345);

        // Negative anchor clamps to 0.
        snap.anchor_position_ms = -500;
        assert_eq!(snap.current_position_ms(), 0);

        // Position past duration clamps to duration_ms.
        snap.anchor_position_ms = 90_000;
        assert_eq!(snap.current_position_ms(), 60_000);
    }

    #[test]
    fn test_current_position_playing_interpolates_with_rate_and_clamps() {
        let anchor = Instant::now() - Duration::from_millis(1_000);
        let snap = PlaybackSnapshot {
            playing: true,
            rate: 1.0,
            anchor_position_ms: 10_000,
            anchor_instant: anchor,
            duration_ms: 60_000,
            ..Default::default()
        };
        let pos = snap.current_position_ms();
        assert!(
            (11_000..=11_250).contains(&pos),
            "expected ~11000ms, got {pos}ms"
        );

        // Double speed (rate = 2.0) advances twice as fast.
        let fast = PlaybackSnapshot {
            playing: true,
            rate: 2.0,
            anchor_position_ms: 10_000,
            anchor_instant: anchor,
            duration_ms: 60_000,
            ..Default::default()
        };
        let fast_pos = fast.current_position_ms();
        assert!(
            (12_000..=12_500).contains(&fast_pos),
            "expected ~12000ms at 2x rate, got {fast_pos}ms"
        );

        // Negative playback rate is clamped to 0.0 (no backward drift).
        let neg_rate = PlaybackSnapshot {
            playing: true,
            rate: -1.5,
            anchor_position_ms: 10_000,
            anchor_instant: anchor,
            duration_ms: 60_000,
            ..Default::default()
        };
        assert_eq!(neg_rate.current_position_ms(), 10_000);

        // Playing past track duration clamps cleanly to duration_ms.
        let past_end = PlaybackSnapshot {
            playing: true,
            rate: 1.0,
            anchor_position_ms: 59_500,
            anchor_instant: anchor,
            duration_ms: 60_000,
            ..Default::default()
        };
        assert_eq!(past_end.current_position_ms(), 60_000);
    }

    #[test]
    fn test_current_position_unknown_duration_and_overflow_safety() {
        let anchor = Instant::now() - Duration::from_millis(500);
        let unknown_dur = PlaybackSnapshot {
            playing: true,
            rate: 1.0,
            anchor_position_ms: 5_000,
            anchor_instant: anchor,
            duration_ms: 0,
            ..Default::default()
        };
        let pos = unknown_dur.current_position_ms();
        assert!(
            (5_500..=5_750).contains(&pos),
            "expected ~5500ms without upper clamp, got {pos}ms"
        );

        // Saturating add avoids overflow on extreme anchor values.
        let overflow = PlaybackSnapshot {
            playing: true,
            rate: 1.0,
            anchor_position_ms: i64::MAX,
            anchor_instant: anchor,
            duration_ms: 0,
            ..Default::default()
        };
        assert_eq!(overflow.current_position_ms(), i64::MAX);
    }

    #[test]
    fn test_pending_lyrics_fetch_debounce_coalesces_split_updates_and_caps() {
        let t0 = tokio::time::Instant::now();
        let partial = TrackQuery {
            title: "Old Title".to_string(),
            artist: "New Artist".to_string(),
            album: String::new(),
            duration_secs: 0.0,
        };
        let mut pending = PendingLyricsFetch::new(partial.clone(), t0);
        assert_eq!(pending.deadline, t0 + TRACK_CHANGE_DEBOUNCE);

        // Identical metadata does not extend debounce.
        assert!(!pending.update(partial, t0 + Duration::from_millis(50)));
        assert_eq!(pending.deadline, t0 + TRACK_CHANGE_DEBOUNCE);

        // Split Title arrival (identity change) resets debounce window.
        let t1 = t0 + Duration::from_millis(60);
        let with_title = TrackQuery {
            title: "New Title".to_string(),
            artist: "New Artist".to_string(),
            album: String::new(),
            duration_secs: 0.0,
        };
        assert!(pending.update(with_title, t1));
        assert_eq!(pending.first_seen, t1);
        assert_eq!(pending.deadline, t1 + TRACK_CHANGE_DEBOUNCE);

        // Subsequent Duration arrival extends debounce up to MAX_TRACK_DEBOUNCE.
        let t2 = t1 + Duration::from_millis(40);
        let with_duration = TrackQuery {
            title: "New Title".to_string(),
            artist: "New Artist".to_string(),
            album: "New Album".to_string(),
            duration_secs: 240.0,
        };
        assert!(pending.update(with_duration, t2));
        assert_eq!(pending.deadline, t2 + TRACK_CHANGE_DEBOUNCE);

        // Past MAX_TRACK_DEBOUNCE, duration-only changes stop deferring the fetch.
        let t_late = t1 + MAX_TRACK_DEBOUNCE + Duration::from_millis(10);
        let jittered = TrackQuery {
            title: "New Title".to_string(),
            artist: "New Artist".to_string(),
            album: "New Album".to_string(),
            duration_secs: 241.0,
        };
        assert!(!pending.update(jittered, t_late));
    }

    #[test]
    fn test_is_browser_mpris_bus() {
        for browser in [
            "org.mpris.MediaPlayer2.chromium.instance1234",
            "org.mpris.MediaPlayer2.chrome.instance99",
            "org.mpris.MediaPlayer2.firefox.instance_1_23",
            "org.mpris.MediaPlayer2.edge.instance1",
            "org.mpris.MediaPlayer2.brave.instance2",
            "org.mpris.MediaPlayer2.vivaldi.instance3",
            "org.mpris.MediaPlayer2.opera.instance4",
            "org.mpris.MediaPlayer2.zen.instance5",
            "org.mpris.MediaPlayer2.mozilla.firefox",
            "org.mpris.MediaPlayer2.plasma-browser-integration",
        ] {
            assert!(
                is_browser_mpris_bus(browser),
                "expected browser bus '{browser}' to be excluded"
            );
        }

        for music_player in [
            "org.mpris.MediaPlayer2.iphone_ams",
            "org.mpris.MediaPlayer2.spotify",
            "org.mpris.MediaPlayer2.rhythmbox",
            "org.mpris.MediaPlayer2.strawberry",
            "org.mpris.MediaPlayer2.elisa",
            "org.mpris.MediaPlayer2.ncspot",
            "org.mpris.MediaPlayer2.mpv",
        ] {
            assert!(
                !is_browser_mpris_bus(music_player),
                "expected music player bus '{music_player}' not to be treated as a browser"
            );
        }
    }

    #[test]
    fn test_candidate_mpris_buses_strict_default_and_any_player() {
        let buses = vec![
            "org.mpris.MediaPlayer2.chromium.instance123".to_string(),
            "org.mpris.MediaPlayer2.firefox.instance_1_2".to_string(),
            "org.mpris.MediaPlayer2.spotify".to_string(),
            "org.mpris.MediaPlayer2.iphone_ams".to_string(),
        ];

        // Default strict mode: ONLY iphone_ams is ever selected.
        assert_eq!(
            candidate_mpris_buses(&buses, None, false),
            vec!["org.mpris.MediaPlayer2.iphone_ams".to_string()]
        );

        // Default strict mode when iphone_ams is absent: never falls back to browser or Spotify.
        let without_ams = vec![
            "org.mpris.MediaPlayer2.chromium.instance123".to_string(),
            "org.mpris.MediaPlayer2.spotify".to_string(),
        ];
        assert!(candidate_mpris_buses(&without_ams, None, false).is_empty());

        // --any-player allows non-browser music players, still excluding browsers.
        assert_eq!(
            candidate_mpris_buses(&buses, None, true),
            vec![
                "org.mpris.MediaPlayer2.spotify".to_string(),
                "org.mpris.MediaPlayer2.iphone_ams".to_string(),
            ]
        );
        assert_eq!(
            candidate_mpris_buses(&without_ams, None, true),
            vec!["org.mpris.MediaPlayer2.spotify".to_string()]
        );

        // Explicit --player <NAME> overrides both strict default and browser exclusion.
        assert_eq!(
            candidate_mpris_buses(&buses, Some("spotify"), false),
            vec!["org.mpris.MediaPlayer2.spotify".to_string()]
        );
        assert_eq!(
            candidate_mpris_buses(&buses, Some("chromium"), false),
            vec!["org.mpris.MediaPlayer2.chromium.instance123".to_string()]
        );
        assert_eq!(
            candidate_mpris_buses(
                &buses,
                Some("org.mpris.MediaPlayer2.firefox.instance_1_2"),
                false
            ),
            vec!["org.mpris.MediaPlayer2.firefox.instance_1_2".to_string()]
        );
        assert!(candidate_mpris_buses(&buses, Some("missing_player"), true).is_empty());
    }

    #[test]
    fn test_parse_and_apply_daemon_status_with_legacy_fallback() {
        let mut map = HashMap::new();
        map.insert("ble_connected".to_string(), OwnedValue::from(true));
        map.insert(
            "device_name".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::from("hans的iPhone")).unwrap(),
        );
        map.insert(
            "device_address".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::from("AA:BB:CC:DD:EE:FF")).unwrap(),
        );
        map.insert(
            "player_name".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::from("Music")).unwrap(),
        );
        map.insert(
            "filtered_reason".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::from("")).unwrap(),
        );
        map.insert("last_event_age_secs".to_string(), OwnedValue::from(12i64));

        let parsed = parse_daemon_status(&map);
        assert!(parsed.ble_connected);
        assert_eq!(parsed.device_name, "hans的iPhone");
        assert_eq!(parsed.device_address, "AA:BB:CC:DD:EE:FF");
        assert_eq!(parsed.ios_player_name, "Music");
        assert!(parsed.filtered_reason.is_empty());
        assert_eq!(parsed.last_event_age_secs, 12);
        // Older daemons omitting last_error gracefully default to empty string.
        assert!(parsed.last_error.is_empty());

        let mut snap = PlaybackSnapshot::default();
        assert!(apply_daemon_status(
            &mut snap,
            Some(&parsed),
            Some(MPRIS_BUS_NAME)
        ));
        assert!(snap.daemon_running);
        assert!(snap.ble_connected);
        assert_eq!(snap.device_name, "hans的iPhone");
        assert_eq!(snap.last_event_age_secs, 12);
        assert!(snap.last_error.is_empty());

        // Identical update reports no change.
        assert!(!apply_daemon_status(
            &mut snap,
            Some(&parsed),
            Some(MPRIS_BUS_NAME)
        ));

        // Disconnected status carrying last_error propagates and triggers change detection.
        map.insert("ble_connected".to_string(), OwnedValue::from(false));
        map.insert(
            "last_error".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::from(
                "Failed to subscribe to AMS Entity Update: Not connected",
            ))
            .unwrap(),
        );
        let parsed_err = parse_daemon_status(&map);
        assert_eq!(
            parsed_err.last_error,
            "Failed to subscribe to AMS Entity Update: Not connected"
        );
        assert!(apply_daemon_status(
            &mut snap,
            Some(&parsed_err),
            Some(MPRIS_BUS_NAME)
        ));
        assert!(!snap.ble_connected);
        assert_eq!(
            snap.last_error,
            "Failed to subscribe to AMS Entity Update: Not connected"
        );

        // Legacy ams-mpris (no status interface, but MPRIS bus active & playing): degrades gracefully.
        snap.playing = true;
        assert!(apply_daemon_status(&mut snap, None, Some(MPRIS_BUS_NAME)));
        assert!(snap.daemon_running);
        assert!(snap.ble_connected);
        assert!(snap.device_name.is_empty());
        assert_eq!(snap.last_event_age_secs, -1);
        assert!(snap.last_error.is_empty());

        // Daemon completely gone -> offline.
        assert!(apply_daemon_status(&mut snap, None, None));
        assert!(!snap.daemon_running);
        assert!(!snap.ble_connected);
    }

    #[test]
    fn test_should_refresh_daemon_targets_ams_only() {
        assert!(should_refresh_daemon(None, None, false));
        assert!(should_refresh_daemon(Some(MPRIS_BUS_NAME), None, false));
        assert!(should_refresh_daemon(
            Some(MPRIS_BUS_NAME),
            Some("iphone_ams"),
            false
        ));
        assert!(should_refresh_daemon(
            Some(MPRIS_BUS_NAME),
            Some(MPRIS_BUS_NAME),
            true
        ));
        assert!(!should_refresh_daemon(
            Some("org.mpris.MediaPlayer2.spotify"),
            None,
            true
        ));
        assert!(!should_refresh_daemon(None, Some("spotify"), false));
    }
}

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::time::interval;
use tracing::{debug, info, warn};
use zbus::zvariant::OwnedValue;
use zbus::{Connection, Proxy};

use crate::lyrics::cache::LyricsCache;
use crate::lyrics::{LyricsFetcher, ResolvedLyrics, TrackQuery};
use crate::mpris::{MPRIS_BUS_NAME, MPRIS_OBJECT_PATH};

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
}

pub fn spawn_backend(
    preferred_player: Option<String>,
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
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
                snapshot,
                cmd_rx,
                repaint_cb,
            ));
        })
        .expect("Failed to spawn backend thread");
}

async fn run_backend_loop(
    preferred_player: Option<String>,
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    mut cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) {
    let conn = match Connection::session().await {
        Ok(c) => c,
        Err(err) => {
            warn!("Failed to connect to Session D-Bus: {err}");
            return;
        }
    };

    let fetcher = Arc::new(LyricsFetcher::new());
    let cache = Arc::new(std::sync::Mutex::new(LyricsCache::open()));

    let mut active_bus: Option<String> = None;
    let mut last_track_key = String::new();
    let mut fetch_gen: u64 = 0;

    let mut tick = interval(Duration::from_millis(250));

    loop {
        tokio::select! {
            _ = tick.tick() => {
                let target_bus = pick_mpris_bus(&conn, preferred_player.as_deref()).await;
                if target_bus != active_bus {
                    if let Some(ref b) = target_bus {
                        info!("Attached lyrics overlay to MPRIS2 player: {b}");
                    } else if active_bus.is_some() {
                        info!("MPRIS2 player disconnected");
                    }
                    active_bus = target_bus.clone();
                }

                let Some(bus) = active_bus.as_deref() else {
                    let mut snap = snapshot.write().unwrap();
                    if snap.connected {
                        snap.connected = false;
                        snap.playing = false;
                        snap.player_bus.clear();
                        repaint_cb();
                    }
                    continue;
                };

                match poll_player(&conn, bus).await {
                    Ok(polled) => {
                        let new_query = TrackQuery {
                            title: polled.title.clone(),
                            artist: polled.artist.clone(),
                            album: polled.album.clone(),
                            duration_secs: (polled.duration_ms as f64) / 1000.0,
                        };
                        let track_key = new_query.identity_key();
                        let track_changed = new_query.is_valid() && track_key != last_track_key;

                        {
                            let mut snap = snapshot.write().unwrap();
                            let prev_pos = snap.current_position_ms();
                            let pos_jump = (polled.position_ms - prev_pos).abs();

                            snap.connected = true;
                            snap.player_bus = bus.to_string();
                            snap.title = polled.title;
                            snap.artist = polled.artist;
                            snap.album = polled.album;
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

                            if !new_query.is_valid() {
                                snap.lyrics = LyricsLoadState::Idle;
                                last_track_key.clear();
                            } else if track_changed {
                                last_track_key = track_key;
                                snap.user_offset_ms = cache.lock().unwrap().get_offset_ms(&new_query);
                                snap.lyrics = LyricsLoadState::Loading;
                            }
                        }

                        if track_changed {
                            fetch_gen += 1;
                            trigger_lyrics_fetch(
                                new_query,
                                fetch_gen,
                                false,
                                Arc::clone(&fetcher),
                                Arc::clone(&cache),
                                Arc::clone(&snapshot),
                                Arc::clone(&repaint_cb),
                            );
                        }

                        repaint_cb();
                    }
                    Err(err) => {
                        debug!("Failed polling MPRIS player '{bus}': {err}");
                    }
                }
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
                            (snap.current_query(), snap.user_offset_ms)
                        };
                        if query.0.is_valid() {
                            cache.lock().unwrap().set_offset_ms(&query.0, query.1);
                        }
                        repaint_cb();
                    }
                    UiCommand::ResetOffset => {
                        let query = {
                            let mut snap = snapshot.write().unwrap();
                            snap.user_offset_ms = 0;
                            snap.current_query()
                        };
                        if query.is_valid() {
                            cache.lock().unwrap().set_offset_ms(&query, 0);
                        }
                        repaint_cb();
                    }
                    UiCommand::RefreshLyrics => {
                        let query = {
                            let mut snap = snapshot.write().unwrap();
                            if snap.current_query().is_valid() {
                                snap.lyrics = LyricsLoadState::Loading;
                                Some(snap.current_query())
                            } else {
                                None
                            }
                        };
                        if let Some(q) = query {
                            fetch_gen += 1;
                            trigger_lyrics_fetch(
                                q,
                                fetch_gen,
                                true,
                                Arc::clone(&fetcher),
                                Arc::clone(&cache),
                                Arc::clone(&snapshot),
                                Arc::clone(&repaint_cb),
                            );
                            repaint_cb();
                        }
                    }
                }
            }
        }
    }
}

fn trigger_lyrics_fetch(
    query: TrackQuery,
    _gen: u64,
    force_refresh: bool,
    fetcher: Arc<LyricsFetcher>,
    cache: Arc<std::sync::Mutex<LyricsCache>>,
    snapshot: Arc<RwLock<PlaybackSnapshot>>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) {
    let expected_key = query.identity_key();
    tokio::spawn(async move {
        let cached = if !force_refresh {
            cache.lock().unwrap().get_lyrics(&query)
        } else {
            None
        };

        let resolved = if let Some(doc) = cached {
            let dummy_cache = LyricsCache::open();
            let _ = dummy_cache;
            Some(crate::lyrics::ResolvedLyrics {
                source: doc.source,
                instrumental: doc.instrumental,
                parsed: if doc.instrumental {
                    Default::default()
                } else if let Some(ref synced) = doc.synced_lrc {
                    crate::lyrics::lrc::ParsedLyrics::parse_lrc(
                        synced,
                        doc.translation_lrc.as_deref(),
                    )
                } else if let Some(ref plain) = doc.plain_lyrics {
                    crate::lyrics::lrc::ParsedLyrics::from_plain(plain)
                } else {
                    Default::default()
                },
            })
        } else {
            let local_cache = LyricsCache::open();
            fetcher.fetch(&query, &local_cache, force_refresh).await
        };

        // Ensure track did not change while fetching.
        let mut snap = snapshot.write().unwrap();
        if snap.current_query().identity_key() != expected_key {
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
        drop(snap);
        repaint_cb();
    });
}

struct PolledPlayer {
    title: String,
    artist: String,
    album: String,
    duration_ms: i64,
    playing: bool,
    rate: f64,
    position_ms: i64,
}

async fn pick_mpris_bus(conn: &Connection, preferred: Option<&str>) -> Option<String> {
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

    if let Some(pref) = preferred {
        let full = if pref.starts_with("org.mpris.MediaPlayer2.") {
            pref.to_string()
        } else {
            format!("org.mpris.MediaPlayer2.{pref}")
        };
        if mpris_names.iter().any(|n| n == &full) {
            return Some(full);
        }
        return None;
    }

    // Prefer our iPhone AMS bridge whenever it is present and has a track or is active.
    if mpris_names.iter().any(|n| n == MPRIS_BUS_NAME) {
        if let Ok(polled) = poll_player(conn, MPRIS_BUS_NAME).await {
            if polled.playing || !polled.title.is_empty() {
                return Some(MPRIS_BUS_NAME.to_string());
            }
        }
    }

    // Otherwise prefer any actively playing MPRIS player.
    for bus in &mpris_names {
        if let Ok(polled) = poll_player(conn, bus).await {
            if polled.playing {
                return Some(bus.clone());
            }
        }
    }

    // Fallback to iphone_ams even if currently stopped, else first available player.
    if mpris_names.iter().any(|n| n == MPRIS_BUS_NAME) {
        return Some(MPRIS_BUS_NAME.to_string());
    }
    mpris_names.into_iter().next()
}

async fn poll_player(conn: &Connection, bus: &str) -> zbus::Result<PolledPlayer> {
    let proxy = Proxy::new(conn, bus, MPRIS_OBJECT_PATH, "org.mpris.MediaPlayer2.Player").await?;

    let status: String = proxy
        .get_property("PlaybackStatus")
        .await
        .unwrap_or_else(|_| "Stopped".to_string());
    let rate: f64 = proxy.get_property("Rate").await.unwrap_or(1.0);
    let position_us: i64 = proxy.get_property("Position").await.unwrap_or(0);
    let metadata: HashMap<String, OwnedValue> = proxy
        .get_property("Metadata")
        .await
        .unwrap_or_default();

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
        rate: if rate > 0.0 { rate } else { 1.0 },
        position_ms: (position_us / 1000).max(0),
    })
}

async fn call_player_method(conn: &Connection, bus: &str, method: &str) -> zbus::Result<()> {
    let proxy = Proxy::new(conn, bus, MPRIS_OBJECT_PATH, "org.mpris.MediaPlayer2.Player").await?;
    let _: () = proxy.call(method, &()).await?;
    Ok(())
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

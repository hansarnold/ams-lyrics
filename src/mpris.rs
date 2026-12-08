use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::{mpsc, RwLock};
use tracing::{debug, info, warn};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{connection, interface};

use crate::ams::RemoteCommand;
use crate::ble::BleControl;
use crate::state::{MediaState, StateChange};

pub const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
pub const MPRIS_BUS_NAME: &str = "org.mpris.MediaPlayer2.iphone_ams";
pub const STATUS_BUS_NAME: &str = "io.github.hansarnold.AmsMpris";
pub const STATUS_OBJECT_PATH: &str = "/io/github/hansarnold/AmsMpris";

struct RootInterface {
    identity: String,
}

#[interface(name = "org.mpris.MediaPlayer2")]
impl RootInterface {
    async fn raise(&self) {}

    async fn quit(&self) {}

    #[zbus(property)]
    async fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn identity(&self) -> String {
        self.identity.clone()
    }

    #[zbus(property)]
    async fn desktop_entry(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    async fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    async fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct PlayerInterface {
    state: Arc<RwLock<MediaState>>,
    cmd_tx: mpsc::UnboundedSender<RemoteCommand>,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl PlayerInterface {
    async fn next(&self) {
        let _ = self.cmd_tx.send(RemoteCommand::NextTrack);
    }

    async fn previous(&self) {
        let _ = self.cmd_tx.send(RemoteCommand::PreviousTrack);
    }

    async fn pause(&self) {
        let _ = self.cmd_tx.send(RemoteCommand::Pause);
    }

    async fn play_pause(&self) {
        let _ = self.cmd_tx.send(RemoteCommand::TogglePlayPause);
    }

    async fn stop(&self) {
        let _ = self.cmd_tx.send(RemoteCommand::Pause);
    }

    async fn play(&self) {
        let _ = self.cmd_tx.send(RemoteCommand::Play);
    }

    async fn seek(&self, offset: i64) {
        let cmd = if offset >= 0 {
            RemoteCommand::SkipForward
        } else {
            RemoteCommand::SkipBackward
        };
        let _ = self.cmd_tx.send(cmd);
    }

    async fn set_position(&self, _track_id: ObjectPath<'_>, _position: i64) {
        debug!("MPRIS SetPosition ignored (AMS does not support absolute seek)");
    }

    async fn open_uri(&self, _uri: &str) {}

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    async fn playback_status(&self) -> String {
        self.state
            .read()
            .await
            .effective_playback_status()
            .as_str()
            .to_string()
    }

    #[zbus(property)]
    async fn rate(&self) -> f64 {
        self.state.read().await.rate
    }

    #[zbus(property)]
    async fn metadata(&self) -> HashMap<String, OwnedValue> {
        let st = self.state.read().await;
        build_metadata_map(&st)
    }

    #[zbus(property)]
    async fn volume(&self) -> f64 {
        self.state.read().await.volume
    }

    #[zbus(property(emits_changed_signal = "false"))]
    async fn position(&self) -> i64 {
        let st = self.state.read().await;
        if st.is_content_ignored() {
            0
        } else {
            st.current_position_us()
        }
    }

    #[zbus(property)]
    async fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn maximum_rate(&self) -> f64 {
        2.0
    }

    #[zbus(property)]
    async fn can_go_next(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_go_previous(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_play(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_seek(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn can_control(&self) -> bool {
        true
    }
}

fn build_metadata_map(st: &MediaState) -> HashMap<String, OwnedValue> {
    if st.is_content_ignored() {
        return HashMap::new();
    }

    let mut map: HashMap<String, OwnedValue> = HashMap::new();

    if let Ok(path) = OwnedObjectPath::try_from(st.track_object_path()) {
        if let Ok(val) = OwnedValue::try_from(Value::from(path)) {
            map.insert("mpris:trackid".to_string(), val);
        }
    }

    if st.duration_us > 0 {
        map.insert("mpris:length".to_string(), OwnedValue::from(st.duration_us));
    }

    if !st.title.is_empty() {
        if let Ok(val) = OwnedValue::try_from(Value::from(st.title.clone())) {
            map.insert("xesam:title".to_string(), val);
        }
    }

    if !st.artist.is_empty() {
        let artists = vec![st.artist.clone()];
        if let Ok(val) = OwnedValue::try_from(Value::from(artists)) {
            map.insert("xesam:artist".to_string(), val);
        }
    }

    if !st.album.is_empty() {
        if let Ok(val) = OwnedValue::try_from(Value::from(st.album.clone())) {
            map.insert("xesam:album".to_string(), val);
        }
    }

    map
}

struct StatusInterface {
    state: Arc<RwLock<MediaState>>,
    control_tx: mpsc::UnboundedSender<BleControl>,
}

#[interface(name = "io.github.hansarnold.AmsMpris")]
impl StatusInterface {
    async fn get_status(&self) -> HashMap<String, OwnedValue> {
        let st = self.state.read().await;
        build_status_map(&st)
    }

    async fn refresh(&self) {
        info!("Received D-Bus Refresh request");
        let _ = self.control_tx.send(BleControl::Refresh);
    }

    async fn reconnect(&self) {
        info!("Received D-Bus Reconnect request");
        let _ = self.control_tx.send(BleControl::Reconnect);
    }
}

fn insert_status_string(map: &mut HashMap<String, OwnedValue>, key: &str, value: &str) {
    if let Ok(val) = OwnedValue::try_from(Value::from(value.to_string())) {
        map.insert(key.to_string(), val);
    }
}

pub fn build_status_map(st: &MediaState) -> HashMap<String, OwnedValue> {
    let mut map: HashMap<String, OwnedValue> = HashMap::new();
    let ignored = st.is_content_ignored();
    let ble_connected = st.connected_device.is_some();

    map.insert("ble_connected".to_string(), OwnedValue::from(ble_connected));
    insert_status_string(
        &mut map,
        "device_name",
        st.connected_device.as_deref().unwrap_or(""),
    );
    insert_status_string(
        &mut map,
        "device_address",
        st.connected_address.as_deref().unwrap_or(""),
    );
    insert_status_string(&mut map, "adapter_name", &st.adapter_name);
    map.insert("advertising".to_string(), OwnedValue::from(st.advertising));
    insert_status_string(
        &mut map,
        "player_name",
        if ble_connected {
            st.player_name.as_str()
        } else {
            ""
        },
    );
    insert_status_string(&mut map, "filtered_reason", &st.filtered_reason());
    insert_status_string(
        &mut map,
        "playback_status",
        st.effective_playback_status().as_str(),
    );
    insert_status_string(&mut map, "title", if ignored { "" } else { &st.title });
    insert_status_string(&mut map, "artist", if ignored { "" } else { &st.artist });
    insert_status_string(&mut map, "album", if ignored { "" } else { &st.album });

    let position_ms = if ignored {
        0
    } else {
        st.current_position_us() / 1_000
    };
    let duration_ms = if ignored { 0 } else { st.duration_us / 1_000 };

    map.insert("position_ms".to_string(), OwnedValue::from(position_ms));
    map.insert("duration_ms".to_string(), OwnedValue::from(duration_ms));
    map.insert(
        "last_event_age_secs".to_string(),
        OwnedValue::from(st.last_event_age_secs()),
    );
    insert_status_string(&mut map, "last_error", &st.last_error);

    map
}

pub async fn run_mpris_server(
    state: Arc<RwLock<MediaState>>,
    mut state_rx: mpsc::UnboundedReceiver<StateChange>,
    cmd_tx: mpsc::UnboundedSender<RemoteCommand>,
    control_tx: mpsc::UnboundedSender<BleControl>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let root = RootInterface {
        identity: String::from("iPhone Apple Music"),
    };
    let player = PlayerInterface {
        state: Arc::clone(&state),
        cmd_tx,
    };
    let status = StatusInterface {
        state: Arc::clone(&state),
        control_tx,
    };

    let conn = connection::Builder::session()
        .context("Failed to connect to session D-Bus (is DBUS_SESSION_BUS_ADDRESS set?)")?
        .name(MPRIS_BUS_NAME)
        .with_context(|| format!("Failed to acquire MPRIS2 bus name '{MPRIS_BUS_NAME}'"))?
        .name(STATUS_BUS_NAME)
        .with_context(|| format!("Failed to acquire status bus name '{STATUS_BUS_NAME}'"))?
        .serve_at(MPRIS_OBJECT_PATH, root)?
        .serve_at(MPRIS_OBJECT_PATH, player)?
        .serve_at(STATUS_OBJECT_PATH, status)?
        .build()
        .await
        .context("Failed to start MPRIS2 D-Bus server")?;

    info!(
        "MPRIS2 server listening on session D-Bus as '{}' ({}) and '{}' ({})",
        MPRIS_BUS_NAME, MPRIS_OBJECT_PATH, STATUS_BUS_NAME, STATUS_OBJECT_PATH
    );

    let iface_ref = conn
        .object_server()
        .interface::<_, PlayerInterface>(MPRIS_OBJECT_PATH)
        .await
        .context("Failed to get MPRIS2 Player interface reference")?;

    loop {
        tokio::select! {
            maybe_change = state_rx.recv() => {
                let Some(change) = maybe_change else {
                    break;
                };
                let emitter = iface_ref.signal_emitter();
                let iface = iface_ref.get().await;

                if change.metadata_changed {
                    if let Err(err) = iface.metadata_changed(emitter).await {
                        warn!("Failed to emit MPRIS Metadata change: {err}");
                    }
                }
                if change.playback_status_changed {
                    if let Err(err) = iface.playback_status_changed(emitter).await {
                        warn!("Failed to emit MPRIS PlaybackStatus change: {err}");
                    }
                }
                if change.rate_changed {
                    if let Err(err) = iface.rate_changed(emitter).await {
                        warn!("Failed to emit MPRIS Rate change: {err}");
                    }
                }
                if change.volume_changed {
                    if let Err(err) = iface.volume_changed(emitter).await {
                        warn!("Failed to emit MPRIS Volume change: {err}");
                    }
                }
                if let Some(pos_us) = change.seeked_to_us {
                    if let Err(err) = PlayerInterface::seeked(emitter, pos_us).await {
                        warn!("Failed to emit MPRIS Seeked({pos_us}): {err}");
                    }
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("Shutting down MPRIS2 server");
                    break;
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ams::{EntityId, PlayerAttribute, TrackAttribute};
    use std::time::Instant;

    #[test]
    fn test_build_metadata_map_empty_when_video_app_ignored() {
        let t0 = Instant::now();
        let mut st = MediaState::default();
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Music",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Title as u8,
            "Imagine",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Artist as u8,
            "John Lennon",
            t0,
        );
        let map = build_metadata_map(&st);
        assert!(map.contains_key("xesam:title"));
        assert!(map.contains_key("xesam:artist"));

        // Switching to YouTube suppresses all metadata.
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "YouTube",
            t0,
        );
        assert!(build_metadata_map(&st).is_empty());

        // Switching back to Apple Music restores metadata.
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Apple Music",
            t0,
        );
        let restored = build_metadata_map(&st);
        assert!(restored.contains_key("xesam:title"));
        assert!(restored.contains_key("xesam:artist"));
    }

    #[test]
    fn test_build_status_map_fields_and_filtering() {
        let t0 = Instant::now();
        let mut st = MediaState {
            adapter_name: "hci0".to_string(),
            advertising: true,
            connected_device: Some("hans的iPhone".to_string()),
            connected_address: Some("AA:BB:CC:DD:EE:FF".to_string()),
            last_ams_event: Some(t0),
            ..Default::default()
        };
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Music",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Title as u8,
            "DOWN BY LAW",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Artist as u8,
            "Killer Mike",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Album as u8,
            "MICHAEL",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Duration as u8,
            "200.0",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,15.0",
            t0,
        );

        let map = build_status_map(&st);
        assert_eq!(map.len(), 15);
        assert!(bool::try_from(&map["ble_connected"]).unwrap());
        assert_eq!(
            String::try_from(map["device_name"].clone()).unwrap(),
            "hans的iPhone"
        );
        assert_eq!(
            String::try_from(map["device_address"].clone()).unwrap(),
            "AA:BB:CC:DD:EE:FF"
        );
        assert_eq!(
            String::try_from(map["adapter_name"].clone()).unwrap(),
            "hci0"
        );
        assert!(bool::try_from(&map["advertising"]).unwrap());
        assert_eq!(
            String::try_from(map["player_name"].clone()).unwrap(),
            "Music"
        );
        assert_eq!(
            String::try_from(map["filtered_reason"].clone()).unwrap(),
            ""
        );
        assert_eq!(
            String::try_from(map["playback_status"].clone()).unwrap(),
            "Playing"
        );
        assert_eq!(
            String::try_from(map["title"].clone()).unwrap(),
            "DOWN BY LAW"
        );
        assert_eq!(
            String::try_from(map["artist"].clone()).unwrap(),
            "Killer Mike"
        );
        assert_eq!(String::try_from(map["album"].clone()).unwrap(), "MICHAEL");
        assert!(i64::try_from(&map["position_ms"]).unwrap() >= 15_000);
        assert_eq!(i64::try_from(&map["duration_ms"]).unwrap(), 200_000);
        assert!(i64::try_from(&map["last_event_age_secs"]).unwrap() >= 0);
        assert_eq!(String::try_from(map["last_error"].clone()).unwrap(), "");

        st.last_error = "Failed to subscribe to AMS Entity Update: Not connected".to_string();
        let with_err = build_status_map(&st);
        assert_eq!(
            String::try_from(with_err["last_error"].clone()).unwrap(),
            "Failed to subscribe to AMS Entity Update: Not connected"
        );
        st.last_error.clear();

        // Switching to a video app clears exposed title/artist/album/position/duration and sets filtered_reason.
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Bilibili",
            t0,
        );
        let filtered = build_status_map(&st);
        assert_eq!(
            String::try_from(filtered["filtered_reason"].clone()).unwrap(),
            "Video app filtered: Bilibili"
        );
        assert_eq!(
            String::try_from(filtered["playback_status"].clone()).unwrap(),
            "Stopped"
        );
        assert_eq!(String::try_from(filtered["title"].clone()).unwrap(), "");
        assert_eq!(String::try_from(filtered["artist"].clone()).unwrap(), "");
        assert_eq!(String::try_from(filtered["album"].clone()).unwrap(), "");
        assert_eq!(i64::try_from(&filtered["position_ms"]).unwrap(), 0);
        assert_eq!(i64::try_from(&filtered["duration_ms"]).unwrap(), 0);
    }
}

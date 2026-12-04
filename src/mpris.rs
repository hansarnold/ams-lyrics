use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::{mpsc, RwLock};
use tracing::{debug, info, warn};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{connection, interface};

use crate::ams::RemoteCommand;
use crate::state::{MediaState, StateChange};

pub const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
pub const MPRIS_BUS_NAME: &str = "org.mpris.MediaPlayer2.iphone_ams";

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
        self.state.read().await.playback_status.as_str().to_string()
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
        self.state.read().await.current_position_us()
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

pub async fn run_mpris_server(
    state: Arc<RwLock<MediaState>>,
    mut state_rx: mpsc::UnboundedReceiver<StateChange>,
    cmd_tx: mpsc::UnboundedSender<RemoteCommand>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let root = RootInterface {
        identity: String::from("iPhone Apple Music"),
    };
    let player = PlayerInterface {
        state: Arc::clone(&state),
        cmd_tx,
    };

    let conn = connection::Builder::session()
        .context("Failed to connect to session D-Bus (is DBUS_SESSION_BUS_ADDRESS set?)")?
        .name(MPRIS_BUS_NAME)
        .with_context(|| format!("Failed to acquire MPRIS2 bus name '{MPRIS_BUS_NAME}'"))?
        .serve_at(MPRIS_OBJECT_PATH, root)?
        .serve_at(MPRIS_OBJECT_PATH, player)?
        .build()
        .await
        .context("Failed to start MPRIS2 D-Bus server")?;

    info!(
        "MPRIS2 server listening on session D-Bus as '{}' ({})",
        MPRIS_BUS_NAME, MPRIS_OBJECT_PATH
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

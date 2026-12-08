use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bluer::adv::{Advertisement, AdvertisementHandle};
use bluer::agent::{Agent, AgentHandle};
use bluer::gatt::local::{
    Application, Characteristic as LocalCharacteristic, CharacteristicRead, Service as LocalService,
};
use bluer::gatt::remote::{Characteristic, CharacteristicWriteRequest};
use bluer::gatt::WriteOp;
use bluer::{Adapter, Address, Device};
use futures::StreamExt;
use tokio::sync::{mpsc, RwLock};
use tokio::time::{interval, sleep};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::ams::{
    parse_entity_update, parse_supported_commands, RemoteCommand, AMS_ENTITY_ATTRIBUTE_UUID,
    AMS_ENTITY_UPDATE_UUID, AMS_REMOTE_COMMAND_UUID, AMS_SERVICE_UUID, SUBSCRIBE_PLAYER_CMD,
    SUBSCRIBE_TRACK_CMD,
};
use crate::state::{MediaState, MprisPlaybackStatus, StateChange};

/// Initial backoff duration applied to a BLE device address after an AMS session fails.
const BASE_BACKOFF_SECS: u64 = 10;
/// Maximum exponential backoff cap for repeated failures on the same BLE device address.
const MAX_BACKOFF_SECS: u64 = 60;
/// Upper bound on single-device BlueZ cleanup operations (`disconnect` / `remove_device`).
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);
/// Delay before re-subscribing AMS when playback lands in `Paused` right at track end
/// (guards against out-of-order end-of-track packets overwriting the next song's start).
const BOUNDARY_RESYNC_DELAY: Duration = Duration::from_millis(1200);
/// Proximity to track end (2 seconds in microseconds) that qualifies as a track-boundary pause.
const TRACK_END_MARGIN_US: i64 = 2_000_000;
/// Actionable hint appended once a device fails repeatedly without recovering.
const STUCK_BLUETOOTH_HINT: &str = " (try restarting the bluetooth service if stuck)";

/// Control commands delivered from D-Bus (`io.github.hansarnold.AmsMpris`) to the BLE AMS loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleControl {
    /// Re-write AMS Entity Update subscriptions on the active BLE session to force iOS
    /// to immediately push the authoritative current Player & Track snapshot.
    Refresh,
    /// Interrupt any active session, clear backoff cooldowns, re-advertise, and re-scan.
    Reconnect,
}

fn merge_ble_control(a: BleControl, b: BleControl) -> BleControl {
    match (a, b) {
        (BleControl::Reconnect, _) | (_, BleControl::Reconnect) => BleControl::Reconnect,
        (BleControl::Refresh, BleControl::Refresh) => BleControl::Refresh,
    }
}

#[derive(Debug, Default)]
struct TrackBoundaryResync {
    pending_deadline: Option<tokio::time::Instant>,
    resynced_this_pause: bool,
}

impl TrackBoundaryResync {
    fn observe(
        &mut self,
        status: MprisPlaybackStatus,
        position_us: i64,
        duration_us: i64,
        ignored: bool,
        now: tokio::time::Instant,
    ) {
        let near_track_end = !ignored
            && status == MprisPlaybackStatus::Paused
            && duration_us > 0
            && position_us >= duration_us.saturating_sub(TRACK_END_MARGIN_US);

        if near_track_end {
            if !self.resynced_this_pause && self.pending_deadline.is_none() {
                self.pending_deadline = Some(now + BOUNDARY_RESYNC_DELAY);
            }
        } else {
            self.pending_deadline = None;
            self.resynced_this_pause = false;
        }
    }

    fn mark_fired(&mut self) {
        self.pending_deadline = None;
        self.resynced_this_pause = true;
    }
}

#[derive(Debug, Clone, Copy)]
struct FailureState {
    failures: u32,
    cooldown_until: Instant,
}

fn backoff_duration(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(3);
    let secs = BASE_BACKOFF_SECS
        .saturating_mul(1u64 << shift)
        .min(MAX_BACKOFF_SECS);
    Duration::from_secs(secs)
}

fn record_failure(
    failure_states: &mut HashMap<Address, FailureState>,
    addr: Address,
    now: Instant,
) -> (u32, Duration) {
    let count = failure_states
        .get(&addr)
        .map_or(1, |st| st.failures.saturating_add(1));
    let delay = backoff_duration(count);
    failure_states.insert(
        addr,
        FailureState {
            failures: count,
            cooldown_until: now + delay,
        },
    );
    (count, delay)
}

fn is_disconnected_error(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    lower.contains("not connected")
        || lower.contains("notconnected")
        || lower.contains("disconnected")
        || lower.contains("connection abort")
}

fn format_session_error(raw: &str, consecutive_failures: u32) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let base = if single_line.is_empty() {
        "BLE AMS session failed".to_string()
    } else {
        single_line
    };
    if consecutive_failures >= 3 {
        format!("{base}{STUCK_BLUETOOTH_HINT}")
    } else {
        base
    }
}

async fn register_ams_advertisement(
    adapter: &Adapter,
    advertise_name: &str,
) -> Result<AdvertisementHandle> {
    let mut solicit_uuids = BTreeSet::new();
    solicit_uuids.insert(AMS_SERVICE_UUID);

    let adv = Advertisement {
        advertisement_type: bluer::adv::Type::Peripheral,
        solicit_uuids,
        local_name: Some(advertise_name.to_string()),
        discoverable: Some(true),
        ..Default::default()
    };

    adapter
        .advertise(adv)
        .await
        .context("Failed to register BLE Peripheral advertisement soliciting AMS")
}

async fn handle_manual_reconnect(
    adapter: &Adapter,
    cfg: &BleConfig,
    adv_handle: &mut Option<AdvertisementHandle>,
    failure_states: &mut HashMap<Address, FailureState>,
    state: &Arc<RwLock<MediaState>>,
) {
    failure_states.clear();
    {
        let mut st = state.write().await;
        st.last_error.clear();
    }

    if !cfg.advertise {
        return;
    }

    // Drop the existing LEAdvertisement1 handle and re-register so iOS sees a fresh AMS wake-up.
    let _ = adv_handle.take();
    sleep(Duration::from_millis(150)).await;
    match register_ams_advertisement(adapter, &cfg.advertise_name).await {
        Ok(handle) => {
            *adv_handle = Some(handle);
            let mut st = state.write().await;
            st.advertising = true;
            info!(
                "Re-registered BLE Peripheral advertisement '{}' on {}",
                cfg.advertise_name,
                adapter.name()
            );
        }
        Err(err) => {
            let mut st = state.write().await;
            st.advertising = false;
            warn!("Failed to re-register BLE advertisement on reconnect: {err:#}");
        }
    }
}

async fn cleanup_stale_device(adapter: &Adapter, device: &Device, addr: Address) {
    if !device.is_connected().await.unwrap_or(false) {
        return;
    }
    debug!(
        "Device {addr} still reports connected after disconnect error; attempting bounded disconnect"
    );
    match tokio::time::timeout(CLEANUP_TIMEOUT, device.disconnect()).await {
        Ok(Ok(())) => debug!("Disconnected stale BlueZ device {addr}"),
        Ok(Err(err)) => debug!("Bounded disconnect for {addr} returned error: {err}"),
        Err(_) => debug!(
            "Bounded disconnect for {addr} timed out after {}s",
            CLEANUP_TIMEOUT.as_secs()
        ),
    }

    if !device.is_paired().await.unwrap_or(true) {
        debug!("Device {addr} is unpaired; attempting bounded remove_device");
        match tokio::time::timeout(CLEANUP_TIMEOUT, adapter.remove_device(addr)).await {
            Ok(Ok(())) => debug!("Removed stale unpaired BlueZ device {addr}"),
            Ok(Err(err)) => debug!("Bounded remove_device for {addr} returned error: {err}"),
            Err(_) => debug!(
                "Bounded remove_device for {addr} timed out after {}s",
                CLEANUP_TIMEOUT.as_secs()
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BleConfig {
    pub adapter_name: Option<String>,
    pub advertise_name: String,
    pub target_device: Option<Address>,
    pub auto_pair: bool,
    pub advertise: bool,
}

struct AmsCharacteristics {
    entity_update: Characteristic,
    entity_attribute: Option<Characteristic>,
    remote_command: Option<Characteristic>,
}

enum SessionOutcome {
    Disconnected,
    ReconnectRequested,
}

async fn recv_ble_control(rx: &mut mpsc::UnboundedReceiver<BleControl>) -> BleControl {
    match rx.recv().await {
        Some(mut ctrl) => {
            while let Ok(next) = rx.try_recv() {
                ctrl = merge_ble_control(ctrl, next);
            }
            ctrl
        }
        None => std::future::pending().await,
    }
}

async fn subscribe_ams_updates(entity_update: &Characteristic) -> Result<()> {
    // Apple AMS characteristics require ATT Write Request; bluer::write() defaults to Command.
    let write_req = CharacteristicWriteRequest {
        op_type: WriteOp::Request,
        ..Default::default()
    };
    entity_update
        .write_ext(SUBSCRIBE_PLAYER_CMD, &write_req)
        .await
        .context("Failed to subscribe to AMS Player attributes")?;
    entity_update
        .write_ext(SUBSCRIBE_TRACK_CMD, &write_req)
        .await
        .context("Failed to subscribe to AMS Track attributes")?;
    Ok(())
}

struct AmsSessionContext<'a> {
    device: &'a Device,
    dev_name: &'a str,
    chars: AmsCharacteristics,
    auto_pair: bool,
    state: Arc<RwLock<MediaState>>,
    state_tx: &'a mpsc::UnboundedSender<StateChange>,
    cmd_rx: &'a mut mpsc::UnboundedReceiver<RemoteCommand>,
    control_rx: &'a mut mpsc::UnboundedReceiver<BleControl>,
    shutdown_rx: &'a mut tokio::sync::watch::Receiver<bool>,
}

pub async fn run_ble_loop(
    cfg: BleConfig,
    state: Arc<RwLock<MediaState>>,
    state_tx: mpsc::UnboundedSender<StateChange>,
    mut cmd_rx: mpsc::UnboundedReceiver<RemoteCommand>,
    mut control_rx: mpsc::UnboundedReceiver<BleControl>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let session = bluer::Session::new()
        .await
        .context("Failed to connect to BlueZ system D-Bus session")?;

    let adapter = match &cfg.adapter_name {
        Some(name) => session
            .adapter(name)
            .with_context(|| format!("Bluetooth adapter '{name}' not found"))?,
        None => session
            .default_adapter()
            .await
            .context("No default Bluetooth adapter found")?,
    };

    if !adapter.is_powered().await? {
        info!("Powering on Bluetooth adapter {}", adapter.name());
        adapter.set_powered(true).await?;
    }

    // Ensure the adapter accepts BLE pairing requests (Ubuntu defaults Pairable=no).
    if !adapter.is_pairable().await.unwrap_or(false) {
        if let Err(err) = adapter.set_pairable(true).await {
            warn!("Could not set adapter pairable=true: {err}");
        }
    }

    let _agent_handle: Option<AgentHandle> = if cfg.auto_pair {
        info!("Registering auto-confirm BlueZ pairing agent (--auto-pair)");
        let agent = Agent {
            request_default: true,
            request_confirmation: Some(Box::new(|req| {
                Box::pin(async move {
                    info!(
                        "Auto-confirming pairing with {} (passkey {:06})",
                        req.device, req.passkey
                    );
                    Ok(())
                })
            })),
            authorize_service: Some(Box::new(|req| {
                Box::pin(async move {
                    debug!("Authorizing service {} for {}", req.service, req.device);
                    Ok(())
                })
            })),
            request_authorization: Some(Box::new(|req| {
                Box::pin(async move {
                    info!("Auto-authorizing pairing with {}", req.device);
                    Ok(())
                })
            })),
            ..Default::default()
        };
        Some(
            session
                .register_agent(agent)
                .await
                .context("Failed to register BlueZ pairing agent")?,
        )
    } else {
        None
    };

    // Register a minimal local GATT service with an encrypt-read characteristic.
    // Per Apple's BLE Accessory Design Guidelines, this encourages iOS to trigger
    // encrypted bonding cleanly when the user taps the peripheral in Bluetooth Settings.
    let _gatt_app_handle = {
        let service_uuid = Uuid::from_u128(0x9b5a0001_6e4a_4d8a_9c12_7a3c4b5d6e7f);
        let char_uuid = Uuid::from_u128(0x9b5a0002_6e4a_4d8a_9c12_7a3c4b5d6e7f);
        let app = Application {
            services: vec![LocalService {
                uuid: service_uuid,
                primary: true,
                characteristics: vec![LocalCharacteristic {
                    uuid: char_uuid,
                    read: Some(CharacteristicRead {
                        read: true,
                        encrypt_read: true,
                        fun: Box::new(|_req| Box::pin(async { Ok(b"ams-mpris".to_vec()) })),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        match adapter.serve_gatt_application(app).await {
            Ok(h) => {
                debug!("Registered local encrypted GATT service for smooth iOS BLE bonding");
                Some(h)
            }
            Err(err) => {
                debug!("Could not register optional local GATT service: {err}");
                None
            }
        }
    };

    let mut adv_handle: Option<AdvertisementHandle> = if cfg.advertise {
        let handle = register_ams_advertisement(&adapter, &cfg.advertise_name).await?;
        let adapter_alias = adapter.alias().await.ok().unwrap_or_default();

        info!(
            "BLE Peripheral advertising as '{}' (soliciting Apple Media Service {}) on {}",
            cfg.advertise_name,
            AMS_SERVICE_UUID,
            adapter.name()
        );
        if !adapter_alias.is_empty() && adapter_alias != cfg.advertise_name {
            info!(
                "On your iPhone: Settings -> Bluetooth -> tap '{}' (or adapter alias '{}') to pair (audio stays on AirPods/iPhone).",
                cfg.advertise_name, adapter_alias
            );
        } else {
            info!(
                "On your iPhone: Settings -> Bluetooth -> tap '{}' to pair (audio stays on AirPods/iPhone).",
                cfg.advertise_name
            );
        }
        Some(handle)
    } else {
        info!(
            "BLE advertising disabled (--no-advertise); watching already-connected devices on {}",
            adapter.name()
        );
        None
    };

    {
        let mut st = state.write().await;
        st.adapter_name = adapter.name().to_string();
        st.advertising = adv_handle.is_some();
    }

    let mut poll_tick = interval(Duration::from_secs(2));
    let mut failure_states: HashMap<Address, FailureState> = HashMap::new();

    loop {
        if *shutdown_rx.borrow() {
            info!("Shutting down BLE AMS loop");
            break;
        }

        // Drain any control requests queued before scanning; Reconnect clears backoff & re-advertises.
        let mut pending_control: Option<BleControl> = None;
        while let Ok(ctrl) = control_rx.try_recv() {
            pending_control = Some(match pending_control {
                Some(prev) => merge_ble_control(prev, ctrl),
                None => ctrl,
            });
        }
        if pending_control == Some(BleControl::Reconnect) {
            info!(
                "Manual BLE reconnect requested; clearing backoff, re-advertising, and re-scanning"
            );
            handle_manual_reconnect(&adapter, &cfg, &mut adv_handle, &mut failure_states, &state)
                .await;
        }

        // Drain any stale remote commands while disconnected.
        while cmd_rx.try_recv().is_ok() {}

        match find_connected_ams_device(&adapter, cfg.target_device, &failure_states).await {
            Ok(Some((device, chars))) => {
                let dev_addr = device.address();
                let dev_name = device
                    .name()
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| dev_addr.to_string());
                info!(
                    "Attached to Apple Media Service on '{}' ({})",
                    dev_name, dev_addr
                );

                {
                    let mut st = state.write().await;
                    st.connected_device = Some(dev_name.clone());
                    st.connected_address = Some(dev_addr.to_string());
                }

                let immediate_rescan = match run_ams_session(AmsSessionContext {
                    device: &device,
                    dev_name: &dev_name,
                    chars,
                    auto_pair: cfg.auto_pair,
                    state: Arc::clone(&state),
                    state_tx: &state_tx,
                    cmd_rx: &mut cmd_rx,
                    control_rx: &mut control_rx,
                    shutdown_rx: &mut shutdown_rx,
                })
                .await
                {
                    Ok(SessionOutcome::Disconnected) => {
                        info!("AMS session on '{}' disconnected cleanly", dev_name);
                        failure_states.remove(&dev_addr);
                        false
                    }
                    Ok(SessionOutcome::ReconnectRequested) => {
                        info!(
                            "AMS session on '{}' interrupted for manual reconnect; clearing backoff, re-advertising, and re-discovering immediately",
                            dev_name
                        );
                        handle_manual_reconnect(
                            &adapter,
                            &cfg,
                            &mut adv_handle,
                            &mut failure_states,
                            &state,
                        )
                        .await;
                        true
                    }
                    Err(err) => {
                        let err_chain = format!("{err:#}");
                        let (failures, delay) =
                            record_failure(&mut failure_states, dev_addr, Instant::now());
                        let user_error = format_session_error(&err_chain, failures);
                        warn!(
                            "AMS session on '{}' ({}) ended with error (attempt #{failures}): {err_chain}; backing off for {}s",
                            dev_name,
                            dev_addr,
                            delay.as_secs()
                        );
                        {
                            let mut st = state.write().await;
                            st.last_error = user_error;
                        }
                        if is_disconnected_error(&err_chain) {
                            cleanup_stale_device(&adapter, &device, dev_addr).await;
                        }
                        true
                    }
                };

                let change = {
                    let mut st = state.write().await;
                    st.mark_disconnected()
                };
                if change.any() {
                    let _ = state_tx.send(change);
                }

                // Immediately re-scan after a failure (e.g. RPA swap) or manual reconnect request.
                if immediate_rescan {
                    continue;
                }
            }
            Ok(None) => {}
            Err(err) => {
                debug!("Scanning BlueZ devices for AMS failed: {err:#}");
            }
        }

        tokio::select! {
            _ = poll_tick.tick() => {}
            ctrl = recv_ble_control(&mut control_rx) => {
                match ctrl {
                    BleControl::Reconnect => {
                        info!("Manual BLE reconnect requested; clearing backoff, re-advertising, and re-scanning");
                        handle_manual_reconnect(
                            &adapter,
                            &cfg,
                            &mut adv_handle,
                            &mut failure_states,
                            &state,
                        )
                        .await;
                    }
                    BleControl::Refresh => {
                        info!("BLE AMS refresh requested while disconnected; re-scanning immediately");
                    }
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    drop(adv_handle);
    {
        let mut st = state.write().await;
        st.advertising = false;
    }

    Ok(())
}

fn is_in_cooldown(
    failure_states: &HashMap<Address, FailureState>,
    addr: Address,
    now: Instant,
) -> bool {
    failure_states
        .get(&addr)
        .is_some_and(|st| now < st.cooldown_until)
}

fn sort_device_candidates<T>(candidates: &mut [(bool, bool, Address, T)]) {
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
}

async fn find_connected_ams_device(
    adapter: &Adapter,
    target_device: Option<Address>,
    failure_states: &HashMap<Address, FailureState>,
) -> Result<Option<(Device, AmsCharacteristics)>> {
    let addrs = adapter.device_addresses().await?;
    let now = Instant::now();
    let mut candidates: Vec<(bool, bool, Address, Device)> = Vec::new();

    for addr in addrs {
        if let Some(target) = target_device {
            if addr != target {
                continue;
            }
        }

        if is_in_cooldown(failure_states, addr, now) {
            debug!("Skipping device {addr} (in failure backoff)");
            continue;
        }

        let Ok(device) = adapter.device(addr) else {
            continue;
        };

        if !device.is_connected().await.unwrap_or(false) {
            continue;
        }

        let paired = device.is_paired().await.unwrap_or(false);
        let trusted = device.is_trusted().await.unwrap_or(false);
        candidates.push((paired, trusted, addr, device));
    }

    sort_device_candidates(&mut candidates);

    for (paired, trusted, addr, device) in candidates {
        debug!("Checking connected BLE candidate {addr} (paired={paired}, trusted={trusted})");
        // Wait briefly for GATT services to finish resolving right after connect.
        if !wait_services_resolved(&device, Duration::from_secs(6)).await {
            debug!("Device {addr} connected, but GATT services not resolved yet");
            continue;
        }

        if let Some(chars) = discover_ams_characteristics(&device).await? {
            return Ok(Some((device, chars)));
        }
    }

    Ok(None)
}

async fn wait_services_resolved(device: &Device, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if !device.is_connected().await.unwrap_or(false) {
            return false;
        }
        if device.is_services_resolved().await.unwrap_or(false) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(250)).await;
    }
}

async fn discover_ams_characteristics(device: &Device) -> Result<Option<AmsCharacteristics>> {
    let services = device.services().await?;
    for service in services {
        if service.uuid().await? != AMS_SERVICE_UUID {
            continue;
        }

        let mut entity_update = None;
        let mut entity_attribute = None;
        let mut remote_command = None;

        for ch in service.characteristics().await? {
            match ch.uuid().await? {
                AMS_ENTITY_UPDATE_UUID => entity_update = Some(ch),
                AMS_ENTITY_ATTRIBUTE_UUID => entity_attribute = Some(ch),
                AMS_REMOTE_COMMAND_UUID => remote_command = Some(ch),
                _ => {}
            }
        }

        if let Some(entity_update) = entity_update {
            return Ok(Some(AmsCharacteristics {
                entity_update,
                entity_attribute,
                remote_command,
            }));
        }
    }
    Ok(None)
}

async fn run_ams_session(ctx: AmsSessionContext<'_>) -> Result<SessionOutcome> {
    let AmsSessionContext {
        device,
        dev_name,
        chars,
        auto_pair,
        state,
        state_tx,
        cmd_rx,
        control_rx,
        shutdown_rx,
    } = ctx;
    // 1. Enable GATT notifications on Entity Update (triggers encryption/bonding if needed).
    //    Wait briefly if the device is not yet paired to avoid racing iOS-initiated SMP bonding.
    if !device.is_paired().await.unwrap_or(false) {
        debug!("Device '{dev_name}' is not paired yet; waiting briefly for iOS SMP bonding...");
        for _ in 0..12 {
            if device.is_paired().await.unwrap_or(false) {
                break;
            }
            if !device.is_connected().await.unwrap_or(false) {
                break;
            }
            sleep(Duration::from_millis(250)).await;
        }
    }

    let mut entity_stream = match chars.entity_update.notify().await {
        Ok(stream) => Box::pin(stream),
        Err(first_err) => {
            debug!("Initial Entity Update notify() returned: {first_err}");
            if !device.is_paired().await.unwrap_or(false) {
                info!("AMS requires encrypted bond; initiating BLE pairing with '{dev_name}'...");
                if !auto_pair {
                    info!("Confirm the pairing prompt on both iPhone and Ubuntu (or rerun with --auto-pair if no desktop prompt appears).");
                }
                match device.pair().await {
                    Ok(()) => {
                        let _ = device.set_trusted(true).await;
                        info!("BLE pairing with '{dev_name}' succeeded");
                    }
                    Err(pair_err) => {
                        // During iOS BLE bonding, BlueZ frequently swaps the temporary RPA device
                        // object for the iPhone's real identity address. Re-polling will pick it up.
                        return Err(pair_err).context(
                            "BLE pairing with iPhone did not complete on temporary RPA (if iPhone just finished pairing, re-attaching automatically)",
                        );
                    }
                }
                // Wait briefly for GATT services to settle after encryption upgrade.
                sleep(Duration::from_millis(400)).await;
                Box::pin(
                    chars
                        .entity_update
                        .notify()
                        .await
                        .context("Failed to subscribe to AMS Entity Update after pairing")?,
                )
            } else {
                return Err(first_err).context("Failed to subscribe to AMS Entity Update");
            }
        }
    };

    if device.is_paired().await.unwrap_or(false) && !device.is_trusted().await.unwrap_or(false) {
        let _ = device.set_trusted(true).await;
    }

    // 2. Optionally subscribe to Remote Command supported list.
    let mut remote_cmd_stream = match &chars.remote_command {
        Some(rc) => match rc.notify().await {
            Ok(stream) => Some(Box::pin(stream)),
            Err(err) => {
                warn!("Could not subscribe to Remote Command notifications: {err}");
                None
            }
        },
        None => None,
    };

    // 3. Write AMS Entity Update subscriptions using Write-With-Response (WriteOp::Request).
    let write_req = CharacteristicWriteRequest {
        op_type: WriteOp::Request,
        ..Default::default()
    };
    subscribe_ams_updates(&chars.entity_update).await?;

    info!("Subscribed to AMS Player & Track updates on '{dev_name}'");
    {
        let mut st = state.write().await;
        st.last_ams_event = Some(Instant::now());
        st.last_error.clear();
    }

    let mut liveness_tick = interval(Duration::from_secs(2));
    let mut boundary_resync = TrackBoundaryResync::default();

    loop {
        tokio::select! {
            maybe_data = entity_stream.next() => {
                let Some(data) = maybe_data else {
                    debug!("Entity Update notification stream closed");
                    break;
                };
                if let Some((status, pos_us, dur_us, ignored)) = handle_entity_update(
                    &data,
                    chars.entity_attribute.as_ref(),
                    &state,
                    state_tx,
                ).await {
                    boundary_resync.observe(
                        status,
                        pos_us,
                        dur_us,
                        ignored,
                        tokio::time::Instant::now(),
                    );
                }
            }

            maybe_rc = async {
                match remote_cmd_stream.as_mut() {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(data) = maybe_rc {
                    let cmds: HashSet<RemoteCommand> =
                        parse_supported_commands(&data).into_iter().collect();
                    debug!("Supported AMS remote commands updated: {:?}", cmds);
                    let mut st = state.write().await;
                    st.last_ams_event = Some(Instant::now());
                    st.last_error.clear();
                    st.supported_commands = cmds;
                } else {
                    debug!("Remote Command stream closed");
                    remote_cmd_stream = None;
                }
            }

            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                if let Some(rc) = &chars.remote_command {
                    info!("Sending AMS Remote Command to iPhone: {:?}", cmd);
                    if let Err(err) = rc.write_ext(&[cmd as u8], &write_req).await {
                        warn!("Failed to send AMS remote command {:?}: {err}", cmd);
                    }
                } else {
                    warn!("Remote Command characteristic unavailable; ignoring {:?}", cmd);
                }
            }

            ctrl = recv_ble_control(control_rx) => {
                match ctrl {
                    BleControl::Reconnect => {
                        info!("Manual BLE reconnect requested; breaking out of AMS session on '{dev_name}'");
                        return Ok(SessionOutcome::ReconnectRequested);
                    }
                    BleControl::Refresh => {
                        boundary_resync.mark_fired();
                        if let Err(err) = subscribe_ams_updates(&chars.entity_update).await {
                            warn!(
                                "Manual AMS subscription refresh failed on '{dev_name}': {err:#}; ending session to re-attach"
                            );
                            return Err(err);
                        }
                        info!("Refreshed AMS subscriptions on '{dev_name}' to sync current playback state");
                    }
                }
            }

            _ = async {
                match boundary_resync.pending_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                boundary_resync.mark_fired();
                info!(
                    "Playback paused at track end on '{dev_name}'; re-subscribing AMS to verify current track state"
                );
                if let Err(err) = subscribe_ams_updates(&chars.entity_update).await {
                    warn!(
                        "Track-boundary AMS resync failed on '{dev_name}': {err:#}; ending session to re-attach"
                    );
                    return Err(err);
                }
            }

            _ = liveness_tick.tick() => {
                if !device.is_connected().await.unwrap_or(false) {
                    debug!("Device '{dev_name}' is no longer connected");
                    break;
                }
            }

            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    Ok(SessionOutcome::Disconnected)
}

async fn handle_entity_update(
    data: &[u8],
    entity_attr_char: Option<&Characteristic>,
    state: &Arc<RwLock<MediaState>>,
    state_tx: &mpsc::UnboundedSender<StateChange>,
) -> Option<(MprisPlaybackStatus, i64, i64, bool)> {
    let Some(mut pkt) = parse_entity_update(data) else {
        debug!("Ignoring short Entity Update packet ({} bytes)", data.len());
        let mut st = state.write().await;
        st.last_ams_event = Some(Instant::now());
        st.last_error.clear();
        return None;
    };

    if pkt.truncated {
        if let Some(attr_ch) = entity_attr_char {
            let req = [pkt.entity_id, pkt.attribute_id];
            let write_req = CharacteristicWriteRequest {
                op_type: WriteOp::Request,
                ..Default::default()
            };
            match attr_ch.write_ext(&req, &write_req).await {
                Ok(()) => match attr_ch.read().await {
                    Ok(full_bytes) => {
                        let full = String::from_utf8_lossy(&full_bytes).into_owned();
                        debug!(
                            "Fetched full truncated attribute ({}, {}): '{}'",
                            pkt.entity_id, pkt.attribute_id, full
                        );
                        pkt.value = full;
                    }
                    Err(err) => {
                        warn!(
                            "Failed to read full Entity Attribute ({}, {}): {err}",
                            pkt.entity_id, pkt.attribute_id
                        );
                    }
                },
                Err(err) => {
                    warn!(
                        "Failed to request full Entity Attribute ({}, {}): {err}",
                        pkt.entity_id, pkt.attribute_id
                    );
                }
            }
        }
    }

    let (change, summary, observed) = {
        let mut st = state.write().await;
        st.last_ams_event = Some(Instant::now());
        st.last_error.clear();
        let change = st.apply_attribute(pkt.entity_id, pkt.attribute_id, &pkt.value);
        let summary = if change.any() {
            Some(format!(
                "[{}] {} - {} ({}) | {}",
                st.effective_playback_status().as_str(),
                if st.artist.is_empty() {
                    "?"
                } else {
                    &st.artist
                },
                if st.title.is_empty() { "?" } else { &st.title },
                st.player_name,
                st.format_position()
            ))
        } else {
            None
        };
        let observed = (
            st.playback_status,
            st.current_position_us(),
            st.duration_us,
            st.is_content_ignored(),
        );
        (change, summary, observed)
    };

    if let Some(line) = summary {
        info!("{line}");
    }
    if change.any() {
        let _ = state_tx.send(change);
    }
    Some(observed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exponential_backoff_progression_and_cap() {
        assert_eq!(backoff_duration(1), Duration::from_secs(10));
        assert_eq!(backoff_duration(2), Duration::from_secs(20));
        assert_eq!(backoff_duration(3), Duration::from_secs(40));
        assert_eq!(backoff_duration(4), Duration::from_secs(60));
        assert_eq!(backoff_duration(5), Duration::from_secs(60));
        assert_eq!(backoff_duration(100), Duration::from_secs(60));
    }

    #[test]
    fn test_failed_device_exponential_cooldown_and_expiry() {
        let addr_a = Address::new([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
        let addr_b = Address::new([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        let t0 = Instant::now();
        let mut failures = HashMap::new();

        let (count1, delay1) = record_failure(&mut failures, addr_a, t0);
        assert_eq!((count1, delay1), (1, Duration::from_secs(10)));
        assert!(is_in_cooldown(&failures, addr_a, t0));
        assert!(is_in_cooldown(
            &failures,
            addr_a,
            t0 + Duration::from_secs(5)
        ));
        assert!(!is_in_cooldown(
            &failures,
            addr_a,
            t0 + Duration::from_secs(10)
        ));
        assert!(!is_in_cooldown(&failures, addr_b, t0));

        // Consecutive failures escalate 20s -> 40s -> 60s cap.
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!(
            record_failure(&mut failures, addr_a, t1),
            (2, Duration::from_secs(20))
        );
        assert!(is_in_cooldown(
            &failures,
            addr_a,
            t1 + Duration::from_secs(19)
        ));
        assert!(!is_in_cooldown(
            &failures,
            addr_a,
            t1 + Duration::from_secs(20)
        ));

        let t2 = t1 + Duration::from_secs(20);
        assert_eq!(
            record_failure(&mut failures, addr_a, t2),
            (3, Duration::from_secs(40))
        );
        let t3 = t2 + Duration::from_secs(40);
        assert_eq!(
            record_failure(&mut failures, addr_a, t3),
            (4, Duration::from_secs(60))
        );
        let t4 = t3 + Duration::from_secs(60);
        assert_eq!(
            record_failure(&mut failures, addr_a, t4),
            (5, Duration::from_secs(60))
        );

        // Clearing on success/reconnect resets the sequence back to 10s.
        failures.remove(&addr_a);
        assert_eq!(
            record_failure(&mut failures, addr_a, t4),
            (1, Duration::from_secs(10))
        );
    }

    #[test]
    fn test_is_disconnected_error_and_session_error_formatting() {
        assert!(is_disconnected_error(
            "Failed to subscribe to AMS Entity Update: Failed: Not connected"
        ));
        assert!(is_disconnected_error("org.bluez.Error.NotConnected"));
        assert!(is_disconnected_error("Peer disconnected unexpectedly"));
        assert!(is_disconnected_error("Software caused connection abort"));
        assert!(!is_disconnected_error("Failed: In Progress"));

        let err1 = format_session_error("Failed:\n  Not   connected", 1);
        assert_eq!(err1, "Failed: Not connected");
        let err2 = format_session_error("Failed: Not connected", 2);
        assert_eq!(err2, "Failed: Not connected");
        let err3 = format_session_error("Failed: Not connected", 3);
        assert_eq!(
            err3,
            "Failed: Not connected (try restarting the bluetooth service if stuck)"
        );
    }

    #[test]
    fn test_sort_device_candidates_prioritizes_paired_and_trusted() {
        let rpa = Address::new([0x01, 0x00, 0x00, 0x00, 0x00, 0x01]);
        let trusted_only = Address::new([0x02, 0x00, 0x00, 0x00, 0x00, 0x02]);
        let paired_only = Address::new([0x03, 0x00, 0x00, 0x00, 0x00, 0x03]);
        let bonded = Address::new([0x04, 0x00, 0x00, 0x00, 0x00, 0x04]);

        let mut candidates = vec![
            (false, false, rpa, "rpa"),
            (false, true, trusted_only, "trusted_only"),
            (true, false, paired_only, "paired_only"),
            (true, true, bonded, "bonded"),
        ];

        sort_device_candidates(&mut candidates);

        let order: Vec<&str> = candidates.into_iter().map(|c| c.3).collect();
        assert_eq!(order, vec!["bonded", "paired_only", "trusted_only", "rpa"]);
    }

    #[test]
    fn test_merge_ble_control_prioritizes_reconnect() {
        assert_eq!(
            merge_ble_control(BleControl::Refresh, BleControl::Refresh),
            BleControl::Refresh
        );
        assert_eq!(
            merge_ble_control(BleControl::Refresh, BleControl::Reconnect),
            BleControl::Reconnect
        );
        assert_eq!(
            merge_ble_control(BleControl::Reconnect, BleControl::Refresh),
            BleControl::Reconnect
        );
    }

    #[test]
    fn test_track_boundary_resync_arms_cancels_and_does_not_loop() {
        let mut resync = TrackBoundaryResync::default();
        let t0 = tokio::time::Instant::now();
        let dur = 289_682_000;

        // Mid-song pause must NOT arm a boundary resync.
        resync.observe(MprisPlaybackStatus::Paused, 60_000_000, dur, false, t0);
        assert!(resync.pending_deadline.is_none());

        // Normal track transition: Paused at track end arms, then Playing cancels immediately.
        resync.observe(MprisPlaybackStatus::Paused, 289_662_000, dur, false, t0);
        let first_deadline = resync.pending_deadline.expect("should arm near track end");
        assert_eq!(first_deadline, t0 + BOUNDARY_RESYNC_DELAY);

        resync.observe(
            MprisPlaybackStatus::Playing,
            0,
            285_000_000,
            false,
            t0 + Duration::from_millis(50),
        );
        assert!(resync.pending_deadline.is_none());

        // Out-of-order transition: Playing 00:00 overwritten by Paused at track end -> arms once.
        let t1 = t0 + Duration::from_millis(120);
        resync.observe(MprisPlaybackStatus::Paused, 289_662_000, dur, false, t1);
        let armed = resync
            .pending_deadline
            .expect("should arm on end-of-track pause");
        // Subsequent metadata updates while still paused at end keep the same deadline.
        resync.observe(
            MprisPlaybackStatus::Paused,
            289_662_000,
            dur,
            false,
            t1 + Duration::from_millis(90),
        );
        assert_eq!(resync.pending_deadline, Some(armed));

        // After firing once, repeated Paused-at-end notifications from iOS must NOT re-arm.
        resync.mark_fired();
        assert!(resync.pending_deadline.is_none());
        resync.observe(
            MprisPlaybackStatus::Paused,
            289_662_000,
            dur,
            false,
            t1 + Duration::from_secs(2),
        );
        assert!(resync.pending_deadline.is_none());

        // Leaving end-of-track (e.g. Playing again) re-enables protection for the next track.
        resync.observe(
            MprisPlaybackStatus::Playing,
            1_000_000,
            285_000_000,
            false,
            t1 + Duration::from_secs(3),
        );
        resync.observe(
            MprisPlaybackStatus::Paused,
            285_000_000,
            285_000_000,
            false,
            t1 + Duration::from_secs(4),
        );
        assert!(resync.pending_deadline.is_some());

        // Ignored video content cancels and never arms.
        resync.observe(
            MprisPlaybackStatus::Paused,
            285_000_000,
            285_000_000,
            true,
            t1 + Duration::from_secs(5),
        );
        assert!(resync.pending_deadline.is_none());
    }
}

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use bluer::adv::Advertisement;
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
use crate::state::{MediaState, StateChange};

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

struct AmsSessionContext<'a> {
    device: &'a Device,
    dev_name: &'a str,
    chars: AmsCharacteristics,
    auto_pair: bool,
    state: Arc<RwLock<MediaState>>,
    state_tx: &'a mpsc::UnboundedSender<StateChange>,
    cmd_rx: &'a mut mpsc::UnboundedReceiver<RemoteCommand>,
    shutdown_rx: &'a mut tokio::sync::watch::Receiver<bool>,
}

pub async fn run_ble_loop(
    cfg: BleConfig,
    state: Arc<RwLock<MediaState>>,
    state_tx: mpsc::UnboundedSender<StateChange>,
    mut cmd_rx: mpsc::UnboundedReceiver<RemoteCommand>,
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

    let _adv_handle = if cfg.advertise {
        let mut solicit_uuids = BTreeSet::new();
        solicit_uuids.insert(AMS_SERVICE_UUID);

        let adv = Advertisement {
            advertisement_type: bluer::adv::Type::Peripheral,
            solicit_uuids,
            local_name: Some(cfg.advertise_name.clone()),
            discoverable: Some(true),
            ..Default::default()
        };

        let handle = adapter
            .advertise(adv)
            .await
            .context("Failed to register BLE Peripheral advertisement soliciting AMS")?;

        info!(
            "BLE Peripheral advertising as '{}' (soliciting Apple Media Service {}) on {}",
            cfg.advertise_name,
            AMS_SERVICE_UUID,
            adapter.name()
        );
        info!(
            "On your iPhone: Settings -> Bluetooth -> tap '{}' to pair (audio stays on AirPods/iPhone).",
            cfg.advertise_name
        );
        Some(handle)
    } else {
        info!(
            "BLE advertising disabled (--no-advertise); watching already-connected devices on {}",
            adapter.name()
        );
        None
    };

    let mut poll_tick = interval(Duration::from_secs(2));

    loop {
        if *shutdown_rx.borrow() {
            info!("Shutting down BLE AMS loop");
            break;
        }

        // Drain any stale remote commands while disconnected.
        while cmd_rx.try_recv().is_ok() {}

        match find_connected_ams_device(&adapter, cfg.target_device).await {
            Ok(Some((device, chars))) => {
                let dev_name = device
                    .name()
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| device.address().to_string());
                info!(
                    "Attached to Apple Media Service on '{}' ({})",
                    dev_name,
                    device.address()
                );

                {
                    let mut st = state.write().await;
                    st.connected_device = Some(dev_name.clone());
                }

                if let Err(err) = run_ams_session(AmsSessionContext {
                    device: &device,
                    dev_name: &dev_name,
                    chars,
                    auto_pair: cfg.auto_pair,
                    state: Arc::clone(&state),
                    state_tx: &state_tx,
                    cmd_rx: &mut cmd_rx,
                    shutdown_rx: &mut shutdown_rx,
                })
                .await
                {
                    warn!("AMS session on '{}' ended with error: {err:#}", dev_name);
                } else {
                    info!("AMS session on '{}' disconnected cleanly", dev_name);
                }

                let change = {
                    let mut st = state.write().await;
                    st.mark_disconnected()
                };
                if change.any() {
                    let _ = state_tx.send(change);
                }
            }
            Ok(None) => {}
            Err(err) => {
                debug!("Scanning BlueZ devices for AMS failed: {err:#}");
            }
        }

        tokio::select! {
            _ = poll_tick.tick() => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    Ok(())
}

async fn find_connected_ams_device(
    adapter: &Adapter,
    target_device: Option<Address>,
) -> Result<Option<(Device, AmsCharacteristics)>> {
    let addrs = adapter.device_addresses().await?;

    for addr in addrs {
        if let Some(target) = target_device {
            if addr != target {
                continue;
            }
        }

        let Ok(device) = adapter.device(addr) else {
            continue;
        };

        if !device.is_connected().await.unwrap_or(false) {
            continue;
        }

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

async fn run_ams_session(ctx: AmsSessionContext<'_>) -> Result<()> {
    let AmsSessionContext {
        device,
        dev_name,
        chars,
        auto_pair,
        state,
        state_tx,
        cmd_rx,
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
    //    Apple AMS characteristics require ATT Write Request; bluer::write() defaults to Command.
    let write_req = CharacteristicWriteRequest {
        op_type: WriteOp::Request,
        ..Default::default()
    };
    chars
        .entity_update
        .write_ext(SUBSCRIBE_PLAYER_CMD, &write_req)
        .await
        .context("Failed to subscribe to AMS Player attributes")?;
    chars
        .entity_update
        .write_ext(SUBSCRIBE_TRACK_CMD, &write_req)
        .await
        .context("Failed to subscribe to AMS Track attributes")?;

    info!("Subscribed to AMS Player & Track updates on '{dev_name}'");

    let mut liveness_tick = interval(Duration::from_secs(2));

    loop {
        tokio::select! {
            maybe_data = entity_stream.next() => {
                let Some(data) = maybe_data else {
                    debug!("Entity Update notification stream closed");
                    break;
                };
                handle_entity_update(
                    &data,
                    chars.entity_attribute.as_ref(),
                    &state,
                    state_tx,
                ).await;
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

    Ok(())
}

async fn handle_entity_update(
    data: &[u8],
    entity_attr_char: Option<&Characteristic>,
    state: &Arc<RwLock<MediaState>>,
    state_tx: &mpsc::UnboundedSender<StateChange>,
) {
    let Some(mut pkt) = parse_entity_update(data) else {
        debug!("Ignoring short Entity Update packet ({} bytes)", data.len());
        return;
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

    let (change, summary) = {
        let mut st = state.write().await;
        let change = st.apply_attribute(pkt.entity_id, pkt.attribute_id, &pkt.value);
        let summary = if change.any() {
            Some(format!(
                "[{}] {} - {} ({}) | {}",
                st.playback_status.as_str(),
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
        (change, summary)
    };

    if let Some(line) = summary {
        info!("{line}");
    }
    if change.any() {
        let _ = state_tx.send(change);
    }
}

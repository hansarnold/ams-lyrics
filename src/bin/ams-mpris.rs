use std::sync::Arc;

use ams_mpris::ble::{self, BleConfig};
use ams_mpris::mpris;
use ams_mpris::state::MediaState;
use anyhow::Result;
use bluer::Address;
use clap::Parser;
use tokio::sync::{mpsc, watch, RwLock};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "ams-mpris",
    version,
    about = "Bridge iPhone Apple Music (BLE Apple Media Service) to Linux MPRIS2"
)]
struct Cli {
    /// Bluetooth adapter name (e.g. hci0). Defaults to the system default adapter.
    #[arg(long)]
    adapter: Option<String>,

    /// BLE peripheral local name shown in iPhone Settings -> Bluetooth.
    #[arg(long, default_value = "Linux Lyrics")]
    name: String,

    /// Optional Bluetooth MAC address of a specific iPhone (e.g. AA:BB:CC:DD:EE:FF).
    #[arg(long)]
    device: Option<Address>,

    /// Register an auto-confirming BlueZ pairing agent (useful if desktop has no Bluetooth popup).
    #[arg(long)]
    auto_pair: bool,

    /// Disable BLE peripheral advertising (only attach to already-connected devices).
    #[arg(long)]
    no_advertise: bool,

    /// Disable MPRIS2 D-Bus server (BLE AMS terminal monitor mode only).
    #[arg(long)]
    no_mpris: bool,

    /// Expose all iPhone media apps (disable default filtering of video/browser apps).
    #[arg(long)]
    all_apps: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cli = Cli::parse();

    let state = Arc::new(RwLock::new(MediaState::with_ignore_video_apps(
        !cli.all_apps,
    )));
    let (state_tx, state_rx) = mpsc::unbounded_channel();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let shutdown_tx_sig = shutdown_tx.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        info!("Received Ctrl-C, stopping...");
        let _ = shutdown_tx_sig.send(true);
    });

    let mpris_handle = if !cli.no_mpris {
        let state_mpris = Arc::clone(&state);
        let shutdown_mpris = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            if let Err(err) =
                mpris::run_mpris_server(state_mpris, state_rx, cmd_tx, shutdown_mpris).await
            {
                error!("MPRIS2 server exited with error: {err:#}");
            }
        }))
    } else {
        info!("MPRIS2 server disabled (--no-mpris); running in terminal monitor mode");
        drop(state_rx);
        drop(cmd_tx);
        None
    };

    let ble_cfg = BleConfig {
        adapter_name: cli.adapter,
        advertise_name: cli.name,
        target_device: cli.device,
        auto_pair: cli.auto_pair,
        advertise: !cli.no_advertise,
    };

    let ble_result = ble::run_ble_loop(ble_cfg, state, state_tx, cmd_rx, shutdown_rx).await;

    let _ = shutdown_tx.send(true);
    if let Some(handle) = mpris_handle {
        let _ = handle.await;
    }

    ble_result
}

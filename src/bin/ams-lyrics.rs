use std::fs;
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::sync::{Arc, RwLock};

use ams_mpris::lyrics::cache::LyricsCache;
use ams_mpris::ui::control::{send_control_command, spawn_control_service, ControlEvent};
use ams_mpris::ui::icon::app_window_icon;
use ams_mpris::ui::mpris_client::{spawn_backend, PlaybackSnapshot};
use ams_mpris::ui::tray::{spawn_tray, TrayHandle};
use ams_mpris::ui::AppleLyricsApp;
use anyhow::Result;
use clap::Parser;
use eframe::egui;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "ams-lyrics",
    version,
    about = "Apple Music-style floating scrolling desktop lyrics overlay for MPRIS2 (ams-mpris)"
)]
struct Cli {
    /// Preferred MPRIS2 player name (default: strictly `iphone_ams` unless `--any-player` is set).
    #[arg(long)]
    player: Option<String>,

    /// Allow attaching to other desktop MPRIS2 music players (excludes web browsers unless named via `--player`).
    #[arg(long)]
    any_player: bool,

    /// Start in compact 2-line subtitle bar mode.
    #[arg(long)]
    compact: bool,

    /// Start in bare floating text mode (fully transparent background).
    #[arg(long)]
    bare: bool,

    /// Disable the top-bar system tray icon (StatusNotifierItem).
    #[arg(long)]
    no_tray: bool,

    /// Toggle click-through lock on an already-running `ams-lyrics` instance and exit.
    #[arg(long)]
    toggle_lock: bool,

    /// Quit an already-running `ams-lyrics` instance and exit.
    #[arg(long)]
    quit: bool,
}

/// Find other running `ams-lyrics` processes owned by the current user (excluding self).
fn find_other_ams_lyrics_pids() -> Vec<u32> {
    let my_pid = std::process::id();
    let my_uid = fs::metadata("/proc/self").ok().map(|m| m.uid());
    let mut pids = Vec::new();

    let Ok(entries) = fs::read_dir("/proc") else {
        return pids;
    };

    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        if let Some(uid) = my_uid {
            if entry.metadata().ok().map(|m| m.uid()) != Some(uid) {
                continue;
            }
        }
        let comm_path = entry.path().join("comm");
        if let Ok(comm) = fs::read_to_string(comm_path) {
            if comm.trim() == "ams-lyrics" {
                pids.push(pid);
            }
        }
    }

    pids.sort_unstable();
    pids
}

/// Send a Unix signal (`-USR1`, `-TERM`, etc.) to any other running `ams-lyrics` instances.
fn signal_other_instances(signal: &str) -> Vec<u32> {
    let mut signaled = Vec::new();
    for pid in find_other_ams_lyrics_pids() {
        let pid_str = pid.to_string();
        if let Ok(status) = Command::new("kill").args([signal, &pid_str]).status() {
            if status.success() {
                signaled.push(pid);
            }
        }
    }
    signaled
}

fn handle_toggle_lock() -> Result<()> {
    match send_control_command(ControlEvent::ToggleLock) {
        Ok(true) => {
            println!("Toggled click-through lock on ams-lyrics");
            return Ok(());
        }
        Ok(false) => {}
        Err(err) => {
            debug!("D-Bus ToggleLock failed, falling back to SIGUSR1: {err}");
        }
    }

    let signaled = signal_other_instances("-USR1");
    if !signaled.is_empty() {
        let pids = signaled
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!("Toggled click-through lock on ams-lyrics (SIGUSR1 -> PID {pids})");
        Ok(())
    } else {
        anyhow::bail!("No running ams-lyrics instance found")
    }
}

fn handle_quit() -> Result<()> {
    match send_control_command(ControlEvent::Quit) {
        Ok(true) => {
            println!("Quit existing ams-lyrics instance");
            return Ok(());
        }
        Ok(false) => {}
        Err(err) => {
            debug!("D-Bus Quit failed, falling back to SIGTERM: {err}");
        }
    }

    let signaled = signal_other_instances("-TERM");
    if !signaled.is_empty() {
        let pids = signaled
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!("Stopped ams-lyrics (SIGTERM -> PID {pids})");
    } else {
        println!("No running ams-lyrics instance found");
    }
    Ok(())
}

fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cli = Cli::parse();

    if cli.quit {
        return handle_quit();
    }

    if cli.toggle_lock {
        return handle_toggle_lock();
    }

    // Single-instance check: relaunching shows and unlocks an already-running overlay instead of
    // opening a duplicate window.
    match send_control_command(ControlEvent::ShowAndUnlock) {
        Ok(true) => {
            println!("Showed and unlocked existing ams-lyrics instance");
            return Ok(());
        }
        Ok(false) => {}
        Err(err) => {
            debug!("D-Bus ShowAndUnlock failed, trying legacy Unlock fallback: {err}");
            match send_control_command(ControlEvent::Unlock) {
                Ok(true) => {
                    println!("Unlocked existing ams-lyrics instance");
                    return Ok(());
                }
                Ok(false) => {}
                Err(unlock_err) => {
                    warn!("Could not query existing ams-lyrics D-Bus instance: {unlock_err}");
                }
            }
        }
    }

    let snapshot = Arc::new(RwLock::new(PlaybackSnapshot::default()));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (control_tx, control_rx) = mpsc::unbounded_channel();

    let startup_prefs = LyricsCache::open().load_prefs();
    let effective_compact = cli.compact || startup_prefs.compact_mode;
    let initial_size = if effective_compact {
        startup_prefs.bar_size
    } else {
        startup_prefs.card_size
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Apple Music Lyrics")
        .with_icon(app_window_icon())
        .with_inner_size(initial_size)
        .with_min_inner_size([280.0_f32, 96.0_f32])
        .with_transparent(true)
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_resizable(true);

    if let Some(pos) = startup_prefs.window_pos {
        viewport = viewport.with_position(pos);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let preferred_player = cli.player;
    let allow_any_player = cli.any_player;
    let start_compact = cli.compact;
    let start_bare = cli.bare;
    let no_tray = cli.no_tray;
    let snap_for_ui = Arc::clone(&snapshot);
    let mut cmd_rx_opt = Some(cmd_rx);
    let mut control_tx_opt = Some(control_tx);
    let mut control_rx_opt = Some(control_rx);

    info!("Starting Apple Music-style floating lyrics overlay...");

    let res = eframe::run_native(
        "ams-lyrics",
        options,
        Box::new(move |cc| {
            let egui_ctx = cc.egui_ctx.clone();
            let repaint_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                egui_ctx.request_repaint();
            });

            let ctrl_tx_for_tray = control_tx_opt.as_ref().cloned();

            if let Some(ctrl_tx) = control_tx_opt.take() {
                spawn_control_service(ctrl_tx, Arc::clone(&repaint_cb));
            }

            let tray_handle = if no_tray {
                info!("System tray icon disabled (--no-tray)");
                TrayHandle::disabled()
            } else if let Some(ctrl_tx) = ctrl_tx_for_tray {
                spawn_tray(cmd_tx.clone(), ctrl_tx, Arc::clone(&repaint_cb))
            } else {
                TrayHandle::disabled()
            };

            if let Some(rx) = cmd_rx_opt.take() {
                spawn_backend(
                    preferred_player,
                    allow_any_player,
                    Arc::clone(&snapshot),
                    rx,
                    repaint_cb,
                    tray_handle.clone(),
                );
            }

            let ctrl_rx = control_rx_opt
                .take()
                .expect("eframe creator should only run once");

            Ok(Box::new(AppleLyricsApp::new(
                cc,
                snap_for_ui,
                cmd_tx,
                ctrl_rx,
                tray_handle,
                start_compact,
                start_bare,
            )))
        }),
    );

    res.map_err(|e| anyhow::anyhow!("eframe error: {e}"))
}

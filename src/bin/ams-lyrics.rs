use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use ams_mpris::lyrics::cache::LyricsCache;
use ams_mpris::ui::mpris_client::{spawn_backend, PlaybackSnapshot};
use ams_mpris::ui::AppleLyricsApp;
use anyhow::Result;
use clap::Parser;
use eframe::egui;
use tokio::sync::mpsc;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "ams-lyrics",
    version,
    about = "Apple Music-style floating scrolling desktop lyrics overlay for MPRIS2 (ams-mpris)"
)]
struct Cli {
    /// Preferred MPRIS2 player name (default: auto-prefers `iphone_ams`).
    #[arg(long)]
    player: Option<String>,

    /// Start in compact 2-line subtitle bar mode.
    #[arg(long)]
    compact: bool,

    /// Start in bare floating text mode (fully transparent background).
    #[arg(long)]
    bare: bool,

    /// Toggle click-through lock on an already-running `ams-lyrics` instance and exit.
    #[arg(long)]
    toggle_lock: bool,
}

fn pid_file_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join("ams-lyrics.pid")
}

fn send_toggle_lock_signal() -> Result<()> {
    let path = pid_file_path();
    let pid_str = fs::read_to_string(&path).map_err(|_| {
        anyhow::anyhow!("No running ams-lyrics instance found ({})", path.display())
    })?;
    let pid = pid_str.trim();
    let status = Command::new("kill").args(["-USR1", pid]).status()?;
    if status.success() {
        println!("Toggled click-through lock on ams-lyrics (PID {pid})");
        Ok(())
    } else {
        anyhow::bail!("Failed to signal ams-lyrics (PID {pid})")
    }
}

fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cli = Cli::parse();

    if cli.toggle_lock {
        return send_toggle_lock_signal();
    }

    let pid_path = pid_file_path();
    let _ = fs::write(&pid_path, std::process::id().to_string());

    let snapshot = Arc::new(RwLock::new(PlaybackSnapshot::default()));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let lock_toggle_flag = Arc::new(AtomicBool::new(false));

    let startup_prefs = LyricsCache::open().load_prefs();
    let effective_compact = cli.compact || startup_prefs.compact_mode;
    let initial_size = if effective_compact {
        startup_prefs.bar_size
    } else {
        startup_prefs.card_size
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Apple Music Lyrics")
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
    let start_compact = cli.compact;
    let start_bare = cli.bare;
    let snap_for_ui = Arc::clone(&snapshot);
    let lock_for_ui = Arc::clone(&lock_toggle_flag);
    let mut cmd_rx_opt = Some(cmd_rx);

    info!("Starting Apple Music-style floating lyrics overlay...");

    let res = eframe::run_native(
        "ams-lyrics",
        options,
        Box::new(move |cc| {
            let egui_ctx = cc.egui_ctx.clone();
            let repaint_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                egui_ctx.request_repaint();
            });

            // Spawn SIGUSR1 listener thread for click-through unlock from CLI / desktop shortcut.
            let flag_sig = Arc::clone(&lock_toggle_flag);
            let repaint_sig = Arc::clone(&repaint_cb);
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    if let Ok(mut sig) = tokio::signal::unix::signal(
                        tokio::signal::unix::SignalKind::user_defined1(),
                    ) {
                        while sig.recv().await.is_some() {
                            flag_sig.store(true, Ordering::SeqCst);
                            repaint_sig();
                        }
                    }
                });
            });

            if let Some(rx) = cmd_rx_opt.take() {
                spawn_backend(preferred_player, Arc::clone(&snapshot), rx, repaint_cb);
            }

            Ok(Box::new(AppleLyricsApp::new(
                cc,
                snap_for_ui,
                cmd_tx,
                lock_for_ui,
                start_compact,
                start_bare,
            )))
        }),
    );

    let _ = fs::remove_file(&pid_path);

    res.map_err(|e| anyhow::anyhow!("eframe error: {e}"))
}

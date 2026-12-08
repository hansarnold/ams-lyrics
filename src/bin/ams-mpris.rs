use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use ams_mpris::ble::{self, BleConfig};
use ams_mpris::mpris;
use ams_mpris::state::MediaState;
use anyhow::{anyhow, Context, Result};
use bluer::Address;
use clap::Parser;
use tokio::sync::{mpsc, watch, RwLock};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use zbus::zvariant::OwnedValue;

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

    /// Query the running ams-mpris daemon over Session D-Bus and print status.
    #[arg(long, conflicts_with_all = ["refresh", "reconnect"])]
    status: bool,

    /// Emit daemon status as JSON (must be combined with --status).
    #[arg(long, requires = "status")]
    json: bool,

    /// Request the running ams-mpris daemon to re-sync current track state from iPhone without disconnecting BLE.
    #[arg(long, conflicts_with_all = ["status", "reconnect"])]
    refresh: bool,

    /// Request the running ams-mpris daemon to clear cooldowns and reconnect BLE.
    #[arg(long, conflicts_with_all = ["status", "refresh"])]
    reconnect: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonStatus {
    ble_connected: bool,
    device_name: String,
    device_address: String,
    adapter_name: String,
    advertising: bool,
    player_name: String,
    filtered_reason: String,
    playback_status: String,
    title: String,
    artist: String,
    album: String,
    position_ms: i64,
    duration_ms: i64,
    last_event_age_secs: i64,
    last_error: String,
}

impl DaemonStatus {
    fn from_dbus_map(map: &HashMap<String, OwnedValue>) -> Self {
        Self {
            ble_connected: get_bool(map, "ble_connected"),
            device_name: get_string(map, "device_name"),
            device_address: get_string(map, "device_address"),
            adapter_name: get_string(map, "adapter_name"),
            advertising: get_bool(map, "advertising"),
            player_name: get_string(map, "player_name"),
            filtered_reason: get_string(map, "filtered_reason"),
            playback_status: get_string(map, "playback_status"),
            title: get_string(map, "title"),
            artist: get_string(map, "artist"),
            album: get_string(map, "album"),
            position_ms: get_i64(map, "position_ms", 0),
            duration_ms: get_i64(map, "duration_ms", 0),
            last_event_age_secs: get_i64(map, "last_event_age_secs", -1),
            last_error: get_string(map, "last_error"),
        }
    }

    fn format_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "ams-mpris: running");

        let adapter = if self.adapter_name.is_empty() {
            "(initializing)"
        } else {
            self.adapter_name.as_str()
        };
        let adv = if self.advertising { "yes" } else { "no" };
        let _ = writeln!(out, "Adapter:   {adapter} (advertising: {adv})");

        if self.ble_connected {
            let dev_name = if self.device_name.is_empty() {
                "Unknown device"
            } else {
                self.device_name.as_str()
            };
            if self.device_address.is_empty() {
                let _ = writeln!(out, "BLE:       connected — {dev_name}");
            } else {
                let _ = writeln!(
                    out,
                    "BLE:       connected — {dev_name} ({})",
                    self.device_address
                );
            }
        } else {
            let _ = writeln!(out, "BLE:       disconnected");
        }

        if !self.last_error.is_empty() {
            let _ = writeln!(out, "Error:     {}", self.last_error);
        }

        if !self.player_name.is_empty() {
            let _ = writeln!(out, "Player:    {}", self.player_name);
        }

        if !self.filtered_reason.is_empty() {
            let _ = writeln!(out, "Filter:    {}", self.filtered_reason);
        }

        let status = if self.playback_status.is_empty() {
            "Stopped"
        } else {
            self.playback_status.as_str()
        };
        if self.duration_ms > 0 {
            let _ = writeln!(
                out,
                "Playback:  {status} ({} / {})",
                format_ms(self.position_ms),
                format_ms(self.duration_ms)
            );
        } else {
            let _ = writeln!(out, "Playback:  {status}");
        }

        if !self.title.is_empty() || !self.artist.is_empty() {
            let title = if self.title.is_empty() {
                "?"
            } else {
                self.title.as_str()
            };
            if self.artist.is_empty() {
                let _ = writeln!(out, "Track:     {title}");
            } else {
                let _ = writeln!(out, "Track:     {title} — {}", self.artist);
            }
        }

        if !self.album.is_empty() {
            let _ = writeln!(out, "Album:     {}", self.album);
        }

        if self.last_event_age_secs < 0 {
            let _ = writeln!(out, "Last AMS:  never");
        } else {
            let _ = writeln!(out, "Last AMS:  {}s ago", self.last_event_age_secs);
        }

        out.trim_end_matches('\n').to_string()
    }

    fn format_json(&self) -> String {
        format!(
            concat!(
                "{{\n",
                "  \"ble_connected\": {},\n",
                "  \"device_name\": \"{}\",\n",
                "  \"device_address\": \"{}\",\n",
                "  \"adapter_name\": \"{}\",\n",
                "  \"advertising\": {},\n",
                "  \"player_name\": \"{}\",\n",
                "  \"filtered_reason\": \"{}\",\n",
                "  \"playback_status\": \"{}\",\n",
                "  \"title\": \"{}\",\n",
                "  \"artist\": \"{}\",\n",
                "  \"album\": \"{}\",\n",
                "  \"position_ms\": {},\n",
                "  \"duration_ms\": {},\n",
                "  \"last_event_age_secs\": {},\n",
                "  \"last_error\": \"{}\"\n",
                "}}"
            ),
            self.ble_connected,
            escape_json_string(&self.device_name),
            escape_json_string(&self.device_address),
            escape_json_string(&self.adapter_name),
            self.advertising,
            escape_json_string(&self.player_name),
            escape_json_string(&self.filtered_reason),
            escape_json_string(&self.playback_status),
            escape_json_string(&self.title),
            escape_json_string(&self.artist),
            escape_json_string(&self.album),
            self.position_ms,
            self.duration_ms,
            self.last_event_age_secs,
            escape_json_string(&self.last_error),
        )
    }
}

fn get_bool(map: &HashMap<String, OwnedValue>, key: &str) -> bool {
    map.get(key)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(false)
}

fn get_string(map: &HashMap<String, OwnedValue>, key: &str) -> String {
    map.get(key)
        .and_then(|v| String::try_from(v.clone()).ok())
        .unwrap_or_default()
}

fn get_i64(map: &HashMap<String, OwnedValue>, key: &str, default: i64) -> i64 {
    map.get(key)
        .and_then(|v| i64::try_from(v).ok())
        .unwrap_or(default)
}

fn format_ms(ms: i64) -> String {
    let total_secs = (ms.max(0)) / 1_000;
    format!("{:02}:{:02}", total_secs / 60, total_secs % 60)
}

fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

async fn run_status_command(as_json: bool) -> Result<()> {
    let conn = zbus::Connection::session()
        .await
        .context("Failed to connect to session D-Bus (is DBUS_SESSION_BUS_ADDRESS set?)")?;

    let reply = conn
        .call_method(
            Some(mpris::STATUS_BUS_NAME),
            mpris::STATUS_OBJECT_PATH,
            Some(mpris::STATUS_BUS_NAME),
            "GetStatus",
            &(),
        )
        .await
        .map_err(|err| {
            anyhow!(
                "ams-mpris daemon is not running (could not reach {}): {err}\nStart it with `systemctl --user start ams-mpris` or run `ams-mpris`.",
                mpris::STATUS_BUS_NAME
            )
        })?;

    let map: HashMap<String, OwnedValue> = reply
        .body()
        .deserialize()
        .context("Failed to decode GetStatus response from ams-mpris")?;

    let status = DaemonStatus::from_dbus_map(&map);
    if as_json {
        println!("{}", status.format_json());
    } else {
        println!("{}", status.format_human());
    }

    Ok(())
}

async fn run_refresh_command() -> Result<()> {
    let conn = zbus::Connection::session()
        .await
        .context("Failed to connect to session D-Bus (is DBUS_SESSION_BUS_ADDRESS set?)")?;

    conn.call_method(
        Some(mpris::STATUS_BUS_NAME),
        mpris::STATUS_OBJECT_PATH,
        Some(mpris::STATUS_BUS_NAME),
        "Refresh",
        &(),
    )
    .await
    .map_err(|err| {
        anyhow!(
            "ams-mpris daemon is not running (could not reach {}): {err}\nStart it with `systemctl --user start ams-mpris` or run `ams-mpris`.",
            mpris::STATUS_BUS_NAME
        )
    })?;

    println!("Sent AMS state refresh request to ams-mpris daemon.");
    Ok(())
}

async fn run_reconnect_command() -> Result<()> {
    let conn = zbus::Connection::session()
        .await
        .context("Failed to connect to session D-Bus (is DBUS_SESSION_BUS_ADDRESS set?)")?;

    conn.call_method(
        Some(mpris::STATUS_BUS_NAME),
        mpris::STATUS_OBJECT_PATH,
        Some(mpris::STATUS_BUS_NAME),
        "Reconnect",
        &(),
    )
    .await
    .map_err(|err| {
        anyhow!(
            "ams-mpris daemon is not running (could not reach {}): {err}\nStart it with `systemctl --user start ams-mpris` or run `ams-mpris`.",
            mpris::STATUS_BUS_NAME
        )
    })?;

    println!("Sent BLE reconnect request to ams-mpris daemon.");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.status {
        return run_status_command(cli.json).await;
    }
    if cli.refresh {
        return run_refresh_command().await;
    }
    if cli.reconnect {
        return run_reconnect_command().await;
    }

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let state = Arc::new(RwLock::new(MediaState::with_ignore_video_apps(
        !cli.all_apps,
    )));
    let (state_tx, state_rx) = mpsc::unbounded_channel();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let shutdown_tx_sig = shutdown_tx.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        info!("Received Ctrl-C, stopping...");
        let _ = shutdown_tx_sig.send(true);
    });

    let _keep_channels_alive = if cli.no_mpris {
        Some((cmd_tx.clone(), control_tx.clone()))
    } else {
        None
    };

    let mpris_handle = if !cli.no_mpris {
        let state_mpris = Arc::clone(&state);
        let shutdown_mpris = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            if let Err(err) =
                mpris::run_mpris_server(state_mpris, state_rx, cmd_tx, control_tx, shutdown_mpris)
                    .await
            {
                error!("MPRIS2 server exited with error: {err:#}");
            }
        }))
    } else {
        info!("MPRIS2 server disabled (--no-mpris); running in terminal monitor mode");
        drop(state_rx);
        drop(cmd_tx);
        drop(control_tx);
        None
    };

    let ble_cfg = BleConfig {
        adapter_name: cli.adapter,
        advertise_name: cli.name,
        target_device: cli.device,
        auto_pair: cli.auto_pair,
        advertise: !cli.no_advertise,
    };

    let ble_result =
        ble::run_ble_loop(ble_cfg, state, state_tx, cmd_rx, control_rx, shutdown_rx).await;

    let _ = shutdown_tx.send(true);
    if let Some(handle) = mpris_handle {
        let _ = handle.await;
    }

    ble_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_json_string() {
        assert_eq!(escape_json_string("plain"), "plain");
        assert_eq!(escape_json_string("hans的iPhone"), "hans的iPhone");
        assert_eq!(
            escape_json_string("say \"hi\" \\ now\nline2\r\t\x08\x0c"),
            r#"say \"hi\" \\ now\nline2\r\t\b\f"#
        );
        assert_eq!(escape_json_string("\x00\x1f"), r"\u0000\u001f");
    }

    #[test]
    fn test_format_status_json() {
        let status = DaemonStatus {
            ble_connected: true,
            device_name: "hans的iPhone".to_string(),
            device_address: "AA:BB:CC:DD:EE:FF".to_string(),
            adapter_name: "hci0".to_string(),
            advertising: true,
            player_name: "Music".to_string(),
            filtered_reason: String::new(),
            playback_status: "Playing".to_string(),
            title: "Track \"One\"\\A\nLine".to_string(),
            artist: "Killer Mike".to_string(),
            album: "MICHAEL".to_string(),
            position_ms: 83_000,
            duration_ms: 225_000,
            last_event_age_secs: 2,
            last_error: String::new(),
        };

        let json = status.format_json();
        assert!(json.starts_with("{\n"));
        assert!(json.ends_with("\n}"));
        assert!(json.contains("\"ble_connected\": true,"));
        assert!(json.contains("\"device_name\": \"hans的iPhone\","));
        assert!(json.contains("\"device_address\": \"AA:BB:CC:DD:EE:FF\","));
        assert!(json.contains("\"adapter_name\": \"hci0\","));
        assert!(json.contains("\"advertising\": true,"));
        assert!(json.contains("\"player_name\": \"Music\","));
        assert!(json.contains("\"filtered_reason\": \"\","));
        assert!(json.contains("\"playback_status\": \"Playing\","));
        assert!(json.contains(r#""title": "Track \"One\"\\A\nLine","#));
        assert!(json.contains("\"artist\": \"Killer Mike\","));
        assert!(json.contains("\"album\": \"MICHAEL\","));
        assert!(json.contains("\"position_ms\": 83000,"));
        assert!(json.contains("\"duration_ms\": 225000,"));
        assert!(json.contains("\"last_event_age_secs\": 2,"));
        assert!(json.contains("\"last_error\": \"\"\n}"));
    }

    #[test]
    fn test_format_status_json_disconnected_negative_age() {
        let status = DaemonStatus {
            ble_connected: false,
            device_name: String::new(),
            device_address: String::new(),
            adapter_name: "hci0".to_string(),
            advertising: false,
            player_name: String::new(),
            filtered_reason: String::new(),
            playback_status: "Stopped".to_string(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            position_ms: 0,
            duration_ms: 0,
            last_event_age_secs: -1,
            last_error: "Failed to subscribe: \"Not connected\"".to_string(),
        };

        let json = status.format_json();
        assert!(json.contains("\"ble_connected\": false,"));
        assert!(json.contains("\"advertising\": false,"));
        assert!(json.contains("\"last_event_age_secs\": -1,"));
        assert!(json.contains(r#""last_error": "Failed to subscribe: \"Not connected\"""#));
    }

    #[test]
    fn test_format_status_human() {
        let mut status = DaemonStatus {
            ble_connected: true,
            device_name: "hans的iPhone".to_string(),
            device_address: "AA:BB:CC:DD:EE:FF".to_string(),
            adapter_name: "hci0".to_string(),
            advertising: true,
            player_name: "Music".to_string(),
            filtered_reason: String::new(),
            playback_status: "Playing".to_string(),
            title: "DOWN BY LAW".to_string(),
            artist: "Killer Mike".to_string(),
            album: "MICHAEL".to_string(),
            position_ms: 83_000,
            duration_ms: 225_000,
            last_event_age_secs: 2,
            last_error: String::new(),
        };
        let text = status.format_human();
        assert!(text.contains("ams-mpris: running"));
        assert!(text.contains("hci0 (advertising: yes)"));
        assert!(text.contains("connected — hans的iPhone (AA:BB:CC:DD:EE:FF)"));
        assert!(text.contains("Playing (01:23 / 03:45)"));
        assert!(text.contains("DOWN BY LAW — Killer Mike"));
        assert!(text.contains("2s ago"));
        assert!(!text.contains("Error:"));

        status.ble_connected = false;
        status.last_error = "Failed to subscribe to AMS Entity Update: Not connected".to_string();
        let err_text = status.format_human();
        assert!(err_text.contains("BLE:       disconnected"));
        assert!(
            err_text.contains("Error:     Failed to subscribe to AMS Entity Update: Not connected")
        );
    }
}

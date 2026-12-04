# ams-mpris & ams-lyrics

A Rust toolkit that brings **iPhone Apple Music** to your Linux desktop with an **Apple Music-style floating scrolling lyrics overlay** — no same-LAN Wi-Fi, no cloud server, and no iPhone companion app required.

It consists of two decoupled binaries:

1. **`ams-mpris`**: Connects to your iPhone over **Bluetooth Low Energy (BLE)** using Apple's native **Apple Media Service (AMS)** and exposes playback state, track metadata, monotonic-interpolated position, and media controls as a standard Linux **MPRIS2** player (`org.mpris.MediaPlayer2.iphone_ams`). Audio stays on your iPhone / AirPods.
2. **`ams-lyrics`**: A transparent, always-on-top, Apple Music-style floating lyrics overlay (GPU-accelerated via `eframe`/`egui`) that subscribes to `ams-mpris` over MPRIS2 and fetches synced lyrics from **LRCLIB** (primary, ideal for Western/global music) with **NetEase Cloud Music** fallback and local disk caching.

## Features

### BLE AMS Bridge (`ams-mpris`)
- **Cross-network by design**: Pure BLE direct link (works when your Linux PC is on corporate Ethernet and your iPhone is on 5G/guest Wi-Fi).
- **Zero iPhone app**: Uses iOS's built-in Apple Media Service; works with screen locked and never gets killed by iOS background limits.
- **Keeps AirPods audio on iPhone**: Advertises as a BLE peripheral accessory rather than a Classic A2DP Bluetooth speaker.
- **Truncated string recovery**: Automatically fetches full UTF-8 titles/artists via AMS `Entity Attribute` when truncated by BLE MTU.
- **Reverse media controls & auto-reconnect**: Desktop media keys and the lyrics HUD control Play/Pause/Next/Previous on your iPhone.

### Apple Music-Style Floating Lyrics (`ams-lyrics`)
- **Frosted glass card & bare floating text modes**: Translucent obsidian card with subtle per-track mood tint and 1px specular border, or fully transparent floating typography over any app.
- **Smooth spring-damped scrolling**: 60 FPS critically-damped scrolling with Apple Music's golden-ratio reading anchor, focus swell on the active line, top/bottom edge fade, and breathing dots (`• • •`) during intros and long instrumental breaks.
- **Enhanced word-by-word & bilingual support**: Parses standard LRC, multi-timestamp LRC, Enhanced word-synced `<mm:ss.xx>` LRC, and dual-language translations.
- **LRCLIB primary + NetEase fallback + local cache**: Exact `/api/get` lookup with duration-scored `/api/search` fallback; cached under `~/.cache/ams-lyrics/`.
- **Per-song timing offset**: Adjust `±0.2s` on the fly and automatically persist offsets per track.
- **Zero-clutter hover HUD & click-through lock**: Controls fade in only on hover; lock click-through mode and unlock anytime via `ams-lyrics --toggle-lock`.

## Quick Start

### 1. Build Both Binaries

```bash
cargo build --release
```

This builds `target/release/ams-mpris` and `target/release/ams-lyrics`.

### 2. Start the BLE AMS Daemon & Pair iPhone

```bash
./target/release/ams-mpris
```

On your iPhone:
1. Open **Settings → Bluetooth**.
2. Under **Other Devices**, tap **`Linux Lyrics`** and confirm pairing (use `--auto-pair` if your desktop has no pairing popup).
3. Play any song in **Apple Music**.

### 3. Launch the Apple Music-Style Floating Lyrics Overlay

In a second terminal (or after enabling the systemd user service below):

```bash
./target/release/ams-lyrics
```

Optional startup flags:
- `--compact`: Start in 2-line floating subtitle bar mode
- `--bare`: Start in fully transparent floating-text mode (no card backdrop)
- `--player <NAME>`: Pin to a specific MPRIS2 player (defaults to preferring `iphone_ams`)
- `--toggle-lock`: Toggle click-through lock on a running `ams-lyrics` instance

### Keyboard Shortcuts (when overlay is focused & unlocked)

| Key | Action |
| :--- | :--- |
| `Space` | Play / Pause on iPhone |
| `Left` / `Right` | Adjust lyric timing offset `-0.2s` / `+0.2s` (saved per track) |
| `C` | Toggle Multi-line Card ↔ 2-line Compact Bar |
| `G` | Toggle Frosted Glass ↔ Bare Floating Text |
| `+` / `-` | Increase / decrease font size |
| `L` | Lock click-through mode (unlock via `ams-lyrics --toggle-lock`) |
| `Esc` | Close overlay |

*(Tip: Bind `ams-lyrics --toggle-lock` to a GNOME custom keyboard shortcut like `Super+Alt+L` to lock/unlock click-through anytime.)*

## Autostart `ams-mpris` with systemd (Optional)

```bash
mkdir -p ~/.local/bin ~/.config/systemd/user
cp target/release/ams-mpris target/release/ams-lyrics ~/.local/bin/
cp systemd/ams-mpris.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now ams-mpris.service
```

## CLI Options (`ams-mpris`)

```text
--adapter <NAME>    Bluetooth adapter name (e.g. hci0; defaults to system default)
--name <NAME>       BLE peripheral local name shown on iPhone (default: "Linux Lyrics")
--device <MAC>      Only attach to a specific iPhone Bluetooth MAC address
--auto-pair         Register an auto-confirming BlueZ pairing agent
--no-advertise      Disable BLE peripheral advertising (attach to already-connected devices only)
--no-mpris          Disable MPRIS2 D-Bus server (terminal monitor mode only)
```

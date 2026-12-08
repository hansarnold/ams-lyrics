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
- **Reverse media controls & auto-reconnect**: Desktop media keys and the lyrics HUD control Play/Pause/Next/Previous on your iPhone, with automatic paired-device failover and video/browser app filtering (opt out via `--all-apps`).
- **Live daemon diagnostics & reconnect CLI**: Inspect BLE connection, active iOS player, filter state, and last event age anytime with `ams-mpris --status` (or `--status --json`), or force a BLE reconnect with `ams-mpris --reconnect`.

### Apple Music-Style Floating Lyrics (`ams-lyrics`)
- **Frosted glass card & bare floating text modes**: Translucent obsidian card with subtle per-track mood tint and 1px specular border, or fully transparent floating typography over any app.
- **Smooth spring-damped scrolling**: 60 FPS critically-damped scrolling with Apple Music's golden-ratio reading anchor, focus swell on the active line, top/bottom edge fade, and breathing dots (`• • •`) during intros and long instrumental breaks.
- **Enhanced word-by-word & bilingual support**: Parses standard LRC, multi-timestamp LRC, Enhanced word-synced `<mm:ss.xx>` LRC, and dual-language translations.
- **LRCLIB primary + NetEase fallback + local cache**: Exact `/api/get` lookup with duration-scored `/api/search` fallback; cached under `~/.cache/ams-lyrics/`.
- **Per-song timing offset & remembered geometry**: Adjust `±0.2s` on the fly with per-track persistence, and keep window position and custom sizes across restarts.
- **Top-bar system tray icon (pure Rust D-Bus SNI)**: Monochrome HiDPI (22x22 & 44x44) Apple-style Lyrics Quote Bubble silhouette with a status badge dot (green when playing music, amber when paused/filtered, gray when disconnected/offline) and a live-updating menu for track info, lyrics source/offset, Play/Pause/Next/Previous, Lock/Unlock Click-Through, Hide/Show Lyrics, and Reconnect BLE & Refresh (gracefully skipped on desktops without a StatusNotifierWatcher; disable via `--no-tray`).
- **Zero-clutter hover HUD, hover-only status dot & click-through lock**: The floating lyrics window stays completely clean when not hovered. On hover, controls fade in along with a 7px status dot beside the track title (green/amber/coral) that reveals live BLE/player/filter/lyrics diagnostics in its tooltip. Lock click-through mode and unlock/show anytime from the tray icon, by clicking the **AMS Lyrics** app icon (single-instance show-and-unlock on relaunch), or via `ams-lyrics --toggle-lock`.

## Quick Start

### Prerequisites (Linux)

- BlueZ (`bluez`) running on the system Bluetooth adapter
- Build-time D-Bus development files: `libdbus-1-dev` and `pkg-config` on Debian/Ubuntu (or `dbus-devel` and `pkgconf-pkg-config` on Fedora/RHEL)

### 1. Build from Source (Full vs. Headless)

GUI dependencies (`eframe`, `x11rb`, `reqwest`, `serde`, `dirs`, etc.) are isolated behind the default `ui` Cargo feature.

**Full build** (both `ams-mpris` daemon and `ams-lyrics` overlay):

```bash
cargo build --release
```

**Headless daemon-only build** (`ams-mpris` only — skips all GUI/HTTP/X11/Wayland dependencies, ideal for servers, SBCs, or custom MPRIS clients):

```bash
cargo build --release --no-default-features --bin ams-mpris
```

### 2. Start the BLE AMS Daemon & Pair iPhone

```bash
./target/release/ams-mpris --auto-pair
```

On your iPhone:
1. Open **Settings → Bluetooth**.
2. Under **Other Devices**, tap **`Linux Lyrics`** and confirm pairing (`--auto-pair` registers an auto-confirming BlueZ agent if your desktop has no pairing dialog).
3. Play any song in **Apple Music**.

### 3. Launch the Floating Lyrics Overlay

In a second terminal (or from your desktop application menu after installing):

```bash
./target/release/ams-lyrics
```

Optional CLI flags:
- `--compact`: Start in 2-line floating subtitle bar mode
- `--bare`: Start in fully transparent floating-text mode (no card backdrop)
- `--no-tray`: Disable the top-bar system tray icon (StatusNotifierItem)
- `--player <NAME>`: Pin to a specific MPRIS2 player (by default, `ams-lyrics` strictly attaches to `iphone_ams` so desktop browser tabs cannot hijack the overlay)
- `--any-player`: Allow attaching to other desktop MPRIS2 music players when `iphone_ams` is unavailable (web browsers remain excluded unless explicitly named via `--player`)
- `--toggle-lock`: Toggle click-through lock on a running `ams-lyrics` instance (via Session D-Bus, with `SIGUSR1` fallback)
- `--quit`: Cleanly close a running `ams-lyrics` instance (via Session D-Bus, with `SIGTERM` fallback)

**Single-instance & Click-Icon-to-Show/Unlock:** Launching `ams-lyrics` (or clicking the **AMS Lyrics** icon in your application launcher/dock) while an instance is already running automatically sends `ShowAndUnlock` to the existing window so it becomes both visible and unlocked instead of opening a duplicate overlay. You can also control lock, visibility, playback, and BLE reconnect from the top-bar tray icon, or right-click the desktop icon for **Toggle Click-Through Lock** and **Quit Lyrics Overlay** actions.

### Keyboard Shortcuts (when overlay is focused & unlocked)

| Key | Action |
| :--- | :--- |
| `Space` | Play / Pause on iPhone |
| `Left` / `Right` | Adjust lyric timing offset `-0.2s` / `+0.2s` (saved per track) |
| `C` | Toggle Multi-line Card ↔ 2-line Compact Bar |
| `G` | Toggle Frosted Glass ↔ Bare Floating Text |
| `+` / `-` | Increase / decrease font size |
| `L` | Lock click-through mode (unlock by clicking the app icon or `ams-lyrics --toggle-lock`) |
| `Esc` | Close overlay |

*(Tip: Bind `ams-lyrics --toggle-lock` to a GNOME/KDE custom keyboard shortcut such as `Super+Alt+L` to lock or unlock click-through anytime.)*

### Session D-Bus Control (`io.github.hansarnold.AmsLyrics`)

A running `ams-lyrics` overlay registers a single-instance control service on your Session D-Bus:

- **Bus name:** `io.github.hansarnold.AmsLyrics`
- **Object path:** `/io/github/hansarnold/AmsLyrics`
- **Interface:** `io.github.hansarnold.AmsLyrics`
- **Methods:** `ToggleLock()`, `Unlock()`, `ToggleVisible()`, `ShowAndUnlock()`, `Quit()`

For example, you can control the overlay directly with `gdbus` or `busctl`:

```bash
busctl --user call io.github.hansarnold.AmsLyrics /io/github/hansarnold/AmsLyrics io.github.hansarnold.AmsLyrics ToggleLock
busctl --user call io.github.hansarnold.AmsLyrics /io/github/hansarnold/AmsLyrics io.github.hansarnold.AmsLyrics ToggleVisible
busctl --user call io.github.hansarnold.AmsLyrics /io/github/hansarnold/AmsLyrics io.github.hansarnold.AmsLyrics ShowAndUnlock
busctl --user call io.github.hansarnold.AmsLyrics /io/github/hansarnold/AmsLyrics io.github.hansarnold.AmsLyrics Quit
```

`SIGUSR1` (`pkill -USR1 ams-lyrics`) is also kept for backward compatibility.

### Daemon Status & Reconnect D-Bus Interface (`io.github.hansarnold.AmsMpris`)

A running `ams-mpris` daemon exposes live BLE diagnostics and reconnect control on Session D-Bus (consumed by `ams-lyrics` for its system tray icon and hover status dot, and by `ams-mpris --status` / `--reconnect`):

- **Bus name:** `io.github.hansarnold.AmsMpris`
- **Object path:** `/io/github/hansarnold/AmsMpris`
- **Interface:** `io.github.hansarnold.AmsMpris`
- **Methods:** `GetStatus() -> a{sv}`, `Reconnect()`

```bash
ams-mpris --status
ams-mpris --status --json
ams-mpris --reconnect
```

## Installation & Packaging

### Local User Install (`packaging/install.sh`)

To build and install binaries into `~/.local/bin`, install the user `systemd` service (with `--auto-pair` enabled), and register the desktop entry (`~/.local/share/applications/ams-lyrics.desktop`) and vector app icon (`~/.local/share/icons/hicolor/scalable/apps/ams-lyrics.svg`):

```bash
./packaging/install.sh
```

Useful options:
- `./packaging/install.sh --headless` — install only `ams-mpris` and its user service
- `./packaging/install.sh --no-build` — install already-built binaries from `target/release/`
- `./packaging/install.sh --no-enable` — install unit files without starting `ams-mpris.service`
- `./packaging/install.sh --uninstall` — disable services and remove all installed user files

### Installing `.deb` and `.rpm` Packages

Prebuilt `.deb`, `.rpm`, and `.tar.gz` packages for `x86_64` and `aarch64` are published on GitHub Releases (targeting glibc 2.17+, verified with `readelf -V`, for broad Linux distro compatibility including CentOS/RHEL 7+, Debian 8+, and Ubuntu 14.04+). Release notes for each version tag are maintained in [`CHANGELOG.md`](CHANGELOG.md) and automatically published to the matching GitHub Release (falling back to GitHub's generated release notes if no matching entry exists).

**Debian / Ubuntu (`.deb`):**

```bash
sudo apt install ./ams-mpris_<version>_amd64.deb
# or for ARM64:
sudo apt install ./ams-mpris_<version>_arm64.deb
```

**Fedora / RHEL / openSUSE (`.rpm`):**

```bash
sudo dnf install ./ams-mpris-<version>-1.x86_64.rpm
# or for ARM64:
sudo dnf install ./ams-mpris-<version>-1.aarch64.rpm
```

System packages install:
- `/usr/bin/ams-mpris` and `/usr/bin/ams-lyrics`
- `/usr/lib/systemd/user/ams-mpris.service`
- `/usr/share/applications/ams-lyrics.desktop`
- `/usr/share/icons/hicolor/scalable/apps/ams-lyrics.svg`
- Documentation and license under `/usr/share/doc/` and `/usr/share/licenses/`

### Building `.deb`, `.rpm`, and Multi-Platform Packages with `cargo-zigbuild`

Install the packaging tools once:

```bash
cargo install cargo-zigbuild cargo-deb cargo-generate-rpm
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
```

Ensure `zig` is installed and available on your `PATH`.

Use `packaging/build-packages.sh` to build glibc-2.17-compatible `.deb`, `.rpm`, and `.tar.gz` artifacts into `dist/`:

```bash
# Default: x86_64-unknown-linux-gnu.2.17 (.deb, .rpm, .tar.gz)
./packaging/build-packages.sh

# Cross-compile both x86_64 and aarch64 (glibc 2.17+)
./packaging/build-packages.sh --all-targets

# Headless ams-mpris-only packages (no GUI dependencies)
./packaging/build-packages.sh --headless --target aarch64-unknown-linux-gnu.2.17

# Select specific formats
./packaging/build-packages.sh --formats deb,rpm --out-dir dist
```

#### Cross-Compiling `libdbus-1` for `aarch64`

Because `bluer` links against `libdbus-1`, cross-compiling for `aarch64-unknown-linux-gnu.2.17` requires target `libdbus-1` headers and pkg-config metadata. On Debian/Ubuntu:

```bash
sudo dpkg --add-architecture arm64
sudo apt-get update
sudo apt-get install -y libdbus-1-dev:arm64
```

Then run with `PKG_CONFIG_ALLOW_CROSS=1` (handled automatically by `packaging/build-packages.sh`, or manually when invoking `cargo zigbuild`):

```bash
PKG_CONFIG_ALLOW_CROSS=1 \
PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig \
  cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.17
```

You can also invoke `cargo-deb` and `cargo-generate-rpm` directly after building:

```bash
cargo deb --no-build --no-strip --target aarch64-unknown-linux-gnu
cargo generate-rpm --target aarch64-unknown-linux-gnu --arch aarch64 --auto-req no
```

Pass `--variant headless` to either command when packaging a `--no-default-features --bin ams-mpris` build.

## Autostart with `systemd --user`

After installing via `.deb`/`.rpm` (which provides `/usr/lib/systemd/user/ams-mpris.service`) or via `./packaging/install.sh` (which installs `~/.config/systemd/user/ams-mpris.service` pointing to `%h/.local/bin/ams-mpris`):

```bash
systemctl --user daemon-reload
systemctl --user enable --now ams-mpris.service
```

Check daemon status and logs:

```bash
systemctl --user status ams-mpris.service
journalctl --user -u ams-mpris.service -f
```

An optional `systemd/ams-lyrics.service` unit is also provided if you want the floating overlay to start automatically with your graphical session:

```bash
systemctl --user enable --now ams-lyrics.service
```

## CLI Options (`ams-mpris`)

```text
--adapter <NAME>    Bluetooth adapter name (e.g. hci0; defaults to system default)
--name <NAME>       BLE peripheral local name shown on iPhone (default: "Linux Lyrics")
--device <MAC>      Only attach to a specific iPhone Bluetooth MAC address
--auto-pair         Register an auto-confirming BlueZ pairing agent
--no-advertise      Disable BLE peripheral advertising (attach to already-connected devices only)
--no-mpris          Disable MPRIS2 D-Bus server (terminal monitor mode only)
--all-apps          Expose all iPhone media apps (disable default filtering of video/browser apps)
--status            Query a running `ams-mpris` daemon's BLE/playback status over D-Bus and exit
--json              Format `--status` output as JSON
--reconnect         Ask a running `ams-mpris` daemon to drop and re-establish its BLE connection and exit
```

## License

Licensed under the [MIT License](LICENSE).

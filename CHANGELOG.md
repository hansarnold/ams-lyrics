# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.8] - 2026-12-16

### Fixed
- Add a cinema-subtitle 1px circular micro-contour and two-layer soft drop shadow (`BareHalo`) in Bare floating-text mode across standard lyrics, word-synced lines, compact 2-line bar mode, breathing dots, and status prompts so white lyrics stay crisp and legible over pure white (`#FFFFFF`) webpages.
- Lift inactive line opacity floors in Bare mode (`0.65` past / `0.78` upcoming / `1.0` active) so dark contours never bleed through translucent glyphs while preserving 3-tier focus hierarchy on both light and dark backgrounds.
- Slightly deepen the temporary hover-only scrim in Bare mode so header metadata and HUD controls remain clear when hovering over white webpages.

## [0.2.7] - 2026-12-08

### Added
- Add a lightweight `Refresh` method on `io.github.hansarnold.AmsMpris` and `ams-mpris --refresh` CLI flag to re-subscribe AMS Entity Updates on the active BLE session without disconnecting Bluetooth.

### Fixed
- Automatically re-subscribe AMS once (~1.2 s after pausing at track end) to recover when iOS sends out-of-order end-of-track notifications that overwrite the next song's start.
- Wire the floating overlay refresh button (`↻`) to trigger `io.github.hansarnold.AmsMpris.Refresh` before re-polling MPRIS2 and refetching lyrics so manual refresh recovers stale track state immediately.

## [0.2.6] - 2026-12-07

### Added
- Expose `last_error` in `ams-mpris` D-Bus `GetStatus`, `--status` CLI output, tray status/tooltip, and overlay hover diagnostics.

### Fixed
- Add exponential backoff and bounded GATT/disconnect cleanup to BLE AMS reconnection loops.
- Re-register BLE peripheral advertising on reconnect so iPhones can re-establish links reliably.

## [0.2.5] - 2026-12-07

### Changed
- Redesign the application icon (`ams-lyrics.svg`), window icon, and monochrome HiDPI system tray icons (22x22 and 44x44) with status badge dots.
- Update packaging scripts and desktop entry to install the scalable SVG application icon.

## [0.2.4] - 2026-12-07

### Added
- Add the `io.github.hansarnold.AmsMpris` Session D-Bus diagnostics interface (`GetStatus`, `Reconnect`) and `ams-mpris --status`, `--status --json`, and `--reconnect` CLI flags.
- Add a pure-Rust StatusNotifierItem (SNI) system tray icon with live playback, lyrics, lock/visibility, and BLE reconnect controls (disable via `--no-tray`).
- Add a hover-only status dot in the floating overlay header with a live BLE, player, filter, and lyrics diagnostics tooltip.

## [0.2.3] - 2026-12-07

### Fixed
- Add BLE Resolvable Private Address (RPA) paired-device failover so reconnections track rotating iPhone addresses.
- Filter video and browser apps by default in `ams-mpris` (opt out with `--all-apps`).
- Default `ams-lyrics` strictly to the `iphone_ams` MPRIS2 player (opt in to other music players with `--any-player`).
- Reset cached playback and lyrics state cleanly on Refresh / reconnect.

## [0.2.2] - 2026-12-04

### Changed
- Replace PID-file signaling with Session D-Bus single-instance control (`io.github.hansarnold.AmsLyrics`) supporting `ToggleLock`, `Unlock`, `ToggleVisible`, `ShowAndUnlock`, and `Quit` (with `SIGUSR1` fallback).
- Make relaunching `ams-lyrics` or clicking the desktop app icon trigger `ShowAndUnlock` on the existing overlay, and add desktop quick actions to toggle click-through lock or quit.

## [0.2.1] - 2026-12-04

### Changed
- Lower the `cargo-zigbuild` target glibc baseline to `2.17` for broader Linux distribution compatibility.

### Fixed
- Annotate `f32` float literals in UI modules to satisfy the `float-literal-f32-fallback` lint.

## [0.2.0] - 2026-12-04

### Added
- Initial `ams-mpris` BLE Apple Media Service (AMS) to MPRIS2 bridge and `ams-lyrics` Apple Music-style floating scrolling lyrics overlay.
- Isolate GUI dependencies behind the default `ui` Cargo feature to support headless `ams-mpris` builds.
- Add `.deb`, `.rpm`, and `.tar.gz` packaging with `cargo-zigbuild` (`packaging/build-packages.sh`), local user installer (`packaging/install.sh`), desktop entry, `systemd --user` service units, and GitHub Actions CI/Release workflows.
- Modularize the UI into `src/ui/{app,render,hud,theme}.rs` with dynamic header elision, vector close button, line-height caching, persisted window geometry, and offline unit tests.

### Fixed
- Use ATT Write Request (`WriteOp::Request`) for Apple AMS GATT writes.
- Apply post-map EWMH `AlwaysOnTop`, `Sticky`, and `SkipTaskbar` hints on GNOME X11.
- Replace the half-card glass sheen with a seamless rounded vertical gradient mesh.
- Avoid an `egui::Context` `RwLock` deadlock when handling keyboard shortcuts.
- Measure wrapped lyric heights in compact bar mode to prevent line overlap.
- Debounce BLE AMS track changes (~150 ms) in `mpris_client` and deduplicate `LyricsFetcher` cache handling.

[Unreleased]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.8...HEAD
[0.2.8]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.7...v0.2.8
[0.2.7]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/hansarnold/ams-lyrics/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/hansarnold/ams-lyrics/releases/tag/v0.2.0

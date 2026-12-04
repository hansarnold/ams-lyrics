use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::lyrics::{LyricsDocument, TrackQuery};

pub const DEFAULT_CARD_SIZE: [f32; 2] = [460.0, 560.0];
pub const DEFAULT_BAR_SIZE: [f32; 2] = [640.0, 148.0];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    pub glass_mode: bool,
    pub compact_mode: bool,
    pub font_scale: f32,
    pub glass_opacity: f32,
    pub window_pos: Option<[f32; 2]>,
    pub card_size: [f32; 2],
    pub bar_size: [f32; 2],
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            glass_mode: true,
            compact_mode: false,
            font_scale: 1.0,
            glass_opacity: 0.74,
            window_pos: None,
            card_size: DEFAULT_CARD_SIZE,
            bar_size: DEFAULT_BAR_SIZE,
        }
    }
}

impl UiPrefs {
    pub fn sanitized(mut self) -> Self {
        self.font_scale = if self.font_scale.is_finite() {
            self.font_scale.clamp(0.75, 1.5)
        } else {
            1.0
        };
        self.glass_opacity = if self.glass_opacity.is_finite() {
            self.glass_opacity.clamp(0.35, 0.95)
        } else {
            0.74
        };
        self.card_size = sanitize_window_size(self.card_size, DEFAULT_CARD_SIZE);
        self.bar_size = sanitize_window_size(self.bar_size, DEFAULT_BAR_SIZE);
        if let Some([x, y]) = self.window_pos {
            if !x.is_finite()
                || !y.is_finite()
                || !(-4000.0..=16000.0).contains(&x)
                || !(-4000.0..=16000.0).contains(&y)
            {
                self.window_pos = None;
            }
        }
        self
    }

    pub fn active_window_size(&self) -> [f32; 2] {
        if self.compact_mode {
            self.bar_size
        } else {
            self.card_size
        }
    }
}

fn sanitize_window_size(size: [f32; 2], fallback: [f32; 2]) -> [f32; 2] {
    let [w, h] = size;
    if w.is_finite()
        && h.is_finite()
        && (280.0..=3840.0).contains(&w)
        && (96.0..=2160.0).contains(&h)
    {
        [w, h]
    } else {
        fallback
    }
}

pub struct LyricsCache {
    tracks_dir: PathBuf,
    offsets_path: PathBuf,
    prefs_path: PathBuf,
    offsets: HashMap<String, i64>,
}

impl LyricsCache {
    pub fn open() -> Self {
        let cache_root = dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("ams-lyrics");
        let config_root = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("ams-lyrics");

        let tracks_dir = cache_root.join("tracks");
        let _ = fs::create_dir_all(&tracks_dir);
        let _ = fs::create_dir_all(&config_root);

        let offsets_path = cache_root.join("offsets.json");
        let prefs_path = config_root.join("prefs.json");

        let offsets = fs::read_to_string(&offsets_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        Self {
            tracks_dir,
            offsets_path,
            prefs_path,
            offsets,
        }
    }

    pub fn track_key(query: &TrackQuery) -> String {
        let raw = format!(
            "{}::{}",
            query.artist.trim().to_lowercase(),
            query.title.trim().to_lowercase()
        );
        // Deterministic FNV-1a 64-bit hex filename (safe across all filesystems).
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in raw.as_bytes() {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }

    pub fn get_lyrics(&self, query: &TrackQuery) -> Option<LyricsDocument> {
        let path = self
            .tracks_dir
            .join(format!("{}.json", Self::track_key(query)));
        let raw = fs::read_to_string(path).ok()?;
        let mut doc: LyricsDocument = serde_json::from_str(&raw).ok()?;
        if !doc.source.ends_with(" · Cache") {
            doc.source = format!("{} · Cache", doc.source);
        }
        Some(doc)
    }

    pub fn save_lyrics(&self, query: &TrackQuery, doc: &LyricsDocument) {
        let path = self
            .tracks_dir
            .join(format!("{}.json", Self::track_key(query)));
        if let Ok(json) = serde_json::to_string_pretty(doc) {
            if let Err(err) = fs::write(path, json) {
                warn!("Failed to write lyrics cache: {err}");
            }
        }
    }

    pub fn get_offset_ms(&self, query: &TrackQuery) -> i64 {
        self.offsets
            .get(&Self::track_key(query))
            .copied()
            .unwrap_or(0)
    }

    pub fn set_offset_ms(&mut self, query: &TrackQuery, offset_ms: i64) {
        let key = Self::track_key(query);
        if offset_ms == 0 {
            self.offsets.remove(&key);
        } else {
            self.offsets.insert(key, offset_ms);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.offsets) {
            let _ = fs::write(&self.offsets_path, json);
        }
    }

    pub fn load_prefs(&self) -> UiPrefs {
        fs::read_to_string(&self.prefs_path)
            .ok()
            .and_then(|s| serde_json::from_str::<UiPrefs>(&s).ok())
            .unwrap_or_default()
            .sanitized()
    }

    pub fn save_prefs(&self, prefs: &UiPrefs) {
        if let Ok(json) = serde_json::to_string_pretty(prefs) {
            let _ = fs::write(&self.prefs_path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_prefs_deserializes_legacy_json_with_defaults() {
        let legacy = r#"{
            "glass_mode": false,
            "compact_mode": true,
            "font_scale": 1.15,
            "glass_opacity": 0.8
        }"#;
        let prefs: UiPrefs = serde_json::from_str(legacy).unwrap();
        assert!(!prefs.glass_mode);
        assert!(prefs.compact_mode);
        assert_eq!(prefs.window_pos, None);
        assert_eq!(prefs.card_size, DEFAULT_CARD_SIZE);
        assert_eq!(prefs.bar_size, DEFAULT_BAR_SIZE);
    }

    #[test]
    fn ui_prefs_roundtrips_window_geometry() {
        let prefs = UiPrefs {
            window_pos: Some([120.0, 240.0]),
            card_size: [520.0, 620.0],
            bar_size: [700.0, 160.0],
            ..UiPrefs::default()
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let parsed: UiPrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.window_pos, Some([120.0, 240.0]));
        assert_eq!(parsed.card_size, [520.0, 620.0]);
        assert_eq!(parsed.bar_size, [700.0, 160.0]);
    }

    #[test]
    fn ui_prefs_sanitizes_invalid_geometry() {
        let bad = UiPrefs {
            window_pos: Some([f32::NAN, 100.0]),
            card_size: [10.0, 20.0],
            bar_size: [99999.0, 50.0],
            font_scale: 5.0,
            glass_opacity: 0.0,
            ..UiPrefs::default()
        }
        .sanitized();
        assert_eq!(bad.window_pos, None);
        assert_eq!(bad.card_size, DEFAULT_CARD_SIZE);
        assert_eq!(bad.bar_size, DEFAULT_BAR_SIZE);
        assert_eq!(bad.font_scale, 1.5);
        assert_eq!(bad.glass_opacity, 0.35);
    }
}

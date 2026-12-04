use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::lyrics::{LyricsDocument, TrackQuery};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPrefs {
    pub glass_mode: bool,
    pub compact_mode: bool,
    pub font_scale: f32,
    pub glass_opacity: f32,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            glass_mode: true,
            compact_mode: false,
            font_scale: 1.0,
            glass_opacity: 0.74,
        }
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
        let path = self.tracks_dir.join(format!("{}.json", Self::track_key(query)));
        let raw = fs::read_to_string(path).ok()?;
        let mut doc: LyricsDocument = serde_json::from_str(&raw).ok()?;
        if !doc.source.ends_with(" · Cache") {
            doc.source = format!("{} · Cache", doc.source);
        }
        Some(doc)
    }

    pub fn save_lyrics(&self, query: &TrackQuery, doc: &LyricsDocument) {
        let path = self.tracks_dir.join(format!("{}.json", Self::track_key(query)));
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
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_prefs(&self, prefs: &UiPrefs) {
        if let Ok(json) = serde_json::to_string_pretty(prefs) {
            let _ = fs::write(&self.prefs_path, json);
        }
    }
}

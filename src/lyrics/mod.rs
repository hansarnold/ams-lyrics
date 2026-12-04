pub mod cache;
pub mod lrc;
pub mod lrclib;
pub mod netease;

use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::lyrics::cache::LyricsCache;
use crate::lyrics::lrc::ParsedLyrics;

#[derive(Debug, Clone, PartialEq)]
pub struct TrackQuery {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
}

impl TrackQuery {
    pub fn is_valid(&self) -> bool {
        !self.title.trim().is_empty()
    }

    pub fn identity_key(&self) -> String {
        format!(
            "{}::{}",
            self.artist.trim().to_lowercase(),
            self.title.trim().to_lowercase()
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricsDocument {
    pub source: String,
    pub synced_lrc: Option<String>,
    pub plain_lyrics: Option<String>,
    pub translation_lrc: Option<String>,
    pub instrumental: bool,
}

#[derive(Debug, Clone)]
pub struct ResolvedLyrics {
    pub source: String,
    pub instrumental: bool,
    pub parsed: ParsedLyrics,
}

pub struct LyricsFetcher {
    client: reqwest::Client,
}

impl Default for LyricsFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl LyricsFetcher {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent("ams-lyrics/0.2 (https://github.com/hansarnold/ams-lyrics)")
            .timeout(Duration::from_secs(8))
            .build()
            .expect("Failed to initialize HTTP client");
        Self { client }
    }

    /// Fetch lyrics using Cache -> LRCLIB (primary) -> NetEase (fallback).
    pub async fn fetch(
        &self,
        query: &TrackQuery,
        cache: &Mutex<LyricsCache>,
        force_refresh: bool,
    ) -> Option<ResolvedLyrics> {
        if !query.is_valid() {
            return None;
        }

        if !force_refresh {
            let cached = cache.lock().ok().and_then(|c| c.get_lyrics(query));
            if let Some(doc) = cached {
                debug!("Lyrics cache hit for '{} - {}'", query.artist, query.title);
                return Some(compile_document(doc));
            }
        }

        let mut best_doc: Option<LyricsDocument> = None;

        // 1. Primary provider: LRCLIB (ideal for Western/global catalog, official free API).
        match lrclib::fetch_from_lrclib(&self.client, query).await {
            Ok(Some(doc)) => {
                let is_complete = doc.synced_lrc.is_some() || doc.instrumental;
                best_doc = Some(doc);
                if is_complete {
                    if let Some(d) = &best_doc {
                        if let Ok(c) = cache.lock() {
                            c.save_lyrics(query, d);
                        }
                    }
                    return best_doc.map(compile_document);
                }
            }
            Ok(None) => {}
            Err(err) => warn!("LRCLIB lookup error: {err}"),
        }

        // 2. Fallback provider: NetEase Cloud Music (fills in CJK / missing synced lyrics).
        match netease::fetch_from_netease(&self.client, query).await {
            Ok(Some(doc)) => {
                if let Ok(c) = cache.lock() {
                    c.save_lyrics(query, &doc);
                }
                return Some(compile_document(doc));
            }
            Ok(None) => {}
            Err(err) => debug!("NetEase fallback error: {err}"),
        }

        // If LRCLIB only had plain lyrics, cache & return that.
        if let Some(doc) = best_doc {
            if let Ok(c) = cache.lock() {
                c.save_lyrics(query, &doc);
            }
            return Some(compile_document(doc));
        }

        None
    }
}

fn compile_document(doc: LyricsDocument) -> ResolvedLyrics {
    let parsed = if doc.instrumental {
        ParsedLyrics::default()
    } else if let Some(synced) = &doc.synced_lrc {
        ParsedLyrics::parse_lrc(synced, doc.translation_lrc.as_deref())
    } else if let Some(plain) = &doc.plain_lyrics {
        ParsedLyrics::from_plain(plain)
    } else {
        ParsedLyrics::default()
    };

    ResolvedLyrics {
        source: doc.source,
        instrumental: doc.instrumental,
        parsed,
    }
}

/// Strip Apple Music edition/remaster/featuring noise for cleaner search matching.
pub fn clean_title(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for suffix in [" - Single", " - EP"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim().to_string();
        }
    }
    // Strip trailing parentheticals like "(feat. ...)", "(Remastered 2011)", "(Deluxe Edition)"
    loop {
        let trimmed = s.trim_end();
        let Some(open_idx) = trimmed.rfind('(') else {
            break;
        };
        if !trimmed.ends_with(')') {
            break;
        }
        let inner = trimmed[open_idx + 1..trimmed.len() - 1].to_lowercase();
        let is_noise = inner.contains("feat.")
            || inner.contains("ft.")
            || inner.contains("remaster")
            || inner.contains("deluxe")
            || inner.contains("edition")
            || inner.contains("version")
            || inner.contains("bonus")
            || inner.contains("single")
            || inner.contains("mix");
        if is_noise && open_idx > 0 {
            s = trimmed[..open_idx].trim().to_string();
        } else {
            break;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_title() {
        assert_eq!(
            clean_title("Instant Crush (feat. Julian Casablancas)"),
            "Instant Crush"
        );
        assert_eq!(
            clean_title("Bohemian Rhapsody (Remastered 2011) - Single"),
            "Bohemian Rhapsody"
        );
        assert_eq!(clean_title("Time (Pink Floyd)"), "Time (Pink Floyd)");
    }

    #[test]
    fn test_track_key_determinism_and_normalization() {
        let q1 = TrackQuery {
            title: "Instant Crush".to_string(),
            artist: "Daft Punk".to_string(),
            album: "Random Access Memories".to_string(),
            duration_secs: 337.0,
        };
        let q2 = TrackQuery {
            title: "  INSTANT CRUSH  ".to_string(),
            artist: " daft punk ".to_string(),
            album: "Different Album".to_string(),
            duration_secs: 120.0,
        };
        let k1 = LyricsCache::track_key(&q1);
        let k2 = LyricsCache::track_key(&q2);

        // Repeated calls and normalized casing/whitespace must yield the exact same key.
        assert_eq!(k1, LyricsCache::track_key(&q1));
        assert_eq!(k1, k2);
        // Must be a 16-char lowercase hex string (64-bit FNV-1a).
        assert_eq!(k1.len(), 16);
        assert!(k1
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    }

    #[test]
    fn test_track_key_distinguishes_tracks_and_handles_unicode() {
        let a = TrackQuery {
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            album: String::new(),
            duration_secs: 269.0,
        };
        let b = TrackQuery {
            title: "七里香".to_string(),
            artist: "周杰伦".to_string(),
            album: String::new(),
            duration_secs: 299.0,
        };
        let ka = LyricsCache::track_key(&a);
        let kb = LyricsCache::track_key(&b);

        assert_ne!(ka, kb);
        assert_eq!(ka.len(), 16);
        assert!(ka.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(ka, LyricsCache::track_key(&a));
    }

    #[test]
    fn test_lyrics_fetcher_default() {
        let _fetcher = LyricsFetcher::default();
    }
}

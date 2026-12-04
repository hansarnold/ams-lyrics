use anyhow::Result;
use serde::Deserialize;
use tracing::debug;

use crate::lyrics::{clean_title, LyricsDocument, TrackQuery};

const LRCLIB_BASE: &str = "https://lrclib.net/api";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibRecord {
    track_name: Option<String>,
    artist_name: Option<String>,
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

pub async fn fetch_from_lrclib(
    client: &reqwest::Client,
    query: &TrackQuery,
) -> Result<Option<LyricsDocument>> {
    // 1. Exact endpoint (/api/get) first when we have title + artist.
    if !query.title.is_empty() && !query.artist.is_empty() {
        let mut params: Vec<(&str, String)> = vec![
            ("track_name", query.title.clone()),
            ("artist_name", query.artist.clone()),
        ];
        if !query.album.is_empty() {
            params.push(("album_name", query.album.clone()));
        }
        if query.duration_secs > 1.0 {
            params.push(("duration", format!("{}", query.duration_secs.round() as u64)));
        }

        let resp = client
            .get(format!("{LRCLIB_BASE}/get"))
            .query(&params)
            .send()
            .await?;

        if resp.status().is_success() {
            if let Ok(rec) = resp.json::<LrcLibRecord>().await {
                if rec.synced_lyrics.is_some() || rec.instrumental {
                    debug!("LRCLIB exact match hit for '{} - {}'", query.artist, query.title);
                    return Ok(Some(record_to_doc(rec, "LRCLIB")));
                }
            }
        }
    }

    // 2. Scored search fallback (/api/search) with cleaned title (handles Deluxe/Remaster/Single suffixes).
    let cleaned_title = clean_title(&query.title);
    let mut search_params: Vec<(&str, String)> = vec![("track_name", cleaned_title.clone())];
    if !query.artist.is_empty() {
        search_params.push(("artist_name", query.artist.clone()));
    }

    let resp = client
        .get(format!("{LRCLIB_BASE}/search"))
        .query(&search_params)
        .send()
        .await?;

    if !resp.status().is_success() {
        return Ok(None);
    }

    let mut candidates: Vec<LrcLibRecord> = resp.json().await.unwrap_or_default();

    // If search with both artist+track returned nothing, retry with unified `q`.
    if candidates.is_empty() && !query.artist.is_empty() {
        let q = format!("{} {}", cleaned_title, query.artist);
        let resp2 = client
            .get(format!("{LRCLIB_BASE}/search"))
            .query(&[("q", q)])
            .send()
            .await?;
        if resp2.status().is_success() {
            candidates = resp2.json().await.unwrap_or_default();
        }
    }

    let best = candidates
        .into_iter()
        .map(|rec| {
            let score = score_candidate(&rec, query, &cleaned_title);
            (score, rec)
        })
        .filter(|(score, _)| *score > 0)
        .max_by_key(|(score, _)| *score)
        .map(|(_, rec)| rec);

    Ok(best.map(|rec| record_to_doc(rec, "LRCLIB")))
}

fn score_candidate(rec: &LrcLibRecord, query: &TrackQuery, cleaned_title: &str) -> i32 {
    let mut score = 0;

    if rec
        .synced_lyrics
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        score += 120;
    } else if rec.instrumental {
        score += 80;
    } else if rec
        .plain_lyrics
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        score += 30;
    } else {
        return -100;
    }

    if let Some(dur) = rec.duration {
        if query.duration_secs > 1.0 {
            let diff = (dur - query.duration_secs).abs();
            if diff <= 2.5 {
                score += 60;
            } else if diff <= 5.0 {
                score += 35;
            } else if diff <= 10.0 {
                score += 10;
            } else if diff > 25.0 {
                score -= 80;
            }
        }
    }

    let q_title = cleaned_title.to_lowercase();
    if let Some(t) = &rec.track_name {
        let rt = clean_title(t).to_lowercase();
        if rt == q_title {
            score += 40;
        } else if rt.contains(&q_title) || q_title.contains(&rt) {
            score += 15;
        }
    }

    let q_artist = query.artist.to_lowercase();
    if !q_artist.is_empty() {
        if let Some(a) = &rec.artist_name {
            let ra = a.to_lowercase();
            if ra == q_artist {
                score += 35;
            } else if ra.contains(&q_artist) || q_artist.contains(&ra) {
                score += 15;
            }
        }
    }

    score
}

fn record_to_doc(rec: LrcLibRecord, source: &str) -> LyricsDocument {
    LyricsDocument {
        source: source.to_string(),
        synced_lrc: rec.synced_lyrics.filter(|s| !s.trim().is_empty()),
        plain_lyrics: rec.plain_lyrics.filter(|s| !s.trim().is_empty()),
        translation_lrc: None,
        instrumental: rec.instrumental,
    }
}

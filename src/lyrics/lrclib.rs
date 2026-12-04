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
            params.push((
                "duration",
                format!("{}", query.duration_secs.round() as u64),
            ));
        }

        let resp = client
            .get(format!("{LRCLIB_BASE}/get"))
            .query(&params)
            .send()
            .await?;

        if resp.status().is_success() {
            if let Ok(rec) = resp.json::<LrcLibRecord>().await {
                if rec.synced_lyrics.is_some() || rec.instrumental {
                    debug!(
                        "LRCLIB exact match hit for '{} - {}'",
                        query.artist, query.title
                    );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_query() -> TrackQuery {
        TrackQuery {
            title: "Instant Crush (feat. Julian Casablancas)".to_string(),
            artist: "Daft Punk".to_string(),
            album: "Random Access Memories".to_string(),
            duration_secs: 337.0,
        }
    }

    fn base_record() -> LrcLibRecord {
        LrcLibRecord {
            track_name: Some("Instant Crush".to_string()),
            artist_name: Some("Daft Punk".to_string()),
            duration: Some(337.0),
            instrumental: false,
            plain_lyrics: None,
            synced_lyrics: Some("[00:10.00]I didn't want to be the one to forget".to_string()),
        }
    }

    #[test]
    fn test_score_prefers_synced_over_instrumental_over_plain_and_rejects_empty() {
        let q = sample_query();
        let cleaned = clean_title(&q.title);

        let synced = base_record();
        let instrumental = LrcLibRecord {
            synced_lyrics: None,
            instrumental: true,
            ..base_record()
        };
        let plain = LrcLibRecord {
            synced_lyrics: None,
            plain_lyrics: Some("I didn't want to be the one to forget".to_string()),
            ..base_record()
        };
        let whitespace_only = LrcLibRecord {
            synced_lyrics: Some("   \n\t ".to_string()),
            plain_lyrics: Some("   ".to_string()),
            ..base_record()
        };

        let s_synced = score_candidate(&synced, &q, &cleaned);
        let s_inst = score_candidate(&instrumental, &q, &cleaned);
        let s_plain = score_candidate(&plain, &q, &cleaned);
        let s_empty = score_candidate(&whitespace_only, &q, &cleaned);

        assert_eq!(s_synced, 120 + 60 + 40 + 35);
        assert_eq!(s_inst, 80 + 60 + 40 + 35);
        assert_eq!(s_plain, 30 + 60 + 40 + 35);
        assert_eq!(s_empty, -100);
        assert!(s_synced > s_inst);
        assert!(s_inst > s_plain);
        assert!(s_empty < 0);
    }

    #[test]
    fn test_score_duration_buckets_and_huge_mismatch_penalty() {
        let q = sample_query();
        let cleaned = clean_title(&q.title);

        let exact = LrcLibRecord {
            duration: Some(339.0), // diff 2.0 <= 2.5 -> +60
            ..base_record()
        };
        let close = LrcLibRecord {
            duration: Some(341.5), // diff 4.5 <= 5.0 -> +35
            ..base_record()
        };
        let medium = LrcLibRecord {
            duration: Some(345.0), // diff 8.0 <= 10.0 -> +10
            ..base_record()
        };
        let neutral = LrcLibRecord {
            duration: Some(355.0), // diff 18.0 -> +0
            ..base_record()
        };
        let huge_mismatch = LrcLibRecord {
            duration: Some(400.0), // diff 63.0 > 25.0 -> -80
            ..base_record()
        };

        let s_exact = score_candidate(&exact, &q, &cleaned);
        let s_close = score_candidate(&close, &q, &cleaned);
        let s_medium = score_candidate(&medium, &q, &cleaned);
        let s_neutral = score_candidate(&neutral, &q, &cleaned);
        let s_huge = score_candidate(&huge_mismatch, &q, &cleaned);

        assert_eq!(s_exact - s_close, 25);
        assert_eq!(s_close - s_medium, 25);
        assert_eq!(s_medium - s_neutral, 10);
        assert_eq!(s_neutral - s_huge, 80);

        // Plain lyrics with a huge duration mismatch and weak metadata must be rejected (<= 0).
        let bad_plain = LrcLibRecord {
            track_name: Some("Instant Crush Live Extended".to_string()), // +15
            artist_name: Some("Other Artist".to_string()),               // +0
            duration: Some(500.0),                                       // -80
            instrumental: false,
            plain_lyrics: Some("Some lyrics".to_string()), // +30
            synced_lyrics: None,
        };
        assert!(score_candidate(&bad_plain, &q, &cleaned) <= 0);
    }

    #[test]
    fn test_score_title_and_artist_matching() {
        let q = sample_query();
        let cleaned = clean_title(&q.title);

        let exact_both = LrcLibRecord {
            track_name: Some("Instant Crush (Remastered 2023)".to_string()), // cleaned exact +40
            artist_name: Some("daft punk".to_string()),                      // exact +35
            duration: None,
            ..base_record()
        };
        let partial_both = LrcLibRecord {
            track_name: Some("Instant Crush (Acoustic)".to_string()), // substring +15
            artist_name: Some("Daft Punk & Julian Casablancas".to_string()), // substring +15
            duration: None,
            ..base_record()
        };
        let mismatch_both = LrcLibRecord {
            track_name: Some("Get Lucky".to_string()),
            artist_name: Some("Justice".to_string()),
            duration: None,
            ..base_record()
        };

        assert_eq!(score_candidate(&exact_both, &q, &cleaned), 120 + 40 + 35);
        assert_eq!(score_candidate(&partial_both, &q, &cleaned), 120 + 15 + 15);
        assert_eq!(score_candidate(&mismatch_both, &q, &cleaned), 120);
    }

    #[test]
    fn test_score_ignores_duration_when_query_duration_unknown() {
        let mut q = sample_query();
        q.duration_secs = 0.0;
        let cleaned = clean_title(&q.title);

        let rec = LrcLibRecord {
            duration: Some(999.0),
            ..base_record()
        };
        // No duration penalty or bonus when query duration <= 1.0s.
        assert_eq!(score_candidate(&rec, &q, &cleaned), 120 + 40 + 35);
    }
}

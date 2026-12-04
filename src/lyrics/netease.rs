use anyhow::Result;
use serde::Deserialize;
use tracing::debug;

use crate::lyrics::{clean_title, LyricsDocument, TrackQuery};

#[derive(Debug, Deserialize)]
struct SearchResp {
    result: Option<SearchResult>,
}

#[derive(Debug, Deserialize)]
struct SearchResult {
    songs: Option<Vec<NetEaseSong>>,
}

#[derive(Debug, Deserialize)]
struct NetEaseSong {
    id: u64,
    name: String,
    #[serde(default)]
    duration: u64,
    #[serde(default)]
    artists: Vec<NetEaseArtist>,
}

#[derive(Debug, Deserialize)]
struct NetEaseArtist {
    name: String,
}

#[derive(Debug, Deserialize)]
struct LyricResp {
    lrc: Option<LyricBlob>,
    tlyric: Option<LyricBlob>,
}

#[derive(Debug, Deserialize)]
struct LyricBlob {
    lyric: Option<String>,
}

/// Fallback lyric fetcher via NetEase Cloud Music public endpoints (great for CJK / missing LRCLIB tracks).
pub async fn fetch_from_netease(
    client: &reqwest::Client,
    query: &TrackQuery,
) -> Result<Option<LyricsDocument>> {
    let cleaned = clean_title(&query.title);
    let keyword = if query.artist.is_empty() {
        cleaned.clone()
    } else {
        format!("{} {}", cleaned, query.artist)
    };

    let search_resp: SearchResp = client
        .post("https://music.163.com/api/search/get/web")
        .header("Referer", "https://music.163.com/")
        .form(&[("s", keyword.as_str()), ("type", "1"), ("limit", "6")])
        .send()
        .await?
        .json()
        .await?;

    let songs = search_resp.result.and_then(|r| r.songs).unwrap_or_default();

    let best = songs
        .into_iter()
        .map(|s| {
            let mut score = 0i32;
            let dur_s = (s.duration as f64) / 1000.0;
            if query.duration_secs > 1.0 && dur_s > 1.0 {
                let diff = (dur_s - query.duration_secs).abs();
                if diff <= 3.0 {
                    score += 60;
                } else if diff <= 8.0 {
                    score += 25;
                } else if diff > 25.0 {
                    score -= 60;
                }
            }
            if clean_title(&s.name).eq_ignore_ascii_case(&cleaned) {
                score += 40;
            }
            let q_artist = query.artist.to_lowercase();
            if !q_artist.is_empty()
                && s.artists.iter().any(|a| {
                    a.name.to_lowercase().contains(&q_artist)
                        || q_artist.contains(&a.name.to_lowercase())
                })
            {
                score += 35;
            }
            (score, s)
        })
        .filter(|(score, _)| *score > 0)
        .max_by_key(|(score, _)| *score)
        .map(|(_, s)| s);

    let Some(song) = best else {
        return Ok(None);
    };

    let lyric_resp: LyricResp = client
        .get("https://music.163.com/api/song/lyric")
        .header("Referer", "https://music.163.com/")
        .query(&[
            ("id", song.id.to_string()),
            ("lv", "1".to_string()),
            ("tv", "1".to_string()),
        ])
        .send()
        .await?
        .json()
        .await?;

    let synced = lyric_resp
        .lrc
        .and_then(|b| b.lyric)
        .filter(|s| !s.trim().is_empty() && s.contains('['));

    let translation = lyric_resp
        .tlyric
        .and_then(|b| b.lyric)
        .filter(|s| !s.trim().is_empty() && s.contains('['));

    if synced.is_none() {
        return Ok(None);
    }

    debug!(
        "NetEase fallback hit for '{} - {}' (id={})",
        query.artist, query.title, song.id
    );
    Ok(Some(LyricsDocument {
        source: "NetEase".to_string(),
        synced_lrc: synced,
        plain_lyrics: None,
        translation_lrc: translation,
        instrumental: false,
    }))
}

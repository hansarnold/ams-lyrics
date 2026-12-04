use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordSpan {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    pub time_ms: i64,
    pub text: String,
    pub translation: Option<String>,
    pub words: Vec<WordSpan>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedLyrics {
    pub lines: Vec<LyricLine>,
    pub offset_ms: i64,
    pub is_synced: bool,
}

impl ParsedLyrics {
    /// Parse synced LRC (standard `[mm:ss.xx]` or enhanced `<mm:ss.xx>word`),
    /// optionally merging a separate translation LRC by timestamp proximity.
    pub fn parse_lrc(raw: &str, translation_raw: Option<&str>) -> Self {
        let mut offset_ms: i64 = 0;
        let mut by_time: BTreeMap<i64, Vec<(String, Vec<WordSpan>)>> = BTreeMap::new();

        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if let Some(off) = parse_offset_tag(trimmed) {
                offset_ms = off;
                continue;
            }

            let (timestamps, remainder) = extract_leading_timestamps(trimmed);
            if timestamps.is_empty() {
                continue;
            }

            let (clean_text, words) = parse_enhanced_words(remainder);
            let clean_text = clean_text.trim().to_string();

            for ts in timestamps {
                by_time
                    .entry(ts)
                    .or_default()
                    .push((clean_text.clone(), words.clone()));
            }
        }

        let mut lines: Vec<LyricLine> = Vec::with_capacity(by_time.len());
        for (time_ms, entries) in by_time {
            // Skip pure empty spacer lines only if there are no non-empty entries,
            // keeping a single empty marker to delimit instrumental breaks if present.
            let mut non_empty = entries.into_iter().filter(|(t, _)| !t.is_empty());
            if let Some((primary_text, words)) = non_empty.next() {
                let translation = non_empty.next().map(|(t, _)| t);
                lines.push(LyricLine {
                    time_ms,
                    text: primary_text,
                    translation,
                    words,
                });
            }
        }

        // Fill word end timestamps cleanly.
        for i in 0..lines.len() {
            let next_line_ms = lines
                .get(i + 1)
                .map(|l| l.time_ms)
                .unwrap_or(lines[i].time_ms + 4_000);
            let words = &mut lines[i].words;
            for w in 0..words.len() {
                if words[w].end_ms <= words[w].start_ms {
                    words[w].end_ms = words
                        .get(w + 1)
                        .map(|nw| nw.start_ms)
                        .unwrap_or(next_line_ms)
                        .max(words[w].start_ms + 150);
                }
            }
        }

        // Merge separate translation LRC if provided.
        if let Some(trans_raw) = translation_raw {
            let trans_parsed = Self::parse_lrc(trans_raw, None);
            for tline in trans_parsed.lines {
                if tline.text.is_empty() {
                    continue;
                }
                if let Some(target) = lines
                    .iter_mut()
                    .min_by_key(|l| (l.time_ms - tline.time_ms).abs())
                {
                    if (target.time_ms - tline.time_ms).abs() <= 450 && target.translation.is_none()
                    {
                        target.translation = Some(tline.text);
                    }
                }
            }
        }

        let is_synced = !lines.is_empty();
        Self {
            lines,
            offset_ms,
            is_synced,
        }
    }

    pub fn from_plain(raw: &str) -> Self {
        let lines = raw
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .enumerate()
            .map(|(i, text)| LyricLine {
                time_ms: (i as i64) * 1000,
                text: text.to_string(),
                translation: None,
                words: Vec::new(),
            })
            .collect();

        Self {
            lines,
            offset_ms: 0,
            is_synced: false,
        }
    }

    /// Return the index of the currently active line at `position_ms` (including LRC `[offset]` and user offset).
    pub fn active_line_index(&self, position_ms: i64, user_offset_ms: i64) -> Option<usize> {
        if !self.is_synced || self.lines.is_empty() {
            return None;
        }
        let effective = position_ms + self.offset_ms + user_offset_ms;
        let idx = self.lines.partition_point(|l| l.time_ms <= effective);
        if idx == 0 {
            None
        } else {
            Some(idx - 1)
        }
    }

    /// Return `Some(progress in 0.0..=1.0)` when the track is in an intro wait before the first line.
    pub fn intro_wait_progress(&self, position_ms: i64, user_offset_ms: i64) -> Option<f32> {
        if !self.is_synced {
            return None;
        }
        let first_ms = self.lines.first()?.time_ms;
        let effective = position_ms + self.offset_ms + user_offset_ms;
        if effective < first_ms && first_ms >= 3_000 {
            let p = (effective.max(0) as f32 / first_ms as f32).clamp(0.0, 1.0);
            Some(p)
        } else {
            None
        }
    }

    /// Return `Some(progress in 0.0..=1.0)` during long instrumental breaks (>6.5s between lines).
    pub fn interlude_progress(
        &self,
        active_idx: usize,
        position_ms: i64,
        user_offset_ms: i64,
    ) -> Option<f32> {
        if !self.is_synced {
            return None;
        }
        let cur = self.lines.get(active_idx)?;
        let next = self.lines.get(active_idx + 1)?;
        let gap = next.time_ms - cur.time_ms;
        if gap < 8_000 {
            return None;
        }
        let effective = position_ms + self.offset_ms + user_offset_ms;
        // Let the current line display cleanly for 4s before showing interlude breathing dots.
        let break_start = cur.time_ms + 4_000;
        let break_end = next.time_ms - 400;
        if effective >= break_start && effective < break_end && break_end > break_start {
            let p = ((effective - break_start) as f32 / (break_end - break_start) as f32)
                .clamp(0.0, 1.0);
            Some(p)
        } else {
            None
        }
    }
}

fn parse_offset_tag(line: &str) -> Option<i64> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let (key, val) = inner.split_once(':')?;
    if key.trim().eq_ignore_ascii_case("offset") {
        val.trim().parse::<i64>().ok()
    } else {
        None
    }
}

fn extract_leading_timestamps(mut input: &str) -> (Vec<i64>, &str) {
    let mut result = Vec::new();
    while let Some(rest) = input.strip_prefix('[') {
        let Some(end_idx) = rest.find(']') else {
            break;
        };
        let token = &rest[..end_idx];
        if let Some(ms) = parse_mm_ss_ms(token) {
            result.push(ms);
            input = &rest[end_idx + 1..];
        } else {
            break;
        }
    }
    (result, input)
}

fn parse_mm_ss_ms(token: &str) -> Option<i64> {
    let (min_str, sec_part) = token.trim().split_once(':')?;
    let mins: i64 = min_str.parse().ok()?;
    let (secs, millis) = if let Some((s, frac)) = sec_part
        .split_once('.')
        .or_else(|| sec_part.split_once(':'))
    {
        let secs: i64 = s.parse().ok()?;
        let frac_digits = frac.trim();
        let ms = match frac_digits.len() {
            0 => 0,
            1 => frac_digits.parse::<i64>().ok()? * 100,
            2 => frac_digits.parse::<i64>().ok()? * 10,
            _ => frac_digits[..3].parse::<i64>().ok()?,
        };
        (secs, ms)
    } else {
        (sec_part.parse::<i64>().ok()?, 0)
    };
    if mins < 0 || secs < 0 {
        return None;
    }
    Some((mins * 60 + secs) * 1000 + millis)
}

/// Parse optional Enhanced LRC word timestamps (`<00:12.34>Hello <00:12.80>world`).
fn parse_enhanced_words(input: &str) -> (String, Vec<WordSpan>) {
    if !input.contains('<') || !input.contains('>') {
        return (input.to_string(), Vec::new());
    }

    let mut clean = String::with_capacity(input.len());
    let mut words: Vec<WordSpan> = Vec::new();
    let mut cursor = input;
    let mut current_start: Option<i64> = None;

    while let Some(lt) = cursor.find('<') {
        let before = &cursor[..lt];
        if !before.is_empty() {
            clean.push_str(before);
            if let Some(start_ms) = current_start {
                words.push(WordSpan {
                    start_ms,
                    end_ms: 0,
                    text: before.to_string(),
                });
            }
        }
        let after_lt = &cursor[lt + 1..];
        if let Some(gt) = after_lt.find('>') {
            let tag = &after_lt[..gt];
            if let Some(ts) = parse_mm_ss_ms(tag) {
                current_start = Some(ts);
                cursor = &after_lt[gt + 1..];
                continue;
            }
        }
        // Not a valid timestamp tag; keep literal '<'
        clean.push('<');
        cursor = after_lt;
    }

    if !cursor.is_empty() {
        clean.push_str(cursor);
        if let Some(start_ms) = current_start {
            words.push(WordSpan {
                start_ms,
                end_ms: 0,
                text: cursor.to_string(),
            });
        }
    }

    if words.is_empty() {
        (input.to_string(), Vec::new())
    } else {
        (clean, words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_standard_and_multi_timestamp_lrc() {
        let lrc = "\
[offset:100]
[00:10.50]First line
[00:15.00][01:02.25]Chorus line
[00:15.00]副歌翻译
";
        let parsed = ParsedLyrics::parse_lrc(lrc, None);
        assert!(parsed.is_synced);
        assert_eq!(parsed.offset_ms, 100);
        assert_eq!(parsed.lines.len(), 3);
        assert_eq!(parsed.lines[0].time_ms, 10_500);
        assert_eq!(parsed.lines[1].time_ms, 15_000);
        assert_eq!(parsed.lines[1].text, "Chorus line");
        assert_eq!(parsed.lines[1].translation.as_deref(), Some("副歌翻译"));
        assert_eq!(parsed.lines[2].time_ms, 62_250);
        assert_eq!(parsed.active_line_index(10_400, 0), Some(0)); // +100ms offset -> 10_500
    }

    #[test]
    fn test_parse_enhanced_word_lrc() {
        let lrc = "[00:05.00]<00:05.00>I <00:05.40>didn't <00:06.10>want";
        let parsed = ParsedLyrics::parse_lrc(lrc, None);
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].text, "I didn't want");
        assert_eq!(parsed.lines[0].words.len(), 3);
        assert_eq!(parsed.lines[0].words[0].start_ms, 5_000);
        assert_eq!(parsed.lines[0].words[0].end_ms, 5_400);
        assert_eq!(parsed.lines[0].words[1].text, "didn't ");
    }
}

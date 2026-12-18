use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};

const MAX_LYRICS_FILE_BYTES: usize = 512 * 1024;
const MAX_LYRICS_LINES: usize = 4_000;
const MAX_TIMESTAMPS_PER_LINE: usize = 32;
const MAX_LYRIC_LINE_BYTES: usize = 2_048;

fn read_bounded_utf8_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_LYRICS_FILE_BYTES as u64 {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(meta.len().min(MAX_LYRICS_FILE_BYTES as u64) as usize);
    file.take((MAX_LYRICS_FILE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_LYRICS_FILE_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LyricsLine {
    pub time_secs: Option<f64>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackLyrics {
    pub synced: bool,
    pub source: String,
    pub lines: Vec<LyricsLine>,
}

pub fn load_track_lyrics(audio_path: &str) -> Option<TrackLyrics> {
    let path = Path::new(audio_path);

    for ext in ["lrc", "LRC"] {
        let candidate = path.with_extension(ext);
        if let Some(content) = read_bounded_utf8_file(&candidate) {
            let parsed = parse_lyrics_text(&content, "lrc");
            if !parsed.lines.is_empty() {
                return Some(parsed);
            }
        }
    }

    for ext in ["txt", "TXT"] {
        let candidate = path.with_extension(ext);
        if let Some(content) = read_bounded_utf8_file(&candidate) {
            let parsed = parse_lyrics_text(&content, "txt");
            if !parsed.lines.is_empty() {
                return Some(parsed);
            }
        }
    }

    let parse_opts = ParseOptions::new().parsing_mode(ParsingMode::Relaxed);
    if let Ok(tagged) = Probe::open(path).and_then(|p| p.options(parse_opts).read()) {
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(raw) = tag.get_string(&ItemKey::Lyrics) {
                let bounded_raw = if raw.len() > MAX_LYRICS_FILE_BYTES {
                    let mut end = MAX_LYRICS_FILE_BYTES;
                    while end > 0 && !raw.is_char_boundary(end) {
                        end -= 1;
                    }
                    &raw[..end]
                } else {
                    raw
                };
                let parsed = parse_lyrics_text(bounded_raw, "embedded");
                if !parsed.lines.is_empty() {
                    return Some(parsed);
                }
            }
        }
    }

    None
}

pub fn parse_lyrics_text(raw: &str, source: &str) -> TrackLyrics {
    let mut timed_lines: Vec<LyricsLine> = Vec::new();
    let mut plain_lines: Vec<LyricsLine> = Vec::new();

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (timestamps, mut text) = extract_lrc_timestamps(trimmed);
        if text.len() > MAX_LYRIC_LINE_BYTES {
            let mut end = MAX_LYRIC_LINE_BYTES;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        if !timestamps.is_empty() {
            for ts in timestamps {
                if timed_lines.len() >= MAX_LYRICS_LINES {
                    break;
                }
                timed_lines.push(LyricsLine {
                    time_secs: Some(ts),
                    text: text.clone(),
                });
            }
        } else if !is_lrc_metadata_tag(trimmed) && plain_lines.len() < MAX_LYRICS_LINES {
            let mut line_text = trimmed.to_string();
            if line_text.len() > MAX_LYRIC_LINE_BYTES {
                let mut end = MAX_LYRIC_LINE_BYTES;
                while end > 0 && !line_text.is_char_boundary(end) {
                    end -= 1;
                }
                line_text.truncate(end);
            }
            plain_lines.push(LyricsLine {
                time_secs: None,
                text: line_text,
            });
        }
        if timed_lines.len() >= MAX_LYRICS_LINES && plain_lines.len() >= MAX_LYRICS_LINES {
            break;
        }
    }

    if !timed_lines.is_empty() {
        timed_lines.sort_by(|a, b| {
            a.time_secs
                .unwrap_or(0.0)
                .total_cmp(&b.time_secs.unwrap_or(0.0))
        });
        TrackLyrics {
            synced: true,
            source: source.to_string(),
            lines: timed_lines,
        }
    } else {
        TrackLyrics {
            synced: false,
            source: source.to_string(),
            lines: plain_lines,
        }
    }
}

fn is_lrc_metadata_tag(line: &str) -> bool {
    if !(line.starts_with('[') && line.ends_with(']')) {
        return false;
    }
    let inner = &line[1..line.len() - 1];
    matches!(
        inner.split(':').next(),
        Some("ar" | "ti" | "al" | "au" | "by" | "offset" | "re" | "ve" | "length")
    )
}

fn extract_lrc_timestamps(line: &str) -> (Vec<f64>, String) {
    let mut timestamps = Vec::new();
    let mut rest = line;

    while rest.starts_with('[') && timestamps.len() < MAX_TIMESTAMPS_PER_LINE {
        if let Some(end) = rest.find(']') {
            let tag = &rest[1..end];
            if let Some(secs) = parse_lrc_time(tag) {
                timestamps.push(secs);
                rest = &rest[end + 1..];
                continue;
            }
        }
        break;
    }

    (timestamps, rest.trim().to_string())
}

fn parse_lrc_time(tag: &str) -> Option<f64> {
    let (min_str, sec_str) = tag.split_once(':')?;
    let mins: f64 = min_str.trim().parse().ok()?;
    let secs: f64 = sec_str.trim().parse().ok()?;
    if mins.is_finite()
        && secs.is_finite()
        && (0.0..10_000.0).contains(&mins)
        && (0.0..60.0).contains(&secs)
    {
        Some(mins * 60.0 + secs)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_lrc_with_multiple_timestamps() {
        let sample = "\
[ar:Pink Floyd]
[ti:Time]
[00:10.50]Ticking away the moments
[00:25.00][01:10.25]Repeated chorus
";
        let parsed = parse_lyrics_text(sample, "lrc");
        assert!(parsed.synced);
        assert_eq!(parsed.lines.len(), 3);
        assert!((parsed.lines[0].time_secs.unwrap() - 10.5).abs() < 1e-4);
        assert_eq!(parsed.lines[0].text, "Ticking away the moments");
        assert!((parsed.lines[2].time_secs.unwrap() - 70.25).abs() < 1e-4);
    }

    #[test]
    fn parses_plain_text_lyrics() {
        let sample = "First line\n\nSecond line\n";
        let parsed = parse_lyrics_text(sample, "txt");
        assert!(!parsed.synced);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[1].text, "Second line");
    }

    #[test]
    fn rejects_non_finite_timestamps_and_caps_lrc_amplification() {
        let bad = "[inf:00]Infinity\n[NaN:10]Not a number\n[00:05.00]Valid\n";
        let parsed = parse_lyrics_text(bad, "lrc");
        assert!(parsed.synced);
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].text, "Valid");

        let mut bomb = String::new();
        for i in 0..100 {
            bomb.push_str(&format!("[00:{:02}.00]", i % 60));
        }
        bomb.push_str("Chorus line");
        let parsed_bomb = parse_lyrics_text(&bomb, "lrc");
        assert_eq!(parsed_bomb.lines.len(), MAX_TIMESTAMPS_PER_LINE);
    }
}

//! 解析 QRC、LRC 和纯文本歌词，统一时间偏移、匹配译文并按播放位置查找当前行。

use qqmusic_api::{
    lyric_parser::{LyricFormat, ParsedLyric, parse_playback_lrc, parse_playback_qrc},
    models::lyric::{GetLyricResponse, decode_lyric_text},
};

const TRANSLATION_MATCH_TOLERANCE_MS: u64 = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricEntry {
    pub start_ms: Option<u64>,
    pub text: String,
    pub translation: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackLyrics {
    pub timed: bool,
    pub has_translation: bool,
    pub lines: Vec<LyricEntry>,
    pub plain_text: String,
}

impl TrackLyrics {
    pub fn from_response(resp: &GetLyricResponse) -> Option<Self> {
        let raw_lyric = decode_lyric_text(&resp.lyric)?;
        let parsed = parse_decoded(&raw_lyric)?;
        let timed = parsed.format != LyricFormat::Plain;
        let offset_ms = extract_offset_ms(&raw_lyric, parsed.offset_ms);

        let mut lines: Vec<LyricEntry> = parsed
            .lines
            .into_iter()
            .filter_map(|line| {
                let text = line.text.trim().to_owned();
                if text.is_empty() {
                    return None;
                }
                let start_ms = if timed {
                    line.start_ms.map(|ms| apply_offset(ms, offset_ms))
                } else {
                    None
                };
                Some(LyricEntry {
                    start_ms,
                    text,
                    translation: None,
                })
            })
            .collect();

        if lines.is_empty() {
            return None;
        }

        if timed {
            lines.sort_by_key(|entry| entry.start_ms.unwrap_or(u64::MAX));
        }

        let mut has_translation = false;
        if timed
            && let Some(raw_trans) = decode_lyric_text(&resp.trans)
            && let Some(parsed_trans) = parse_decoded(&raw_trans)
            && parsed_trans.format != LyricFormat::Plain
        {
            // 原文和译文可能有不同的时间偏移，分别校正后再按最近时间匹配，允许译文缺行。
            let trans_offset = extract_offset_ms(&raw_trans, parsed_trans.offset_ms);
            let mut trans_lines: Vec<(u64, String)> = parsed_trans
                .lines
                .into_iter()
                .filter_map(|line| {
                    let start_ms = line.start_ms?;
                    let text = line.text.trim();
                    if text.is_empty() || text == "//" {
                        return None;
                    }
                    Some((apply_offset(start_ms, trans_offset), text.to_owned()))
                })
                .collect();
            trans_lines.sort_by_key(|(ms, _)| *ms);

            if !trans_lines.is_empty() {
                for entry in &mut lines {
                    if let Some(orig_ms) = entry.start_ms
                        && let Some(matched) = nearest_translation(&trans_lines, orig_ms)
                    {
                        entry.translation = Some(matched);
                        has_translation = true;
                    }
                }
            }
        }

        let plain_text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        Some(Self {
            timed,
            has_translation,
            lines,
            plain_text,
        })
    }

    pub fn active_index(&self, position_ms: u64) -> Option<usize> {
        if !self.timed || self.lines.is_empty() {
            return None;
        }
        self.lines
            .partition_point(|line| line.start_ms.unwrap_or(u64::MAX) <= position_ms)
            .checked_sub(1)
    }

    pub fn active_line_text(&self, index: Option<usize>) -> Option<String> {
        let line = self.lines.get(index?)?;
        let normalized = line.text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!normalized.is_empty()).then_some(normalized)
    }
}

fn parse_decoded(raw: &str) -> Option<ParsedLyric> {
    parse_playback_qrc(raw).or_else(|| parse_playback_lrc(raw))
}

fn extract_offset_ms(raw: &str, parsed_offset: i64) -> i64 {
    if parsed_offset != 0 {
        return parsed_offset;
    }
    raw.lines()
        .find_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed
                .strip_prefix("[offset:")
                .or_else(|| trimmed.strip_prefix("[OFFSET:"))?;
            let value = rest.strip_suffix(']')?.trim();
            value.parse::<i64>().ok()
        })
        .unwrap_or(0)
}

fn apply_offset(start_ms: u64, offset_ms: i64) -> u64 {
    let adjusted = i128::from(start_ms) - i128::from(offset_ms);
    adjusted.max(0).min(i128::from(u64::MAX)) as u64
}

fn nearest_translation(trans_lines: &[(u64, String)], target_ms: u64) -> Option<String> {
    let idx = trans_lines.partition_point(|(ms, _)| *ms < target_ms);
    let mut best: Option<(u64, &str)> = None;
    for candidate in [idx.checked_sub(1), Some(idx)].into_iter().flatten() {
        if let Some((ms, text)) = trans_lines.get(candidate) {
            let diff = ms.abs_diff(target_ms);
            if diff <= TRANSLATION_MATCH_TOLERANCE_MS
                && best.is_none_or(|(best_diff, _)| diff < best_diff)
            {
                best = Some((diff, text.as_str()));
            }
        }
    }
    best.map(|(_, text)| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_with_offset_and_aligned_translation() {
        let resp = GetLyricResponse {
            lyric: "[offset:500]\n[00:01.00]First line\n[00:05.00]Second line\n[00:10.00]Instrumental\n".into(),
            trans: "[00:00.60]第一行\n[00:04.40]第二行\n[00:09.50]//\n".into(),
            ..Default::default()
        };

        let parsed = TrackLyrics::from_response(&resp).expect("parsed lyrics");
        assert!(parsed.timed);
        assert!(parsed.has_translation);
        assert_eq!(parsed.lines.len(), 3);

        assert_eq!(parsed.lines[0].start_ms, Some(500));
        assert_eq!(parsed.lines[0].text, "First line");
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("第一行"));

        assert_eq!(parsed.lines[1].start_ms, Some(4500));
        assert_eq!(parsed.lines[1].text, "Second line");
        assert_eq!(parsed.lines[1].translation.as_deref(), Some("第二行"));

        assert_eq!(parsed.lines[2].start_ms, Some(9500));
        assert_eq!(parsed.lines[2].text, "Instrumental");
        assert_eq!(parsed.lines[2].translation, None);
        assert_eq!(parsed.plain_text, "First line\nSecond line\nInstrumental");
    }

    #[test]
    fn parses_qrc_xml_and_base64_payloads() {
        let qrc_xml = r#"<QrcInfos><LyricInfo><LyricContent>[offset:0]
[1000,2000]Hello(1000,500) world(1500,500)
[4000,1500]Again(4000,1500)
</LyricContent></LyricInfo></QrcInfos>"#;
        let trans_lrc = "[00:01.05]你好世界\n[00:04.00]再次";

        let encoded_lyric = gtk::glib::base64_encode(qrc_xml.as_bytes()).to_string();
        let encoded_trans = gtk::glib::base64_encode(trans_lrc.as_bytes()).to_string();
        let resp = GetLyricResponse {
            lyric: encoded_lyric,
            trans: encoded_trans,
            ..Default::default()
        };

        let parsed = TrackLyrics::from_response(&resp).expect("parsed qrc");
        assert!(parsed.timed);
        assert!(parsed.has_translation);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start_ms, Some(1000));
        assert_eq!(parsed.lines[0].text, "Hello world");
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("你好世界"));
        assert_eq!(parsed.lines[1].start_ms, Some(4000));
        assert_eq!(parsed.lines[1].text, "Again");
    }

    #[test]
    fn handles_plain_untimed_lyrics_and_active_lookup() {
        let plain = GetLyricResponse {
            lyric: "Line one\nLine two\n".into(),
            trans: "[00:01.00]Ignored\n".into(),
            ..Default::default()
        };
        let parsed_plain = TrackLyrics::from_response(&plain).expect("plain lyrics");
        assert!(!parsed_plain.timed);
        assert!(!parsed_plain.has_translation);
        assert_eq!(parsed_plain.active_index(1000), None);
        assert_eq!(parsed_plain.lines[0].start_ms, None);

        let timed = TrackLyrics::from_response(&GetLyricResponse {
            lyric: "[00:02.00]First\n[00:05.00]Line\n  break\n[00:10.00]Third\n".into(),
            ..Default::default()
        })
        .expect("timed lyrics");
        assert_eq!(timed.active_index(1999), None);
        assert_eq!(timed.active_index(2000), Some(0));
        assert_eq!(timed.active_index(4999), Some(0));
        assert_eq!(timed.active_index(5000), Some(1));
        assert_eq!(timed.active_index(20000), Some(2));
        assert_eq!(timed.active_line_text(Some(0)).as_deref(), Some("First"));
        assert_eq!(timed.active_line_text(None), None);

        let multiline = TrackLyrics {
            timed: true,
            has_translation: false,
            lines: vec![LyricEntry {
                start_ms: Some(0),
                text: "Hello\n   world  ".into(),
                translation: None,
            }],
            plain_text: "Hello\n   world  ".into(),
        };
        assert_eq!(
            multiline.active_line_text(Some(0)).as_deref(),
            Some("Hello world")
        );
    }
}

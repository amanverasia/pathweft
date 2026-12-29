//! Splitting a longer personal or group text into ordinary messages (0.3.23, E-98,
//! docs/large-items-design.md section 3 at the top note). No wire format changes: every part is
//! an ordinary message of at most 512 UTF-8 bytes (`MAX_TEXT_BYTES` in pathweft-core), so every
//! version and every path (nearby, internet relays, mailbox) carries it unchanged.
//!
//! What happens at a cut, exactly. Each part but the last is cut at, in this order:
//! 1. the last line end at or after byte [`MIN_CUT_BYTES`] of the window: the part ends before
//!    it and that one line end is dropped (for a CRLF both bytes are dropped), so the receiver
//!    sees the line break as the break between the two bubbles;
//! 2. else the last space at or after byte [`MIN_CUT_BYTES`] of the window: the part ends
//!    before it and that one space is dropped (any other spaces stay);
//! 3. else a UTF-8 character boundary, moved back out of a combined character or emoji sequence
//!    when that fits (see `boundary_cut`); if one cluster alone fills the window the cut
//!    stays at the character boundary, inside that cluster.
//!
//! The line-end and space cuts are only taken well into the window: an early cut would leave
//! a very short part, and a 4,000-byte text of 257-byte lines once went as 15 parts. With the
//! minimum cut, every part but the last is at least 384 bytes or a full window less a cluster
//! back-off, and the fuzz test over 20,000 generated texts proves at most 9 parts (the shared
//! fixtures in `text_split_cases.json` pin the exact lengths in both languages).
//!
//! A part that is only whitespace is never sent: it is dropped whole. A text of only
//! whitespace, which the composer already refuses, is refused here too. Nothing else is lost,
//! added or changed: joining the parts with the dropped line ends or spaces back in gives the
//! original text (less any dropped whitespace-only part), and for a third-kind cut the parts
//! join directly. A text of at most 512 bytes is returned unchanged as the only part. The
//! Android composer mirrors this count for its "Goes as N messages" note, so the tables in
//! `is_continuation` and `is_virama` and the [`MIN_CUT_BYTES`] value must stay the same in both.

use anyhow::{Result, ensure};
use pathweft_core::MAX_TEXT_BYTES;

/// The most a personal or group text may be and still go as several ordinary messages.
pub(crate) const MAX_LONG_TEXT_BYTES: usize = 4000;
/// The size of every part: the ordinary message limit, unchanged.
pub(crate) const PART_BYTES: usize = MAX_TEXT_BYTES;
/// A line-end or space cut is only taken at or after this byte of the window, so no part is
/// left very short by an early line end or space.
pub(crate) const MIN_CUT_BYTES: usize = 384;

/// Split `text` into parts of at most [`PART_BYTES`] UTF-8 bytes each, in order. A part of
/// only whitespace is dropped; a text of only whitespace is refused.
pub(crate) fn split_text(text: &str) -> Result<Vec<String>> {
    Ok(split_ranges(text)?
        .into_iter()
        .map(|(start, end)| text[start..end].to_owned())
        .collect())
}

/// The parts of `text` as byte ranges, in order, whitespace-only parts already dropped. Used
/// where the unsent remainder of a partly sent text matters (group sends).
pub(crate) fn split_ranges(text: &str) -> Result<Vec<(usize, usize)>> {
    ensure!(
        !text.is_empty() && text.len() <= MAX_LONG_TEXT_BYTES,
        "message must contain 1 to {MAX_LONG_TEXT_BYTES} UTF-8 bytes"
    );
    if text.len() <= PART_BYTES {
        return Ok(vec![(0, text.len())]);
    }
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut start = 0;
    while bytes.len() - start > PART_BYTES {
        let window_end = floor_boundary(bytes, start + PART_BYTES);
        let (part_end, next) = choose_cut(text, start, window_end);
        ranges.push((start, part_end));
        start = next;
    }
    // A cut can consume a trailing line end exactly to the end of the text; then there is no
    // final part (and never an empty one).
    if start < bytes.len() {
        ranges.push((start, bytes.len()));
    }
    // Never send a part of only whitespace.
    ranges.retain(|&(part_start, part_end)| !text[part_start..part_end].trim().is_empty());
    ensure!(
        !ranges.is_empty(),
        "message must contain 1 to {MAX_LONG_TEXT_BYTES} UTF-8 bytes"
    );
    Ok(ranges)
}

/// How many parts `text` goes as, without building them (the Android counter mirrors this).
#[cfg(test)]
pub(crate) fn part_count(text: &str) -> Result<usize> {
    Ok(split_text(text)?.len())
}

/// The cut for a full window `start..window_end` (which is not the end of the text):
/// `(part end, next part start)`. The two differ only for the dropped line end or space.
fn choose_cut(text: &str, start: usize, window_end: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let window = &bytes[start..window_end];
    if let Some(relative) = window.iter().rposition(|byte| *byte == b'\n')
        && relative >= MIN_CUT_BYTES
    {
        let newline = start + relative;
        let mut part_end = newline;
        if part_end > start && bytes[part_end - 1] == b'\r' {
            part_end -= 1;
        }
        if part_end > start {
            return (part_end, newline + 1);
        }
    }
    if let Some(relative) = window.iter().rposition(|byte| *byte == b' ')
        && relative >= MIN_CUT_BYTES
    {
        let space = start + relative;
        if space > start {
            return (space, space + 1);
        }
    }
    boundary_cut(text, start, window_end)
}

/// The largest character boundary at or before `end`.
fn floor_boundary(bytes: &[u8], end: usize) -> usize {
    let mut boundary = end.min(bytes.len());
    while boundary > 0 && boundary < bytes.len() && bytes[boundary] & 0xC0 == 0x80 {
        boundary -= 1;
    }
    boundary
}

/// Move a character-boundary cut back out of a combined character or emoji sequence: while the
/// cut would leave a continuation (a combining mark, a variation selector, a skin tone, a joiner
/// or the second half of a flag) to start the next part, or would strand a joiner, a virama or a
/// CR at the end of this part, cut before the whole cluster instead. If the cluster starting at
/// `start` alone fills the window, the original cut stands (inside that one cluster).
fn boundary_cut(text: &str, start: usize, cut: usize) -> (usize, usize) {
    let mut at = cut;
    loop {
        if at <= start {
            return (cut, cut);
        }
        let (previous, previous_start) = previous_char(text, at);
        let first = text[at..].chars().next();
        // A CRLF pair straddling the window: the part ends before the pair and the pair is
        // dropped whole, as a line-end cut drops it.
        if previous == '\r' && first == Some('\n') {
            return (previous_start, at + 1);
        }
        let previous_code = previous as u32;
        let back = first.is_some_and(|ch| is_continuation(ch as u32))
            || previous == '\u{200D}'
            || is_virama(previous_code)
            || (is_regional_indicator(previous_code)
                && trailing_regionals(text, start, at) % 2 == 1);
        if !back {
            break;
        }
        at = previous_start;
    }
    // `at` reached `start` only by the loop ending there, which the guard above turns back
    // into the plain character cut; a cut below `start` cannot happen.
    if at <= start { (cut, cut) } else { (at, at) }
}

fn previous_char(text: &str, at: usize) -> (char, usize) {
    let bytes = text.as_bytes();
    let mut start = at - 1;
    while start > 0 && bytes[start] & 0xC0 == 0x80 {
        start -= 1;
    }
    (text[start..at].chars().next().unwrap_or('\0'), start)
}

fn trailing_regionals(text: &str, from: usize, to: usize) -> usize {
    let mut count = 0;
    let mut at = to;
    while at > from {
        let (ch, start) = previous_char(text, at);
        if !is_regional_indicator(ch as u32) {
            break;
        }
        count += 1;
        at = start;
    }
    count
}

fn is_regional_indicator(code: u32) -> bool {
    (0x1F1E6..=0x1F1FF).contains(&code)
}

/// A code point that continues the previous character's cluster: combining marks, variation
/// selectors, enclosing marks (including the keycap), skin tones, joiners, tag characters, and
/// the dependent signs of the Indic blocks (their low byte is 0x3A..0x4F, from the vowel signs
/// through the virama at 0x4D). An approximation without a grapheme library; the Android mirror
/// uses the same table.
fn is_continuation(code: u32) -> bool {
    matches!(code,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2
        | 0x05C4..=0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED | 0x0711 | 0x0730..=0x074A
        | 0x07A6..=0x07B0 | 0x07EB..=0x07F3 | 0x0816..=0x0819 | 0x081B..=0x0823
        | 0x0825..=0x0827 | 0x0829..=0x082D | 0x0859..=0x085B | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC
        | 0x0EC8..=0x0ECE | 0x1F3FB..=0x1F3FF | 0xE0100..=0xE01EF | 0xE0020..=0xE007F)
        || code == 0x200C
        || code == 0x200D
        || ((0x0900..=0x0DFF).contains(&code) && (0x3A..=0x4F).contains(&(code & 0x7F)))
}

/// An Indic virama: the next character belongs to the same conjunct. The viramas of the
/// Devanagari-to-Malayalam blocks all end in low byte 0x4D; two more are listed by name.
fn is_virama(code: u32) -> bool {
    ((0x0900..=0x0DFF).contains(&code) && code & 0x7F == 0x4D)
        || code == 0x0DCA
        || code == 0x17D1
        || code == 0x17D3
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn joined(parts: &[String], between: &str) -> String {
        parts.join(between)
    }

    #[test]
    fn short_texts_stay_one_part_and_limits_hold() {
        assert_eq!(split_text("hello").unwrap(), ["hello"]);
        let exact = "a".repeat(512);
        assert_eq!(split_text(&exact).unwrap(), [exact]);
        assert_eq!(part_count(&"a".repeat(513)).unwrap(), 2);
        let longest = "a".repeat(4000);
        let parts = split_text(&longest).unwrap();
        assert_eq!(parts.len(), 8);
        assert!(parts.iter().all(|part| part.len() <= 512));
        assert_eq!(joined(&parts, ""), longest);
        assert!(split_text(&"a".repeat(4001)).is_err());
        assert!(split_text("").is_err());
    }

    #[test]
    fn a_long_word_without_spaces_cuts_at_character_boundaries() {
        let text = "a".repeat(4000);
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 512);
        assert_eq!(parts[7].len(), 4000 - 7 * 512);
        assert_eq!(joined(&parts, ""), text);
        // Multibyte characters are never cut in half.
        let text = "é".repeat(600); // 1,200 bytes
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 512);
        assert_eq!(joined(&parts, ""), text);
        assert_eq!(part_count(&text).unwrap(), 3);
    }

    #[test]
    fn spaces_are_the_cut_and_only_the_cut_space_is_dropped() {
        let text = "word ".repeat(300).trim_end().to_owned(); // 1,499 bytes, single spaces
        let parts = split_text(&text).unwrap();
        assert!(parts.len() > 1);
        assert!(
            parts
                .iter()
                .all(|part| !part.is_empty() && part.len() <= 512)
        );
        assert_eq!(joined(&parts, " "), text);
        // Double spaces: only the one space at each cut goes.
        let text = "a  ".repeat(300).trim_end().to_owned();
        let parts = split_text(&text).unwrap();
        assert_eq!(joined(&parts, " "), text);
    }

    #[test]
    fn only_spaces_are_refused_and_a_whitespace_only_part_is_never_sent() {
        // A text of only whitespace stays refused, as the composer refuses it.
        assert!(split_text(&" ".repeat(4000)).is_err());
        assert!(split_text(&"\n".repeat(600)).is_err());
        // A whitespace-only run between content is dropped whole, never sent as a part.
        let text = format!(
            "{}\n{}\n{}",
            "a".repeat(400),
            " ".repeat(450),
            "b".repeat(400)
        );
        let parts = split_text(&text).unwrap();
        assert_eq!(
            parts.iter().map(String::len).collect::<Vec<_>>(),
            [400, 400]
        );
        assert!(parts.iter().all(|part| !part.trim().is_empty()));
    }

    #[test]
    fn line_ends_are_the_cut_and_only_that_line_end_is_dropped() {
        let text = (0..200)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let parts = split_text(&text).unwrap();
        assert!(parts.len() > 2);
        assert_eq!(joined(&parts, "\n"), text);
        // A CRLF pair is dropped whole and never straddles a cut.
        let text = format!("{}\r\n{}", "a".repeat(510), "b".repeat(100));
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 510);
        assert!(parts.iter().all(|part| !part.ends_with('\r')));
        assert_eq!(joined(&parts, "\r\n"), text);
        let text = format!("{}\r\n{}", "a".repeat(511), "b".repeat(100));
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 511);
        assert!(parts.iter().all(|part| !part.ends_with('\r')));
        assert_eq!(joined(&parts, "\r\n"), text);
    }

    #[test]
    fn a_combining_mark_stays_with_its_letter() {
        // "e" + combining acute, 3 bytes a pair: a plain 512 cut lands right after an "e".
        let text = "e\u{301}".repeat(200); // 600 bytes
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 510);
        assert!(parts[0].ends_with('\u{301}'));
        assert_eq!(joined(&parts, ""), text);
    }

    #[test]
    fn hindi_conjuncts_are_not_torn_apart() {
        // क + virama + ष (9 bytes): a plain 512 cut lands between the virama and ष.
        let text = "क\u{94d}ष".repeat(100); // 900 bytes
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 504);
        assert!(parts[0].ends_with('ष'));
        assert_eq!(joined(&parts, ""), text);
    }

    #[test]
    fn emoji_sequences_are_not_torn_apart_when_avoidable() {
        // A family joined by ZWJ (25 bytes): a plain 512 cut lands inside the 22nd family.
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let text = family.repeat(30);
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 500);
        assert_eq!(joined(&parts, ""), text);
        // A skin tone stays with its hand: the cut backs off to before the hand.
        let text = format!("🌍{}", "👍🏽".repeat(80));
        let parts = split_text(&text).unwrap();
        assert!(!parts[0].ends_with('👍'));
        assert_eq!(parts[0].len(), 508);
        assert_eq!(joined(&parts, ""), text);
        // A flag (two regional indicators) is not split between its halves.
        let text = format!("x{}", "🇮🇳".repeat(100));
        let parts = split_text(&text).unwrap();
        assert_eq!(parts[0].len(), 505);
        assert_eq!(joined(&parts, ""), text);
    }

    /// The shared fixtures: the same file the Android composer test reads, so the two split
    /// rules cannot drift apart. Each case pins the exact byte length of every part.
    #[test]
    fn the_shared_fixture_cases_match_exactly() {
        let file: Value = serde_json::from_str(include_str!("text_split_cases.json")).unwrap();
        for case in file["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let text = case["text"].as_str().unwrap();
            let expected: Vec<usize> = case["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|part| part.as_u64().unwrap() as usize)
                .collect();
            let parts = split_text(text).unwrap_or_else(|error| panic!("{name}: {error}"));
            let lengths: Vec<usize> = parts.iter().map(String::len).collect();
            assert_eq!(lengths, expected, "case {name}");
            assert!(
                parts.iter().all(|part| !part.trim().is_empty()),
                "case {name}"
            );
        }
    }

    /// 20,000 generated texts (token soup, random lines, random words): never more than 9
    /// parts for 4,000 bytes, every part within the limit and never only whitespace. The
    /// generator is a fixed-seed LCG, so the run is reproducible.
    #[test]
    fn fuzz_twenty_thousand_texts_never_exceed_nine_parts() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 = self
                    .0
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                self.0 >> 11
            }
            fn below(&mut self, bound: usize) -> usize {
                (self.next() % bound as u64) as usize
            }
        }
        const TOKENS: [&str; 16] = [
            "a",
            "bb",
            "ccc",
            " ",
            "\n",
            "\r\n",
            "🌱",
            "👍🏽",
            "क\u{94d}ष",
            "e\u{301}",
            "é",
            "🇮🇳",
            "word",
            "  ",
            "\n\n",
            "delta",
        ];
        let mut rng = Rng(0x5eed_1234_5678_9abc);
        let mut widest = 0;
        for case in 0..20_000usize {
            let target = 513 + rng.below(4000 - 512);
            let mut text = String::new();
            match case % 3 {
                0 => {
                    while text.len() < target {
                        let piece = TOKENS[rng.below(TOKENS.len())];
                        if text.len() + piece.len() > MAX_LONG_TEXT_BYTES {
                            break;
                        }
                        text.push_str(piece);
                    }
                }
                1 => {
                    while text.len() < target {
                        let line_len = rng.below(601);
                        let ch = if rng.below(4) == 0 { "é" } else { "a" };
                        let line = ch.repeat(line_len);
                        if text.len() + line.len() + 1 > MAX_LONG_TEXT_BYTES {
                            break;
                        }
                        text.push_str(&line);
                        text.push('\n');
                    }
                }
                _ => {
                    while text.len() < target {
                        let word_len = 1 + rng.below(20);
                        let word = "w".repeat(word_len);
                        let sep = if rng.below(3) == 0 { "\n" } else { " " };
                        if text.len() + word.len() + sep.len() > MAX_LONG_TEXT_BYTES {
                            break;
                        }
                        text.push_str(&word);
                        text.push_str(sep);
                    }
                }
            }
            if text.trim().is_empty() {
                assert!(
                    split_text(&text).is_err(),
                    "case {case}: all-whitespace refused"
                );
                continue;
            }
            let parts = split_text(&text).unwrap_or_else(|error| panic!("case {case}: {error}"));
            widest = widest.max(parts.len());
            assert!(
                parts.len() <= 9,
                "case {case}: {} parts from {} bytes",
                parts.len(),
                text.len()
            );
            assert!(
                parts.iter().all(|part| !part.is_empty()
                    && part.len() <= PART_BYTES
                    && !part.trim().is_empty()),
                "case {case}: every part whole, in limit and not only whitespace"
            );
        }
        assert!(
            widest >= 7,
            "the fuzz really reaches long texts (widest {widest})"
        );
    }
}

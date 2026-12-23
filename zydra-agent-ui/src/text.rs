// SPDX-License-Identifier: AGPL-3.0-only
//! Agent text made safe to draw: every control character, bidi control and
//! zero-width character becomes something you can see, so a reply can't
//! move the cursor, set the clipboard (OSC 52), open a link (OSC 8) or
//! reorder a line. Window text sent to an agent is cleaned the other way:
//! escape sequences go, the text stays.

/// Characters that reorder or hide text, shown by name.
const NAMED: &[(char, &str)] = &[
    ('\u{200B}', "ZWSP"),
    ('\u{200C}', "ZWNJ"),
    ('\u{200D}', "ZWJ"),
    ('\u{200E}', "LRM"),
    ('\u{200F}', "RLM"),
    ('\u{061C}', "ALM"),
    ('\u{202A}', "LRE"),
    ('\u{202B}', "RLE"),
    ('\u{202C}', "PDF"),
    ('\u{202D}', "LRO"),
    ('\u{202E}', "RLO"),
    ('\u{2066}', "LRI"),
    ('\u{2067}', "RLI"),
    ('\u{2068}', "FSI"),
    ('\u{2069}', "PDI"),
    ('\u{2060}', "WJ"),
    ('\u{FEFF}', "BOM"),
];

/// A character that shows as nothing and isn't in [`NAMED`]: soft hyphens,
/// fillers, line and paragraph separators, invisible operators, the tag
/// characters that spell hidden ASCII. A variation selector counts unless it
/// follows a character that has variants (an emoji, a digit's keycap).
fn unseen(char: char, last: char) -> bool {
    let selector = |char: char| ('\u{FE00}'..='\u{FE0F}').contains(&char);
    if selector(char) {
        return selector(last) || last.is_ascii() && !matches!(last, '0'..='9' | '#' | '*');
    }
    matches!(
        char,
        '\u{AD}' | '\u{34F}' | '\u{115F}'..='\u{1160}' | '\u{17B4}'..='\u{17B5}' | '\u{180B}'..='\u{180F}' | '\u{2028}'..='\u{2029}' | '\u{2061}'..='\u{2065}' | '\u{206A}'..='\u{206F}' | '\u{3164}' | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// `text` with nothing a terminal would act on: C0 controls but newline
/// and tab as their Control Pictures (ESC is ␛), DEL as ␡, C1 controls as
/// `<U+0085>`, bidi and zero-width characters as `<RLO>`, and
/// any other character that shows as nothing by its number (`<U+00AD>`), so
/// what is asked or run never has a part you can't see.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = '\n';
    for char in text.chars() {
        match char {
            '\n' | '\t' => out.push(char),
            '\u{0}'..='\u{1F}' => out.push(char::from_u32(0x2400 + char as u32).unwrap_or('\u{FFFD}')),
            '\u{7F}' => out.push('\u{2421}'),
            '\u{80}'..='\u{9F}' => out.push_str(&format!("<U+{:04X}>", char as u32)),
            _ if unseen(char, last) => out.push_str(&format!("<U+{:04X}>", char as u32)),
            _ => match NAMED.iter().find(|(named, _)| *named == char) {
                Some((_, name)) => {
                    out.push('<');
                    out.push_str(name);
                    out.push('>');
                }
                None => out.push(char),
            },
        }
        last = char;
    }
    out
}

/// [`visible`], with what looks like a space and is none a shell would split
/// at (no-break and typographic spaces, the empty Braille pattern) by its
/// number too: for what you are asked to allow, not for prose.
pub fn exact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for char in visible(text).chars() {
        match char {
            '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{2800}' => out.push_str(&format!("<U+{:04X}>", char as u32)),
            _ => out.push(char),
        }
    }
    out
}

/// At most `limit` bytes of `text`, cut at a character boundary.
pub fn cap(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// At most about `limit` bytes of `text`; one cut there says how many bytes
/// it left out, so a cut text never reads as the whole one.
pub fn cut(text: &str, limit: usize) -> String {
    let kept = cap(text, limit);
    if kept.len() == text.len() { text.to_owned() } else { format!("{kept}\u{2026} ({} more bytes not shown)", text.len() - kept.len()) }
}

/// Terminal text as data for an agent: escape sequences (CSI, OSC, DCS and
/// the rest) removed, other controls but newline and tab removed, bidi and
/// zero-width characters removed, trailing spaces trimmed per line.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '\u{1B}' => match chars.next() {
                // CSI: parameters and intermediates, then one final byte.
                Some('[') => {
                    while let Some(&next) = chars.peek() {
                        chars.next();
                        if ('\u{40}'..='\u{7E}').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC, DCS, SOS, PM, APC: up to BEL or ST.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' || (next == '\u{1B}' && chars.peek() == Some(&'\\')) {
                            if next == '\u{1B}' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\t' => out.push(char),
            '\u{0}'..='\u{1F}' | '\u{7F}'..='\u{9F}' => {}
            _ if NAMED.iter().any(|(named, _)| *named == char) || unseen(char, '\u{2600}') => {}
            _ => out.push(char),
        }
    }
    let mut trimmed = String::with_capacity(out.len());
    for (index, line) in out.split('\n').enumerate() {
        if index > 0 {
            trimmed.push('\n');
        }
        trimmed.push_str(line.trim_end());
    }
    trimmed
}

/// The size in words: "2.1 MB".
pub fn size_words(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.1} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

/// `name` as a plain file name: no folders, no control or bidi
/// characters, no leading dots, at most 200 bytes; "download" when nothing
/// is left.
pub fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = base
        .chars()
        .filter(|char| !char.is_control() && !matches!(char, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
        .collect();
    clean = clean.trim_start_matches('.').trim().to_owned();
    while clean.len() > 200 {
        clean.pop();
    }
    if clean.is_empty() { "download".into() } else { clean }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_a_path_or_controls_becomes_a_plain_name() {
        assert_eq!(clean_name("../../.bashrc"), "bashrc");
        assert_eq!(clean_name("a\u{1B}[2J\u{202E}fdp.exe"), "a[2Jfdp.exe");
        assert_eq!(clean_name("C:\\Users\\x\\report.pdf"), "report.pdf");
        assert_eq!(clean_name("..."), "download");
    }

    #[test]
    fn agent_text_with_escapes_and_bidi_shows_as_visible_characters() {
        let hostile = "a\u{1B}]8;;https://evil\u{7}link\u{1B}]8;;\u{7} \u{1B}]52;c;cm0gLXJm\u{7} \u{1B}[2J b\u{202E}gnp.exe\u{200B}\u{9B}31m\r";
        let shown = visible(hostile);
        for char in shown.chars() {
            assert!(char == '\n' || char == '\t' || !char.is_control(), "{char:?} in {shown:?}");
        }
        assert!(shown.contains("\u{241B}]8;;https://evil\u{2407}link"), "{shown}");
        assert!(shown.contains("\u{241B}]52;c;cm0gLXJm\u{2407}"), "{shown}");
        assert!(shown.contains("\u{241B}[2J"), "{shown}");
        assert!(shown.contains("b<RLO>gnp.exe<ZWSP><U+009B>31m\u{240D}"), "{shown}");
        assert_eq!(visible("line one\n\tline two"), "line one\n\tline two");
    }

    #[test]
    fn window_text_loses_its_escape_sequences_but_keeps_its_words() {
        let screen = "\u{1B}[1;31merror[E0308]\u{1B}[0m: mismatched types   \n\u{1B}]0;title\u{7}  --> src/main.rs:4:5\u{1B}]8;;file:///x\u{1B}\\x\u{1B}]8;;\u{1B}\\\r\n\u{202E}ok\u{200D}";
        assert_eq!(plain(screen), "error[E0308]: mismatched types\n  --> src/main.rs:4:5x\nok");
    }

    #[test]
    fn a_character_that_shows_as_nothing_shows_by_its_number() {
        // "rm" hidden in tag characters, a soft hyphen, a filler, a line
        // separator, a selector on a letter; an emoji keeps its own.
        assert_eq!(visible("ls\u{E0072}\u{E006D} a\u{AD}b\u{3164}\u{2028}c\u{FE0F} \u{26A0}\u{FE0F} 1\u{FE0F}\u{20E3}"), "ls<U+E0072><U+E006D> a<U+00AD>b<U+3164><U+2028>c<U+FE0F> \u{26A0}\u{FE0F} 1\u{FE0F}\u{20E3}");
        assert_eq!(visible(&visible("\u{202E}a\u{AD}")), visible("\u{202E}a\u{AD}"), "once is enough");
        assert_eq!(plain("a\u{E0072}\u{AD}b"), "ab");
    }

    #[test]
    fn a_cap_never_splits_a_character() {
        assert_eq!(cap("héllo", 2), "h");
        assert_eq!(cap("héllo", 3), "hé");
        assert_eq!(cap("hi", 9), "hi");
    }

    #[test]
    fn a_cut_text_says_how_much_is_missing() {
        assert_eq!(cut("hi", 2), "hi");
        assert_eq!(exact("rm\u{A0}-rf \u{2800}x\u{202F}\u{2007}"), "rm<U+00A0>-rf <U+2800>x<U+202F><U+2007>");
        assert_eq!(visible("5\u{202F}000"), "5\u{202F}000", "prose keeps them");
        assert_eq!(cut("h\u{e9}llo", 2), "h\u{2026} (5 more bytes not shown)");
    }

    #[test]
    fn a_size_reads_in_words() {
        assert_eq!(size_words(2_100_000), "2.1 MB");
        assert_eq!(size_words(512), "512 bytes");
    }
}

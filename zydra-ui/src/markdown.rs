// SPDX-License-Identifier: AGPL-3.0-only
//! Markdown as an agent writes it, to widgets: headings, paragraphs,
//! lists that hang, fenced code in syntax colours, quotes, rules, pipe
//! tables, and inline code, bold, italic and links. The text must already
//! have been made visible (`zydra_agent_ui::text::visible`); nothing here
//! acts on it. Links show underlined, with their address when their text
//! reads as another one; nothing opens them from here.
//!
//! [`parse`] splits a text into [`Block`]s and [`block`] lowers one block
//! to a widget: the one place a new kind of block joins.


use crate::layout::*;
use crate::parts::{self, Column, Cx};
use crate::surface::St;
use crate::syntax::{self, Lang, Lexer};
use crate::theme::Theme;
use crate::state::UiState;

/// A block of a Markdown text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading(u8, String),
    Para(String),
    /// A list item: its depth, its mark (`•` or `3.`) and its text.
    Item { depth: u8, mark: String, text: String },
    /// A fenced block: its language (maybe empty) and its lines; `open`
    /// while its closing fence hasn't come (a streaming answer).
    Code { lang: String, lines: Vec<String>, open: bool },
    Quote(String),
    Rule,
    Table { head: Vec<String>, rows: Vec<Vec<String>> },
    /// A blank line between blocks.
    Gap,
    /// `![caption](src)` alone on its line (`crate::rich`).
    Media(crate::rich::MediaRef),
    /// A closed ```chart block whose lines are all `label: number`.
    Chart(Vec<String>),
    /// A closed ```diff block: a unified diff.
    Diff(Vec<String>),
}

fn cells(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|cell| cell.trim().to_owned()).collect()
}

fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3 && (t.chars().all(|c| c == '-' || c == ' ') || t.chars().all(|c| c == '*' || c == ' ') || t.chars().all(|c| c == '_' || c == ' ')) && t.chars().filter(|c| *c != ' ').count() >= 3
}

/// A list item's depth, mark and text, if `line` is one.
fn item(line: &str) -> Option<(u8, String, String)> {
    let indent = line.len() - line.trim_start().len();
    let rest = line.trim_start();
    let depth = u8::try_from(indent / 2).unwrap_or(u8::MAX).min(4);
    for bullet in ["- ", "* ", "+ "] {
        if let Some(text) = rest.strip_prefix(bullet) {
            let (mark, text) = match text.strip_prefix("[ ] ").map(|t| ("\u{2610}", t)).or_else(|| text.strip_prefix("[x] ").map(|t| ("\u{2611}", t))) {
                Some((mark, text)) => (mark, text),
                None => ("\u{2022}", text),
            };
            return Some((depth, mark.to_owned(), text.to_owned()));
        }
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && digits < 4 && rest[digits..].starts_with(". ") {
        return Some((depth, rest[..=digits].to_owned(), rest[digits + 2..].to_owned()));
    }
    None
}

/// `src` as blocks.
pub fn parse(src: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut at = 0;
    let gap = |out: &mut Vec<Block>| {
        if !matches!(out.last(), None | Some(Block::Gap)) {
            out.push(Block::Gap);
        }
    };
    while at < lines.len() {
        let line = lines[at];
        let trimmed = line.trim_start();
        if let Some(lang) = trimmed.strip_prefix("```").or_else(|| trimmed.strip_prefix("~~~")) {
            let fence = &trimmed[..3];
            let mut body = Vec::new();
            at += 1;
            let mut open = true;
            while at < lines.len() {
                if lines[at].trim_start().starts_with(fence) {
                    open = false;
                    at += 1;
                    break;
                }
                body.push(lines[at].to_owned());
                at += 1;
            }
            let lang = lang.trim();
            out.push(match lang.to_ascii_lowercase().as_str() {
                "chart" if !open && crate::rich::chart(&body).is_some() => Block::Chart(body),
                "diff" | "patch" if !open => Block::Diff(body),
                _ => Block::Code { lang: lang.to_owned(), lines: body, open },
            });
            continue;
        }
        if trimmed.is_empty() {
            gap(&mut out);
            at += 1;
            continue;
        }
        if let Some(media) = crate::rich::media_line(line) {
            out.push(Block::Media(media));
            at += 1;
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            out.push(Block::Heading(hashes as u8, trimmed[hashes..].trim().trim_end_matches('#').trim().to_owned()));
            at += 1;
            continue;
        }
        if is_rule(line) {
            out.push(Block::Rule);
            at += 1;
            continue;
        }
        if trimmed.starts_with('|') && lines.get(at + 1).is_some_and(|next| next.trim_start().starts_with('|') && next.contains("--")) {
            let head = cells(line);
            at += 2;
            let mut rows = Vec::new();
            while at < lines.len() && lines[at].trim_start().starts_with('|') {
                rows.push(cells(lines[at]));
                at += 1;
            }
            out.push(Block::Table { head, rows });
            continue;
        }
        if let Some(quote) = trimmed.strip_prefix('>') {
            let mut text = quote.trim().to_owned();
            at += 1;
            while at < lines.len() && let Some(more) = lines[at].trim_start().strip_prefix('>') {
                text.push(' ');
                text.push_str(more.trim());
                at += 1;
            }
            out.push(Block::Quote(text));
            continue;
        }
        if let Some((depth, mark, text)) = item(line) {
            let mut text = text;
            at += 1;
            // A wrapped item goes on in indented lines.
            while at < lines.len() && !lines[at].trim().is_empty() && lines[at].starts_with("  ") && item(lines[at]).is_none() && !lines[at].trim_start().starts_with("```") {
                text.push(' ');
                text.push_str(lines[at].trim());
                at += 1;
            }
            out.push(Block::Item { depth, mark, text });
            continue;
        }
        let mut text = trimmed.to_owned();
        at += 1;
        while at < lines.len() {
            let next = lines[at];
            let t = next.trim_start();
            if t.is_empty() || t.starts_with("```") || t.starts_with('#') || t.starts_with('>') || t.starts_with('|') || item(next).is_some() || is_rule(next) || crate::rich::media_line(next).is_some() {
                break;
            }
            text.push(' ');
            text.push_str(t);
            at += 1;
        }
        out.push(Block::Para(text));
    }
    while matches!(out.last(), Some(Block::Gap)) {
        out.pop();
    }
    out
}

/// Inline Markdown in `base`: `code`, **bold**, *italic* and _italic_,
/// [links](url) (the text shown underlined; the address too when the text
/// reads as a different one, [`misleads`]), and
/// `:icon:`s of `crate::rich::ICONS` in their meaning's colour.
pub fn inline(t: &Theme, text: &str, base: St) -> Vec<Span> {
    crate::rich::recolor(t, marks(t, &crate::rich::with_icons(text), base))
}

/// Whether a link's text reads as an address that isn't where it goes:
/// `[https://good.example](https://evil.example)`. The name of the file it
/// goes to (`[main.rs](https://host/src/main.rs)`) is no address.
fn misleads(text: &str, address: &str) -> bool {
    /// The address without its scheme, `www.` and a last `/`.
    fn bare(address: &str) -> &str {
        let address = address.split_whitespace().next().unwrap_or("").trim_start_matches('<').trim_end_matches('>');
        let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
        rest.strip_prefix("www.").unwrap_or(rest).trim_end_matches('/')
    }
    let text = text.trim_matches(|char: char| char.is_whitespace() || matches!(char, '`' | '*' | '_' | '"' | '\''));
    let scheme = text.contains("://");
    let host = text.split(['/', '?', '#']).next().unwrap_or("");
    let named = text.starts_with("www.") || !text.contains(char::is_whitespace) && host.rsplit_once('.').is_some_and(|(name, end)| !name.is_empty() && end.chars().count() >= 2 && end.chars().all(char::is_alphabetic));
    if !scheme && (!named || !address.contains("://") || bare(address).rsplit('/').next() == Some(text)) {
        return false;
    }
    !bare(text).eq_ignore_ascii_case(bare(address))
}

fn marks(t: &Theme, text: &str, base: St) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let push = |out: &mut Vec<Span>, text: &str, st: St| match out.last_mut() {
        Some((last, s)) if *s == st => last.push_str(text),
        _ => out.push((text.to_owned(), st)),
    };
    // A mark with no closing one has none further on either.
    let mut open: Vec<&str> = Vec::new();
    let mut find = |body: &str, mark: &'static str| -> Option<usize> {
        if open.contains(&mark) {
            return None;
        }
        let found = body.find(mark);
        if found.is_none() {
            open.push(mark);
        }
        found
    };
    let mut rest = text;
    while !rest.is_empty() {
        let next = rest.find(['`', '*', '_', '[']).unwrap_or(rest.len());
        if next > 0 {
            push(&mut out, &rest[..next], base);
            rest = &rest[next..];
            continue;
        }
        let word_start = |s: &str| s.chars().next().is_some_and(|c| !c.is_whitespace());
        if let Some(body) = rest.strip_prefix('`')
            && let Some(end) = find(body, "`")
        {
            push(&mut out, &body[..end], St { fg: Some(t.accent), ..base });
            rest = &body[end + 1..];
        } else if let Some(body) = rest.strip_prefix("**").or_else(|| rest.strip_prefix("__"))
            && word_start(body)
            && let Some(end) = find(body, if rest.starts_with('*') { "**" } else { "__" })
        {
            for (text, st) in inline(t, &body[..end], St { bold: true, ..base }) {
                push(&mut out, &text, st);
            }
            rest = &body[end + 2..];
        } else if let Some(body) = rest.strip_prefix('*').or_else(|| rest.strip_prefix('_'))
            && word_start(body)
            && let Some(end) = find(body, if rest.starts_with('*') { "*" } else { "_" })
            && end > 0
        {
            push(&mut out, &body[..end], St { italic: true, ..base });
            rest = &body[end + 1..];
        } else if let Some(body) = rest.strip_prefix('[')
            && let Some(end) = find(body, "](")
            && let Some(close) = find(&body[end..], ")")
        {
            push(&mut out, &body[..end], St { fg: Some(t.accent), underline: true, ..base });
            let address = body[end + 2..end + close].trim();
            if misleads(&body[..end], address) {
                push(&mut out, " (", base);
                push(&mut out, address, St { fg: Some(t.warning), ..base });
                push(&mut out, ")", base);
            }
            rest = &body[end + close + 1..];
        } else {
            let c = rest.chars().next().expect("not empty");
            push(&mut out, &rest[..c.len_utf8()], base);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// Lines of a fenced block that show; the rest is counted.
const CODE_LINES: usize = 5000;
/// Columns of a table that show: each takes three at the least.
const TABLE_COLUMNS: usize = 64;

/// A fenced block: sunk into the panel, its language on top, the lines in
/// syntax colours, cut at the edge (not wrapped).
pub fn code<'a>(t: &Theme, lang: &str, lines: &[String]) -> El<'a> {
    let mut lexer = Lang::of(lang).map(Lexer::new);
    let mut rows: Vec<Vec<Span>> = lines
        .iter()
        .take(CODE_LINES)
        .map(|line| match lexer.as_mut() {
            Some(lexer) => lexer.line(line).into_iter().map(|(range, tok)| (line[range].to_owned(), syntax::style(t, tok))).collect(),
            None => vec![(line.clone(), St::fg(t.text))],
        })
        .collect();
    if lines.len() > CODE_LINES {
        rows.push(vec![sp(format!("\u{2026} {} more lines", lines.len() - CODE_LINES), St::fg(t.muted).italic())]);
    }
    let head = line(vec![sp(if lang.is_empty() { "text" } else { lang }, St::fg(t.muted))]);
    frame(col(vec![auto(head), auto(text(rows, Wrap::Elide))])).bg(t.sunken).pad(0, 1, 0, 1).el()
}

/// One block as a widget. A new kind of block (a picture, a video) joins
/// here.
pub fn block<'a>(t: &Theme, b: &Block) -> El<'a> {
    let base = St::fg(t.text);
    match b {
        Block::Heading(level, text) => {
            let st = if *level <= 2 { base.bold() } else { St { fg: Some(t.muted), ..base.bold() } };
            para(inline(t, text, st))
        }
        Block::Para(text) => para(inline(t, text, base)),
        Block::Item { depth, mark, text } => {
            let indent = u16::from(*depth) * 2;
            let mark_st = if mark.ends_with('.') { St::fg(t.muted) } else { St::fg(t.accent) };
            let mut spans = vec![sp(" ".repeat(usize::from(indent)), base), sp(format!("{mark} "), mark_st)];
            spans.extend(inline(t, text, base));
            hanging(spans, indent + crate::layout::tw(mark) + 1)
        }
        Block::Code { lang, lines, .. } => code(t, lang, lines),
        Block::Quote(text) => frame(para(inline(t, text, St::fg(t.muted).italic()))).border(Border::Edge(t.faint, "\u{2502}")).pad(0, 0, 0, 1).el(),
        Block::Rule => {
            struct Rule(crate::Rgb);
            impl W for Rule {
                fn height(&self, _: u16) -> u32 {
                    1
                }
                fn paint(&self, s: &mut crate::Surface, r: crate::Rect) {
                    s.put(r.x, r.y, &"\u{2500}".repeat(usize::from(r.w)), St::fg(self.0), r.w);
                }
            }
            Box::new(Rule(t.hairline))
        }
        Block::Table { head, rows } => {
            let ui = UiState::default();
            let cx = Cx { t, ui: &ui };
            let wide = head.len() > TABLE_COLUMNS;
            let head = &head[..head.len().min(TABLE_COLUMNS)];
            let mut columns: Vec<Column<'_>> = head.iter().map(|h| Column { head: h, size: Sz::Auto, right: false }).collect();
            if wide {
                columns.push(Column { head: "\u{2026}", size: Sz::Px(1), right: false });
            }
            let rows = rows.iter().map(|cells| (0, (0..head.len()).map(|i| line(inline(t, cells.get(i).map_or("", String::as_str), base))).collect())).collect();
            // Rows here are no controls: no focus, no target.
            strip(parts::table(cx, &columns, rows, None, 0))
        }
        Block::Gap => gap(1),
        Block::Media(media) => crate::rich::media(t, media, None),
        Block::Chart(lines) => match crate::rich::chart(lines) {
            Some(bars) => crate::rich::bars(t, &bars),
            None => code(t, "chart", lines),
        },
        Block::Diff(lines) => {
            let (path, hunks) = crate::rich::unified(lines);
            parts::diff_view(t, &path, std::sync::Arc::new(crate::diff::Diff::new(hunks)), !path.is_empty(), false)
        }
    }
}

/// `el` painted without the targets and focus it declares.
fn strip(el: El<'_>) -> El<'_> {
    struct Inert<'a>(El<'a>);
    impl W for Inert<'_> {
        fn width(&self) -> u16 {
            self.0.width()
        }
        fn height(&self, w: u16) -> u32 {
            self.0.height(w)
        }
        fn paint(&self, s: &mut crate::Surface, r: crate::Rect) {
            let (targets, focus) = (s.targets.len(), s.focus.len());
            self.0.paint(s, r);
            s.targets.truncate(targets);
            s.focus.truncate(focus);
        }
    }
    Box::new(Inert(el))
}

/// A Markdown text as one column of blocks.
pub fn render<'a>(t: &Theme, src: &str) -> El<'a> {
    col(parse(src).iter().map(|b| auto(block(t, b))).collect())
}

/// A Markdown text as one column of blocks, its pictures and videos drawn
/// with what the screen knows of them (`crate::rich::Pictures`).
pub fn render_with<'a>(t: &Theme, src: &str, pictures: &crate::rich::Pictures<'_>) -> El<'a> {
    let blocks = parse(src)
        .iter()
        .map(|b| match b {
            Block::Media(media) => auto(crate::rich::media(t, media, Some(pictures))),
            _ => auto(block(t, b)),
        })
        .collect();
    col(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::kitty;

    #[test]
    fn blocks_come_apart_by_their_marks() {
        let src = "# Fixed\nThe test fails because `add`\nsubtracts.\n\n- one\n  goes on\n  - nested\n1. first\n\n```rust\nfn x() {}\n```\n> said\n\n| a | b |\n|---|---|\n| 1 | 2 |\n---\n```sh\necho streaming";
        let blocks = parse(src);
        assert_eq!(
            blocks,
            [
                Block::Heading(1, "Fixed".into()),
                Block::Para("The test fails because `add` subtracts.".into()),
                Block::Gap,
                Block::Item { depth: 0, mark: "\u{2022}".into(), text: "one goes on".into() },
                Block::Item { depth: 1, mark: "\u{2022}".into(), text: "nested".into() },
                Block::Item { depth: 0, mark: "1.".into(), text: "first".into() },
                Block::Gap,
                Block::Code { lang: "rust".into(), lines: vec!["fn x() {}".into()], open: false },
                Block::Quote("said".into()),
                Block::Gap,
                Block::Table { head: vec!["a".into(), "b".into()], rows: vec![vec!["1".into(), "2".into()]] },
                Block::Rule,
                Block::Code { lang: "sh".into(), lines: vec!["echo streaming".into()], open: true },
            ]
        );
    }

    #[test]
    fn inline_marks_style_their_words_and_drop_the_marks() {
        let t = Theme::new(&kitty(true));
        let spans = inline(&t, "use **bold** and *it* or `code`, see [docs](https://x.y) a*b", St::fg(t.text));
        let text: String = spans.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(text, "use bold and it or code, see docs a*b");
        let style = |word: &str| spans.iter().find(|(s, _)| s == word).map(|(_, st)| *st).unwrap_or_else(|| panic!("{word:?} in {spans:?}"));
        assert!(style("bold").bold && style("it").italic && style("docs").underline);
        assert_eq!(style("code").fg, Some(t.accent));
    }

    #[test]
    fn a_link_that_reads_as_another_address_shows_where_it_goes() {
        let t = Theme::new(&kitty(true));
        let shown = |src: &str| inline(&t, src, St::fg(t.text)).iter().map(|(text, _)| text.as_str()).collect::<String>();
        assert_eq!(shown("[https://good.example](https://evil.example/x)"), "https://good.example (https://evil.example/x)");
        assert_eq!(shown("see [good.example/login](http://evil.example)"), "see good.example/login (http://evil.example)");
        assert_eq!(shown("[**www.good.example**](https://good.example.evil.example)"), "**www.good.example** (https://good.example.evil.example)");
        assert_eq!(shown("[https://good.example](javascript:x)"), "https://good.example (javascript:x)");
        // The same place, words, and a file's own name need no address.
        for same in ["[https://good.example/](https://good.example)", "[good.example](https://www.good.example/)", "[the docs](https://good.example)", "[main.rs](https://git.example/src/main.rs)", "[v1.2](https://good.example)", "[README.md](docs/README.md)"] {
            assert!(!shown(same).contains('('), "{same}: {}", shown(same));
        }
    }

    /// Marks that never close, a table of thousands of columns and a code
    /// block of tens of thousands of lines stay quick to draw.
    #[test]
    fn hostile_markdown_stays_quick() {
        let t = Theme::new(&kitty(true));
        let table = format!("{}\n|--|\n{}", "|a".repeat(20_000), "|b\n".repeat(5000));
        let wide = format!("|{}\n|{}\n{}", format!(" {} |", "h".repeat(2000)).repeat(50), "--|".repeat(50), "| x | y |\n".repeat(400));
        let code = format!("```\n{}```", "x\n".repeat(65_000));
        for (name, src) in [("marks", "[*".repeat(40_000)), ("columns", table), ("wide columns", wide), ("code", code)] {
            let started = std::time::Instant::now();
            let el = render(&t, &src);
            assert!(el.height(50) > 0);
            crate::layout::paint(el.as_ref(), &[], 50, 40, t.text, t.base);
            let took = started.elapsed();
            assert!(took < std::time::Duration::from_secs(3), "{name}: {took:?}");
        }
        let el = render(&t, &format!("```\n{}```", "x\n".repeat(CODE_LINES + 7)));
        let mut s = crate::Surface::new(20, 3, t.text, t.base);
        let h = el.height(20);
        el.paint(&mut s, crate::Rect::new(0, 3 - h as i32, 20, h));
        assert!(s.row_text(2).contains("\u{2026} 7 more lines"), "{:?}", s.row_text(2));
    }

    #[test]
    fn a_list_item_hangs_under_its_text_and_code_is_cut_not_wrapped() {
        let t = Theme::new(&kitty(true));
        let el = render(&t, "- a list item that wraps onto the next row\n\n```rust\nlet long_line_that_does_not_fit = 1;\n```");
        let mut s = crate::Surface::new(20, 8, t.text, t.base);
        let h = el.height(20).min(8) as u16;
        el.paint(&mut s, crate::Rect::new(0, 0, 20, h.into()));
        let rows: Vec<String> = (0..h).map(|y| s.row_text(y).trim_end().to_owned()).collect();
        assert_eq!(&rows[..3], ["\u{2022} a list item that", "  wraps onto the", "  next row"]);
        assert_eq!(rows[4].trim(), "rust");
        assert!(rows[5].ends_with('\u{2026}'), "{rows:?}");
    }

    /// A table's columns are as wide as their content; short of room the
    /// widest gives way first, so a short column stays whole.
    #[test]
    fn a_tables_columns_fit_their_content_and_the_widest_gives_way() {
        let t = Theme::new(&kitty(true));
        let src = "| Crate | Time |\n|---|---|\n| zydra-agent-ui | 2s |\n| zydra | 41s |";
        let shown = |w: u16| {
            let el = render(&t, src);
            let mut s = crate::Surface::new(w, 6, t.text, t.base);
            let h = el.height(w).min(6) as u16;
            el.paint(&mut s, crate::Rect::new(0, 0, w, h.into()));
            (0..h).map(|y| s.row_text(y).trim_end().to_owned()).collect::<Vec<_>>()
        };
        let wide = shown(30);
        assert!(wide.iter().any(|row| row.contains("zydra-agent-ui") && row.contains("2s")), "{wide:?}");
        let narrow = shown(16);
        assert!(narrow.iter().any(|row| row.contains('\u{2026}') && row.ends_with("2s")), "{narrow:?}");
        assert!(narrow.iter().any(|row| row.ends_with("Time")) && narrow.iter().any(|row| row.ends_with("41s")), "{narrow:?}");
    }
}

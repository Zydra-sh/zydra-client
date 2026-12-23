// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use crate::markdown::{self, Block, parse};
use crate::theme::kitty;

fn theme() -> Theme {
    Theme::new(&kitty(true))
}

fn media(caption: &str, src: &str, video: bool) -> Block {
    Block::Media(MediaRef { caption: caption.into(), src: src.into(), video })
}

/// `el` painted `w` wide at its own height: the surface and its rows.
fn painted(el: &El<'_>, w: u16) -> (Surface, Vec<String>) {
    let t = theme();
    let h = el.height(w);
    let mut s = Surface::new(w, h.max(1) as u16, t.text, t.base);
    el.paint(&mut s, Rect::new(0, 0, w, h));
    let rows = (0..h as u16).map(|y| s.row_text(y).trim_end().to_owned()).collect();
    (s, rows)
}

#[test]
fn a_picture_on_its_own_line_is_a_block_of_its_own() {
    let blocks = parse("Here is the plot:\n![Build times](out/plot.png)\nIt got faster.");
    assert_eq!(blocks, [Block::Para("Here is the plot:".into()), media("Build times", "out/plot.png", false), Block::Para("It got faster.".into())]);
    assert_eq!(parse("![demo](~/rec/demo.MP4)"), [media("demo", "~/rec/demo.MP4", true)]);
    assert_eq!(parse("![](https://example.com/a.webm?x=1.png#t)"), [media("", "https://example.com/a.webm?x=1.png#t", true)]);
    assert_eq!(parse("![cat](/tmp/cat.jpeg \"a cat\")"), [media("cat", "/tmp/cat.jpeg", false)]);
    assert!(MediaRef { caption: String::new(), src: "HTTPS://x.org/a.png".into(), video: false }.remote());
}

#[test]
fn media_inside_a_sentence_or_of_an_unknown_kind_stays_text() {
    for text in ["See ![plot](plot.png) for details.", "![notes](notes.txt)", "![x](a b.png)", "![x]()"] {
        assert_eq!(parse(text), [Block::Para(text.into())], "{text}");
    }
}

#[test]
fn icons_replace_known_names_outside_code_in_their_meaning_s_colour() {
    assert_eq!(with_icons(":check: tests pass, :warning: one flaky"), "\u{EAB2} tests pass, \u{EA6C} one flaky");
    assert_eq!(with_icons("`:check:` and :nope: and 12:30:45"), "`:check:` and :nope: and 12:30:45");
    let t = theme();
    let spans = markdown::inline(&t, ":check: built, :x: e2e, `:check:`", St::fg(t.text));
    let fg_of = |glyph: &str| spans.iter().find(|(text, _)| text.contains(glyph)).and_then(|(_, st)| st.fg);
    assert_eq!(fg_of("\u{EAB2}"), Some(t.ok));
    assert_eq!(fg_of("\u{EA76}"), Some(t.danger));
    assert_eq!(fg_of(" built"), Some(t.text));
    assert!(spans.iter().any(|(text, _)| text == ":check:"), "code keeps the name: {spans:?}");
    // In a table's cells too.
    let el = markdown::block(&t, &parse("| Test | Result |\n|---|---|\n| unit | :check: ok |")[0]);
    let (s, rows) = painted(&el, 30);
    let row = rows.iter().position(|row| row.contains('\u{EAB2}')).expect("the icon in the table");
    let col = rows[row].chars().position(|char| char == '\u{EAB2}').unwrap();
    assert_eq!(s.style_at(col as u16, row as u16).0, t.ok);
}

#[test]
fn a_chart_block_draws_bars_scaled_to_the_largest_value() {
    let blocks = parse("```chart\ncold boot: 20 s\nwarm boot: 5 s\n```");
    let [Block::Chart(lines)] = &blocks[..] else { panic!("{blocks:?}") };
    let bars = chart(lines).unwrap();
    assert_eq!(bars.iter().map(|bar| (bar.label.as_str(), bar.value, bar.shown.as_str())).collect::<Vec<_>>(), [("cold boot", 20.0, "20 s"), ("warm boot", 5.0, "5 s")]);
    let t = theme();
    let (s, rows) = painted(&markdown::block(&t, &blocks[0]), 40);
    // A blank row between the bars, so they never read as one block.
    assert_eq!(rows.len(), 3);
    assert!(rows[1].is_empty(), "{rows:?}");
    // The track is 40 - 9 (label) - 4 (value) - 2 = 25 columns.
    assert_eq!(rows[0].matches('\u{2588}').count(), 25);
    assert_eq!(rows[2].matches('\u{2588}').count(), 6);
    assert!(rows[2].contains('\u{258E}'), "{:?}", rows[2]);
    // The values end at the right edge, one under the other.
    assert!(rows[0].ends_with("20 s") && rows[2].ends_with("5 s"), "{rows:?}");
    assert_eq!(rows[0].chars().count(), rows[2].chars().count());
    // Neighbouring bars in different shades.
    let bar_fg = |row: u16| s.style_at(10, row).0;
    assert_eq!(bar_fg(0), t.accent);
    assert_ne!(bar_fg(0), bar_fg(2));
    // A line that isn't `label: number` keeps the block as code.
    assert!(matches!(&parse("```chart\ncold: 20\nhello there\n```")[0], Block::Code { .. }));
}

#[test]
fn a_diff_block_becomes_hunks_with_line_numbers_from_its_heads() {
    let blocks = parse("```diff\n--- a/src/x.rs\n+++ b/src/x.rs\n@@ -10,2 +10,2 @@\n-old\n+new\n same\n```");
    let [Block::Diff(lines)] = &blocks[..] else { panic!("{blocks:?}") };
    let (path, hunks) = unified(lines);
    assert_eq!(path, "src/x.rs");
    let changes: Vec<_> = hunks[0].iter().map(|line| (line.change, line.old, line.new, line.text.as_str())).collect();
    assert_eq!(changes, [(Change::Del, Some(10), None, "old"), (Change::Add, None, Some(10), "new"), (Change::Same, Some(11), Some(11), "same")]);
    // An open fence while streaming is still code.
    assert!(matches!(&parse("```diff\n-old")[0], Block::Code { open: true, .. }));
}

#[test]
fn a_picture_is_as_wide_as_the_room_and_as_tall_as_its_aspect() {
    // 52 columns of 13 px: 676 px wide, 338 px tall is 12 rows of 29.
    assert_eq!(cells_of(800, 400, 52, 30, (13, 29)), (52, 12));
    // A 20 px icon is drawn at most twice its size: 40 px is 4 columns.
    assert_eq!(cells_of(20, 20, 52, 30, (13, 29)), (4, 2));
    // A tall one stops at the most rows and narrows to keep its aspect.
    assert_eq!(cells_of(100, 1000, 52, 10, (13, 29)), (3, 10));
}

fn pictures_of<'a>(shown: &'a dyn Fn(&str) -> Shown, action: &'a dyn Fn(usize) -> u32) -> Pictures<'a> {
    Pictures { shown, action, count: Cell::new(0) }
}

#[test]
fn a_ready_picture_leaves_room_for_its_pixels_with_its_text_under_them() {
    let t = theme();
    let shown = |_: &str| Shown::Ready { width: 800, height: 400, moving: false, playing: false };
    let action = |n: usize| 700 + n as u32;
    let el = markdown::render_with(&t, "Here:\n![Build times](plot.png)\nDone.", &pictures_of(&shown, &action));
    let (s, rows) = painted(&el, 40);
    // 40 columns of 13 px: 520 by 260 px, 9 rows, then the caption.
    assert_eq!(s.pictures, [PictureAt { rect: Rect::new(0, 1, 40, 9), rows: 9, skip: 0, key: 700 }]);
    assert_eq!(rows[0], "Here:");
    assert_eq!(rows[1], "\u{25A3} Build times");
    assert!(rows[2..10].iter().all(String::is_empty), "{rows:?}");
    assert!(rows[10].starts_with("Build times") && rows[10].ends_with("click to open"), "{:?}", rows[10]);
    assert_eq!(rows[11], "Done.");
    assert!(s.targets.iter().any(|(r, id, _)| *r == Rect::new(0, 1, 40, 9) && *id == 700));
}

#[test]
fn a_picture_scrolled_partly_out_records_only_what_shows() {
    let t = theme();
    let shown = |_: &str| Shown::Ready { width: 260, height: 232, moving: false, playing: false };
    let action = |n: usize| 700 + n as u32;
    let el = markdown::render_with(&t, "![p](p.png)", &pictures_of(&shown, &action));
    let mut s = Surface::new(20, 4, t.text, t.base);
    // The picture is 20 columns, 8 rows; painted 4 rows up, as a scroll does.
    el.paint(&mut s, Rect::new(0, -4, 20, 9));
    assert_eq!(s.pictures, [PictureAt { rect: Rect::new(0, 0, 20, 4), rows: 8, skip: 4, key: 700 }]);
}

#[test]
fn a_remote_picture_is_a_load_button_naming_its_host_and_a_refused_one_says_why() {
    let t = theme();
    let shown = |src: &str| match src {
        "https://cats.example/cat.png" => Shown::Remote { host: "cats.example".into() },
        "~/.ssh/id.png" => Shown::Failed { note: "outside the folders the chat shows files from".into() },
        _ => Shown::Pending,
    };
    let action = |n: usize| 700 + n as u32;
    let el = markdown::render_with(&t, "![a cat](https://cats.example/cat.png)\n![key](~/.ssh/id.png)\n![later](later.png)", &pictures_of(&shown, &action));
    let (s, rows) = painted(&el, 60);
    assert!(rows[0].contains("Load image from cats.example"), "{rows:?}");
    assert_eq!(rows[1], "a cat");
    assert_eq!(rows[2], "\u{25A3} key: outside the folders the chat shows files from");
    assert_eq!(rows[3], "~/.ssh/id.png");
    assert_eq!(rows[4], "\u{25A3} later \u{2026}");
    assert!(s.pictures.is_empty());
    let clickable: Vec<u32> = s.targets.iter().map(|(_, id, _)| *id).collect();
    assert_eq!(clickable, [700], "only the Load button");
}

#[test]
fn a_video_says_whether_a_click_pauses_or_plays_it() {
    let t = theme();
    let action = |n: usize| 700 + n as u32;
    for (playing, hint) in [(true, "\u{F03E5} click to pause"), (false, "\u{F040C} click to play")] {
        let shown = move |_: &str| Shown::Ready { width: 480, height: 270, moving: true, playing };
        let (_, rows) = painted(&markdown::render_with(&t, "![demo](demo.mp4)", &pictures_of(&shown, &action)), 40);
        assert!(rows[0].starts_with("\u{25B6} demo"), "{rows:?}");
        assert!(rows.last().unwrap().ends_with(hint), "{rows:?}");
    }
}

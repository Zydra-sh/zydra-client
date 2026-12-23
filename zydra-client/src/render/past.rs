// SPDX-License-Identifier: AGPL-3.0-only
//! The past's badge under Tiling. While this viewer watches the recording
//! (`Rich.mode` is `Past`) and the timeline's sheet is down, the top row
//! shows " Watching hh:mm:ss " on a faint accent and the accent button
//! " Back to live " at its right, as the guest's compositor draws it for
//! the owner's terminal (`compositor/playback.rs`, `playback_badge`). A
//! press on the button sends Escape, the desktop's own way back to live,
//! as the web page's badge does (`render/past.ts`).
//!
//! The scene gives the playhead as an instant and no time zone; the
//! desktop writes its times on its own clock. The sheet's transport row
//! writes the playhead's time that way, so the two together give the
//! desktop's zone ([`desktop_zone`], the web's `past-clock.ts`); until the
//! sheet has said it the badge says "Watching" alone.

use unicode_width::UnicodeWidthStr;
use zydra_desktop_paint::palette::contrast;
use zydra_desktop_paint::status::MARGIN;
use zydra_proto::Rect;
use zydra_proto::attrs;
use zydra_proto::scene::{Mode, PanelKind, SceneSnapshot};

use super::View;
use super::theme::{Colors, over};
use crate::frame::{Frame, Hit, Rgb};

const WATCHING: &str = "Watching";
const LIVE_LABEL: &str = " Back to live ";
const DAY: i64 = 86_400;
/// Time zones lie a quarter of an hour apart (s).
const QUARTER: i64 = 900;

/// The desktop's clock less UTC in seconds, `0..DAY`, from the sheet's
/// rows of text and the playhead's instant `time` (µs since the epoch): an
/// `hh:mm:ss` on the sheet a whole number of quarter hours from the
/// instant, give or take a second. `known`, the zone the sheet said
/// before, stands while any time there agrees with it; else the first such
/// time's. None when the sheet writes no such time.
pub fn desktop_zone<'a>(lines: impl IntoIterator<Item = &'a str>, time: u64, known: Option<i64>) -> Option<i64> {
    let utc = (time / 1_000_000) as i64 % DAY;
    let mut first = None;
    for line in lines {
        for seconds in clocks(line) {
            let apart = (seconds - utc).rem_euclid(DAY);
            let nearest = (apart + QUARTER / 2) / QUARTER * QUARTER;
            if (apart - nearest).abs() > 1 {
                continue;
            }
            let zone = nearest % DAY;
            if Some(zone) == known {
                return known;
            }
            first = first.or(Some(zone));
        }
    }
    first
}

/// Every `hh:mm:ss` in `line` standing alone (not inside a longer run of
/// digits), as seconds of the day.
fn clocks(line: &str) -> Vec<i64> {
    let bytes = line.as_bytes();
    let digit = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_digit);
    let mut found = Vec::new();
    for start in 0..bytes.len().saturating_sub(7) {
        let shape = [0, 1, 3, 4, 6, 7].iter().all(|&offset| digit(start + offset)) && bytes[start + 2] == b':' && bytes[start + 5] == b':';
        let alone = (start == 0 || !bytes[start - 1].is_ascii_alphanumeric()) && !bytes.get(start + 8).is_some_and(u8::is_ascii_alphanumeric);
        if shape && alone {
            let number = |offset: usize| i64::from(bytes[start + offset] - b'0') * 10 + i64::from(bytes[start + offset + 1] - b'0');
            found.push(number(0) * 3600 + number(3) * 60 + number(6));
        }
    }
    found
}

/// Instant `time` (µs since the epoch) as `hh:mm:ss` on a clock `zone`
/// seconds ahead of UTC.
pub fn clock_in(time: u64, zone: i64) -> String {
    let second = ((time / 1_000_000) as i64 + zone).rem_euclid(DAY);
    format!("{:02}:{:02}:{:02}", second / 3600, second / 60 % 60, second % 60)
}

/// The text of the timeline sheet's rows, for [`desktop_zone`].
pub fn sheet_lines(scene: &SceneSnapshot) -> Vec<String> {
    scene
        .panels
        .iter()
        .filter(|panel| panel.kind == PanelKind::TIMELINE_SHEET)
        .flat_map(|panel| panel.rows.iter().map(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>()))
        .collect()
}

/// Where the badge's words and button lie on the top row: `None` when
/// they do not fit inside the margins.
fn badge_columns(cols: u16, clock: &str) -> Option<(u16, u16, u16)> {
    let words = (1 + WATCHING.width() + 1 + if clock.is_empty() { 0 } else { clock.width() + 1 }) as u16;
    let live = LIVE_LABEL.width() as u16;
    let right = cols.checked_sub(MARGIN)?;
    let live_start = right.checked_sub(live)?;
    let start = live_start.checked_sub(1 + words)?;
    (start >= MARGIN).then_some((start, live_start, right))
}

/// The badge, while this viewer watches the past and the sheet is down.
pub fn draw(frame: &mut Frame, view: &View, colors: &Colors) {
    let Some(scene) = view.mirror.scene() else { return };
    let Some(Mode::Past(past)) = view.mirror.rich().map(|rich| rich.mode) else { return };
    if scene.panels.iter().any(|panel| panel.kind == PanelKind::TIMELINE_SHEET) {
        return;
    }
    let clock = view.ui.desktop_zone().map(|zone| clock_in(past.time, zone)).unwrap_or_default();
    let Some((start, live_start, right)) = badge_columns(frame.screen.cols, &clock) else { return };
    let canvas = colors.background;
    let accent = colors.selection;
    let ground = over([accent.r, accent.g, accent.b, 56], canvas);
    let words = format!(" {WATCHING} ");
    let mut col = i32::from(start);
    col += i32::from(super::text(frame, &words, col, 0, words.width() as u16, colors.foreground, ground, 0));
    if !clock.is_empty() {
        let clock = format!("{clock} ");
        super::text(frame, &clock, col, 0, clock.width() as u16, colors.foreground, ground, attrs::BOLD);
    }
    let on_accent = on_accent(accent);
    super::text(frame, LIVE_LABEL, i32::from(live_start), 0, right - live_start, on_accent, accent, attrs::BOLD);
    frame.hits.push(Rect { left: i32::from(live_start), top: 0, width: right - live_start, height: 1 }, Hit::BackToLive);
}

/// White or the guest's dark ink on the accent, whichever reads better.
fn on_accent(accent: Rgb) -> Rgb {
    let ink = Rgb { r: 0x16, g: 0x11, b: 0x0e };
    let white = Rgb { r: 255, g: 255, b: 255 };
    let channels = |color: Rgb| [color.r, color.g, color.b];
    if contrast([255; 3], channels(accent)) >= contrast(channels(ink), channels(accent)) { white } else { ink }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-13 14:47:21 UTC.
    const AT: u64 = 1_797_173_241_000_000;

    #[test]
    fn the_sheet_s_clock_gives_the_desktop_s_zone() {
        assert_eq!(clock_in(AT, 0), "14:47:21");
        assert_eq!(desktop_zone(["14:47:21 / 14:51:02"], AT, None), Some(0));
        // Amman, three hours ahead; a second off still counts.
        assert_eq!(desktop_zone(["branch from 10:58  \u{b7}  17:47:22 / 17:51:02"], AT, None), Some(3 * 3600));
        assert_eq!(clock_in(AT, 3 * 3600), "17:47:21");
        // Behind UTC wraps to the day's end.
        assert_eq!(desktop_zone(["09:47:21"], AT, None), Some(DAY - 5 * 3600));
        assert_eq!(clock_in(AT, DAY - 5 * 3600), "09:47:21");
    }

    #[test]
    fn a_time_that_is_no_zone_away_or_inside_digits_says_nothing() {
        assert_eq!(desktop_zone(["14:40:00"], AT, None), None);
        assert_eq!(desktop_zone(["114:47:21"], AT, None), None);
        assert_eq!(desktop_zone(["no time here"], AT, None), None);
    }

    #[test]
    fn the_zone_known_stands_while_a_time_on_the_sheet_agrees() {
        // A branch's start half an hour before the playhead, then the
        // playhead's own time: the zone said before wins.
        let lines = ["from 15:17:21", "14:47:21 / 14:51:02"];
        assert_eq!(desktop_zone(lines, AT, None), Some(1800));
        assert_eq!(desktop_zone(lines, AT, Some(0)), Some(0));
    }

    #[test]
    fn the_badge_sits_right_inside_the_margin_and_needs_room() {
        let (start, live, right) = badge_columns(192, "14:47:21").unwrap();
        assert_eq!(right, 191);
        assert_eq!(right - live, LIVE_LABEL.width() as u16);
        assert_eq!(live - start, 1 + " Watching 14:47:21 ".width() as u16);
        assert!(badge_columns(30, "14:47:21").is_none());
    }
}

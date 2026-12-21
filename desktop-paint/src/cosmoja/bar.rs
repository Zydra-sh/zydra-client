// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's top bar, one cell row: the Zydra menu and the focused app's
//! name at the left; the agent's status, published ports, the recording
//! indicator, the ping and signal, the update dot and the clock at the
//! right. It reuses the status bar's item painters and colours, and lies
//! on the look's glass drawn from the wallpaper under it.
use super::{
    Look, Metrics,
    glass::{Part, TEXT_CONTRAST, extremes, glass_base, tint, worst_contrast},
};
use crate::{
    canvas::PixelRect,
    cells::{CellRow, CellStyle, Clickables, GraphicCell},
    frame::PixelFrame,
    palette::ThemeColors,
    status::{
        AgentView, ConnectionView, FooterColors, GAP, MARGIN, MIN_TEXT, PublishedView, TimelineIndicator, agent_item, connection_warning_item,
        dark, ping_item,
    },
};
use anyhow::Result;
use std::ops::Range;
use unicode_width::UnicodeWidthStr as _;

/// What the top bar shows.
#[derive(Clone, Copy, Debug)]
pub struct TopBarInput<'a> {
    pub cols: u16,
    /// The menu's label at the left end, after the Zydra mark.
    pub menu: &'a str,
    /// The focused app's name.
    pub app: Option<&'a str>,
    pub agent: Option<AgentView<'a>>,
    pub published: Option<PublishedView>,
    pub timeline: Option<TimelineIndicator>,
    pub connection: Option<ConnectionView>,
    pub update_waiting: bool,
    /// A notice for a few seconds (what the Tiling status bar's hint says,
    /// "Application failed: ..."): shown in place of the app's name, in the
    /// accent, and given the app's room first.
    pub notice: Option<&'a str>,
    /// The time, as the desktop formats it ("21:40").
    pub clock: &'a str,
}

/// What a click on the top bar does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TopBarTarget {
    Menu,
    App,
    Agent,
    Ports,
    Timeline,
    Connection,
    Update,
    Clock,
}

/// The top bar's row and its click targets, in absolute columns.
#[derive(Clone, Debug)]
pub struct TopBarContent {
    pub row: CellRow,
    pub text: String,
    pub targets: Clickables<TopBarTarget>,
}

/// The Zydra mark before the menu's label.
const MARK: &str = "\u{25C6}";

/// The top bar's row (see the module). When the row runs short, items go
/// in this order: the agent's words, the ports' words, the ping's signal,
/// the app's name, the agent, the ping, the ports; the recording dot, the
/// menu and the clock always stay.
pub fn top_bar(input: &TopBarInput<'_>, colors: &FooterColors) -> TopBarContent {
    let cols = input.cols;
    let plain = colors.plain(colors.text);
    let available = cols.saturating_sub(MARGIN * 2);
    let mut targets = Clickables::default();

    // The fixed right end: the update dot, then the clock.
    let mut clock = CellRow::default();
    if input.update_waiting {
        clock.text("\u{25CF}", colors.plain(colors.update), 1);
        clock.spaces(GAP, plain);
    }
    clock.text(input.clock, plain, input.clock.width() as u16);
    // The recording indicator is a privacy signal: it always shows, as a
    // dot when the bar is narrow.
    let recording = input.timeline.map(|state| match state {
        TimelineIndicator::Recording => ("\u{25CF}", " REC", colors.danger),
        TimelineIndicator::Paused => ("\u{25CB}", " PAUSED", colors.warning),
        TimelineIndicator::Failed => ("\u{25CB}", " REC OFF", colors.warning),
    });
    let mut menu = CellRow::default();
    menu.text(MARK, colors.plain(colors.accent_text), 1);
    menu.spaces(1, plain);
    menu.text(input.menu, CellStyle { bold: true, ..plain }, input.menu.width() as u16);

    let fixed = menu.width() + clock.width() + recording.map_or(0, |_| 1 + GAP);
    let mut room = available.saturating_sub(fixed + GAP);
    // Optional items by priority, each with the gap before it.
    let take = |room: &mut u16, item: CellRow| -> Option<CellRow> {
        let need = item.width() + GAP;
        (item.width() != 0 && need <= *room).then(|| {
            *room -= need;
            item
        })
    };
    let recording_word = recording.and_then(|(_, word, color)| {
        let mut item = CellRow::default();
        item.text(word, colors.plain(color), word.width() as u16);
        (item.width() + MIN_TEXT <= room).then(|| {
            room -= item.width();
            item
        })
    });
    let ping = input.connection.and_then(|connection| {
        let budget = room.saturating_sub(GAP);
        take(&mut room, ping_item(connection, colors, budget))
    });
    let published = input.published.and_then(|view| {
        let color = if view.public > 0 { colors.warning } else { colors.accent_text };
        let mut item = CellRow::default();
        item.text("\u{25CF}", colors.plain(color), 1);
        take(&mut room, item)
    });
    let agent = input.agent.and_then(|agent| {
        let budget = room.saturating_sub(GAP).min(available / 4);
        take(&mut room, agent_item(&agent, colors, budget))
    });
    let app = match input.notice.filter(|notice| !notice.is_empty()) {
        Some(notice) => {
            let mut item = CellRow::default();
            let limit = room.saturating_sub(GAP).min(available / 2);
            if limit >= MIN_TEXT.min(notice.width() as u16) {
                item.text_elided(notice, colors.plain(colors.accent_text), limit);
            }
            take(&mut room, item)
        }
        None => input.app.and_then(|name| {
            let mut item = CellRow::default();
            let limit = room.saturating_sub(GAP).min(available / 3);
            if limit >= MIN_TEXT.min(name.width() as u16) {
                item.text_elided(name, CellStyle { bold: true, ..plain }, limit);
            }
            take(&mut room, item)
        }),
    };
    let signal = input.connection.and_then(|connection| {
        let warning = connection_warning_item(connection, colors, room.saturating_sub(1));
        let item = if warning.width() != 0 {
            warning
        } else {
            let mut item = CellRow::default();
            item.graphic(GraphicCell::signal(connection.bars, colors.fill(colors.text, 220), colors.fill(colors.text, 60), colors.plain(colors.text)));
            item
        };
        (item.width() + 1 <= room).then(|| {
            room -= item.width() + 1;
            item
        })
    });
    let published_words = input.published.filter(|_| published.is_some()).and_then(|view| {
        let color = if view.public > 0 { colors.warning } else { colors.accent_text };
        let words = view.words();
        let mut item = CellRow::default();
        item.text(&words, colors.plain(color), words.width() as u16);
        (item.width() <= room).then(|| {
            room -= item.width();
            item
        })
    });

    let mut row = CellRow::default();
    row.spaces(MARGIN, plain);
    let span = |row: &CellRow, start: u16| -> Option<Range<u16>> { Some(start..row.width()) };
    let start = row.width();
    row.append(menu);
    targets.add(span(&row, start), TopBarTarget::Menu);
    if let Some(app) = app {
        row.spaces(GAP, plain);
        let start = row.width();
        row.append(app);
        // A notice is only words: a click on it does nothing.
        if input.notice.is_none_or(str::is_empty) {
            targets.add(span(&row, start), TopBarTarget::App);
        }
    }
    // The right-hand group, laid out on its own and pushed to the end.
    let mut right = CellRow::default();
    let mut right_targets: Vec<(Range<u16>, TopBarTarget)> = Vec::new();
    let mut push = |right: &mut CellRow, item: CellRow, target: TopBarTarget| {
        if right.width() != 0 {
            right.spaces(GAP, plain);
        }
        let start = right.width();
        right.append(item);
        right_targets.push((start..right.width(), target));
    };
    if let Some(agent) = agent {
        push(&mut right, agent, TopBarTarget::Agent);
    }
    if let Some(mut dot) = published {
        if let Some(words) = published_words {
            dot.append(words);
        }
        push(&mut right, dot, TopBarTarget::Ports);
    }
    if let Some((dot, _, color)) = recording {
        let mut item = CellRow::default();
        item.text(dot, colors.plain(color), 1);
        if let Some(word) = recording_word {
            item.append(word);
        }
        push(&mut right, item, TopBarTarget::Timeline);
    }
    if ping.is_some() || signal.is_some() {
        let mut item = CellRow::default();
        if let Some(ping) = ping {
            item.append(ping);
        }
        if let Some(signal) = signal {
            if item.width() != 0 {
                item.spaces(1, plain);
            }
            item.append(signal);
        }
        push(&mut right, item, TopBarTarget::Connection);
    }
    let clock_start = right.width() + if right.width() == 0 { 0 } else { GAP };
    let update = input.update_waiting.then_some(clock_start..clock_start + 1);
    push(&mut right, clock, TopBarTarget::Clock);
    let offset = cols.saturating_sub(MARGIN + right.width()).max(row.width() + GAP);
    row.spaces(offset - row.width(), plain);
    for (span, target) in right_targets {
        let span = span.start + offset..span.end + offset;
        if target == TopBarTarget::Clock {
            if let Some(update) = update.clone() {
                targets.add(Some(update.start + offset..update.end + offset), TopBarTarget::Update);
                targets.add(Some(update.end + offset + GAP..span.end), TopBarTarget::Clock);
                continue;
            }
        }
        targets.add(Some(span), target);
    }
    row.append(right);
    row.spaces(cols.saturating_sub(row.width()), plain);
    let text = row.substitute_text();
    TopBarContent { row, text, targets }
}

/// The colours of the top bar's cells: the status bar's roles on the p9
/// palette's paper, with its text and muted ([`super::ChromePalette`]).
pub fn colors(theme: &impl ThemeColors) -> FooterColors {
    let palette = super::ChromePalette::new(dark(theme.canvas()));
    FooterColors { text: palette.text, muted: palette.muted, ..FooterColors::on(theme, palette.top_bar_paper) }
}

/// The top bar's glass in the look's [`Glass`](super::Glass): the
/// wallpaper under it, clear or frosted, under the paper's tint, or the
/// paper alone, with a light rim along its bottom edge. Opaque. Where the
/// theme's text would not reach a contrast of 4.5 on the busiest part of
/// the picture, the tint thickens until it does.
pub fn top_bar_glass(wallpaper: &PixelFrame, metrics: &Metrics, look: &Look) -> Result<PixelFrame> {
    let rect = metrics.top_bar();
    let mut canvas = glass_base(wallpaper, rect, look, Part::TopBar, metrics.cell.1)?;
    let palette = super::ChromePalette::new(look.dark);
    let mut alpha = look.tint(Part::TopBar);
    while alpha < u8::MAX && worst_contrast(palette.text, extremes(&canvas.to_straight())) < TEXT_CONTRAST {
        alpha = alpha.saturating_add(16);
        tint(&mut canvas, look.paper(), 32);
    }
    canvas.blend_rect(PixelRect::new(0, rect.height - 1, rect.width, 1), palette.hairline);
    Ok(canvas.into_frame())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cosmoja::wallpaper::{builtin, cover},
        palette::Colors,
        status::AgentState,
    };

    fn input(cols: u16) -> TopBarInput<'static> {
        TopBarInput {
            cols,
            menu: "Zydra",
            app: Some("Hermes Agent"),
            agent: Some(AgentView { tile: None, state: AgentState::Working, text: "reading files", progress: None }),
            published: Some(PublishedView { count: 2, public: 0, side_vms: 0 }),
            timeline: Some(TimelineIndicator::Recording),
            connection: Some(ConnectionView { rtt_ms: 42, bars: 4, slow: false }),
            update_waiting: true,
            notice: None,
            clock: "21:40",
        }
    }

    #[test]
    fn wide_bar_shows_every_item_in_order() {
        let colors = colors(&Colors::DEFAULT);
        let content = top_bar(&input(160), &colors);
        assert_eq!(content.row.width(), 160);
        let text = &content.text;
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} in {text:?}"));
        assert!(at("\u{25C6} Zydra") < at("Hermes Agent"));
        assert!(at("Hermes Agent") < at("working"));
        assert!(at("working") < at("2 ports"));
        assert!(at("2 ports") < at("REC"));
        assert!(at("REC") < at("42 ms"));
        assert!(at("42 ms") < at("21:40"));
        assert!(text.trim_end().ends_with("21:40"));
        // A column, not a byte offset: the mark and the dots are multibyte.
        let clock = unicode_width::UnicodeWidthStr::width(&text[..text.find("21:40").unwrap()]) as u16;
        assert_eq!(content.targets.at(clock).map(|(_, target)| target), Some(TopBarTarget::Clock));
        assert_eq!(content.targets.at(2).map(|(_, target)| target), Some(TopBarTarget::Menu));
        // The update dot, then GAP spaces, then the clock.
        assert_eq!(content.targets.at(clock - 1 - GAP).map(|(_, target)| target), Some(TopBarTarget::Update));
        assert_eq!(content.targets.at(clock - 1), None);
    }

    #[test]
    fn narrow_bar_keeps_menu_recording_dot_and_clock() {
        let colors = colors(&Colors::DEFAULT);
        let content = top_bar(&input(24), &colors);
        assert_eq!(content.row.width(), 24);
        let text = &content.text;
        assert!(text.contains("Zydra"), "{text:?}");
        assert!(text.contains("21:40"), "{text:?}");
        assert!(text.contains('\u{25CF}'), "{text:?}");
        assert!(!text.contains("working"), "{text:?}");
    }

    /// The Tiling status bar's hint has no bar under Cosmoja: it shows in the
    /// top bar in place of the app's name, cut on a narrow bar, and goes
    /// with the hint.
    #[test]
    fn a_notice_takes_the_apps_place_while_it_lasts() {
        let colors = colors(&Colors::DEFAULT);
        let notice = "Application failed: Files could not start";
        let content = top_bar(&TopBarInput { notice: Some(notice), ..input(160) }, &colors);
        assert_eq!(content.row.width(), 160);
        let text = &content.text;
        assert!(text.contains(notice) && !text.contains("Hermes Agent"), "{text:?}");
        assert!(text.find("Zydra").unwrap() < text.find(notice).unwrap());
        let column = unicode_width::UnicodeWidthStr::width(&text[..text.find(notice).unwrap()]) as u16;
        assert_eq!(content.targets.at(column + 3), None, "the notice takes no click");
        assert!(text.contains("21:40") && text.contains("REC"), "{text:?}");
        let narrow = top_bar(&TopBarInput { notice: Some(notice), ..input(80) }, &colors);
        assert_eq!(narrow.row.width(), 80);
        assert!(narrow.text.contains("Application") && narrow.text.contains("21:40"), "{:?}", narrow.text);
        assert!(top_bar(&TopBarInput { notice: Some(""), ..input(160) }, &colors).text.contains("Hermes Agent"));
    }

    #[test]
    fn glass_is_opaque_in_every_look_and_text_reads_on_it() {
        use crate::cosmoja::{Glass, glass::{extremes, worst_contrast}, preview::tests::{dark_colors, light_colors}};
        let metrics = Metrics::new((320, 200), (8, 16));
        for (colors, dark) in [(dark_colors(), true), (light_colors(), false)] {
            let wallpaper = cover(&builtin(dark), 320, 200).unwrap();
            let mut means = Vec::new();
            for glass in [Glass::Solid, Glass::Clear, Glass::Frosted] {
                let look = Look::new(&colors).with_glass(glass);
                let frame = top_bar_glass(&wallpaper, &metrics, &look).unwrap();
                assert_eq!((frame.width(), frame.height()), (320, 16));
                assert!(frame.rgba().chunks_exact(4).all(|pixel| pixel[3] == 255));
                // The rim aside, the theme's text reads everywhere.
                let body = &frame.rgba()[..320 * 15 * 4];
                assert!(worst_contrast(look.text, extremes(body)) >= 4.5, "{glass:?} dark {dark}");
                means.push(frame.rgba().iter().map(|&v| u64::from(v)).sum::<u64>());
            }
            assert!(means[0] != means[1] && means[1] != means[2], "the three looks differ");
        }
    }
}

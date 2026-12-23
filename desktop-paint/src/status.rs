// SPDX-License-Identifier: AGPL-3.0-only
//! The status bar's row: the workspace segment, the recording indicator,
//! the published ports item, the focused title and the other items by
//! priority, the key hints on the right, and the strip of glass behind it.
//! The desktop sends the row to the terminal; the web player draws it
//! under a recording.
use crate::{
    LIVE_DESKTOP,
    canvas::{Canvas, IconFrame, PixelRect},
    cells::{
        Cell, CellRow, CellStyle, Clickables, GraphicCell, KeycapColors, MAX_GRAPHIC_COLUMNS, StripColors,
        TimelineStrip, hover_bright, line_colors, over,
    },
    frame::PixelFrame,
    palette::{ThemeColors, text_on},
};
use anyhow::Result;
use std::ops::Range;
use unicode_width::UnicodeWidthStr as _;

/// Columns the status bar keeps clear at each end.
pub const MARGIN: u16 = 1;

/// The timeline bar's strip needs this many columns, or the bar is left out.
pub const MIN_STRIP_COLUMNS: u16 = 10;

/// The workspace name editor as the bar shows it in `room` columns.
pub trait FooterEditor {
    fn view(&self, room: u16) -> EditorView<'_>;
}

/// What the workspace name editor shows: its text, the selected columns and
/// the cursor's column.
pub struct EditorView<'a> {
    pub text: &'a str,
    pub selection: Option<Range<u16>>,
    pub cursor: u16,
}

/// The timeline bar in the status bar, for terminals that cannot draw the
/// line on its top edge.
pub trait FooterTimeline {
    /// The playhead's clock while watching; none while live.
    fn clock(&self) -> Option<&str>;
    /// The strip across `columns` columns.
    fn strip(&self, columns: u16, colors: StripColors) -> TimelineStrip;
}

/// The state an agent reported with the OS API's `set_status`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentState {
    Working,
    Waiting,
    Done,
    Error,
    Idle,
}

/// Keys a transient hint ends with, and what they do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HintKeys {
    pub keys: &'static [&'static str],
    pub action: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceView<'a> {
    Running {
        label: &'static str,
        percent: Option<u8>,
        /// What the operation is doing now, such as "downloading 12/87".
        detail: Option<&'a str>,
        phase: u8,
    },
    /// A failed or cancelled operation the user has not dismissed.
    Ended { message: &'a str, failed: bool },
}

/// What a click on the status bar does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FooterTarget {
    /// The workspace segment: rename the workspace.
    Label,
    /// Maintenance progress or failure: cancel or dismiss it.
    Maintenance,
    /// The recording indicator: pause or resume.
    Timeline,
    /// The published ports item: open the ports panel.
    Ports,
    /// LIVE after the timeline strip: back to the live desktop.
    Live,
    Overview,
    Bindings,
    /// The applications hint: open the launcher.
    Apps,
    Menu,
    /// A demo's Launch button at the bar's centre: the welcome card's grid
    /// of things to launch opens again.
    Launch,
    /// The mailbox item, while the mailbox holds mail: open the mailbox.
    Mail,
    /// The centre's Ask item (ZPKM): the prompt box on the window it names.
    Ask,
}

/// The status bar row and its click targets, in absolute columns.
pub struct FooterContent {
    pub row: CellRow,
    /// The content columns inside the margins, graphics by their substitutes.
    pub text: String,
    /// The workspace segment: its label, or the name editor while renaming.
    pub label: Range<u16>,
    pub maintenance: Option<Range<u16>>,
    pub menu: Range<u16>,
    /// The key binding list's hint, when it fits.
    pub bindings: Option<Range<u16>>,
    /// The overview's hint, when it fits.
    pub overview: Option<Range<u16>>,
    /// The recording indicator, which toggles the pause.
    pub timeline: Option<Range<u16>>,
    /// The published ports item, which opens the ports panel.
    pub published: Option<Range<u16>>,
    /// The timeline's elapsed-time strip, when it fits: presses scrub.
    pub timeline_bar: Option<Range<u16>>,
    /// The LIVE word after the strip: a press returns to live.
    pub timeline_live: Option<Range<u16>>,
    pub cursor: Option<u16>,
    /// Every item a click acts on; the one under the pointer lights up.
    /// The strip is not one: hovering it opens the timeline panel instead.
    pub targets: Clickables<FooterTarget>,
}

pub struct FooterInput<'a> {
    pub cols: u16,
    pub label: &'a str,
    /// The workspace name editor while renaming; it replaces the label.
    pub editor: Option<&'a dyn FooterEditor>,
    /// The focused app's title, shown after the segment as `› title`.
    pub focused: Option<&'a str>,
    /// A phone controls the focused app: a phone in the accent colour goes
    /// before its title.
    pub focused_phone: bool,
    pub name: Option<&'a str>,
    pub avatar: Option<&'a IconFrame>,
    pub maintenance: Option<MaintenanceView<'a>>,
    /// The SSH agent warning, and whether its blink is bright.
    pub agent_warning: Option<bool>,
    pub hint: Option<HintView<'a>>,
    /// The keycaps of the menu, launcher and key binding list keys, as
    /// the account bound them.
    pub menu_keys: &'a [&'a str],
    pub launcher_keys: &'a [&'a str],
    pub bindings_keys: &'a [&'a str],
    pub overview_keys: &'a [&'a str],
    /// The timeline recorder's state; None hides the indicator (no recorder).
    pub timeline: Option<TimelineIndicator>,
    /// The timeline bar, once the recording has something to show.
    pub timeline_bar: Option<&'a dyn FooterTimeline>,
    /// An agent's status (OS API `set_status`), after the focused title.
    pub agent: Option<AgentView<'a>>,
    /// The client link's ping and signal bars; None before the first
    /// measurement (or from a front door that sends none).
    pub connection: Option<ConnectionView>,
    /// A newer Zydra image waits for the next boot: a blue dot follows the
    /// menu's label, inside its target.
    pub update_waiting: bool,
    /// Columns at the bar's left end the host draws over (a demo's
    /// countdown strip). The workspace segment grows to them, so the
    /// recording indicator and what follows stay in view; 0 changes nothing.
    pub covered: u16,
    /// Ports of this machine or its side VMs are published, or side VMs
    /// run; None hides the item.
    pub published: Option<PublishedView>,
}

/// The published ports item after the recording indicator: how many ports
/// are published, how many of those are public (game ports included), and
/// how many Side-VMs run: "3 ports, 1 public · 1 Side-VM".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PublishedView {
    pub count: u16,
    pub public: u16,
    pub side_vms: u16,
}

impl PublishedView {
    /// The item's words after its dot: "2 ports" while all are private,
    /// "1 public port" while all are public, else "3 ports, 1 public". It
    /// never calls a private port public (R171Smoke2 item 4). Plain
    /// `format!`s: the web player's wasm has a size budget (flake.nix)
    /// this item once passed.
    pub fn words(&self) -> String {
        let (count, public, side) = (self.count, self.public.min(self.count), self.side_vms);
        let plural = if count == 1 { "" } else { "s" };
        let ports = match public {
            _ if count == 0 => String::new(),
            0 => format!("{count} port{plural}"),
            _ if public == count => format!("{count} public port{plural}"),
            _ => format!("{count} ports, {public} public"),
        };
        if side == 0 {
            return format!(" {ports}");
        }
        format!(" {ports}{}{side} Side-VM{}", if count == 0 { "" } else { " \u{00B7} " }, if side == 1 { "" } else { "s" })
    }
}

/// The mailbox item: how many mails the desktop's mailbox holds and how
/// many of them are unread. A mailbox with no mail shows no item.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MailView {
    pub total: usize,
    pub unread: usize,
}

/// The envelope the mailbox item starts with.
pub const MAIL_GLYPH: &str = "\u{2709}";

/// Puts the mailbox item into the bar `footer` laid out and makes it a
/// click target: "✉ 2" with the unread count in the accent, a plain "✉"
/// once all is read; a text-only terminal gets "mail 2" or "mail", since
/// its font may draw no envelope. It goes into the bar's empty middle,
/// [`GAP`] after the left items, and only into empty columns, so it never
/// covers an item; without that room it is left out. Returns whether it
/// went in. The bar's own layout stays as it was: the guest adds the item
/// afterwards, as it adds a demo's Launch button.
pub fn place_mail_item(content: &mut FooterContent, view: MailView, text_only: bool, colors: &FooterColors) -> bool {
    if view.total == 0 {
        return false;
    }
    let mut item = CellRow::default();
    let head = if text_only { "mail" } else { MAIL_GLYPH };
    let head_color = if view.unread > 0 { colors.text } else { colors.muted };
    item.text(head, colors.plain(head_color), head.width() as u16);
    if view.unread > 0 {
        let count = format!(" {}", view.unread.min(999));
        item.text(&count, colors.plain(colors.accent_text), count.width() as u16);
    }
    let width = item.width();
    let cols = content.row.width();
    let Some(blank) = blank_middle(&content.row, cols) else {
        return false;
    };
    if blank.len() < usize::from(width + 2 * GAP) {
        return false;
    }
    let start = blank.start + GAP;
    let span = start..start + width;
    let mut row = CellRow::default();
    let mut text = String::new();
    for (column, cell) in content.row.positioned() {
        if span.contains(&column) {
            if column == start {
                text.push_str(&item.substitute_text());
                row.append(std::mem::take(&mut item));
            }
            continue;
        }
        row.push(cell.clone());
        if column >= MARGIN && column < cols.saturating_sub(MARGIN) {
            text.push_str(match cell {
                Cell::Text { grapheme, .. } => grapheme,
                Cell::Graphic(graphic) => &graphic.substitute,
            });
        }
    }
    content.row = row;
    content.text = text;
    content.targets.add(Some(span), FooterTarget::Mail);
    true
}

/// The longest run of empty columns between the bar's margins: its middle,
/// between what the left items and the right items took.
pub fn blank_middle(row: &CellRow, cols: u16) -> Option<Range<u16>> {
    let blank = |cell: &Cell| matches!(cell, Cell::Text { grapheme, style, .. } if &**grapheme == " " && style.fill.is_none());
    let mut run: Option<Range<u16>> = None;
    let mut longest: Option<Range<u16>> = None;
    for (column, cell) in row.positioned() {
        let inside = column >= MARGIN && column < cols.saturating_sub(MARGIN);
        if inside && blank(cell) {
            let current = run.get_or_insert(column..column);
            current.end = column + 1;
            if longest.as_ref().is_none_or(|longest| current.len() > longest.len()) {
                longest = Some(current.clone());
            }
        } else {
            run = None;
        }
    }
    longest
}

/// The client link on the bar: the ping, and while slow or poor the warning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectionView {
    pub rtt_ms: u16,
    pub bars: u8,
    /// The link cannot keep motion smooth (`Connection::slow`).
    pub slow: bool,
}

/// What the recording indicator after the workspace segment says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimelineIndicator {
    Recording,
    Paused,
    /// The recorder stopped on an error (for example a full disk).
    Failed,
}

/// A transient hint: text and keys it ends with.
#[derive(Clone, Copy, Debug)]
pub struct HintView<'a> {
    pub text: &'a str,
    pub keys: Option<HintKeys>,
}

#[derive(Clone, Copy, Debug)]
pub struct FooterColors {
    pub base: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    /// Key hint labels: near the text colour, so they read as legends.
    pub label: [u8; 3],
    /// The accent's fills: the workspace segment's tint, progress bars.
    pub accent: [u8; 3],
    /// The accent as text and glyphs on the bar: itself where it reads
    /// there (4.5:1), else mixed toward black or white (`text_on`). A dark
    /// blue palette 4 (Konsole's #1818b2, xterm's #0000ee) does not.
    pub accent_text: [u8; 3],
    pub warning: [u8; 3],
    pub danger: [u8; 3],
    /// The ping: a soft green, nudged towards the text so it reads on light
    /// and dark glass alike.
    pub ping: [u8; 3],
    /// The slow-connection step: amber, nudged towards the text like the
    /// ping.
    pub slow: [u8; 3],
    /// The update dot by the menu (`NOTICE_BLUE`).
    pub update: [u8; 3],
    pub keycap: KeycapColors,
    pub strip: StripColors,
    /// What a hovered item's text and glyphs light up towards.
    pub bright: [u8; 3],
}

impl FooterColors {
    pub fn new(theme: &impl ThemeColors) -> Self {
        // The bar's glass, not the bare canvas, is what the footer cells and
        // their precomposited graphics sit on.
        Self::on(theme, panel_base(theme.canvas()))
    }

    /// For keycaps and text drawn straight on the desktop's canvas.
    pub fn on_canvas(theme: &impl ThemeColors) -> Self {
        Self::on(theme, theme.canvas())
    }

    pub(crate) fn on(theme: &impl ThemeColors, base: [u8; 3]) -> Self {
        let [r, g, b] = theme.foreground();
        Self {
            base,
            text: theme.foreground(),
            muted: over([r, g, b, 150], base),
            label: over([r, g, b, 200], base),
            accent: theme.ui_accent(),
            accent_text: text_on(base, theme.ui_accent()),
            warning: theme.warning(),
            danger: theme.danger(),
            ping: over([r, g, b, PING_TOWARDS_TEXT], SOFT_GREEN),
            slow: over([r, g, b, PING_TOWARDS_TEXT], AMBER),
            update: NOTICE_BLUE,
            bright: hover_bright(theme.foreground(), base),
            keycap: KeycapColors {
                text: [r, g, b, 235],
                face: [r, g, b, 18],
                border: [r, g, b, 64],
            },
            strip: line_colors(base),
        }
    }

    pub fn plain(&self, fg: [u8; 3]) -> CellStyle {
        CellStyle::plain(fg, self.base)
    }

    /// The timeline strip's colours, which the timeline panel's lines share.
    pub fn strip(&self) -> StripColors {
        self.strip
    }

    pub fn fill(&self, color: [u8; 3], alpha: u8) -> [u8; 4] {
        [color[0], color[1], color[2], alpha]
    }

    /// The workspace segment: the accent's tint over the bar, its text the
    /// accent as it reads on that tint. The guest bar's workspace name and
    /// the host bar's "zydra · <seal>" both sit on it.
    pub fn segment(&self) -> CellStyle {
        let fill = self.fill(self.accent, SEGMENT_ALPHA);
        CellStyle::filled(text_on(over(fill, self.base), self.accent), self.base, fill)
    }
}

/// Spaces between groups.
pub const GAP: u16 = 2;
pub const PROGRESS_COLUMNS: u16 = 10;
/// Elided texts keep at least this many columns, or the item is dropped.
pub const MIN_TEXT: u16 = 8;
pub const SEGMENT_ALPHA: u8 = 56;
/// The ping's green: a literal, not a theme role, since the theme binds no
/// green role (theme.rs tests that).
const SOFT_GREEN: [u8; 3] = [120, 200, 130];
/// How much of the text colour the ping takes over `SOFT_GREEN` (30%).
const PING_TOWARDS_TEXT: u8 = 77;
/// The slow step's amber: a literal for the same reason as `SOFT_GREEN`;
/// the terminal's yellow is often lemon or, unknown, plain white.
const AMBER: [u8; 3] = [240, 165, 40];
/// The update dot's blue: a literal like `SOFT_GREEN`, since the accent
/// falls back to white when the terminal reports no blue.
pub const NOTICE_BLUE: [u8; 3] = [56, 145, 255];
/// The update dot, after a space: by the status bar's menu and the menu's
/// Updates row.
pub const UPDATE_DOT: &str = " \u{25CF}";
/// Signal bars at or below this are a poor connection.
pub const POOR_BARS: u8 = 1;
const POOR_CONNECTION: &str = "Poor connection";
const SLOW_CONNECTION: &str = "Slow connection";

/// The bottom bar: a powerline-style workspace segment on the left, the
/// focused app's title, then the identity, maintenance progress or failure,
/// warnings and hints, the timeline bar in the space left over, with the
/// poor connection warning, the ping, key hints and the menu on the right.
/// When the width runs short, items go in this order: the timeline bar, the
/// overview hint, the key list hint, the apps hint, the identity, the
/// transient hint, the agent warning, the title, maintenance, the warning
/// (down to its signal bars), and the ping last. The menu target is always
/// present, with the update dot when an update waits.
///
/// A build without the `live-desktop` feature (the web player's) leaves the
/// live items out whatever `input` names: it draws a recording's bar, which
/// is the segment, the recording indicator, the focused title, the key
/// hints and the menu.
pub fn footer(input: &FooterInput<'_>, colors: &FooterColors) -> FooterContent {
    let cols = input.cols;
    let available = cols.saturating_sub(MARGIN * 2);
    let update_waiting = LIVE_DESKTOP && input.update_waiting;
    let focused_phone = LIVE_DESKTOP && input.focused_phone;
    let connection = live(input.connection);
    let covered = if LIVE_DESKTOP { input.covered } else { 0 };
    let dot_width = if update_waiting { UPDATE_DOT.width() as u16 } else { 0 };
    let mut menu = key_hint(input.menu_keys, "menu", colors);
    if menu.width() + dot_width + 6 > available {
        menu = CellRow::default();
        menu.text("menu", colors.plain(colors.muted), available);
    }
    if update_waiting {
        let room = available.saturating_sub(menu.width());
        menu.text(UPDATE_DOT, colors.plain(colors.update), room);
    }
    let left_room = available.saturating_sub(menu.width());

    let segment_style = colors.segment();
    let segment_fill = colors.fill(colors.accent, SEGMENT_ALPHA);
    let mut row = CellRow::default();
    row.spaces(MARGIN, segment_style);
    let mut cursor = None;
    let label_room = left_room.saturating_sub(2);
    if let Some(editor) = live(input.editor) {
        let view = editor.view(label_room);
        let accent = colors.fill(colors.accent, 255);
        let selected = CellStyle::filled(text_on(colors.accent, colors.base), colors.base, accent);
        // Typed text reads as ordinary text on the segment.
        let typing = CellStyle::filled(colors.text, colors.base, segment_fill);
        let mut used = 0_u16;
        for grapheme in unicode_segmentation::UnicodeSegmentation::graphemes(view.text, true) {
            let style = if view
                .selection
                .as_ref()
                .is_some_and(|selection| selection.contains(&used))
            {
                selected
            } else {
                typing
            };
            used += row.text(grapheme, style, label_room.saturating_sub(used));
        }
        row.spaces(label_room.saturating_sub(used), segment_style);
        cursor = Some(MARGIN + view.cursor.min(label_room.saturating_sub(1)));
    } else {
        let limit = (available / 3).max(12).min(label_room);
        let used = row.text_elided(input.label, segment_style, limit);
        if used == 0 && limit > 0 {
            row.spaces(1, segment_style);
        }
        // The host's strip covers the left end (a demo's countdown): the
        // segment reaches past it, so what follows shows whole.
        let pad = covered.saturating_sub(row.width() + 2).min((MARGIN + label_room).saturating_sub(row.width()));
        row.spaces(pad, segment_style);
    }
    if left_room >= 2 {
        row.spaces(1, segment_style);
        row.graphic(GraphicCell::arrow(segment_fill, colors.plain(colors.text)));
    }
    let label = 0..row.width();
    // The recording indicator is a privacy signal: it comes before every
    // other item and drops to its dot alone when the bar is narrow.
    let mut timeline = None;
    if let Some(state) = input.timeline {
        let (dot, word, color) = match state {
            TimelineIndicator::Recording => ("\u{25CF}", " REC", colors.danger),
            TimelineIndicator::Paused => ("\u{25CB}", " PAUSED", colors.warning),
            TimelineIndicator::Failed => ("\u{25CB}", " REC OFF", colors.warning),
        };
        let room = (MARGIN + left_room).saturating_sub(row.width());
        if room >= 2 {
            row.spaces(1, colors.plain(colors.text));
            let start = row.width();
            row.text(dot, colors.plain(color), 1);
            let word_width = word.width() as u16;
            if room >= 2 + word_width + GAP + MIN_TEXT {
                row.text(word, colors.plain(color), word_width);
            }
            timeline = Some(start..row.width());
        }
    }
    // Published ports say that something on this machine is exposed: the
    // item follows the recording indicator by the same rule, down to its
    // dot when the bar is narrow, in the warning tone while one is public.
    let mut published = None;
    if let Some(view) = live(input.published) {
        let color = if view.public > 0 { colors.warning } else { colors.accent_text };
        let word = view.words();
        let room = (MARGIN + left_room).saturating_sub(row.width());
        if room >= 2 {
            row.spaces(1, colors.plain(colors.text));
            let start = row.width();
            row.text("\u{25CF}", colors.plain(color), 1);
            let word_width = word.width() as u16;
            if room >= 2 + word_width + GAP + MIN_TEXT {
                row.text(&word, colors.plain(color), word_width);
            }
            published = Some(start..row.width());
        }
    }

    // Fill the middle by priority; each item then takes its natural place.
    let mut remaining = (MARGIN + left_room).saturating_sub(row.width());
    let mut items: [Option<CellRow>; 10] = Default::default();
    for index in [8, 9, 3, 1, 4, 5, 2, 0, 6, 7] {
        // The right-hand items have a gap on each side: after the middle
        // items and before the menu. Every other item has one before it.
        let gaps = if matches!(index, 0 | 6 | 7 | 8 | 9) { 2 * GAP } else { GAP };
        let Some(budget) = remaining.checked_sub(gaps) else {
            break;
        };
        let item = match index {
            0 | 6 | 7 => {
                let (keys, label) = match index {
                    0 => (input.launcher_keys, "apps"),
                    6 => (input.bindings_keys, "keys"),
                    _ => (input.overview_keys, "overview"),
                };
                if keys.is_empty() { CellRow::default() } else { key_hint(keys, label, colors) }
            }
            1 => {
                let mut item = CellRow::default();
                if let Some(title) = input.focused {
                    let limit = budget.min(available / 3);
                    let mark = if focused_phone { 2 } else { 0 };
                    if limit >= 2 + mark + MIN_TEXT.min(title.width() as u16) {
                        item.text("\u{203A} ", colors.plain(colors.text), 2);
                        if focused_phone {
                            item.graphic(GraphicCell::phone(colors.fill(colors.accent_text, 255), colors.plain(colors.accent_text)));
                            item.spaces(1, colors.plain(colors.text));
                        }
                        item.text_elided(title, colors.plain(colors.text), limit - 2 - mark);
                    }
                }
                if let Some(agent) = live(input.agent.as_ref()) {
                    let gap = if item.width() == 0 { 0 } else { GAP };
                    let agent = agent_item(agent, colors, budget.saturating_sub(item.width() + gap).min(available / 3));
                    if agent.width() != 0 {
                        item.spaces(gap, colors.plain(colors.text));
                        item.append(agent);
                    }
                }
                item
            }
            // Every item from here on is a live one.
            _ if !LIVE_DESKTOP => CellRow::default(),
            2 => identity(input, colors, budget),
            3 => maintenance(input, colors, budget),
            4 => input.agent_warning.map_or_else(CellRow::default, |bright| {
                let color = if bright { colors.warning } else { colors.muted };
                let mut item = CellRow::default();
                if budget >= MIN_TEXT {
                    item.text_elided("SSH agent unavailable", colors.plain(color), budget);
                }
                item
            }),
            5 => input.hint.map_or_else(CellRow::default, |hint| {
                let mut item = CellRow::default();
                let keys = hint.keys.map_or_else(CellRow::default, |keys| {
                    let mut row = CellRow::default();
                    row.spaces(1, colors.plain(colors.text));
                    row.append(key_hint(keys.keys, keys.action, colors));
                    row
                });
                let text_budget = if budget >= keys.width() + MIN_TEXT { budget - keys.width() } else { budget };
                if text_budget >= MIN_TEXT.min(hint.text.width() as u16) {
                    item.text_elided(hint.text, colors.plain(colors.text), text_budget);
                    if item.width() + keys.width() <= budget {
                        item.append(keys);
                    }
                }
                item
            }),
            8 => connection.map_or_else(CellRow::default, |connection| ping_item(connection, colors, budget)),
            _ => connection.map_or_else(CellRow::default, |connection| {
                connection_warning_item(connection, colors, budget)
            }),
        };
        if item.width() != 0 && item.width() <= budget {
            remaining -= item.width() + gaps;
            items[index] = Some(item);
        } else if index == 8 && connection.is_some_and(|connection| connection.rtt_ms != 0) {
            // The ping goes last: without room for it nothing else fits.
            break;
        }
    }
    let plain = colors.plain(colors.text);
    let mut maintenance_range = None;
    for (index, item) in items.iter_mut().enumerate().take(6).skip(1) {
        if let Some(item) = item.take() {
            row.spaces(GAP, plain);
            let start = row.width();
            row.append(item);
            if index == 3 {
                maintenance_range = Some(start..row.width());
            }
        }
    }
    let apps = items[0].take();
    let bindings_hint = items[6].take();
    let overview_hint = items[7].take();
    let ping = items[8].take();
    let warning = items[9].take();
    let right = MARGIN + left_room
        - apps.as_ref().map_or(0, |apps| apps.width() + GAP)
        - bindings_hint.as_ref().map_or(0, |hint| hint.width() + GAP)
        - overview_hint.as_ref().map_or(0, |hint| hint.width() + GAP)
        - ping.as_ref().map_or(0, |ping| ping.width() + GAP)
        - warning.as_ref().map_or(0, |warning| warning.width() + GAP);
    row.spaces(GAP.min(right.saturating_sub(row.width())), plain);
    // The timeline bar takes what is left between the left items and the
    // key hints, so it is the first thing a narrow bar drops.
    let (timeline_bar, timeline_live) = live(input.timeline_bar)
        .and_then(|bar| timeline_bar(&mut row, bar, right, colors))
        .unzip();
    row.spaces(right.saturating_sub(row.width()), plain);
    for item in [warning, ping].into_iter().flatten() {
        row.append(item);
        row.spaces(GAP, plain);
    }
    let mut overview = None;
    if let Some(hint) = overview_hint {
        let start = row.width();
        row.append(hint);
        overview = Some(start..row.width());
        row.spaces(GAP, plain);
    }
    let mut bindings = None;
    if let Some(hint) = bindings_hint {
        let start = row.width();
        row.append(hint);
        bindings = Some(start..row.width());
        row.spaces(GAP, plain);
    }
    let mut apps_range = None;
    if let Some(apps) = apps {
        let start = row.width();
        row.append(apps);
        apps_range = Some(start..row.width());
        row.spaces(GAP, plain);
    }
    let menu_start = row.width();
    row.append(menu);
    let menu = menu_start..row.width();
    row.spaces(cols.saturating_sub(row.width()), plain);
    let text = content_text(&row, cols);
    let mut targets = Clickables::default();
    targets.add(Some(label.clone()), FooterTarget::Label);
    targets.add(timeline.clone(), FooterTarget::Timeline);
    targets.add(published.clone(), FooterTarget::Ports);
    targets.add(maintenance_range.clone(), FooterTarget::Maintenance);
    targets.add(timeline_live.clone(), FooterTarget::Live);
    targets.add(overview.clone(), FooterTarget::Overview);
    targets.add(bindings.clone(), FooterTarget::Bindings);
    targets.add(apps_range, FooterTarget::Apps);
    targets.add(Some(menu.clone()), FooterTarget::Menu);
    FooterContent {
        row,
        text,
        label,
        maintenance: maintenance_range,
        menu,
        bindings,
        overview,
        timeline,
        published,
        timeline_bar,
        timeline_live,
        cursor,
        targets,
    }
}

/// `item` where the live desktop is built in, nothing where it is not.
fn live<T>(item: Option<T>) -> Option<T> {
    if LIVE_DESKTOP { item } else { None }
}


/// The timeline segment: the strip, then the playhead's clock while
/// watching, then LIVE (red while live, a muted button while watching). It
/// fills the row up to `right` less a gap, or is left out when the strip
/// would be narrower than [`MIN_STRIP_COLUMNS`](super::timeline::MIN_STRIP_COLUMNS).
/// Returns the strip's and the LIVE word's columns.
fn timeline_bar(
    row: &mut CellRow,
    bar: &dyn FooterTimeline,
    right: u16,
    colors: &FooterColors,
) -> Option<(Range<u16>, Range<u16>)> {
    let plain = colors.plain(colors.text);
    let mut label = CellRow::default();
    if let Some(clock) = bar.clock() {
        label.text(clock, plain, clock.width() as u16);
        label.spaces(1, plain);
    }
    let live_at = label.width();
    let live_style = if bar.clock().is_some() {
        CellStyle { bold: true, ..colors.plain(colors.muted) }
    } else {
        CellStyle { bold: true, ..colors.plain(colors.danger) }
    };
    label.text("LIVE", live_style, 4);
    // The leading gap is already in the row; one space before the label
    // and a gap before the key hints.
    let columns = right
        .saturating_sub(row.width())
        .saturating_sub(1 + label.width() + GAP)
        .min(MAX_GRAPHIC_COLUMNS);
    if columns < MIN_STRIP_COLUMNS {
        return None;
    }
    let start = row.width();
    row.graphic(GraphicCell::timeline(bar.strip(columns, colors.strip), columns, plain));
    let strip = start..row.width();
    row.spaces(1, plain);
    let live = row.width() + live_at..row.width() + live_at + 4;
    row.append(label);
    Some((strip, live))
}

/// Keycaps, one per key, then a label.
pub fn key_hint(keys: &[&str], label: &str, colors: &FooterColors) -> CellRow {
    key_hint_in(keys, label, colors.label, colors)
}

fn key_hint_in(keys: &[&str], label: &str, label_color: [u8; 3], colors: &FooterColors) -> CellRow {
    let mut row = CellRow::default();
    for key in keys {
        row.graphic(GraphicCell::keycap(
            key,
            colors.keycap,
            colors.plain(colors.muted),
        ));
    }
    row.spaces(1, colors.plain(colors.text));
    row.text(label, colors.plain(label_color), label.width() as u16);
    row
}

/// The ping as `NN ms` in soft green; nothing before the first sample.
pub(crate) fn ping_item(connection: ConnectionView, colors: &FooterColors, budget: u16) -> CellRow {
    let mut row = CellRow::default();
    if connection.rtt_ms == 0 {
        return row;
    }
    let text = format!("{} ms", connection.rtt_ms.min(9999));
    let width = text.width() as u16;
    if budget >= width {
        row.text(&text, colors.plain(colors.ping), width);
    }
    row
}

/// While the link is poor, a steady bold red "Poor connection", then red
/// signal bars. While it is only slow, a steady amber "Slow connection" and
/// amber bars in the same places. Neither animates: a link already short of
/// frames gets no animation to carry (a red pulse asked a poor link for four
/// frames a second, more than it delivers; FPERF2, r6). A narrow bar keeps
/// the bars alone. The bars' image is uploaded once per bars value.
pub(crate) fn connection_warning_item(connection: ConnectionView, colors: &FooterColors, budget: u16) -> CellRow {
    let mut row = CellRow::default();
    let (word, color) = if connection.bars <= POOR_BARS {
        (POOR_CONNECTION, colors.danger)
    } else if connection.slow {
        (SLOW_CONNECTION, colors.slow)
    } else {
        return row;
    };
    let signal = GraphicCell::signal(
        connection.bars,
        colors.fill(color, u8::MAX),
        colors.fill(colors.text, 60),
        colors.plain(color),
    );
    let width = word.width() as u16;
    if budget >= width + 1 + signal.columns {
        let style = CellStyle { bold: true, ..colors.plain(color) };
        row.text(word, style, width);
        row.spaces(1, colors.plain(colors.text));
    }
    if budget >= row.width() + signal.columns {
        row.graphic(signal);
    }
    row
}

fn identity(input: &FooterInput<'_>, colors: &FooterColors, budget: u16) -> CellRow {
    let mut row = CellRow::default();
    let Some(name) = input.name else {
        return row;
    };
    let icon = if input.avatar.is_some() { 3 } else { 0 };
    if budget < icon + MIN_TEXT.min(name.width() as u16) {
        return row;
    }
    if let Some(avatar) = input.avatar {
        row.graphic(GraphicCell::icon(
            avatar.clone(),
            2,
            true,
            "@",
            colors.plain(colors.muted),
        ));
        row.spaces(1, colors.plain(colors.text));
    }
    row.text_elided(name, colors.plain(colors.text), budget - icon);
    row
}

/// The richest variant that fits: progress, label, keycaps and action; then
/// without the key hint; then the label elided.
fn maintenance(input: &FooterInput<'_>, colors: &FooterColors, budget: u16) -> CellRow {
    let Some(view) = input.maintenance else {
        return CellRow::default();
    };
    let plain = colors.plain(colors.text);
    let (lead, text, keys, action, text_style): (CellRow, String, &[&str], &str, CellStyle) =
        match view {
            MaintenanceView::Running {
                label,
                percent,
                detail,
                phase,
            } => {
                let mut lead = CellRow::default();
                lead.graphic(GraphicCell::progress(
                    percent,
                    phase,
                    PROGRESS_COLUMNS,
                    colors.fill(colors.accent, 255),
                    colors.fill(colors.text, 40),
                    plain,
                ));
                lead.spaces(1, plain);
                let mut text = match percent {
                    Some(percent) => format!("{label} {percent}%"),
                    None => label.to_owned(),
                };
                // The detail is elided first when the bar runs short.
                if let Some(detail) = detail {
                    text.push_str(" \u{B7} ");
                    text.push_str(detail);
                }
                (lead, text, &["alt", "g"], "cancel", plain)
            }
            MaintenanceView::Ended { message, failed } => {
                let color = if failed { colors.danger } else { colors.warning };
                (
                    CellRow::default(),
                    message.to_owned(),
                    &["esc"],
                    "dismiss",
                    colors.plain(color),
                )
            }
        };
    let hint = {
        let mut hint = CellRow::default();
        hint.spaces(GAP, plain);
        hint.append(key_hint(keys, action, colors));
        hint
    };
    let full = lead.width() + text.width() as u16 + hint.width();
    let mut row = lead.clone();
    if full <= budget {
        row.text(&text, text_style, budget);
        row.append(hint);
        return row;
    }
    let room = budget.saturating_sub(lead.width());
    if room >= hint.width() + MIN_TEXT {
        row.text_elided(&text, text_style, room - hint.width());
        row.append(hint);
        return row;
    }
    if room >= MIN_TEXT.min(text.width() as u16) {
        row.text_elided(&text, text_style, room);
        return row;
    }
    if lead.width() != 0 && lead.width() <= budget {
        return lead;
    }
    CellRow::default()
}

/// The substitute text of the columns between the margins.
fn content_text(row: &CellRow, cols: u16) -> String {
    let end = cols.saturating_sub(MARGIN);
    let mut text = String::new();
    for (column, cell) in row.positioned() {
        if column < MARGIN || column >= end {
            continue;
        }
        match cell {
            Cell::Text { grapheme, .. } => text.push_str(grapheme),
            Cell::Graphic(graphic) => text.push_str(&graphic.substitute),
        }
    }
    text
}

/// The empty-workspace hint: `[alt][p] opens applications`, its label in
/// the text colour so it reads at a glance in the empty slot.
pub fn launcher_hint(keys: &[&str], colors: &FooterColors) -> CellRow {
    key_hint_in(keys, "opens applications", colors.text, colors)
}

/// The overview's hint below its grid, on the canvas: keycaps for the keys,
/// then what the mouse does. Too narrow for both, the keys alone; too narrow
/// for them, nothing.
pub fn overview_hint(cols: u16, colors: &FooterColors) -> CellRow {
    let plain = colors.plain(colors.text);
    let mut keys = CellRow::default();
    let groups: [(&[&str], &str); 3] =
        [(&["\u{2190}", "\u{2191}", "\u{2193}", "\u{2192}"], "select"), (&["\u{21B5}"], "open"), (&["esc"], "close")];
    for (index, (caps, label)) in groups.into_iter().enumerate() {
        if index > 0 {
            keys.spaces(OVERVIEW_HINT_GAP, plain);
        }
        keys.append(key_hint(caps, label, colors));
    }
    let mut mouse = CellRow::default();
    for (index, (word, action)) in [("wheel", "scrolls sideways"), ("drag", "pans"), ("click", "opens")].into_iter().enumerate() {
        if index > 0 {
            mouse.spaces(OVERVIEW_HINT_GAP, plain);
        }
        mouse.text(word, plain, word.width() as u16);
        mouse.spaces(1, plain);
        mouse.text(action, colors.plain(colors.muted), action.width() as u16);
    }
    let room = cols.saturating_sub(MARGIN * 2);
    let both = keys.width() + OVERVIEW_HINT_GAP * 2 + mouse.width();
    if both <= room {
        keys.spaces(OVERVIEW_HINT_GAP * 2, plain);
        keys.append(mouse);
        keys
    } else if keys.width() <= room {
        keys
    } else {
        CellRow::default()
    }
}

/// Spaces between the overview hint's items; twice that between its keys
/// and its mouse.
const OVERVIEW_HINT_GAP: u16 = 3;

/// An agent's `set_status` as the status bar shows it: the focused tile's
/// own, or another tile that waits for the user (named by its title).
#[derive(Clone, Copy, Debug)]
pub struct AgentView<'a> {
    pub tile: Option<&'a str>,
    pub state: AgentState,
    pub text: &'a str,
    pub progress: Option<u8>,
}

pub(crate) fn agent_item(agent: &AgentView<'_>, colors: &FooterColors, budget: u16) -> CellRow {
    let (dot, word, color) = match agent.state {
        AgentState::Working => ("\u{25D0}", "working", colors.accent_text),
        AgentState::Waiting => ("\u{25C6}", "waiting", colors.warning),
        AgentState::Done => ("\u{2713}", "done", colors.text),
        AgentState::Error => ("\u{2715}", "error", colors.danger),
        AgentState::Idle => ("\u{25CB}", "idle", colors.muted),
    };
    let mut text = match agent.tile {
        Some(tile) => format!("{tile} {word}"),
        None => word.to_owned(),
    };
    if !agent.text.is_empty() {
        text.push_str(": ");
        text.push_str(agent.text);
    }
    if let Some(progress) = agent.progress {
        text.push_str(&format!(" {progress}%"));
    }
    let mut item = CellRow::default();
    if budget >= 2 + MIN_TEXT {
        item.text(dot, colors.plain(color), 1);
        item.spaces(1, colors.plain(color));
        item.text_elided(&text, colors.plain(color), budget - 2);
    }
    item
}

/// The status bar's pixels on a theme whose canvas is `canvas`: the opaque
/// panel base, `fills` as (x, width, colour) and the top hairline. The host's
/// own status bar uses the same strip.
pub fn status_strip(canvas_color: [u8; 3], width: u32, height: u32, fills: &[(u32, u32, [u8; 4])]) -> Result<PixelFrame> {
    let mut canvas = Canvas::new(width, height)?;
    let [r, g, b] = panel_base(canvas_color);
    canvas.fill(PixelRect::new(0, 0, width, height), [r, g, b, 255]);
    for (x, fill_width, fill) in fills {
        canvas.blend_rect(PixelRect::new(*x, 0, *fill_width, height), *fill);
    }
    canvas.blend_rect(PixelRect::new(0, 0, width, 1), light_border(canvas_color));
    Ok(canvas.into_frame())
}

pub fn dark(color: [u8; 3]) -> bool {
    54 * u32::from(color[0]) + 183 * u32::from(color[1]) + 19 * u32::from(color[2]) < 128 * 256
}

/// Frosted glass: the canvas colour lifted towards white on dark themes
/// (towards black on light ones), laid nearly opaque over the settled blur.
/// On a black canvas the panel base is 28.
pub fn glass_tint(canvas: [u8; 3]) -> [u8; 4] {
    let toward = if dark(canvas) { [255; 3] } else { [0; 3] };
    let [r, g, b] = over([toward[0], toward[1], toward[2], 32], canvas);
    [r, g, b, 224]
}

/// The timeline sheet's frost (timeline bar v2): a calm deep ink-teal on
/// dark themes (a pale mist on light ones), see-through enough that the
/// blurred desktop shows through it as frosted glass, not grey paint.
pub fn sheet_tint(canvas: [u8; 3]) -> [u8; 4] {
    if dark(canvas) { [14, 30, 40, 156] } else { [232, 241, 246, 170] }
}

/// A light 1 px hairline on dark themes, a dark one on light themes.
pub fn light_border(canvas: [u8; 3]) -> [u8; 4] {
    if dark(canvas) {
        [255, 255, 255, 80]
    } else {
        [0, 0, 0, 65]
    }
}

/// The opaque colour a panel's glass averages to over the canvas: the cell
/// background of panel text where no glass is drawn.
pub fn panel_base(canvas: [u8; 3]) -> [u8; 3] {
    over(glass_tint(canvas), canvas)
}

/// The opaque colour the timeline sheet's glass averages to over the
/// canvas: the background of its cells.
pub fn sheet_base(canvas: [u8; 3]) -> [u8; 3] {
    over(sheet_tint(canvas), canvas)
}

/// The hairline drawn between panel sections.
pub fn panel_hairline(canvas: [u8; 3]) -> [u8; 4] {
    light_border(canvas)
}

/// The ask line while the prompt box is open (ZPKM): the window and the
/// harness the message goes to, the typed text in view with the caret's
/// column in it, or the placeholder.
pub struct AskInput<'a> {
    pub window: &'a str,
    pub harness: &'a str,
    pub text: &'a str,
    pub cursor: Option<u16>,
    pub placeholder: bool,
}

/// The columns the ask line's text gets in a bar `cols` wide.
pub fn ask_room(cols: u16, input: &AskInput<'_>, colors: &FooterColors) -> u16 {
    let fixed = ask_segment(colors).width() + ask_tail(input, colors).width();
    cols.saturating_sub(2 * MARGIN + fixed + 2 * GAP)
}

fn ask_segment(colors: &FooterColors) -> CellRow {
    let style = CellStyle { bold: true, ..colors.segment() };
    let mut row = CellRow::default();
    row.text(&format!(" {ASK_MARK} Ask "), style, 8);
    row.graphic(GraphicCell::arrow(colors.fill(colors.accent, SEGMENT_ALPHA), colors.plain(colors.text)));
    row
}

fn ask_tail(input: &AskInput<'_>, colors: &FooterColors) -> CellRow {
    let mut row = CellRow::default();
    row.text_elided(input.window, colors.plain(colors.label), ASK_NAME_COLUMNS);
    row.text(" \u{00B7} ", colors.plain(colors.muted), 3);
    row.text_elided(input.harness, colors.plain(colors.accent), ASK_NAME_COLUMNS);
    row.spaces(GAP, colors.plain(colors.text));
    row.append(key_hint(&["enter"], "send", colors));
    row.spaces(GAP, colors.plain(colors.text));
    row.append(key_hint(&["esc"], "close", colors));
    row
}

/// The bar as the ask line, while the prompt box is open (ZPKM): the Ask
/// segment and its arrow, the text with its caret, then the window and
/// harness it goes to, and Enter and Esc. Its sheet grows up from here.
pub fn ask_bar(cols: u16, input: &AskInput<'_>, colors: &FooterColors) -> FooterContent {
    let plain = colors.plain(colors.text);
    let room = ask_room(cols, input, colors);
    let mut row = CellRow::default();
    row.spaces(MARGIN, colors.segment());
    row.append(ask_segment(colors));
    row.spaces(GAP, plain);
    let start = row.width();
    let style = if input.placeholder { CellStyle { italic: true, ..colors.plain(colors.muted) } } else { plain };
    row.text(input.text, style, room);
    row.spaces((start + room).saturating_sub(row.width()), plain);
    row.spaces(GAP, plain);
    let tail = ask_tail(input, colors);
    row.spaces(cols.saturating_sub(row.width() + tail.width() + MARGIN), plain);
    row.append(tail);
    row.spaces(cols.saturating_sub(row.width()), plain);
    let text = content_text(&row, cols);
    let mut targets = Clickables::default();
    targets.add(Some(MARGIN..start), FooterTarget::Ask);
    FooterContent {
        row,
        text,
        label: MARGIN..start,
        maintenance: None,
        menu: 0..0,
        bindings: None,
        overview: None,
        timeline: None,
        published: None,
        timeline_bar: None,
        timeline_live: None,
        cursor: input.cursor.map(|cursor| start + cursor.min(room.saturating_sub(1))),
        targets,
    }
}

/// The Ask mark (ZPKM): a prompt's chevron, before "Ask".
pub const ASK_MARK: &str = "\u{276F}";
/// The window's name in the Ask item, at most.
const ASK_NAME_COLUMNS: u16 = 24;

/// Puts `❯ Ask NAME` at the centre of the bar's empty middle, as the
/// guest's `place_launch_button`: only into empty columns with a gap each
/// side, so it never covers an item; no room, no item. Returns its
/// columns.
pub fn place_ask(content: &mut FooterContent, colors: &FooterColors, name: &str) -> Option<Range<u16>> {
    let mut item = CellRow::default();
    item.text(ASK_MARK, colors.plain(colors.accent), 1);
    item.text(" Ask ", colors.plain(colors.label), 5);
    item.text_elided(name, colors.plain(colors.label), ASK_NAME_COLUMNS);
    let width = item.width();
    let cols = content.row.width();
    let blank = blank_middle(&content.row, cols)?;
    if blank.len() < usize::from(width + 2 * GAP) {
        return None;
    }
    let start = (cols.saturating_sub(width) / 2).clamp(blank.start + GAP, blank.end - GAP - width);
    let span = start..start + width;
    let mut row = CellRow::default();
    for (column, cell) in content.row.positioned() {
        if span.contains(&column) {
            if column == start {
                row.append(std::mem::take(&mut item));
            }
            continue;
        }
        row.push(cell.clone());
    }
    content.text = row.substitute_text().chars().skip(usize::from(MARGIN)).take(usize::from(cols.saturating_sub(2 * MARGIN))).collect();
    content.row = row;
    Some(span)
}

#[cfg(test)]
mod tests {

    /// While the prompt box is open the bar is its ask line: the Ask
    /// segment, the text and its caret, the window and harness, the keys;
    /// one row as wide as the bar however long the text.
    #[test]
    fn the_ask_bar_shows_the_text_with_its_caret_and_where_it_goes() {
        let colors = FooterColors::new(&Colors::DEFAULT);
        let input = AskInput { window: "bash", harness: "Claude Code", text: "why does this fail", cursor: Some(3), placeholder: false };
        let bar = ask_bar(147, &input, &colors);
        let text = bar.row.substitute_text();
        assert_eq!(bar.row.width(), 147);
        assert!(text.contains(&format!("{ASK_MARK} Ask")) && text.contains("why does this fail") && text.contains("bash \u{00B7} Claude Code"), "{text}");
        assert!(text.contains("send") && text.contains("close"), "{text}");
        let start = text.find("why").unwrap();
        assert_eq!(bar.cursor, Some(text[..start].chars().count() as u16 + 3));
        // A narrow bar keeps the keys and the target, and cuts the text.
        let narrow = AskInput { text: &"x".repeat(200), ..input };
        let room = ask_room(80, &narrow, &colors);
        let bar = ask_bar(80, &narrow, &colors);
        assert_eq!(bar.row.width(), 80);
        assert!(bar.row.substitute_text().contains("close") && room > 10 && room < 60, "{room}");
    }
    use super::*;
    use crate::{LIVE_DESKTOP, palette::Colors};

    /// R171Smoke2 item 4: "10 ports public" right after All private. The
    /// item counts the public ports apart and never calls a private one
    /// public.
    #[test]
    fn the_published_item_counts_public_ports_apart() {
        let words = |count, public, side_vms| PublishedView { count, public, side_vms }.words();
        assert_eq!(words(10, 0, 0), " 10 ports");
        assert_eq!(words(1, 0, 0), " 1 port");
        assert_eq!(words(3, 1, 0), " 3 ports, 1 public");
        assert_eq!(words(2, 2, 0), " 2 public ports");
        assert_eq!(words(1, 1, 2), " 1 public port \u{00B7} 2 Side-VMs");
        assert_eq!(words(0, 0, 1), " 1 Side-VM");
    }

    struct Editor;

    impl FooterEditor for Editor {
        fn view(&self, _room: u16) -> EditorView<'_> {
            EditorView { text: "renamed", selection: None, cursor: 3 }
        }
    }

    struct Bar;

    impl FooterTimeline for Bar {
        fn clock(&self) -> Option<&str> {
            None
        }

        fn strip(&self, columns: u16, colors: StripColors) -> TimelineStrip {
            TimelineStrip { pieces: vec![(0, columns * 8)], played: columns * 8, dots: Vec::new(), head: None, colors }
        }
    }

    /// A recording's bar: what `compose::status_row` asks for.
    fn recorded<'a>() -> FooterInput<'a> {
        FooterInput {
            cols: 240,
            label: "main",
            editor: None,
            focused: Some("shell"),
            focused_phone: false,
            name: None,
            avatar: None,
            maintenance: None,
            agent_warning: None,
            hint: None,
            menu_keys: &["alt", "m"],
            launcher_keys: &["alt", "p"],
            bindings_keys: &["alt", "/"],
            overview_keys: &["alt", "space"],
            timeline: Some(TimelineIndicator::Recording),
            timeline_bar: None,
            agent: None,
            connection: None,
            update_waiting: false,
            covered: 0,
            published: None,
        }
    }

    /// Each live item changes the bar where the live desktop is built in
    /// and leaves a recording's bar where it is not (the web player).
    #[test]
    fn the_live_desktops_items_show_only_where_they_are_built_in() {
        let colors = FooterColors::new(&Colors::DEFAULT);
        let plain = footer(&recorded(), &colors);
        assert!(plain.text.starts_with("main \u{258C} \u{25CF} REC  \u{203A} shell  "), "{}", plain.text);
        let (editor, bar) = (Editor, Bar);
        let live = [
            ("the name editor", FooterInput { editor: Some(&editor), ..recorded() }),
            ("the phone mark", FooterInput { focused_phone: true, ..recorded() }),
            ("the identity", FooterInput { name: Some("ada"), ..recorded() }),
            (
                "maintenance",
                FooterInput { maintenance: Some(MaintenanceView::Running { label: "Updating", percent: Some(40), detail: None, phase: 0 }), ..recorded() },
            ),
            ("the SSH agent warning", FooterInput { agent_warning: Some(true), ..recorded() }),
            ("a hint", FooterInput { hint: Some(HintView { text: "Copied", keys: None }), ..recorded() }),
            ("the timeline bar", FooterInput { timeline_bar: Some(&bar), ..recorded() }),
            ("an agent's status", FooterInput { agent: Some(AgentView { tile: None, state: AgentState::Working, text: "building", progress: None }), ..recorded() }),
            ("the ping", FooterInput { connection: Some(ConnectionView { rtt_ms: 42, bars: 4, slow: false }), ..recorded() }),
            ("the connection warning", FooterInput { connection: Some(ConnectionView { rtt_ms: 0, bars: 1, slow: true }), ..recorded() }),
            ("the update dot", FooterInput { update_waiting: true, ..recorded() }),
            ("a covered left end", FooterInput { covered: 30, ..recorded() }),
            ("published ports", FooterInput { published: Some(PublishedView { count: 2, public: 0, side_vms: 0 }), ..recorded() }),
        ];
        for (item, input) in live {
            let bar = footer(&input, &colors);
            assert_eq!(bar.row != plain.row || bar.cursor != plain.cursor, LIVE_DESKTOP, "{item}");
        }
    }

    /// The mailbox item: "✉ 2" while two are unread, "✉" once all are
    /// read, "mail 2" on a text-only terminal, nothing for an empty
    /// mailbox; it goes into empty columns only and is a click target.
    #[test]
    fn the_mail_item_counts_unread_mail_and_takes_clicks() {
        let colors = FooterColors::new(&Colors::DEFAULT);
        let plain = footer(&recorded(), &colors);
        let placed = |view: MailView, text_only: bool| {
            let mut content = footer(&recorded(), &colors);
            let went_in = place_mail_item(&mut content, view, text_only, &colors);
            (went_in, content)
        };
        let (went_in, unread) = placed(MailView { total: 3, unread: 2 }, false);
        assert!(went_in);
        assert!(unread.text.contains("\u{2709} 2"), "{}", unread.text);
        assert_eq!(unread.row.width(), plain.row.width());
        let span = unread.targets.span(FooterTarget::Mail).expect("a click target");
        assert_eq!(span.len(), 3);
        for target in [FooterTarget::Label, FooterTarget::Menu, FooterTarget::Apps] {
            assert_eq!(unread.targets.span(target), plain.targets.span(target), "{target:?} moved");
        }
        // The count is in the accent.
        let count = unread.row.positioned().find(|(column, _)| *column == span.end - 1).unwrap().1.style();
        assert_eq!(count.fg, colors.accent_text);
        let (_, read) = placed(MailView { total: 3, unread: 0 }, false);
        assert_eq!(read.targets.span(FooterTarget::Mail).map(|span| span.len()), Some(1));
        let (_, text) = placed(MailView { total: 3, unread: 2 }, true);
        assert!(text.text.contains("mail 2") && !text.text.contains('\u{2709}'), "{}", text.text);
        let (went_in, empty) = placed(MailView { total: 0, unread: 0 }, false);
        assert!(!went_in && empty.targets.span(FooterTarget::Mail).is_none());
        let mut narrow = footer(&FooterInput { cols: 24, ..recorded() }, &colors);
        assert!(!place_mail_item(&mut narrow, MailView { total: 1, unread: 1 }, false, &colors), "a full bar has no room");
    }
}

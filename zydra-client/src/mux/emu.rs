// SPDX-License-Identifier: AGPL-3.0-only
//! One window's screen: alacritty_terminal fed with the PTY's output, read
//! back as protocol rows (picked over vt100 and wezterm-term).
//! It answers the program's queries itself (DSR, DA, colours, the text area
//! size), keeps OSC 52 stores for the client and refuses OSC 52 reads, and
//! records which lines changed so only those are rebuilt (`Term::damage`).

use zydra_proto::common::{Color, Rgb, Row, Run, Style, attrs};
use zydra_proto::control::TerminalColors;
use zydra_proto::pane::{Cursor, CursorShape, Hyperlink, Modes};

/// What a window's emulator starts with: the desktop's colours, and how
/// many history rows it keeps above its screen (`scrollback` in
/// `config.toml`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub colors: TerminalColors,
    pub scrollback: usize,
}

/// The colours a local desktop draws in while no client said its
/// terminal's: the desktop's default theme with xterm's palette, as the
/// guest draws for a terminal that reports none.
pub fn default_colors() -> TerminalColors {
    let theme = zydra_desktop_paint::palette::Colors::DEFAULT;
    TerminalColors { foreground: theme.foreground, background: theme.canvas, palette: theme.palette }
}

/// A pane's hyperlinks (OSC 8): each distinct id and target gets the
/// number its cells' runs carry. The client filters the schemes it opens.
#[derive(Default)]
pub struct Links {
    by_key: std::collections::HashMap<(String, String), u32>,
    list: Vec<Hyperlink>,
    /// The first `sent` of `list` are the client's.
    sent: usize,
}

/// Links a pane keeps before its table starts over with a snapshot (the
/// guest's limit; the mirror holds twice as many).
pub const MAX_LINKS: usize = 4096;
/// A link target's length, bytes; longer ones are not links.
const MAX_URI: usize = 2048;

impl Links {
    fn intern(&mut self, id: &str, uri: &str) -> u32 {
        if uri.len() > MAX_URI || uri.chars().any(char::is_control) {
            return 0;
        }
        if let Some(number) = self.by_key.get(&(id.to_owned(), uri.to_owned())) {
            return *number;
        }
        let number = self.list.len() as u32 + 1;
        self.list.push(Hyperlink { id: number, uri: uri.to_owned() });
        self.by_key.insert((id.to_owned(), uri.to_owned()), number);
        number
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The whole table, which the client now holds.
    pub fn all(&mut self) -> Vec<Hyperlink> {
        self.sent = self.list.len();
        self.list.clone()
    }

    /// The links the client does not hold yet, which it now holds.
    pub fn take_new(&mut self) -> Vec<Hyperlink> {
        let new = self.list[self.sent..].to_vec();
        self.sent = self.list.len();
        new
    }
}

/// Appends `cols` cells of `text` in `style` to the row's last run when it
/// has the same style and link, else as a new run.
fn push(row: &mut Row, style: Style, link: u32, text: &str, cols: u16) {
    match row.runs.last_mut() {
        Some(run) if run.style == style && run.link == link => {
            run.text.push_str(text);
            run.cols = run.cols.saturating_add(cols);
        }
        _ => row.runs.push(Run { style, text: text.to_owned(), cols, link }),
    }
}

fn finish(mut row: Row) -> Row {
    zydra_proto::mirror::normalize_row(&mut row);
    row
}

mod backend {
    use std::cell::RefCell;
    use std::rc::Rc;

    use alacritty_terminal::event::{Event, EventListener, WindowSize};
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::term::{ClipboardType, Config, Osc52, Term, TermDamage, TermMode};
    use alacritty_terminal::vte::ansi::{self, CursorShape as Shape, NamedColor, Processor};
    use zydra_proto::ClipboardTarget;

    use super::*;

    #[derive(Clone, Default)]
    struct Events(Rc<RefCell<Vec<Event>>>);

    impl EventListener for Events {
        fn send_event(&self, event: Event) {
            self.0.borrow_mut().push(event);
        }
    }

    struct Size {
        cols: usize,
        rows: usize,
    }

    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.rows
        }
        fn screen_lines(&self) -> usize {
            self.rows
        }
        fn columns(&self) -> usize {
            self.cols
        }
    }

    pub struct Emu {
        term: Term<Events>,
        parser: Processor,
        events: Events,
        replies: Vec<u8>,
        title: Option<String>,
        clipboard: Vec<(ClipboardTarget, String)>,
        /// Screen lines changed since the last `take_damage`.
        damaged: Vec<bool>,
        cols: u16,
        rows: u16,
        /// Rows ever scrolled off the top: the stable index of screen row 0.
        scrolled: u64,
        /// Lines scrolled since the last [`Emu::take_scroll`].
        pending: u64,
        /// The count was lost (a clear, the alternate screen, a resize, a
        /// flood past the slack): indices jumped and the client needs a
        /// snapshot.
        jumped: bool,
        /// The colours the desktop draws in: queries (OSC 10, 11, 4) get
        /// them, and inverse video of default colours resolves against them.
        colors: TerminalColors,
        /// Bumped by every jump of the stable indices.
        jumps: u64,
        /// A cell's size in pixels, for the program's pixel-size queries.
        cell: (u16, u16),
        /// History rows kept above the screen, at most.
        scrollback: usize,
    }

    /// How the screen moved since the last [`Emu::take_scroll`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Scrolled {
        Lines(u64),
        /// Stable indices jumped: only a snapshot describes the pane now.
        Jump,
    }

    fn color(color: ansi::Color) -> Color {
        match color {
            ansi::Color::Spec(rgb) => Color::Rgb([rgb.r, rgb.g, rgb.b]),
            ansi::Color::Indexed(index) => Color::Indexed(index),
            ansi::Color::Named(named) => {
                let index = named as usize;
                if index < 16 {
                    Color::Indexed(index as u8)
                } else {
                    match named {
                        NamedColor::DimBlack => Color::Indexed(0),
                        NamedColor::DimRed => Color::Indexed(1),
                        NamedColor::DimGreen => Color::Indexed(2),
                        NamedColor::DimYellow => Color::Indexed(3),
                        NamedColor::DimBlue => Color::Indexed(4),
                        NamedColor::DimMagenta => Color::Indexed(5),
                        NamedColor::DimCyan => Color::Indexed(6),
                        NamedColor::DimWhite => Color::Indexed(7),
                        _ => Color::Default,
                    }
                }
            }
        }
    }

    fn resolve(color: Color, default: Rgb) -> Color {
        match color {
            Color::Default => Color::Rgb(default),
            other => other,
        }
    }

    fn rgb_of(colors: &TerminalColors, index: usize) -> ansi::Rgb {
        // alacritty's indices: 0-255 the palette, 256 the foreground, 257
        // the background, 258 the cursor (drawn in the foreground here).
        let [r, g, b] = match index {
            0..=15 => colors.palette[index],
            16..=255 => xterm_color(index as u8),
            257 => colors.background,
            _ => colors.foreground,
        };
        ansi::Rgb { r, g, b }
    }

    /// xterm's colour `index` past the 16 base ones: the 6x6x6 cube, then
    /// the 24 greys.
    fn xterm_color(index: u8) -> [u8; 3] {
        let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
        match index {
            16..=231 => {
                let cube = index - 16;
                [level(cube / 36), level(cube / 6 % 6), level(cube % 6)]
            }
            232..=255 => [8 + (index - 232) * 10; 3],
            _ => [0; 3],
        }
    }

    /// The number a Kitty row or column diacritic stands for.
    fn diacritic(mark: char) -> Option<u32> {
        static TABLE: std::sync::LazyLock<std::collections::HashMap<u32, u32>> =
            std::sync::LazyLock::new(|| crate::present::kitty::DIACRITICS.iter().enumerate().map(|(index, code)| (*code, index as u32)).collect());
        TABLE.get(&u32::from(mark)).copied()
    }

    /// The Kitty keyboard protocol for programs: alacritty answers its
    /// queries and keeps the flags, zydra-term-input encodes keys by them.
    const KITTY_KEYBOARD: bool = true;
    /// alacritty's storage room past the scrollback. History is trimmed
    /// back to the scrollback after every chunk, so the storage never
    /// rotates and the history's growth is exactly the lines scrolled.
    const SLACK: usize = 4096;
    /// Bytes fed at once; one chunk scrolls at most a few thousand lines.
    const CHUNK: usize = 1024;

    impl Emu {
        pub fn new(cols: u16, rows: u16, setup: Setup) -> Self {
            let events = Events::default();
            let size = Size { cols: cols.into(), rows: rows.into() };
            let config = Config {
                scrolling_history: setup.scrollback + SLACK,
                kitty_keyboard: KITTY_KEYBOARD,
                osc52: Osc52::OnlyCopy,
                ..Config::default()
            };
            let term = Term::new(config, &size, events.clone());
            Self {
                term,
                parser: Processor::new(),
                events,
                replies: Vec::new(),
                title: None,
                clipboard: Vec::new(),
                damaged: vec![true; usize::from(rows)],
                cols,
                rows,
                scrolled: 0,
                pending: 0,
                jumped: false,
                colors: setup.colors,
                jumps: 0,
                cell: (1, 1),
                scrollback: setup.scrollback,
            }
        }

        /// A cell's size in pixels: `CSI 14 t` and `CSI 16 t` answer with it.
        pub fn set_cell(&mut self, cell: (u16, u16)) {
            self.cell = (cell.0.max(1), cell.1.max(1));
        }

        /// An answer for the program, after the ones the emulator made so far.
        pub fn push_reply(&mut self, reply: &[u8]) {
            self.replies.extend_from_slice(reply);
        }

        /// How many times the stable indices jumped (a cleared history, the
        /// alternate screen, a flood, a resize).
        pub fn jumps(&self) -> u64 {
            self.jumps
        }

        pub fn alternate(&self) -> bool {
            self.term.mode().contains(TermMode::ALT_SCREEN)
        }

        /// The screen's Kitty placeholder cells (U+10EEEE), row by row: the
        /// image id in the foreground colour (its top byte in a third
        /// diacritic), the placement id in the underline colour, the
        /// picture's row and column in the first two diacritics.
        pub fn placeholders(&self) -> Vec<super::super::graphics::Placeholder> {
            use super::super::graphics::Placeholder;
            let grid = self.term.grid();
            let number = |color: ansi::Color| match color {
                ansi::Color::Spec(rgb) => (u32::from(rgb.r) << 16) | (u32::from(rgb.g) << 8) | u32::from(rgb.b),
                ansi::Color::Indexed(index) => u32::from(index),
                ansi::Color::Named(_) => 0,
            };
            let mut found = Vec::new();
            for line in 0..grid.screen_lines() {
                let row = &grid[Line(line as i32)];
                for col in 0..grid.columns() {
                    let cell = &row[Column(col)];
                    if cell.c != crate::present::kitty::PLACEHOLDER {
                        continue;
                    }
                    let marks: Vec<u32> = cell.zerowidth().unwrap_or(&[]).iter().filter_map(|mark| diacritic(*mark)).collect();
                    let image = number(cell.fg) | marks.get(2).map_or(0, |high| (high & 0xff) << 24);
                    found.push(Placeholder {
                        row: line as u16,
                        col: col as u16,
                        image,
                        placement: cell.underline_color().map_or(0, number),
                        image_row: marks.first().copied(),
                        image_col: marks.get(1).copied(),
                    });
                }
            }
            found
        }

        /// The desktop's colours changed (another terminal attached): every
        /// line is drawn again in them.
        pub fn set_colors(&mut self, colors: TerminalColors) {
            if colors != self.colors {
                self.colors = colors;
                self.damaged.fill(true);
            }
        }

        pub fn colors(&self) -> TerminalColors {
            self.colors
        }

        /// What a new emulator for the same window starts with.
        pub fn setup(&self) -> Setup {
            Setup { colors: self.colors, scrollback: self.scrollback }
        }

        pub fn feed(&mut self, bytes: &[u8]) {
            for chunk in bytes.chunks(CHUNK) {
                let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
                let before = self.term.grid().history_size();
                self.parser.advance(&mut self.term, chunk);
                let after = self.term.grid().history_size();
                if alternate != self.term.mode().contains(TermMode::ALT_SCREEN) || after < before {
                    // The alternate screen or a cleared history: no line
                    // scrolled, the client just needs the new state.
                    self.jump(false);
                } else if after >= self.scrollback + SLACK {
                    // A flood past the slack: the count is lost.
                    self.jump(true);
                } else {
                    let lines = (after - before) as u64;
                    self.scrolled += lines;
                    self.pending += lines;
                }
                if after > self.scrollback {
                    let grid = self.term.grid_mut();
                    grid.update_history(self.scrollback);
                    grid.update_history(self.scrollback + SLACK);
                }
            }
            for event in self.events.0.borrow_mut().drain(..) {
                match event {
                    // DA1: a VT220 with colour, as xterm and Kitty answer
                    // (alacritty's VT102 `?6c` has no attribute list, and
                    // Kitty's kittens wait for one).
                    Event::PtyWrite(text) if text == "\x1b[?6c" => self.replies.extend_from_slice(b"\x1b[?62;22c"),
                    Event::PtyWrite(text) => self.replies.extend_from_slice(text.as_bytes()),
                    Event::Title(title) => self.title = Some(title),
                    Event::ResetTitle => self.title = Some(String::new()),
                    Event::ColorRequest(index, format) => self.replies.extend_from_slice(format(rgb_of(&self.colors, index)).as_bytes()),
                    Event::TextAreaSizeRequest(format) => {
                        let size = WindowSize { num_lines: self.rows, num_cols: self.cols, cell_width: self.cell.0, cell_height: self.cell.1 };
                        self.replies.extend_from_slice(format(size).as_bytes());
                    }
                    Event::ClipboardStore(kind, text) => {
                        let target = match kind {
                            ClipboardType::Clipboard => ClipboardTarget::Clipboard,
                            ClipboardType::Selection => ClipboardTarget::Primary,
                        };
                        self.clipboard.push((target, text));
                    }
                    // Reads are refused: OnlyCopy never asks, and nothing a
                    // program prints may read the person's clipboard.
                    _ => {}
                }
            }
            self.collect_damage();
        }

        /// The client needs a snapshot. With `lost`, the lines scrolled are
        /// unknown and indices move past everything the client could hold;
        /// otherwise they stay (marks keep their rows), never below the
        /// history's size.
        fn jump(&mut self, lost: bool) {
            let history = self.term.grid().history_size() as u64;
            if lost {
                self.scrolled += history + u64::from(self.rows) + 1;
            }
            self.scrolled = self.scrolled.max(history);
            self.pending = 0;
            self.jumped = true;
            self.jumps += 1;
        }

        /// A restarted window's emulator: indices continue from `top`.
        pub fn start_at(&mut self, top: u64) {
            self.scrolled = top;
        }

        /// How the screen moved since the last call.
        pub fn take_scroll(&mut self) -> Scrolled {
            let scrolled = if self.jumped { Scrolled::Jump } else { Scrolled::Lines(self.pending) };
            (self.pending, self.jumped) = (0, false);
            scrolled
        }

        /// The stable index of screen row 0.
        pub fn top(&self) -> u64 {
            self.scrolled
        }

        /// History rows held above the screen.
        pub fn history(&self) -> u32 {
            self.term.grid().history_size().min(self.scrollback) as u32
        }

        /// The history row with stable index `index`, if still held.
        pub fn history_row(&self, index: u64, links: &mut Links) -> Option<Row> {
            let back = self.scrolled.checked_sub(index).filter(|back| (1..=u64::from(self.history())).contains(back))?;
            Some(self.render(Line(-(back as i32)), links))
        }

        fn collect_damage(&mut self) {
            match self.term.damage() {
                TermDamage::Full => self.damaged.iter_mut().for_each(|line| *line = true),
                TermDamage::Partial(lines) => {
                    for bounds in lines {
                        if let Some(line) = self.damaged.get_mut(bounds.line) {
                            *line = true;
                        }
                    }
                }
            }
            self.term.reset_damage();
        }

        /// The answers to the program's queries, to write to its PTY.
        pub fn take_replies(&mut self) -> Vec<u8> {
            std::mem::take(&mut self.replies)
        }

        pub fn take_title(&mut self) -> Option<String> {
            self.title.take()
        }

        /// OSC 52 stores since the last call, oldest first.
        pub fn take_clipboard(&mut self) -> Vec<(ClipboardTarget, String)> {
            std::mem::take(&mut self.clipboard)
        }

        /// Whether line `line` changed since the last [`Emu::clear_damage`].
        pub fn damaged(&self, line: usize) -> bool {
            self.damaged.get(line).copied().unwrap_or(true)
        }

        pub fn clear_damage(&mut self) {
            self.damaged.iter_mut().for_each(|line| *line = false);
        }

        /// A new size: alacritty reflows the history, so indices jump and
        /// the client gets a snapshot.
        pub fn resize(&mut self, cols: u16, rows: u16) {
            (self.cols, self.rows) = (cols, rows);
            self.term.resize(Size { cols: cols.into(), rows: rows.into() });
            self.term.reset_damage();
            self.damaged = vec![true; usize::from(rows)];
            self.jump(false);
        }

        /// Columns and rows.
        pub fn size(&self) -> (u16, u16) {
            (self.cols, self.rows)
        }

        pub fn screen_lines(&self) -> usize {
            self.term.grid().screen_lines()
        }

        /// The last `lines` lines of the history and the screen as plain
        /// text, at most `bytes` long: wrapped lines joined, trailing blanks
        /// cut. None on the alternate screen (a full-screen program), whose
        /// grid is not the terminal's text.
        pub fn text_tail(&self, lines: usize, bytes: usize) -> Option<String> {
            if self.alternate() {
                return None;
            }
            let grid = self.term.grid();
            let cols = grid.columns();
            let oldest = -(i32::try_from(grid.history_size()).unwrap_or(i32::MAX));
            let bottom = i32::try_from(grid.screen_lines()).unwrap_or(0);
            // Twice the lines asked for leaves room for lines that wrap,
            // without reading the whole history each time.
            let top = oldest.max(bottom.saturating_sub(i32::try_from(lines.saturating_mul(2)).unwrap_or(i32::MAX)));
            let mut kept: Vec<String> = Vec::new();
            let mut current = String::new();
            for line in top..bottom {
                let source = &grid[Line(line)];
                for col in 0..cols {
                    let cell = &source[Column(col)];
                    if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                        continue;
                    }
                    current.push(if cell.c == '\0' || cell.c.is_control() { ' ' } else { cell.c });
                    if let Some(zerowidth) = cell.zerowidth() {
                        current.extend(zerowidth.iter().filter(|char| !char.is_control()));
                    }
                }
                if cols > 0 && source[Column(cols - 1)].flags.contains(Flags::WRAPLINE) {
                    continue;
                }
                current.truncate(current.trim_end().len());
                kept.push(std::mem::take(&mut current));
                if kept.len() > lines * 2 {
                    kept.drain(..kept.len() - lines);
                }
            }
            if !current.is_empty() {
                current.truncate(current.trim_end().len());
                kept.push(current);
            }
            while kept.last().is_some_and(String::is_empty) {
                kept.pop();
            }
            let start = kept.len().saturating_sub(lines);
            let mut text = kept[start..].join("\n");
            if text.len() > bytes {
                let mut cut = text.len() - bytes;
                while !text.is_char_boundary(cut) {
                    cut += 1;
                }
                // From the next whole line.
                let cut = text[cut..].find('\n').map_or(text.len(), |at| cut + at + 1);
                text.drain(..cut);
            }
            Some(text)
        }

        /// Every screen row.
        pub fn rows(&self, links: &mut Links) -> Vec<Row> {
            (0..self.screen_lines()).map(|line| self.row(line, links)).collect()
        }

        /// The screen's text and up to `scrollback` history lines above it,
        /// as plain lines: wrapped rows joined, hidden cells (password
        /// echo set to conceal) left out, trailing blanks trimmed. For an
        /// agent's context (`mux::agent`).
        pub fn text(&self, scrollback: usize) -> String {
            let grid = self.term.grid();
            let cols = grid.columns();
            let history = grid.history_size().min(scrollback) as i32;
            let mut text = String::new();
            for line in -history..grid.screen_lines() as i32 {
                let source = &grid[Line(line)];
                let mut row = String::new();
                for col in 0..cols {
                    let cell = &source[Column(col)];
                    if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN) {
                        if cell.flags.contains(Flags::HIDDEN) {
                            row.push(' ');
                        }
                        continue;
                    }
                    row.push(if cell.c == '\0' { ' ' } else { cell.c });
                    if let Some(zerowidth) = cell.zerowidth() {
                        row.extend(zerowidth);
                    }
                }
                let wrapped = cols > 0 && source[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
                if wrapped {
                    text.push_str(&row);
                } else {
                    text.push_str(row.trim_end());
                    text.push('\n');
                }
            }
            let trimmed = text.trim_end_matches(['\n', ' ']).len();
            text.truncate(trimmed);
            text
        }

        /// Screen row `line` from the top.
        pub fn row(&self, line: usize, links: &mut Links) -> Row {
            self.render(Line(line as i32), links)
        }

        /// A grid line: the screen from 0, the history above it.
        fn render(&self, line: Line, links: &mut Links) -> Row {
            let grid = self.term.grid();
            let cols = grid.columns();
            let source = &grid[line];
            let mut row = Row::default();
            let mut text = String::new();
            for col in 0..cols {
                let cell = &source[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut bits = 0;
                for (flag, bit) in [
                    (Flags::BOLD, attrs::BOLD),
                    (Flags::ITALIC, attrs::ITALIC),
                    (Flags::ALL_UNDERLINES, attrs::UNDERLINE),
                    (Flags::INVERSE, attrs::REVERSE),
                    (Flags::DIM, attrs::DIM),
                    (Flags::STRIKEOUT, attrs::STRIKE),
                ] {
                    if cell.flags.intersects(flag) {
                        bits |= bit;
                    }
                }
                let (mut fg, mut bg) = (color(cell.fg), color(cell.bg));
                if cell.flags.contains(Flags::INVERSE) {
                    (fg, bg) = (resolve(bg, self.colors.background), resolve(fg, self.colors.foreground));
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    fg = bg;
                }
                text.clear();
                let blank = cell.c == '\0' || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER);
                text.push(if blank { ' ' } else { cell.c });
                if let Some(zerowidth) = cell.zerowidth() {
                    text.extend(zerowidth);
                }
                let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
                let link = cell.hyperlink().map_or(0, |link| links.intern(link.id(), link.uri()));
                push(&mut row, Style { fg, bg, attrs: bits }, link, &text, width);
            }
            row.wrapped = cols > 0 && source[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            finish(row)
        }

        pub fn cursor(&self) -> Cursor {
            let point = self.term.grid().cursor.point;
            let style = self.term.cursor_style();
            let shape = match style.shape {
                Shape::Underline => CursorShape::Underline,
                Shape::Beam => CursorShape::Bar,
                _ => CursorShape::Block,
            };
            let visible = self.term.mode().contains(TermMode::SHOW_CURSOR) && style.shape != Shape::Hidden;
            Cursor { row: point.line.0.max(0) as u16, col: point.column.0 as u16, shape, blink: style.blinking, visible }
        }

        /// The modes the protocol's pane carries.
        pub fn modes(&self) -> Modes {
            let mode = self.term.mode();
            Modes {
                mouse: mode.intersects(TermMode::MOUSE_MODE),
                alt_screen: mode.contains(TermMode::ALT_SCREEN),
                bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            }
        }

        /// The modes that change what the program is sent, for
        /// zydra-term-input's encoders.
        pub fn input_modes(&self) -> zydra_term_input::Modes {
            use zydra_term_input::{Keyboard, Mouse};
            let mode = *self.term.mode();
            let mut flags = 0u16;
            for (bit, flag) in [
                (TermMode::DISAMBIGUATE_ESC_CODES, 1),
                (TermMode::REPORT_EVENT_TYPES, 2),
                (TermMode::REPORT_ALTERNATE_KEYS, 4),
                (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
                (TermMode::REPORT_ASSOCIATED_TEXT, 16),
            ] {
                if mode.contains(bit) {
                    flags |= flag;
                }
            }
            let mouse = if mode.contains(TermMode::MOUSE_MOTION) {
                Mouse::Motion
            } else if mode.contains(TermMode::MOUSE_DRAG) {
                Mouse::Drag
            } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
                Mouse::Press
            } else {
                Mouse::Off
            };
            zydra_term_input::Modes {
                keyboard: if flags == 0 { Keyboard::Legacy } else { Keyboard::Kitty(flags) },
                modify_other_keys: false,
                app_cursor: mode.contains(TermMode::APP_CURSOR),
                app_keypad: mode.contains(TermMode::APP_KEYPAD),
                mouse,
                sgr: mode.contains(TermMode::SGR_MOUSE),
                pixels: false,
                bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
                focus_events: mode.contains(TermMode::FOCUS_IN_OUT),
            }
        }
    }
}

pub use backend::{Emu, Scrolled};

#[cfg(test)]
mod tests {
    use super::*;

    /// A program asking for colours (Claude Code's "Auto" theme asks OSC
    /// 11) hears the desktop's: the background, the foreground for the
    /// cursor, and xterm's palette past the 16 base colours.
    #[test]
    fn colour_queries_answer_the_desktops_colours() {
        let mut palette = [[0u8; 3]; 16];
        palette[7] = [0xa0, 0xa1, 0xa7];
        let light = TerminalColors { foreground: [0x38, 0x3a, 0x42], background: [0xfa, 0xfa, 0xfa], palette };
        let mut emu = Emu::new(80, 24, Setup { colors: light, scrollback: crate::settings::DEFAULT_SCROLLBACK });
        let mut ask = |query: &[u8]| {
            emu.feed(query);
            String::from_utf8(emu.take_replies()).unwrap()
        };
        assert_eq!(ask(b"\x1b]11;?\x1b\\"), "\x1b]11;rgb:fafa/fafa/fafa\x1b\\");
        assert_eq!(ask(b"\x1b]10;?\x1b\\"), "\x1b]10;rgb:3838/3a3a/4242\x1b\\");
        assert_eq!(ask(b"\x1b]12;?\x1b\\"), "\x1b]12;rgb:3838/3a3a/4242\x1b\\");
        assert_eq!(ask(b"\x1b]4;7;?\x1b\\"), "\x1b]4;7;rgb:a0a0/a1a1/a7a7\x1b\\");
        assert_eq!(ask(b"\x1b]4;196;?\x1b\\"), "\x1b]4;196;rgb:ffff/0000/0000\x1b\\");
        assert_eq!(ask(b"\x1b]4;244;?\x1b\\"), "\x1b]4;244;rgb:8080/8080/8080\x1b\\");
    }

    /// `scrollback` in config.toml: a window keeps that many history rows,
    /// the newest ones.
    #[test]
    fn a_window_keeps_the_scrollback_it_was_given() {
        let text = |emu: &Emu, index: u64| emu.history_row(index, &mut Links::default()).map(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>());
        let mut emu = Emu::new(20, 5, Setup { colors: default_colors(), scrollback: 50 });
        for line in 0..300 {
            emu.feed(format!("line {line}\r\n").as_bytes());
        }
        // 296 lines left the screen; the 50 newest stay.
        assert_eq!(emu.history(), 50);
        let oldest = emu.top() - 50;
        assert!(text(&emu, oldest).is_some_and(|row| row.starts_with("line 246")), "{:?}", text(&emu, oldest));
        assert_eq!(text(&emu, oldest - 1), None);
        let mut none = Emu::new(20, 5, Setup { colors: default_colors(), scrollback: 0 });
        none.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\n");
        assert_eq!(none.history(), 0);
    }

    /// A terminal's kept text: the newest lines of history and screen, wrapped
    /// lines whole, none on the alternate screen.
    #[test]
    fn the_text_tail_keeps_the_newest_lines_whole() {
        let mut emu = Emu::new(10, 4, Setup { colors: default_colors(), scrollback: crate::settings::DEFAULT_SCROLLBACK });
        for line in 1..=20 {
            emu.feed(format!("line {line}\r\n").as_bytes());
        }
        emu.feed(b"0123456789abc");
        assert_eq!(emu.text_tail(3, 1 << 10).as_deref(), Some("line 19\nline 20\n0123456789abc"));
        assert_eq!(emu.text_tail(100, 25).as_deref(), Some("line 20\n0123456789abc"), "cut at a line, from the front");
        emu.feed(b"\x1b[?1049h");
        assert_eq!(emu.text_tail(3, 1 << 10), None);
    }
}

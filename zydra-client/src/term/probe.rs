// SPDX-License-Identifier: AGPL-3.0-only
//! The capability probe, ported from the guest's `GraphicsProbe`
//! (`terminal/capabilities.rs`): queries written before a DA1 sentinel,
//! replies read from the stdin reader before the input parser
//! starts. Terminals answer in order, so a reply that has not come before
//! the DA1 reply never will: DA1 is the fence. Two waits bound it. While
//! the terminal has sent nothing at all the probe waits up to
//! `SILENT_DEADLINE`: Kitty running the client as its own program reads
//! its child's output only once its window is up, 3.5 s on a loaded
//! machine. From the terminal's first byte it waits up to `DEADLINE` for
//! DA1, so a slow machine or a slow SSH hop answers late but whole and
//! keeps its tier and colours. Only a terminal that never answers DA1
//! draws the text tier with 256 colours. After DA1 the probe reads `GRACE`
//! longer for a reply that came out of order (a multiplexer's).

use std::fmt;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;
use zydra_desktop_paint::palette::{Colors, indexed_color};

use super::input::{Token, next_token};
use super::profile::{
    Advertised, GraphicsTier, Identity, NotifySupport, Profile, Terminal, notification_osc, release_supported,
};

/// How long the probe waits for a terminal that has sent nothing yet.
pub const SILENT_DEADLINE: Duration = Duration::from_secs(8);

/// From the terminal's first byte to the DA1 reply, at most.
pub const DEADLINE: Duration = Duration::from_secs(2);

/// How long replies are still taken after DA1.
pub const GRACE: Duration = Duration::from_millis(30);

/// The Kitty graphics query's image id (the guest's `GRAPHICS_PROBE_ID`).
const KITTY_PROBE_ID: u32 = 0x7000_0004;
/// The Kitty graphics query that reads a picture from shared memory
/// (`t=s`): only a terminal on this computer answers OK.
const KITTY_SHM_PROBE_ID: u32 = 0x7000_0005;

/// Identifier of the OSC 99 support query.
const NOTIFY_QUERY_ID: &str = "zydra-q";

/// The 24-bit colour the DECRQSS round trip sets and asks back.
const TRUECOLOR_PROBE: [u8; 3] = [18, 52, 86];

/// Replies kept for diagnostics (`Probe::replies`).
const MAX_KEPT_REPLIES: usize = 64;

/// What the client reads from the environment before it touches the
/// terminal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Env {
    pub term: Option<String>,
    pub colorterm: Option<String>,
    pub term_program: Option<String>,
    /// `WT_SESSION` is set: Windows Terminal started this console.
    pub wt_session: bool,
}

impl Env {
    pub fn from_process() -> Self {
        let var = |name| std::env::var(name).ok().filter(|value: &String| !value.is_empty());
        Self {
            term: var("TERM"),
            colorterm: var("COLORTERM"),
            term_program: var("TERM_PROGRAM"),
            wt_session: var("WT_SESSION").is_some(),
        }
    }

    /// Who the environment says the terminal is, used while XTVERSION names
    /// nobody.
    fn identity(&self) -> Identity {
        match &self.term_program {
            Some(program) => Identity::from_term_program(program),
            None if self.wt_session => Identity { terminal: Terminal::Windows, version: None },
            None => Identity::default(),
        }
    }

    fn colorterm_truecolor(&self) -> bool {
        self.colorterm.as_deref().is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "truecolor" | "24bit"))
    }
}

/// Why the client does not start in this terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// stdin or stdout is not a terminal.
    NotATerminal,
    /// `TERM=dumb`.
    DumbTerminal,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotATerminal => {
                "zydra draws your desktop in a terminal, and its input or output is not one here. \
                 Run it in a terminal, or use `zydra --dump` to print the desktop as text."
            }
            Self::DumbTerminal => {
                "zydra needs a terminal that understands escape sequences, and TERM is `dumb` here. \
                 Use `ssh zydra.sh` from this terminal, or run zydra in a terminal emulator."
            }
        })
    }
}

impl std::error::Error for Refusal {}

/// Whether the client may start: a terminal on stdin and stdout, and not
/// `TERM=dumb`. `--dump` needs no terminal.
pub fn preflight(env: &Env, stdin_terminal: bool, stdout_terminal: bool, dump: bool) -> Result<(), Refusal> {
    if dump {
        return Ok(());
    }
    if !(stdin_terminal && stdout_terminal) {
        return Err(Refusal::NotATerminal);
    }
    if env.term.as_deref() == Some("dumb") {
        return Err(Refusal::DumbTerminal);
    }
    Ok(())
}

/// `preflight` for this process.
pub fn preflight_process(env: &Env, dump: bool) -> Result<(), Refusal> {
    use std::io::IsTerminal;
    preflight(env, io::stdin().is_terminal(), io::stdout().is_terminal(), dump)
}

/// What the probe learned about the terminal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Capabilities {
    /// XTVERSION, else the environment.
    pub identity: Identity,
    pub profile: Profile,
    /// 24-bit colour; 256 colours otherwise.
    pub truecolor: bool,
    /// DEC 2026 synchronized updates.
    pub sync_updates: bool,
    /// DEC 1016 SGR pixel mouse reports.
    pub pixel_mouse: bool,
    /// The Kitty keyboard protocol (a `CSI ? flags u` reply).
    pub kitty_keyboard: bool,
    /// xterm's DEC 1036 (metaSendsEscape) and 1039 (altSendsEscape) exist
    /// and are off: Alt+x would type a Latin-1 character (Alt+x is `ø`)
    /// instead of `ESC x`, so the client turns them on for the desktop.
    pub meta_sends_escape_off: bool,
    pub alt_sends_escape_off: bool,
    /// One cell in pixels, width and height (`CSI 16 t`).
    pub cell_pixels: Option<(u16, u16)>,
    /// The text area in pixels, width and height (`CSI 14 t`).
    pub text_area_pixels: Option<(u16, u16)>,
    pub notify: NotifySupport,
    /// OSC 52 clipboard writes reach the system clipboard (the guest's
    /// `legacy_writes` rule).
    pub osc52: bool,
    /// The terminal answered the DA1 sentinel in time.
    pub answered: bool,
    /// Kitty graphics from shared memory (`t=s`) work: the terminal runs
    /// on this computer.
    pub shm: bool,
    /// The terminal's own colours (OSC 10, 11 and 4, as the host's
    /// `probe_theme` reads them) as the desktop's default theme takes them;
    /// `None` unless it reported both its text and background colours.
    /// Palette entries it did not report are xterm's.
    pub colors: Option<Colors>,
}

impl Capabilities {
    /// Mac Option characters stand for Alt chords here.
    pub fn option_characters(&self) -> bool {
        self.identity.terminal.option_characters()
    }
}

/// One probe round. Pure: the caller writes `request()`, feeds what stdin
/// gives and asks `finish` with the current time (after DA1, `straggle`
/// keeps taking replies for [`GRACE`]).
#[derive(Debug)]
pub struct Probe {
    start: Instant,
    /// When the terminal sent its first byte.
    heard: Option<Instant>,
    /// DA1 came and replies that come after it are still taken
    /// ([`GRACE`]).
    straggling: bool,
    env: Env,
    pending: Vec<u8>,
    answered: bool,
    xtversion: Option<Identity>,
    advertised: Advertised,
    truecolor_echo: bool,
    sync_updates: bool,
    pixel_mouse: bool,
    meta_sends_escape_off: bool,
    alt_sends_escape_off: bool,
    kitty_keyboard: bool,
    shm: bool,
    cell_pixels: Option<(u16, u16)>,
    text_area_pixels: Option<(u16, u16)>,
    notify_answered: bool,
    notify_icon: bool,
    notify_unfocused: bool,
    replies: Vec<Vec<u8>>,
    foreground: Option<[u8; 3]>,
    background: Option<[u8; 3]>,
    palette: [Option<[u8; 3]>; 16],
}

impl Probe {
    /// The queries, DA1 last. The DECRQSS round trip sets a 24-bit
    /// foreground, asks for it back and resets the attributes. The Kitty
    /// graphics query sits between a push and a pop of the window title
    /// (XTWINOPS 22 and 23), as the guest's does: tmux takes every APC for
    /// the pane's title and showed "Gi=1879048196,s=1,..." in its status
    /// bar; its title stack gives the old title back, and terminals
    /// without one ignore both.
    /// The colour queries (OSC 10, 11, and OSC 4 for each of the 16 base
    /// colours, one query each as the host's probe asks) cost no wait: a
    /// terminal answers them before DA1 or never.
    /// `shm` names a shared memory object holding one RGBA pixel: the
    /// second graphics query reads it (`t=s`).
    pub fn request(shm: Option<&str>) -> Vec<u8> {
        let [red, green, blue] = TRUECOLOR_PROBE;
        let palette: String = (0..16).map(|index| format!("\x1b]4;{index};?\x1b\\")).collect();
        let shm = shm.map_or_else(String::new, |name| format!("\x1b_Gi={KITTY_SHM_PROBE_ID},s=1,v=1,a=q,t=s,f=32;{}\x1b\\", base64(name.as_bytes())));
        format!(
            "\x1b[>0q\
             \x1b]1337;ReportCellSize\x1b\\\
             \x1b[22;0t\x1b_Gi={KITTY_PROBE_ID},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\{shm}\x1b[23;0t\
             \x1b[?2;1;0S\
             \x1b]99;i={NOTIFY_QUERY_ID}:p=?;\x1b\\\
             \x1b[?1016$p\x1b[?2026$p\x1b[?1036$p\x1b[?1039$p\
             \x1b[?u\
             \x1b[14t\x1b[16t\
             \x1b]10;?\x1b\\\x1b]11;?\x1b\\{palette}\
             \x1b[38;2;{red};{green};{blue}m\x1bP$qm\x1b\\\x1b[m\
             \x1b[c"
        )
        .into_bytes()
    }

    /// A probe whose request was written at `start`.
    pub fn new(env: Env, start: Instant) -> Self {
        Self {
            start,
            heard: None,
            straggling: false,
            env,
            pending: Vec::new(),
            answered: false,
            xtversion: None,
            advertised: Advertised::default(),
            truecolor_echo: false,
            sync_updates: false,
            pixel_mouse: false,
            meta_sends_escape_off: false,
            alt_sends_escape_off: false,
            kitty_keyboard: false,
            shm: false,
            cell_pixels: None,
            text_area_pixels: None,
            notify_answered: false,
            notify_icon: false,
            notify_unfocused: false,
            replies: Vec::new(),
            foreground: None,
            background: None,
            palette: [None; 16],
        }
    }

    /// Takes the replies that come after DA1 too, as [`run`] does for
    /// [`GRACE`].
    pub fn straggle(&mut self) {
        self.straggling = true;
    }

    /// The terminal sent bytes at `now`; call it before `feed`.
    pub fn heard(&mut self, now: Instant) {
        self.heard.get_or_insert(now);
    }

    /// When the probe gives up waiting for DA1: `SILENT_DEADLINE` after
    /// the request while the terminal has sent nothing, `DEADLINE` after
    /// its first byte once it has.
    pub fn deadline(&self) -> Instant {
        match self.heard {
            None => self.start + SILENT_DEADLINE,
            Some(heard) => heard + DEADLINE,
        }
    }

    /// The terminal answered the DA1 sentinel.
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// The replies consumed so far, for diagnostics.
    pub fn replies(&self) -> &[Vec<u8>] {
        &self.replies
    }

    /// Takes probe replies out of `bytes`; returns everything else in order
    /// (keys typed during the probe), for the input parser. Until the DA1
    /// reply an incomplete escape sequence waits, as it may start a reply.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(bytes);
        let mut passed = Vec::new();
        let mut offset = 0;
        while offset < pending.len() {
            let rest = &pending[offset..];
            if self.answered && !self.straggling {
                passed.extend_from_slice(rest);
                offset = pending.len();
                break;
            }
            if rest[0] != 0x1b {
                let text = rest.iter().position(|byte| *byte == 0x1b).unwrap_or(rest.len());
                passed.extend_from_slice(&rest[..text]);
                offset += text;
                continue;
            }
            let Some((token, length)) = next_token(rest, false) else {
                break;
            };
            if self.consume(token) {
                if self.replies.len() < MAX_KEPT_REPLIES {
                    self.replies.push(rest[..length].to_vec());
                }
            } else {
                passed.extend_from_slice(&rest[..length]);
            }
            offset += length;
        }
        pending.drain(..offset);
        self.pending = pending;
        passed
    }

    /// Bytes held back as a possible reply prefix, for a probe that timed out.
    pub fn take_pending(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }

    /// The capabilities once the terminal answered, or at the deadline the
    /// text tier with 256 colours; `None` while waiting.
    pub fn finish(&self, now: Instant) -> Option<Capabilities> {
        let identity = self.xtversion.unwrap_or_else(|| self.env.identity());
        if !self.answered {
            if now < self.deadline() {
                return None;
            }
            return Some(Capabilities {
                identity,
                profile: Profile { tier: GraphicsTier::Text, ..Profile::choose(identity, Advertised::default()) },
                ..Capabilities::default()
            });
        }
        let xtversion = self.xtversion.unwrap_or_default();
        Some(Capabilities {
            identity,
            profile: Profile::choose(identity, self.advertised),
            truecolor: self.env.colorterm_truecolor() || xtversion.terminal.truecolor() || self.truecolor_echo,
            sync_updates: self.sync_updates,
            pixel_mouse: self.pixel_mouse,
            kitty_keyboard: self.kitty_keyboard,
            meta_sends_escape_off: self.meta_sends_escape_off,
            alt_sends_escape_off: self.alt_sends_escape_off,
            cell_pixels: self.cell_pixels,
            text_area_pixels: self.text_area_pixels,
            notify: NotifySupport {
                osc: if self.notify_answered { 99 } else { notification_osc(xtversion) },
                icon: self.notify_icon,
                unfocused: self.notify_unfocused,
            },
            osc52: release_supported(xtversion) && xtversion.terminal != Terminal::Windows,
            answered: true,
            shm: self.shm && self.advertised.kitty,
            colors: self.colors(),
        })
    }

    /// The terminal's colours as the desktop's default theme takes them,
    /// once it reported its text and background colours.
    fn colors(&self) -> Option<Colors> {
        let palette = std::array::from_fn(|index| self.palette[index].unwrap_or_else(|| indexed_color(index as u8)));
        Some(Colors::from_terminal(self.foreground?, self.background?, palette))
    }

    /// One complete sequence: whether it was a reply. Every control string
    /// is a reply (no key makes one), and so is every `CSI ?` report and
    /// window report; anything else is input.
    fn consume(&mut self, token: Token<'_>) -> bool {
        match token {
            Token::Str { introducer, body } => {
                if let Ok(body) = std::str::from_utf8(body) {
                    match introducer {
                        b'P' => self.device_control(body),
                        b']' => self.operating_system(body),
                        b'_' => self.kitty_graphics(body),
                        _ => {}
                    }
                }
                true
            }
            Token::Csi { private: b'?', params, intermediates, final_byte } => {
                match (intermediates, final_byte) {
                    // DA1, the sentinel. Attribute 4 is Sixel.
                    (b"", b'c') if numeric(params) => {
                        self.answered = true;
                        self.advertised.sixel |= params.split(';').any(|attribute| attribute == "4");
                    }
                    // XTSMGRAPHICS: item 1 (colours) or 2 (geometry); status 0 is success.
                    (b"", b'S') if numeric(params) => {
                        let mut fields = params.split(';');
                        let item = fields.next();
                        self.advertised.sixel |= matches!(item, Some("1" | "2")) && fields.next() == Some("0");
                    }
                    (b"$", b'y') => self.mode_report(params),
                    (b"", b'u') => self.kitty_keyboard |= params.parse::<u16>().is_ok(),
                    _ => {}
                }
                true
            }
            Token::Csi { private: 0, params, intermediates: b"", final_byte: b't' } => {
                self.window_report(params);
                true
            }
            _ => false,
        }
    }

    /// XTVERSION (`>|name version`) and the DECRQSS SGR reply (`1$r...m`).
    fn device_control(&mut self, body: &str) {
        if let Some(version) = body.strip_prefix(">|") {
            self.xtversion = Some(Identity::from_xtversion(version));
        } else if let Some(sgr) = body.strip_prefix("1$r").and_then(|sgr| sgr.strip_suffix('m')) {
            self.truecolor_echo |= echoes_truecolor(sgr);
        }
    }

    fn operating_system(&mut self, body: &str) {
        let Some((command, value)) = body.split_once(';') else {
            return;
        };
        match command {
            "1337" => {
                // `ReportCellSize=height;width[;scale]`: the iTerm2 image protocol.
                if let Some(size) = value.strip_prefix("ReportCellSize=") {
                    let fields: Vec<&str> = size.split(';').collect();
                    let number = |field: &&str| field.parse::<f32>().is_ok_and(|value| value > 0.0);
                    self.advertised.iterm |= (2..=3).contains(&fields.len()) && fields.iter().all(number);
                }
            }
            "99" => self.notify_support(value),
            "10" => self.foreground = parse_color(value).or(self.foreground),
            "11" => self.background = parse_color(value).or(self.background),
            "4" => {
                if let Some(palette) = palette_report(value, self.palette) {
                    self.palette = palette;
                }
            }
            _ => {}
        }
    }

    /// The OSC 99 `p=?` reply: `i=zydra-q:p=?;key=value:key=value`, where
    /// `p` lists payload types and `o` occasions, each comma separated.
    fn notify_support(&mut self, value: &str) {
        let Some((metadata, payload)) = value.split_once(';') else {
            return;
        };
        let mut id = false;
        let mut query = false;
        for pair in metadata.split(':') {
            id |= pair.strip_prefix("i=") == Some(NOTIFY_QUERY_ID);
            query |= pair == "p=?";
        }
        if !(id && query) {
            return;
        }
        self.notify_answered = true;
        for (key, list) in payload.split(':').filter_map(|pair| pair.split_once('=')) {
            let mut items = list.split(',');
            match key {
                "p" => self.notify_icon |= items.any(|item| item == "icon"),
                "o" => self.notify_unfocused |= items.any(|item| item == "unfocused"),
                _ => {}
            }
        }
    }

    /// `Gi=<id>;OK` or an error for the probe's image id.
    fn kitty_graphics(&mut self, body: &str) {
        let Some((header, result)) = body.strip_prefix('G').and_then(|body| body.split_once(';')) else {
            return;
        };
        let id = header.split(',').find_map(|field| field.strip_prefix("i=").and_then(|id| id.parse().ok()));
        match id {
            Some(KITTY_PROBE_ID) => self.advertised.kitty = result == "OK",
            Some(KITTY_SHM_PROBE_ID) => self.shm = result == "OK",
            _ => {}
        }
    }

    /// DECRPM `mode;status`: 1 set, 2 reset, 3 permanently set are
    /// supported; 0 unknown and 4 permanently reset are not.
    fn mode_report(&mut self, params: &str) {
        let Some((mode, status)) = params.split_once(';') else {
            return;
        };
        let supported = matches!(status, "1" | "2" | "3");
        match mode {
            "1016" => self.pixel_mouse = supported,
            "2026" => self.sync_updates = supported,
            "1036" => self.meta_sends_escape_off = status == "2",
            "1039" => self.alt_sends_escape_off = status == "2",
            _ => {}
        }
    }

    /// XTWINOPS `6;height;width` (one cell) and `4;height;width` (the text
    /// area), in pixels.
    fn window_report(&mut self, params: &str) {
        let mut fields = params.split(';');
        let kind = fields.next();
        let mut size = || fields.next()?.parse::<u16>().ok().filter(|value| *value > 0);
        let (Some(height), Some(width)) = (size(), size()) else {
            return;
        };
        if fields.next().is_some() {
            return;
        }
        match kind {
            Some("6") => self.cell_pixels = Some((width, height)),
            Some("4") => self.text_area_pixels = Some((width, height)),
            _ => {}
        }
    }
}

fn numeric(params: &str) -> bool {
    !params.is_empty() && params.bytes().all(|byte| byte.is_ascii_digit() || byte == b';')
}

/// An OSC 4 report, `index;color;index;color...`, applied to `palette`;
/// `None` unless the whole report is valid (the host's `palette_report`).
fn palette_report(value: &str, mut palette: [Option<[u8; 3]>; 16]) -> Option<[Option<[u8; 3]>; 16]> {
    let mut fields = value.split(';');
    while let Some(index) = fields.next() {
        let index = index.parse::<usize>().ok()?;
        let color = fields.next().and_then(parse_color)?;
        if let Some(slot) = palette.get_mut(index) {
            *slot = Some(color);
        }
    }
    Some(palette)
}

/// `#rrggbb` or `rgb:r/g/b` with 1 to 4 hex digits a channel, as
/// terminals report colours (the host's `parse_color`).
fn parse_color(value: &str) -> Option<[u8; 3]> {
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        return Some([u8::from_str_radix(&hex[..2], 16).ok()?, u8::from_str_radix(&hex[2..4], 16).ok()?, u8::from_str_radix(&hex[4..], 16).ok()?]);
    }
    let mut parts = value.strip_prefix("rgb:")?.split('/');
    let mut color = [0; 3];
    for channel in &mut color {
        let part = parts.next()?;
        if !(1..=4).contains(&part.len()) || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(part, 16).ok()?;
        let max = (1u32 << (part.len() * 4)) - 1;
        *channel = ((value * 255 + max / 2) / max) as u8;
    }
    parts.next().is_none().then_some(color)
}

/// Whether an SGR report holds the probe's 24-bit foreground, in any of the
/// forms terminals write it: `38;2;r;g;b`, `38:2:r:g:b`, `38:2::r:g:b` or
/// `38:2:<colour space>:r:g:b`.
fn echoes_truecolor(sgr: &str) -> bool {
    let fields: Vec<&str> = sgr.split([';', ':']).collect();
    let probe = TRUECOLOR_PROBE.map(|channel| channel.to_string());
    let matches_at = |at: usize| fields.get(at..at + 3).is_some_and(|rgb| rgb.iter().zip(&probe).all(|(a, b)| a == b));
    fields.windows(2).enumerate().any(|(at, pair)| pair == ["38", "2"] && (matches_at(at + 2) || matches_at(at + 3)))
}

/// Writes the probe, reads replies from the stdin reader until the DA1
/// reply or the deadline, then `GRACE` longer for replies out of order, and
/// returns the capabilities with the bytes that were not replies (keys
/// typed meanwhile, or a reply prefix left at the end), which go to the
/// input parser next.
/// `shm` names a shared memory object holding one RGBA pixel for the
/// `t=s` query (`present::kitty::ShmProbe`), or none to skip it.
pub async fn run(out: &mut impl Write, input: &mut UnboundedReceiver<Vec<u8>>, env: Env, shm: Option<&str>) -> io::Result<(Capabilities, Probe, Vec<u8>)> {
    out.write_all(&Probe::request(shm))?;
    out.flush()?;
    let mut probe = Probe::new(env, Instant::now());
    let mut passed = Vec::new();
    let mut grace_until = None;
    loop {
        let now = Instant::now();
        match grace_until {
            Some(until) if now >= until => {
                passed.extend(probe.take_pending());
                let capabilities = probe.finish(now).expect("DA1 came");
                return Ok((capabilities, probe, passed));
            }
            Some(_) => {}
            None => {
                if let Some(capabilities) = probe.finish(now) {
                    if probe.answered() {
                        probe.straggle();
                        grace_until = Some(now + GRACE);
                        continue;
                    }
                    passed.extend(probe.take_pending());
                    return Ok((capabilities, probe, passed));
                }
            }
        }
        let wait = grace_until.unwrap_or_else(|| probe.deadline()).saturating_duration_since(now);
        match tokio::time::timeout(wait, input.recv()).await {
            Ok(Some(bytes)) => {
                probe.heard(Instant::now());
                passed.extend(probe.feed(&bytes));
            }
            Ok(None) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "stdin closed during the terminal probe")),
            Err(_elapsed) => {}
        }
    }
}

#[cfg(test)]
mod tests;

/// `data` in standard base64 with padding.
fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let value = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            out.push(if index <= chunk.len() { char::from(TABLE[(value >> (18 - 6 * index) & 63) as usize]) } else { '=' });
        }
    }
    out
}

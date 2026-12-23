// SPDX-License-Identifier: AGPL-3.0-only
//! A byte pre-scanner in front of the emulator for the OSCs alacritty
//! drops: 7 (the working directory), 9, 99 and 777 (notifications) and 133
//! (prompt and command marks), and for Kitty graphics commands (APC `G`,
//! `mux::graphics`). It splits a feed at the end of each, so the caller
//! feeds the emulator everything up to it first and records a mark (or
//! places a picture) at the cursor as it is right then. The sequence's own
//! bytes stay in the feed (alacritty ignores them). A sequence may span
//! feeds; an OSC longer than 8 KiB is dropped, as the guest drops it, and
//! a graphics command longer than [`MAX_GRAPHICS`].

/// The longest OSC body kept, in bytes.
const MAX_OSC: usize = 8192;
/// The longest graphics command kept, in bytes: a 4K RGBA picture sent in
/// one command, base64.
pub const MAX_GRAPHICS: usize = 48 << 20;
/// Notification text, in bytes, as the guest's notifications carry it.
pub const MAX_TITLE: usize = 256;
pub const MAX_BODY: usize = 1024;
/// The command an OSC 133 C mark may name, in bytes.
const MAX_COMMAND: usize = 1024;

/// What a recognised OSC asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc {
    /// OSC 7: the shell's working directory.
    Cwd(String),
    /// OSC 9, 99 or 777: a desktop notification.
    Notify { title: String, body: String },
    /// OSC 133 A: a prompt starts.
    Prompt,
    /// OSC 133 C: the command line started running.
    Command(String),
    /// OSC 133 D: the command finished.
    Finished(i32),
}

/// One piece of a feed, in order.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    /// Bytes for the emulator.
    Bytes(&'a [u8]),
    /// An OSC that ended with the bytes before it.
    Osc(Osc),
    /// A Kitty graphics command (`ESC _ G ... ESC \`): its body after `G`.
    Graphics(Vec<u8>),
    /// The screen was erased (`CSI 2 J` or `CSI 3 J`): Kitty drops its
    /// pictures with it.
    Erased,
    /// SGR pixel mouse reports (DEC 1016) on or off, which alacritty does
    /// not keep.
    PixelMouse(bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    /// ESC seen.
    Escape,
    /// Inside `ESC ]`.
    Body,
    /// ESC seen inside the body: `ESC \` ends it.
    BodyEscape,
    /// Inside `ESC _` (an APC string).
    Apc,
    /// ESC seen inside an APC string.
    ApcEscape,
    /// Inside `ESC [`, its parameters so far in `csi`.
    Csi,
}

/// The scanner's state between feeds.
#[derive(Default)]
pub struct Scanner {
    state: State,
    body: Vec<u8>,
    overflow: bool,
    /// The APC string so far; kept only when it is a graphics command.
    apc: Vec<u8>,
    /// The APC string is not a graphics command, or grew too long.
    apc_dropped: bool,
    /// A control sequence's parameter and intermediate bytes, a few kept.
    csi: Vec<u8>,
    /// OSC 99 chunks (`d=0`) by notification id, title and body so far.
    pending: Vec<(String, String, String)>,
}

impl Scanner {
    /// Splits `bytes` at the end of each OSC it recognises and hands the
    /// pieces to `each` in order.
    pub fn scan<'a>(&mut self, bytes: &'a [u8], mut each: impl FnMut(Piece<'a>)) {
        let mut from = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            let ended = match (self.state, byte) {
                (State::Ground, 0x1b) => {
                    self.state = State::Escape;
                    false
                }
                (State::Ground, _) => false,
                (State::Escape, b']') => {
                    self.state = State::Body;
                    self.body.clear();
                    self.overflow = false;
                    false
                }
                (State::Escape, b'[') => {
                    self.state = State::Csi;
                    self.csi.clear();
                    false
                }
                (State::Csi, 0x20..=0x3f) => {
                    if self.csi.len() < 16 {
                        self.csi.push(byte);
                    }
                    false
                }
                (State::Csi, final_byte) => {
                    self.state = if final_byte == 0x1b { State::Escape } else { State::Ground };
                    let piece = match (final_byte, self.csi.split_first()) {
                        (b'J', _) if matches!(self.csi.as_slice(), b"2" | b"3") => Some(Piece::Erased),
                        (b'h' | b'l', Some((b'?', modes))) if modes.split(|byte| *byte == b';').any(|mode| mode == b"1016") => Some(Piece::PixelMouse(final_byte == b'h')),
                        _ => None,
                    };
                    if let Some(piece) = piece {
                        each(Piece::Bytes(&bytes[from..=index]));
                        from = index + 1;
                        each(piece);
                    }
                    continue;
                }
                (State::Escape, b'_') => {
                    self.state = State::Apc;
                    self.apc.clear();
                    self.apc_dropped = false;
                    false
                }
                (State::Escape, 0x1b) => false,
                (State::Escape, _) => {
                    self.state = State::Ground;
                    false
                }
                // An APC string ends at ST only (BEL is data, as Kitty reads it).
                (State::Apc, 0x1b) => {
                    self.state = State::ApcEscape;
                    false
                }
                (State::Apc, 0x18 | 0x1a) => {
                    self.state = State::Ground;
                    false
                }
                (State::Apc, _) => {
                    if self.apc.is_empty() && byte != b'G' {
                        self.apc_dropped = true;
                    }
                    if !self.apc_dropped {
                        if self.apc.len() < MAX_GRAPHICS {
                            self.apc.push(byte);
                        } else {
                            self.apc_dropped = true;
                            self.apc = Vec::new();
                        }
                    }
                    false
                }
                (State::ApcEscape, b'\\') => {
                    self.state = State::Ground;
                    if !self.apc_dropped && self.apc.first() == Some(&b'G') {
                        let mut command = std::mem::take(&mut self.apc);
                        command.remove(0);
                        each(Piece::Bytes(&bytes[from..=index]));
                        from = index + 1;
                        each(Piece::Graphics(command));
                    }
                    continue;
                }
                (State::ApcEscape, b']') => {
                    self.body.clear();
                    self.overflow = false;
                    self.state = State::Body;
                    false
                }
                (State::ApcEscape, _) => {
                    self.state = State::Ground;
                    false
                }
                (State::Body, 0x07) => true,
                (State::Body, 0x1b) => {
                    self.state = State::BodyEscape;
                    false
                }
                // CAN and SUB abort a control string.
                (State::Body, 0x18 | 0x1a) => {
                    self.state = State::Ground;
                    false
                }
                (State::Body, _) => {
                    if self.body.len() < MAX_OSC {
                        self.body.push(byte);
                    } else {
                        self.overflow = true;
                    }
                    false
                }
                (State::BodyEscape, b'\\') => true,
                // ESC then anything but `\` ends the string and starts a new
                // escape (as a terminal parses it).
                (State::BodyEscape, b']') => {
                    self.body.clear();
                    self.overflow = false;
                    self.state = State::Body;
                    false
                }
                (State::BodyEscape, _) => {
                    self.state = State::Ground;
                    false
                }
            };
            if ended {
                self.state = State::Ground;
                if !self.overflow
                    && let Some(osc) = self.parse()
                {
                    each(Piece::Bytes(&bytes[from..=index]));
                    from = index + 1;
                    each(Piece::Osc(osc));
                }
            }
        }
        if from < bytes.len() {
            each(Piece::Bytes(&bytes[from..]));
        }
    }

    fn parse(&mut self) -> Option<Osc> {
        let body = String::from_utf8_lossy(&self.body).into_owned();
        let (command, value) = body.split_once(';')?;
        match command {
            "7" => cwd(value).map(Osc::Cwd),
            "9" => {
                // OSC 9;4 is progress, never a notification.
                if value.split_once(';').is_some_and(|(first, _)| first.bytes().all(|byte| byte.is_ascii_digit())) {
                    return None;
                }
                notify(value, "")
            }
            "777" => {
                let rest = value.strip_prefix("notify;")?;
                let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
                notify(title, body)
            }
            "99" => self.kitty_notification(value),
            "133" => {
                let mut parts = value.split(';');
                match parts.next()? {
                    "A" => Some(Osc::Prompt),
                    "C" => Some(Osc::Command(clean(parts.next().unwrap_or(""), MAX_COMMAND))),
                    "D" => Some(Osc::Finished(parts.next().and_then(|code| code.parse().ok()).unwrap_or(0))),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Kitty's OSC 99: `metadata;payload`, metadata `key=value` pairs by
    /// `:`. `p=title` (the default) or `p=body`; `d=0` means more chunks
    /// follow for id `i`; `e=1` means the payload is base64.
    fn kitty_notification(&mut self, value: &str) -> Option<Osc> {
        let (metadata, payload) = value.split_once(';')?;
        let (mut id, mut part, mut done, mut base64) = ("", "title", true, false);
        for pair in metadata.split(':').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=')?;
            match key {
                "i" => id = value,
                "p" => part = value,
                "d" => done = value != "0",
                "e" => base64 = value == "1",
                _ => {}
            }
        }
        // Queries (`p=?`), icons, buttons and close requests show nothing.
        if !matches!(part, "title" | "body") {
            return None;
        }
        let text = if base64 { String::from_utf8(decode_base64(payload)?).ok()? } else { payload.to_owned() };
        let index = match self.pending.iter().position(|(pending, ..)| pending == id) {
            Some(index) => index,
            None => {
                // A bounded table: the oldest unfinished one goes.
                if self.pending.len() >= 8 {
                    self.pending.remove(0);
                }
                self.pending.push((id.to_owned(), String::new(), String::new()));
                self.pending.len() - 1
            }
        };
        let entry = &mut self.pending[index];
        let target = if part == "title" { &mut entry.1 } else { &mut entry.2 };
        if target.len() + text.len() <= MAX_BODY * 4 {
            target.push_str(&text);
        }
        if !done {
            return None;
        }
        let (_, title, body) = self.pending.remove(index);
        notify(&title, &body)
    }
}

/// Text with control characters dropped, cut to `limit` bytes on a
/// character boundary.
pub fn clean(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for char in text.chars().filter(|char| !char.is_control()) {
        if out.len() + char.len_utf8() > limit {
            break;
        }
        out.push(char);
    }
    out
}

fn notify(title: &str, body: &str) -> Option<Osc> {
    let (title, body) = (clean(title, MAX_TITLE), clean(body, MAX_BODY));
    (!title.is_empty() || !body.is_empty()).then_some(Osc::Notify { title, body })
}

/// OSC 7's `file://host/path`, percent-decoded.
fn cwd(value: &str) -> Option<String> {
    let rest = value.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let mut iter = path.bytes();
    while let Some(byte) = iter.next() {
        if byte == b'%' {
            let high = iter.next().and_then(|digit| char::from(digit).to_digit(16))?;
            let low = iter.next().and_then(|digit| char::from(digit).to_digit(16))?;
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(byte);
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    (!path.chars().any(char::is_control)).then_some(path)
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(scanner: &mut Scanner, bytes: &[u8]) -> (Vec<u8>, Vec<Osc>) {
        let (mut passed, mut found) = (Vec::new(), Vec::new());
        scanner.scan(bytes, |piece| match piece {
            Piece::Bytes(bytes) => passed.extend_from_slice(bytes),
            Piece::Osc(osc) => found.push(osc),
            Piece::Graphics(_) | Piece::Erased | Piece::PixelMouse(_) => {}
        });
        (passed, found)
    }

    #[test]
    fn every_byte_reaches_the_emulator_and_the_oscs_come_out_in_order() {
        let mut scanner = Scanner::default();
        let input = b"a\x1b]133;A\x07$ \x1b]133;C\x1b\\out\x1b]133;D;2\x07\x1b]7;file://host/home/ada/my%20dir\x07z";
        let (passed, found) = scan(&mut scanner, input);
        assert_eq!(passed, input);
        assert_eq!(found, [Osc::Prompt, Osc::Command(String::new()), Osc::Finished(2), Osc::Cwd("/home/ada/my dir".into())]);
    }

    #[test]
    fn the_feed_splits_right_after_each_osc() {
        let mut scanner = Scanner::default();
        let mut pieces = Vec::new();
        scanner.scan(b"x\x1b]133;A\x07y", |piece| pieces.push(format!("{piece:?}")));
        assert_eq!(pieces.len(), 3, "{pieces:?}");
        assert!(pieces[0].contains("Bytes") && pieces[1].contains("Prompt") && pieces[2].contains("Bytes"));
    }

    #[test]
    fn a_sequence_split_across_feeds_is_recognised() {
        let mut scanner = Scanner::default();
        assert!(scan(&mut scanner, b"\x1b]777;notify;Bu").1.is_empty());
        assert!(scan(&mut scanner, b"ild;done\x1b").1.is_empty());
        let (_, found) = scan(&mut scanner, b"\\");
        assert_eq!(found, [Osc::Notify { title: "Build".into(), body: "done".into() }]);
    }

    #[test]
    fn notifications_in_each_dialect_and_progress_is_not_one() {
        let mut scanner = Scanner::default();
        let (_, found) = scan(&mut scanner, b"\x1b]9;hi\x07\x1b]9;4;1;50\x07\x1b]99;;plain\x07");
        assert_eq!(found, [Osc::Notify { title: "hi".into(), body: String::new() }, Osc::Notify { title: "plain".into(), body: String::new() }]);
        let (_, found) = scan(&mut scanner, b"\x1b]99;i=1:d=0;Title\x1b\\\x1b]99;i=1:p=body:e=1;Ym9keQ==\x1b\\");
        assert_eq!(found, [Osc::Notify { title: "Title".into(), body: "body".into() }]);
        let (_, found) = scan(&mut scanner, b"\x1b]99;i=zydra-q:p=?;\x07");
        assert!(found.is_empty(), "a support query shows nothing");
    }

    #[test]
    fn controls_are_dropped_and_text_is_cut() {
        let mut scanner = Scanner::default();
        let long = "x".repeat(MAX_TITLE + 10);
        let input = format!("\x1b]777;notify;a\u{9b}b{long};c\x07");
        let (_, found) = scan(&mut scanner, input.as_bytes());
        let Osc::Notify { title, body } = &found[0] else { panic!("{found:?}") };
        assert!(title.starts_with("abx") && title.len() == MAX_TITLE, "{title}");
        assert_eq!(body, "c");
        let oversized = format!("\x1b]9;{}\x07", "y".repeat(MAX_OSC + 1));
        assert!(scan(&mut scanner, oversized.as_bytes()).1.is_empty());
    }

    /// Kitty graphics commands come out whole, split across feeds or not,
    /// with their bytes still in the feed; other APC strings do not.
    #[test]
    fn graphics_commands_come_out_in_order() {
        let mut scanner = Scanner::default();
        let mut pieces = Vec::new();
        let mut passed = Vec::new();
        for feed in [&b"a\x1b_Ga=T,f=100;iVBO"[..], b"Rw==\x1b", b"\\b\x1b_Xnot\x1b\\\x1b_Gi=1,a=q;\x1b\\"] {
            scanner.scan(feed, |piece| match piece {
                Piece::Bytes(bytes) => passed.extend_from_slice(bytes),
                Piece::Graphics(command) => pieces.push(String::from_utf8(command).unwrap()),
                Piece::Erased => pieces.push("erased".into()),
                Piece::PixelMouse(on) => pieces.push(format!("pixels {on}")),
                Piece::Osc(osc) => panic!("{osc:?}"),
            });
        }
        assert_eq!(pieces, ["a=T,f=100;iVBORw==", "i=1,a=q;"]);
        // `clear` erases; erasing below the cursor does not.
        let mut erased = 0;
        scanner.scan(b"\x1b[H\x1b[2J\x1b[3Jx\x1b[J\x1b[0J\x1b[1;5H", |piece| erased += u32::from(matches!(piece, Piece::Erased)));
        assert_eq!(erased, 2);
        let mut modes = Vec::new();
        scanner.scan(b"\x1b[?1003;1016h\x1b[?1016l\x1b[1016h", |piece| {
            if let Piece::PixelMouse(on) = piece {
                modes.push(on);
            }
        });
        assert_eq!(modes, [true, false], "private mode 1016 only");
        assert_eq!(passed, b"a\x1b_Ga=T,f=100;iVBORw==\x1b\\b\x1b_Xnot\x1b\\\x1b_Gi=1,a=q;\x1b\\");
    }
}

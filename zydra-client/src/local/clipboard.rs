// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's copies on this computer's clipboard: through arboard
//! (X11, Wayland's data control protocol, macOS, Windows), else as OSC 52
//! when the probe found that the terminal puts OSC 52 writes on the system
//! clipboard (`Capabilities::osc52`).
//!
//! On Linux and the BSDs arboard needs a display: without `DISPLAY` or
//! `WAYLAND_DISPLAY` (a login over SSH, a console) the copy goes out as
//! OSC 52 to the terminal, which then runs on the computer in front of the
//! user. arboard starts on the first copy; a failure to start or to set
//! the text falls back to OSC 52 too.
//!
//! The text is the server's and is never typed or run: arboard takes it as
//! data, and OSC 52 carries it as base64, which cannot hold a control.

use zydra_proto::ClipboardTarget;
use zydra_proto::clipboard::MAX_TEXT;

use crate::session;

/// Where copies went.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Copied {
    /// The system clipboard, through arboard.
    System,
    /// OSC 52 to the terminal.
    Terminal,
    /// Nowhere: no clipboard here takes it (a primary selection on a
    /// system without one, no display and no OSC 52, or past `MAX_TEXT`).
    Dropped,
}

/// The system clipboard, once tried.
enum System {
    Untried,
    Ready(arboard::Clipboard),
    Unavailable,
}

pub struct Clipboard {
    system: System,
    /// The terminal puts OSC 52 writes on the system clipboard.
    osc52: bool,
    /// Where the last copy went, for the diagnostics.
    last: Option<Copied>,
}

impl Clipboard {
    pub fn new(osc52: bool) -> Self {
        let system = if display_present() { System::Untried } else { System::Unavailable };
        Self { system, osc52, last: None }
    }

    /// A clipboard that never tries arboard: unit tests leave the user's
    /// clipboard alone.
    #[cfg(test)]
    pub fn terminal_only(osc52: bool) -> Self {
        Self { system: System::Unavailable, osc52, last: None }
    }

    /// The terminal was probed again (after a terminal session).
    pub fn configure(&mut self, osc52: bool) {
        self.osc52 = osc52;
    }

    /// Puts `text` on `target`; any OSC 52 it needs is appended to `out`.
    pub fn copy(&mut self, target: ClipboardTarget, text: &str, out: &mut Vec<u8>) -> Copied {
        let copied = self.put(target, text, out);
        session::log(format_args!("clipboard: {} bytes to {target:?}: {copied:?}", text.len()));
        self.last = Some(copied);
        copied
    }

    fn put(&mut self, target: ClipboardTarget, text: &str, out: &mut Vec<u8>) -> Copied {
        if text.len() > MAX_TEXT || (target == ClipboardTarget::Primary && !HAS_PRIMARY) {
            return Copied::Dropped;
        }
        if let Some(system) = self.system() {
            match set(system, target, text) {
                Ok(()) => return Copied::System,
                Err(error) => session::log(format_args!("clipboard: arboard: {error}; trying OSC 52")),
            }
        }
        if !self.osc52 {
            return Copied::Dropped;
        }
        osc52(target, text, out);
        Copied::Terminal
    }

    /// The text `target` holds, for the native window (a terminal pastes by
    /// itself). None when it holds none or cannot be read. It waits for the
    /// program that holds it.
    #[cfg(all(target_os = "linux", feature = "window"))]
    pub fn paste(&mut self, target: ClipboardTarget) -> Option<String> {
        use arboard::{GetExtLinux, LinuxClipboardKind};
        let kind = match target {
            ClipboardTarget::Clipboard => LinuxClipboardKind::Clipboard,
            ClipboardTarget::Primary => LinuxClipboardKind::Primary,
        };
        let read = self.system()?.get().clipboard(kind).text();
        session::log(format_args!("clipboard: read {target:?}: {}", read.as_ref().map_or_else(ToString::to_string, |text| format!("{} bytes", text.len()))));
        read.ok()
    }

    /// arboard, started on first use.
    fn system(&mut self) -> Option<&mut arboard::Clipboard> {
        if let System::Untried = self.system {
            self.system = match arboard::Clipboard::new() {
                Ok(clipboard) => System::Ready(clipboard),
                Err(error) => {
                    session::log(format_args!("clipboard: arboard unavailable: {error}"));
                    System::Unavailable
                }
            };
        }
        match &mut self.system {
            System::Ready(clipboard) => Some(clipboard),
            _ => None,
        }
    }

    /// One line for the diagnostics.
    pub fn describe(&self) -> String {
        let system = match self.system {
            System::Untried => "system clipboard (not used yet)",
            System::Ready(_) => "system clipboard",
            System::Unavailable => "no system clipboard",
        };
        let terminal = if self.osc52 { ", OSC 52 fallback" } else { ", no OSC 52" };
        let last = self.last.map(|last| format!(", last copy: {last:?}")).unwrap_or_default();
        format!("clipboard: {system}{terminal}{last}")
    }
}

/// Systems with a primary selection: X11 and Wayland.
const HAS_PRIMARY: bool = cfg!(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))));

/// Whether arboard can reach a clipboard: always on macOS and Windows; on
/// X11 and Wayland systems only with a display to talk to.
fn display_present() -> bool {
    if !HAS_PRIMARY {
        return true;
    }
    ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn set(clipboard: &mut arboard::Clipboard, target: ClipboardTarget, text: &str) -> Result<(), arboard::Error> {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    let kind = match target {
        ClipboardTarget::Clipboard => LinuxClipboardKind::Clipboard,
        ClipboardTarget::Primary => LinuxClipboardKind::Primary,
    };
    clipboard.set().clipboard(kind).text(text)
}

#[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
fn set(clipboard: &mut arboard::Clipboard, _target: ClipboardTarget, text: &str) -> Result<(), arboard::Error> {
    clipboard.set_text(text)
}

/// OSC 52 setting `target` to `text`: `ESC ] 52 ; c|p ; base64 ST`.
pub fn osc52(target: ClipboardTarget, text: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(match target {
        ClipboardTarget::Clipboard => b"\x1b]52;c;",
        ClipboardTarget::Primary => b"\x1b]52;p;",
    });
    base64(text.as_bytes(), out);
    out.extend_from_slice(b"\x1b\\");
}

/// Standard base64 with padding (RFC 4648 section 4).
fn base64(bytes: &[u8], out: &mut Vec<u8>) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    out.reserve(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(group >> (18 - 6 * index) & 63) as usize]);
            } else {
                out.push(b'=');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(bytes: &[u8]) -> String {
        let mut out = Vec::new();
        base64(bytes, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn base64_matches_rfc_4648() {
        for (plain, expected) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(encoded(plain.as_bytes()), expected, "{plain}");
        }
        assert_eq!(encoded(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn osc_52_carries_any_text_as_base64() {
        let mut out = Vec::new();
        osc52(ClipboardTarget::Clipboard, "a\u{1b}]2;x\u{7}\u{9b}", &mut out);
        osc52(ClipboardTarget::Primary, "hi", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b]52;c;YRtdMjt4B8Kb\x1b\\\x1b]52;p;aGk=\x1b\\");
    }

    #[test]
    fn without_a_system_clipboard_copies_go_to_the_terminal_when_it_takes_them() {
        let mut clipboard = Clipboard::terminal_only(true);
        let mut out = Vec::new();
        assert_eq!(clipboard.copy(ClipboardTarget::Clipboard, "hi", &mut out), Copied::Terminal);
        assert_eq!(out, b"\x1b]52;c;aGk=\x1b\\");
        let mut out = Vec::new();
        let too_long = "x".repeat(MAX_TEXT + 1);
        assert_eq!(clipboard.copy(ClipboardTarget::Clipboard, &too_long, &mut out), Copied::Dropped);
        clipboard.configure(false);
        assert_eq!(clipboard.copy(ClipboardTarget::Clipboard, "hi", &mut out), Copied::Dropped);
        assert!(out.is_empty());
        assert!(clipboard.describe().contains("no system clipboard, no OSC 52, last copy: Dropped"), "{}", clipboard.describe());
    }
}

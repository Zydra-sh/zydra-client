// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's notifications as the terminal's own: OSC 99, 777 or 9,
//! picked as the guest's `encode_notification` picks them (the probe's
//! OSC 99 reply, else the XTVERSION release table, `NotifySupport::osc`).
//!
//! The first scene of each connection counts as history, as in the web
//! app (`render/notifications.ts`): only notifications that arrive after it
//! reach the terminal. The text is the server's, so it goes through
//! [`CellText`] (no C0, DEL or C1 controls) and is cut to a length the
//! terminals show.

use zydra_proto::scene::Notification;

use crate::frame::CellText;
use crate::term::profile::NotifySupport;

/// Characters of a title, and of a body, that reach the terminal.
const MAX_TITLE: usize = 200;
const MAX_BODY: usize = 1000;

pub struct Notifier {
    support: NotifySupport,
    /// The next scene's notifications are history.
    history: bool,
    /// The ids the last scene held.
    seen: Vec<u64>,
    /// DEC 1004: the terminal has focus; `None` before the first report.
    focused: Option<bool>,
}

impl Notifier {
    pub fn new(support: NotifySupport) -> Self {
        Self { support, history: true, seen: Vec::new(), focused: None }
    }

    /// The terminal was probed again (after a terminal session).
    pub fn configure(&mut self, support: NotifySupport) {
        self.support = support;
    }

    /// A new connection: its first scene is history.
    pub fn new_session(&mut self) {
        self.history = true;
    }

    pub fn focus(&mut self, focused: bool) {
        self.focused = Some(focused);
    }

    /// The notifications the scene holds now; writes the new ones.
    pub fn scene(&mut self, notifications: &[Notification], out: &mut Vec<u8>) {
        if !std::mem::take(&mut self.history) {
            for notification in notifications.iter().filter(|notification| !self.seen.contains(&notification.id)) {
                if self.wanted() {
                    let title = if notification.title.trim().is_empty() { &notification.app } else { &notification.title };
                    encode(self.support, &clip(title, MAX_TITLE), &clip(&notification.body, MAX_BODY), out);
                }
            }
        }
        self.seen.clear();
        self.seen.extend(notifications.iter().map(|notification| notification.id));
    }

    /// Whether a new notification goes to the terminal. A terminal with
    /// focus shows the desktop, which draws its notifications itself, so
    /// it gets none, unless OSC 99 lets the terminal decide (`o=unfocused`).
    fn wanted(&self) -> bool {
        match self.support.osc {
            0 => false,
            99 if self.support.unfocused => true,
            _ => self.focused != Some(true),
        }
    }
}

/// `text` without controls, at most `max` characters.
fn clip(text: &str, max: usize) -> CellText {
    let text = CellText::new(text);
    match text.as_str().char_indices().nth(max) {
        Some((end, _)) => CellText::new(&text.as_str()[..end]),
        None => text,
    }
}

/// One notification in the terminal's dialect, as the guest encodes it
/// (`terminal::capabilities::encode_notification`), with OSC 99's
/// `o=unfocused` where the terminal listed it. Nothing for `osc` 0.
pub fn encode(support: NotifySupport, title: &CellText, body: &CellText, out: &mut Vec<u8>) {
    let (title, body) = (title.as_str(), body.as_str());
    let mut osc = |command: &str, value: &str| {
        out.extend_from_slice(b"\x1b]");
        out.extend_from_slice(command.as_bytes());
        out.push(b';');
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\x1b\\");
    };
    match support.osc {
        99 => {
            // No ids and no activation action: nothing listens for reports.
            let occasion = if support.unfocused { ":o=unfocused" } else { "" };
            if body.is_empty() {
                osc("99", &format!("a=-focus{occasion};{title}"));
            } else {
                osc("99", &format!("a=-focus{occasion}:d=0;{title}"));
                osc("99", &format!("a=-focus:p=body;{body}"));
            }
        }
        777 => osc("777", &format!("notify;{};{body}", title.replace(';', " "))),
        9 => {
            let text = if body.is_empty() { title.to_owned() } else { format!("{title}: {body}") };
            // The prefix keeps the title from reading as an OSC 9
            // subcommand (ConEmu's `9;4;...` progress).
            osc("9", &format!("Notification: {text}"));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: u64, title: &str, body: &str) -> Notification {
        Notification { id, window: None, app: "app".into(), title: title.into(), body: body.into() }
    }

    fn support(osc: u16, unfocused: bool) -> NotifySupport {
        NotifySupport { osc, icon: false, unfocused }
    }

    fn written(notifier: &mut Notifier, notifications: &[Notification]) -> String {
        let mut out = Vec::new();
        notifier.scene(notifications, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn each_dialect_as_the_guest_writes_it() {
        let encoded = |support: NotifySupport, title: &str, body: &str| {
            let mut out = Vec::new();
            encode(support, &CellText::new(title), &CellText::new(body), &mut out);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(encoded(support(99, false), "Build", ""), "\x1b]99;a=-focus;Build\x1b\\");
        assert_eq!(
            encoded(support(99, true), "Build", "done; 3 s"),
            "\x1b]99;a=-focus:o=unfocused:d=0;Build\x1b\\\x1b]99;a=-focus:p=body;done; 3 s\x1b\\"
        );
        assert_eq!(encoded(support(777, false), "a;b", "c"), "\x1b]777;notify;a b;c\x1b\\");
        assert_eq!(encoded(support(9, false), "4;1", "x"), "\x1b]9;Notification: 4;1: x\x1b\\");
        assert_eq!(encoded(support(9, false), "t", ""), "\x1b]9;Notification: t\x1b\\");
        assert_eq!(encoded(support(0, false), "t", "b"), "");
    }

    #[test]
    fn the_first_scene_is_history_and_later_ones_notify_once() {
        let mut notifier = Notifier::new(support(777, false));
        assert_eq!(written(&mut notifier, &[note(1, "old", "")]), "");
        assert_eq!(written(&mut notifier, &[note(1, "old", ""), note(2, "new", "b")]), "\x1b]777;notify;new;b\x1b\\");
        assert_eq!(written(&mut notifier, &[note(1, "old", ""), note(2, "new", "b")]), "");
        // An empty title falls back to the app's name.
        assert_eq!(written(&mut notifier, &[note(3, " ", "b")]), "\x1b]777;notify;app;b\x1b\\");
        // A new connection's first scene is history again.
        notifier.new_session();
        assert_eq!(written(&mut notifier, &[note(4, "again", "")]), "");
        assert_eq!(written(&mut notifier, &[note(4, "again", ""), note(5, "fresh", "")]), "\x1b]777;notify;fresh;\x1b\\");
    }

    #[test]
    fn a_focused_terminal_gets_none_unless_osc_99_decides() {
        let mut notifier = Notifier::new(support(777, false));
        written(&mut notifier, &[]);
        notifier.focus(true);
        assert_eq!(written(&mut notifier, &[note(1, "t", "")]), "");
        notifier.focus(false);
        assert_eq!(written(&mut notifier, &[note(1, "t", ""), note(2, "u", "")]), "\x1b]777;notify;u;\x1b\\");
        let mut notifier = Notifier::new(support(99, true));
        written(&mut notifier, &[]);
        notifier.focus(true);
        assert_eq!(written(&mut notifier, &[note(1, "t", "")]), "\x1b]99;a=-focus:o=unfocused;t\x1b\\");
        let mut notifier = Notifier::new(support(0, false));
        written(&mut notifier, &[]);
        assert_eq!(written(&mut notifier, &[note(1, "t", "")]), "");
    }

    #[test]
    fn hostile_text_loses_its_controls_and_is_cut() {
        let mut notifier = Notifier::new(support(99, false));
        written(&mut notifier, &[]);
        let title = "a\u{1b}]52;c;cHduZWQ=\u{7}b\u{9d}2;x\u{9c}";
        let body = format!("\u{1b}P$q\u{1b}\\{}", "z".repeat(2000));
        let out = written(&mut notifier, &[note(1, title, &body)]);
        assert_eq!(out, format!("\x1b]99;a=-focus:d=0;a]52;c;cHduZWQ=b2;x\x1b\\\x1b]99;a=-focus:p=body;P$q\\{}\x1b\\", "z".repeat(MAX_BODY - 4)));
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! What the client does on this computer: the clipboard through arboard
//! with an OSC 52 fallback (`clipboard.rs`), OSC 99/777/9 notifications
//! (`notify.rs`), OSC 8 links behind the scheme gate (`links.rs`), OSC 22
//! pointer shapes (`pointer.rs`), and the Alt+Shift+Z menu (`menu.rs`).
//!
//! The app loop holds one [`Local`] and calls it at these points:
//! - [`Local::new`] after the probe, [`Local::configure`] after the probe
//!   that follows a terminal session;
//! - [`Local::new_session`] when a connection starts, [`Local::batch`] with
//!   each batch of session events (clipboard copies);
//! - [`Local::focus`] with DEC 1004 focus reports;
//! - the menu: [`menu::is_menu_key`] opens it with [`Local::open_menu`];
//!   while [`Local::menu_open`], every input goes to [`Local::menu_input`];
//!   [`Local::draw_menu`] draws it over the frame before presenting;
//! - [`Local::scene`] with the mirror's notifications while it draws, and
//!   [`Local::after_present`] with the frame just presented: the pointer
//!   shape, and the bytes the calls above left (OSC 52, notifications);
//! - [`Local::leave`] before a terminal session and on quit.
//!
//! OSC 8 is not written here: presenters write it through
//! [`links::LinkPen`] from the cells' [`links::Link`]s.
//!
//! Everything written here is the client's own sequence around server text
//! that went through [`crate::frame::CellText`] (notifications), base64
//! (OSC 52) or a fixed table (pointer names).

pub mod clipboard;
pub mod links;
pub mod menu;
pub mod notify;
pub mod pointer;

use zydra_proto::scene::Notification;
use zydra_proto::{ClipboardTarget, Events};

use crate::frame::{CellText, Frame, ImageStore, PointerShape};
use crate::side::{Look, Side};
use crate::session;
use crate::term::input::Event;
use crate::term::probe::Capabilities;

pub use menu::{MenuAction, MenuContext};

pub struct Local {
    capabilities: Capabilities,
    /// The `--tier` name drawn with, for the diagnostics.
    tier: &'static str,
    host: String,
    clipboard: clipboard::Clipboard,
    notifier: notify::Notifier,
    pointer: pointer::PointerOut,
    menu: menu::Menu,
    /// What the app's state was when the menu opened, for the diagnostics.
    status: String,
    /// Bytes for the terminal, written after the next frame.
    pending: Vec<u8>,
}

impl Local {
    pub fn new(capabilities: &Capabilities, tier: &'static str, host: &str) -> Self {
        Self {
            capabilities: *capabilities,
            tier,
            host: host.to_owned(),
            clipboard: clipboard::Clipboard::new(capabilities.osc52),
            notifier: notify::Notifier::new(capabilities.notify),
            pointer: pointer::PointerOut::new(capabilities.identity),
            menu: menu::Menu::default(),
            status: String::new(),
            pending: Vec::new(),
        }
    }

    /// The terminal was probed again (after a terminal session): it may be
    /// another one, and it shows its own pointer.
    pub fn configure(&mut self, capabilities: &Capabilities) {
        self.capabilities = *capabilities;
        self.clipboard.configure(capabilities.osc52);
        self.notifier.configure(capabilities.notify);
        self.pointer.configure(capabilities.identity);
        self.menu.close();
    }

    /// A connection starts: its first scene's notifications are history.
    pub fn new_session(&mut self) {
        self.notifier.new_session();
    }

    /// One batch of session events: clipboard copies go to the clipboard.
    pub fn batch(&mut self, events: &Events) {
        for copy in &events.clipboard {
            self.clipboard.copy(copy.target, &copy.text, &mut self.pending);
        }
    }

    pub fn focus(&mut self, focused: bool) {
        self.notifier.focus(focused);
    }

    pub fn menu_open(&self) -> bool {
        self.menu.is_open()
    }

    /// Opens the menu; `status` is the app's state in a few words, for the
    /// diagnostics.
    pub fn open_menu(&mut self, context: MenuContext, status: &str) {
        status.clone_into(&mut self.status);
        self.menu.open(context);
    }

    /// Input while the menu is open: what the app should do, if anything.
    /// Copy diagnostics is done here, and the menu says where they went.
    pub fn menu_input(&mut self, event: &Event) -> Option<MenuAction> {
        match self.menu.input(event) {
            menu::Outcome::Action(action) => Some(action),
            menu::Outcome::CopyDiagnostics => {
                let diagnostics = self.diagnostics();
                session::log(format_args!("diagnostics:\n{diagnostics}"));
                let note = match self.clipboard.copy(ClipboardTarget::Clipboard, &diagnostics, &mut self.pending) {
                    clipboard::Copied::System => "Diagnostics copied to the clipboard.",
                    clipboard::Copied::Terminal => "Diagnostics sent to the terminal's clipboard.",
                    clipboard::Copied::Dropped => "No clipboard here; the diagnostics went to the log.",
                };
                self.menu.note(CellText::new(note));
                None
            }
            menu::Outcome::Closed | menu::Outcome::Taken => None,
        }
    }

    pub fn draw_menu(&mut self, frame: &mut Frame, side: &mut Side, look: &Look, images: &mut ImageStore) {
        self.menu.draw(frame, side, look, images);
    }

    /// The notifications the drawn scene holds.
    pub fn scene(&mut self, notifications: &[Notification]) {
        self.notifier.scene(notifications, &mut self.pending);
    }

    /// After `frame` was presented into `out`: its pointer shape (the
    /// default while the menu is open), then what is pending.
    pub fn after_present(&mut self, frame: &Frame, out: &mut Vec<u8>) {
        let shape = if self.menu.is_open() { PointerShape::DEFAULT } else { frame.pointer };
        self.pointer.show(shape, out);
        out.append(&mut self.pending);
    }

    /// Gives the terminal its own pointer back. Pending bytes wait for the
    /// next frame.
    pub fn leave(&mut self, out: &mut Vec<u8>) {
        self.pointer.leave(out);
        self.menu.close();
    }

    /// What Copy diagnostics copies: no keys, no host key, no screen text.
    fn diagnostics(&self) -> String {
        let capabilities = &self.capabilities;
        let identity = capabilities.identity;
        let version = identity.version.map(|(major, minor, patch)| format!(" {major}.{minor}.{patch}")).unwrap_or_default();
        let yes = |value: bool| if value { "yes" } else { "no" };
        let cell = capabilities.cell_pixels.map(|(width, height)| format!("{width}x{height} px")).unwrap_or_else(|| "unknown".into());
        let notify = match capabilities.notify.osc {
            0 => "none".to_owned(),
            osc => format!("OSC {osc}{}", if capabilities.notify.unfocused { " (when unfocused)" } else { "" }),
        };
        [
            format!("zydra {} ({} {})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH),
            format!("terminal: {:?}{version}; probe answered: {}", identity.terminal, yes(capabilities.answered)),
            format!(
                "tier: {}; truecolor: {}; synchronized updates: {}; Kitty keyboard: {}; pixel mouse: {}; cell: {cell}",
                self.tier,
                yes(capabilities.truecolor),
                yes(capabilities.sync_updates),
                yes(capabilities.kitty_keyboard),
                yes(capabilities.pixel_mouse),
            ),
            format!("notifications: {notify}; pointer shapes: {}", yes(self.pointer.supported())),
            self.clipboard.describe(),
            format!("host: {}; {}", self.host, self.status),
        ]
        .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use zydra_proto::client::ClipboardCopy;

    use super::*;
    use crate::term::profile::{Identity, NotifySupport};

    fn kitty() -> Capabilities {
        Capabilities {
            identity: Identity::from_xtversion("kitty(0.40.1)"),
            notify: NotifySupport { osc: 99, icon: false, unfocused: false },
            osc52: true,
            answered: true,
            ..Capabilities::default()
        }
    }

    fn local() -> Local {
        let mut local = Local::new(&kitty(), "text", "zydra.sh");
        // No arboard in unit tests: copies take the OSC 52 path.
        local.clipboard = clipboard::Clipboard::terminal_only(true);
        local
    }

    #[test]
    fn copies_notifications_and_the_pointer_follow_the_frame() {
        let mut local = local();
        let events = Events { clipboard: vec![ClipboardCopy { target: ClipboardTarget::Clipboard, text: "hi".into() }], ..Events::default() };
        local.batch(&events);
        let note = |id| Notification { id, window: None, app: "a".into(), title: "t".into(), body: String::new() };
        local.scene(&[note(1)]);
        local.scene(&[note(1), note(2)]);
        let mut frame = Frame::default();
        frame.pointer = PointerShape::HAND;
        let mut out = Vec::new();
        local.after_present(&frame, &mut out);
        local.leave(&mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\x1b]22;pointer\x1b\\\x1b]52;c;aGk=\x1b\\\x1b]99;a=-focus;t\x1b\\\x1b]22;\x1b\\"
        );
    }

    #[test]
    fn diagnostics_name_the_terminal_and_paths_but_no_secrets() {
        let mut local = local();
        local.open_menu(MenuContext { plain: false, windows: Vec::new(), update: None }, "desktop");
        let diagnostics = local.diagnostics();
        assert!(diagnostics.starts_with(concat!("zydra ", env!("CARGO_PKG_VERSION"))), "{diagnostics}");
        assert!(diagnostics.contains("terminal: Kitty 0.40.1; probe answered: yes"), "{diagnostics}");
        assert!(diagnostics.contains("notifications: OSC 99; pointer shapes: yes"), "{diagnostics}");
        assert!(diagnostics.contains("host: zydra.sh; desktop"), "{diagnostics}");
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The mouse pointer's shape, Kitty's OSC 22
//! (<https://sw.kovidgoyal.net/kitty/pointer-shapes/>): the frame's
//! [`PointerShape`] as a CSS cursor name, written when it changes and only
//! to terminals that implement it. The names are the ones the guest maps
//! from (`ui/client.rs`), so a shape goes out as it came in. A shape the
//! client does not know is the default.

use crate::frame::PointerShape;
use crate::term::profile::{Identity, Terminal};

/// Whether the terminal changes its pointer on OSC 22: Kitty since 0.31.0
/// (its changelog), foot since 1.12.0 (its changelog; invalid names crashed
/// it before 1.19.0, and the client sends only valid ones), Ghostty since
/// 1.0 (ghostty.org/docs/vt/osc/22). Others ignore an unknown OSC, but a
/// terminal that does not implement it is not sent one.
pub fn supported(identity: Identity) -> bool {
    match identity.terminal {
        Terminal::Kitty => identity.at_least((0, 31, 0)),
        Terminal::Foot => identity.at_least((1, 12, 0)),
        Terminal::Ghostty => identity.at_least((1, 0, 0)),
        _ => false,
    }
}

/// The CSS cursor name of `shape`.
pub fn name(shape: PointerShape) -> &'static str {
    match shape {
        PointerShape::TEXT => "text",
        PointerShape::HAND => "pointer",
        PointerShape::GRAB => "grab",
        PointerShape::GRABBING => "grabbing",
        PointerShape::RESIZE_COLUMN => "ew-resize",
        PointerShape::RESIZE_ROW => "ns-resize",
        PointerShape::CROSSHAIR => "crosshair",
        PointerShape::WAIT => "wait",
        PointerShape::NOT_ALLOWED => "not-allowed",
        // HIDDEN: a pixel window draws its own pointer, which a terminal
        // client cannot show, so the terminal's stays.
        _ => "default",
    }
}

/// What the terminal's pointer shows.
pub struct PointerOut {
    supported: bool,
    /// The name written last; `None` once the terminal is back to its own.
    shown: Option<&'static str>,
}

impl PointerOut {
    pub fn new(identity: Identity) -> Self {
        Self { supported: supported(identity), shown: None }
    }

    /// The terminal was probed again (after a terminal session).
    pub fn configure(&mut self, identity: Identity) {
        self.supported = supported(identity);
        self.shown = None;
    }

    pub fn supported(&self) -> bool {
        self.supported
    }

    /// Writes `shape` if the terminal shows another one.
    pub fn show(&mut self, shape: PointerShape, out: &mut Vec<u8>) {
        let name = name(shape);
        if !self.supported || self.shown == Some(name) {
            return;
        }
        out.extend_from_slice(b"\x1b]22;");
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"\x1b\\");
        self.shown = Some(name);
    }

    /// Gives the terminal its own pointer back (an empty name resets it):
    /// before a terminal session or on quit.
    pub fn leave(&mut self, out: &mut Vec<u8>) {
        if self.shown.take().is_some() {
            out.extend_from_slice(b"\x1b]22;\x1b\\");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(report: &str) -> Identity {
        Identity::from_xtversion(report)
    }

    #[test]
    fn only_terminals_that_implement_it_get_shapes() {
        for (report, expected) in [
            ("kitty(0.31.0)", true),
            ("kitty(0.30.1)", false),
            ("foot(1.20.2)", true),
            ("foot(1.11.0)", false),
            ("ghostty 1.3.1", true),
            ("WezTerm 20240203-110809-5046fc22", false),
            ("XTerm(410)", false),
            ("tmux 3.6a", false),
        ] {
            assert_eq!(supported(identity(report)), expected, "{report}");
        }
        assert!(!supported(Identity::default()));
    }

    #[test]
    fn shapes_go_out_when_they_change_and_leave_resets() {
        let mut pointer = PointerOut::new(identity("kitty(0.40.1)"));
        let mut out = Vec::new();
        pointer.show(PointerShape::DEFAULT, &mut out);
        pointer.show(PointerShape::DEFAULT, &mut out);
        pointer.show(PointerShape::HAND, &mut out);
        pointer.show(PointerShape(200), &mut out);
        pointer.show(PointerShape::HIDDEN, &mut out);
        pointer.leave(&mut out);
        pointer.leave(&mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\x1b]22;default\x1b\\\x1b]22;pointer\x1b\\\x1b]22;default\x1b\\\x1b]22;\x1b\\"
        );
        let mut pointer = PointerOut::new(identity("WezTerm 20240203-110809-5046fc22"));
        let mut out = Vec::new();
        pointer.show(PointerShape::HAND, &mut out);
        pointer.leave(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn every_known_shape_has_its_own_name() {
        let names: Vec<_> = (0..=9).map(|shape| name(PointerShape(shape))).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "{names:?}");
        assert!(names.iter().all(|name| name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'-')));
    }
}

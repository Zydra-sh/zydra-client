// SPDX-License-Identifier: AGPL-3.0-only
//! OSC 8 hyperlinks behind the scheme gate, because guest output is
//! untrusted. A pane's link table comes from the guest, where any program
//! can print any URI. Only http, https and mailto targets become links
//! ([`Hyperlink::is_safe_scheme`]); anything else is drawn as plain text.
//!
//! [`Link`] is the only form a target reaches a presenter in, and
//! [`LinkPen`] is the only writer of OSC 8: presenters call
//! [`LinkPen::set`] before each cell's text and [`LinkPen::finish`] at the
//! end of a frame.

use std::fmt::Write as _;
use std::sync::Arc;

use zydra_proto::pane::Hyperlink;

/// The longest target written, after percent-encoding. VTE ignores longer
/// ones and Kitty caps theirs near this; a longer link shows as text.
pub const MAX_TARGET: usize = 2048;

/// A link target the client may write into OSC 8: an http, https or mailto
/// URI of printable ASCII only (bytes 0x21 to 0x7E; everything else is
/// percent-encoded), at most [`MAX_TARGET`] bytes. It cannot hold ESC, BEL,
/// a C1 control or a space, so it cannot end the OSC early or start
/// another sequence. Cells compare by target.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Link(Arc<str>);

impl Link {
    /// The pane's link as a writable target, `None` when the gate refuses
    /// it.
    pub fn new(link: &Hyperlink) -> Option<Self> {
        if !link.is_safe_scheme() {
            return None;
        }
        let mut target = String::with_capacity(link.uri.len());
        for byte in link.uri.bytes() {
            if (0x21..=0x7e).contains(&byte) {
                target.push(char::from(byte));
            } else {
                let _ = write!(target, "%{byte:02X}");
            }
            if target.len() > MAX_TARGET {
                return None;
            }
        }
        Some(Self(target.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A pane's link table behind the gate, each id gated once per frame (the
/// renderer's view of `PaneMirror::links`). The default holds no links,
/// for panels.
#[derive(Debug, Default)]
pub struct PaneLinks<'a> {
    table: &'a [Hyperlink],
    gated: Vec<(u32, Option<Link>)>,
}

impl<'a> PaneLinks<'a> {
    pub fn new(table: &'a [Hyperlink]) -> Self {
        Self { table, gated: Vec::new() }
    }

    /// The link a run's `link` id names, `None` for 0, an id the table
    /// lacks or a target the gate refuses.
    pub fn get(&mut self, id: u32) -> Option<Link> {
        if id == 0 {
            return None;
        }
        if let Some((_, link)) = self.gated.iter().find(|(held, _)| *held == id) {
            return link.clone();
        }
        let link = self.table.iter().find(|link| link.id == id).and_then(Link::new);
        self.gated.push((id, link.clone()));
        link
    }
}

/// The link the terminal draws with, written only when it changes.
#[derive(Debug, Default)]
pub struct LinkPen {
    open: Option<Link>,
}

impl LinkPen {
    /// Makes `link` the terminal's current hyperlink before a cell's text.
    pub fn set(&mut self, link: Option<&Link>, out: &mut Vec<u8>) {
        if self.open.as_ref() == link {
            return;
        }
        out.extend_from_slice(b"\x1b]8;;");
        if let Some(link) = link {
            out.extend_from_slice(link.as_str().as_bytes());
        }
        out.extend_from_slice(b"\x1b\\");
        self.open = link.cloned();
    }

    /// Ends the open link, if any: after a frame, so no later text (the
    /// cursor's moves, another presenter, a terminal session) links.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        self.set(None, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(uri: &str) -> Option<Link> {
        Link::new(&Hyperlink { id: 1, uri: uri.to_owned() })
    }

    #[test]
    fn only_http_https_and_mailto_pass_the_gate() {
        for safe in ["https://zydra.sh/", "HTTP://example.com/a?b=c;d", "mailto:a@b.c", "https://x/#frag"] {
            assert_eq!(link(safe).map(|link| link.as_str().to_owned()).as_deref(), Some(safe), "{safe}");
        }
        for unsafe_uri in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>",
            "ssh://host",
            " https://x",
            "\thttps://x",
            "https",
            "",
            "ht\u{1b}tps://x",
            "https://x/\u{1b}]52;c;cHduZWQ=\u{7}",
            "https://x/\u{9d}2;title\u{9c}",
            "https://x/\u{7f}",
            "https://x/\u{1b}\\",
        ] {
            assert_eq!(link(unsafe_uri), None, "{unsafe_uri:?}");
        }
    }

    #[test]
    fn targets_are_printable_ascii_and_bounded() {
        let link = link("https://zydra.sh/ä b\"<>").unwrap();
        assert_eq!(link.as_str(), "https://zydra.sh/%C3%A4%20b\"<>");
        let long = format!("https://zydra.sh/{}", "a".repeat(MAX_TARGET));
        assert_eq!(super::Link::new(&Hyperlink { id: 1, uri: long }), None);
        let fits = format!("https://{}", "a".repeat(MAX_TARGET - 8));
        assert_eq!(super::Link::new(&Hyperlink { id: 1, uri: fits }).map(|link| link.as_str().len()), Some(MAX_TARGET));
    }

    #[test]
    fn the_pen_writes_changes_only_and_closes_at_the_end() {
        let (a, b) = (link("https://a/").unwrap(), link("https://b/").unwrap());
        let mut pen = LinkPen::default();
        let mut out = Vec::new();
        pen.set(None, &mut out);
        assert!(out.is_empty());
        pen.set(Some(&a), &mut out);
        pen.set(Some(&a), &mut out);
        pen.set(Some(&b), &mut out);
        pen.set(None, &mut out);
        pen.set(Some(&a), &mut out);
        pen.finish(&mut out);
        pen.finish(&mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\x1b]8;;https://a/\x1b\\\x1b]8;;https://b/\x1b\\\x1b]8;;\x1b\\\x1b]8;;https://a/\x1b\\\x1b]8;;\x1b\\"
        );
    }
}

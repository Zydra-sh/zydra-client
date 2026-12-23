// SPDX-License-Identifier: AGPL-3.0-only
//! Per-terminal profiles, ported from the guest's `terminal/profile.rs` (the
//! same tier order and quirk table). The probe learns who the terminal is
//! (XTVERSION, else `TERM_PROGRAM` or `WT_SESSION` from the local
//! environment) and what it advertises (a Kitty graphics reply, Sixel in DA1
//! or XTSMGRAPHICS, an iTerm2 `ReportCellSize` reply). A profile turns that
//! into how the client draws there: the tier and the way the tier is used.
//! Version bounds encode known bugs.
//!
//! Replies the guest measured on 2026-10-16 (nixpkgs builds, local):
//!
//! | terminal | XTVERSION | DA1 | Kitty | 1337 cell size |
//! |---|---|---|---|---|
//! | Kitty 0.48.2 | `kitty(0.48.2)` | `62;52;` | OK | no |
//! | WezTerm 0-unstable-2026-03-31 | `WezTerm 0-unstable-2026-03-31` | `65;4;6;18;22;52` | OK | yes |
//! | Ghostty 1.3.1 | `ghostty 1.3.1` | `62;22;52` | OK | no |
//! | Konsole 26.04.3 | `Konsole 26.04.3` | `62;1;4` | OK | yes |
//! | xterm 410 (`-ti vt340`) | `XTerm(410)` | `63;...;4;...` | no | no |
//! | Alacritty 0.17.0 | none | `6` | no | no |
//! | tmux 3.6a (in Kitty) | `tmux 3.6a` | `1;2;4` | no | no |

/// How the terminal shows composed pixels, best first.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GraphicsTier {
    Kitty,
    /// iTerm2 inline images (`OSC 1337 ; File=`).
    Iterm,
    Sixel,
    /// No image protocol: half blocks and box drawing. Always works.
    #[default]
    Text,
}

impl GraphicsTier {
    /// The tiers that paint images into cells. They never paint the last
    /// row: an image there could scroll the screen.
    pub fn paints_images(self) -> bool {
        matches!(self, Self::Iterm | Self::Sixel)
    }

    /// The `--tier` name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Kitty => "kitty",
            Self::Iterm => "iterm",
            Self::Sixel => "sixel",
            Self::Text => "text",
        }
    }
}

/// A terminal release: major, minor, patch. WezTerm's date versions put the
/// date in `major` (`20240203-110809-5046fc22` and nixpkgs'
/// `0-unstable-2026-03-31` both give `(yyyymmdd, 0, 0)`).
pub type Version = (u32, u32, u32);

/// The terminal programs a profile tells apart.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Terminal {
    #[default]
    Unknown,
    Kitty,
    WezTerm,
    Ghostty,
    Iterm,
    Windows,
    Konsole,
    Foot,
    Xterm,
    Mlterm,
    Vte,
    /// tmux and screen answer the probe themselves; the terminal behind them
    /// stays unknown. They get the text tier (`Profile::choose`).
    Multiplexer,
}

impl Terminal {
    /// The terminal may be a Mac one whose Option key types characters
    /// (Option+Shift+Q is Œ): iTerm2, and terminals that name nobody, as
    /// Terminal.app does. The input parser then reads a lone Mac Option
    /// character as its Alt chord (`input::Parser::set_option_chords`). Any
    /// other named terminal runs on Linux or Windows too, where a keyboard
    /// layout may type those characters.
    pub fn option_characters(self) -> bool {
        matches!(self, Self::Iterm | Self::Unknown)
    }

    /// The terminal draws 24-bit colour as given. xterm maps it to its
    /// palette unless built and started for direct colour, and a
    /// multiplexer depends on its own configuration, so neither is listed:
    /// `COLORTERM` or the DECRQSS round trip decide for them.
    pub fn truecolor(self) -> bool {
        matches!(
            self,
            Self::Kitty
                | Self::WezTerm
                | Self::Ghostty
                | Self::Iterm
                | Self::Windows
                | Self::Konsole
                | Self::Foot
                | Self::Mlterm
                | Self::Vte
        )
    }
}

/// Who the terminal says it is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Identity {
    pub terminal: Terminal,
    pub version: Option<Version>,
}

impl Identity {
    /// The text of an XTVERSION report (`\eP>|text\e\\`).
    pub fn from_xtversion(report: &str) -> Self {
        let lower = report.trim().to_ascii_lowercase();
        // `name(version)` (kitty, XTerm, foot, mlterm, VTE) or `name version`.
        let (name, version) = match lower.split_once('(') {
            Some((name, rest)) if rest.ends_with(')') && !name.contains(' ') => (name, &rest[..rest.len() - 1]),
            _ => lower.split_once(' ').unwrap_or((lower.as_str(), "")),
        };
        let terminal = match name {
            "kitty" => Terminal::Kitty,
            "wezterm" => Terminal::WezTerm,
            "ghostty" => Terminal::Ghostty,
            "iterm2" => Terminal::Iterm,
            "windowsterminal" | "windows-terminal" => Terminal::Windows,
            "konsole" => Terminal::Konsole,
            "foot" => Terminal::Foot,
            "xterm" => Terminal::Xterm,
            "mlterm" => Terminal::Mlterm,
            "vte" => Terminal::Vte,
            "tmux" | "screen" => Terminal::Multiplexer,
            _ => Terminal::Unknown,
        };
        let version = if terminal == Terminal::WezTerm { wezterm_version(version) } else { version_tuple(version) };
        Self { terminal, version }
    }

    /// `TERM_PROGRAM` from the environment. It names the program but never
    /// a version the client trusts.
    pub fn from_term_program(value: &str) -> Self {
        let terminal = match value.to_ascii_lowercase().as_str() {
            "wezterm" => Terminal::WezTerm,
            "iterm.app" => Terminal::Iterm,
            "ghostty" => Terminal::Ghostty,
            "kitty" => Terminal::Kitty,
            "tmux" | "screen" => Terminal::Multiplexer,
            _ => Terminal::Unknown,
        };
        Self { terminal, version: None }
    }

    /// The release reached `floor`. An unreadable version never does.
    pub fn at_least(self, floor: Version) -> bool {
        self.version.is_some_and(|version| version >= floor)
    }
}

/// What the terminal answered to the probe.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Advertised {
    /// The Kitty graphics query got `OK`.
    pub kitty: bool,
    /// DA1 attribute 4, or a successful XTSMGRAPHICS reply.
    pub sixel: bool,
    /// An `OSC 1337 ; ReportCellSize` reply: the iTerm2 image protocol's
    /// own query, answered by iTerm2, WezTerm and Konsole.
    pub iterm: bool,
}

/// How the client draws on one terminal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Profile {
    pub tier: GraphicsTier,
    /// Kitty graphics placements through Unicode placeholders (U+10EEEE).
    pub placeholders: bool,
    /// The terminal keeps a wide glyph whole when graphics touch its
    /// trailing cell. WezTerm erases it.
    pub preserve_wide_cells: bool,
    /// Ask for Unicode 14 widths (`OSC 1337 ; UnicodeVersion=14`), so
    /// variation selectors match the cell model.
    pub unicode_14: bool,
    /// The terminal acknowledges Kitty transmissions and placements. WezTerm
    /// (measured on 0-unstable-2026-03-31) answers only queries.
    pub kitty_receipts: bool,
    /// The terminal paints every cell whose background is not its default
    /// over the images placed below the text (z < 0). Konsole 26.04.3 does,
    /// so text on a panel's glass keeps the default background there.
    pub backgrounds_cover_images: bool,
}

/// The tiers a terminal may use, best first; the first one it advertises
/// wins. Text always works.
const DEFAULT_ORDER: &[GraphicsTier] = &[GraphicsTier::Kitty, GraphicsTier::Iterm, GraphicsTier::Sixel, GraphicsTier::Text];

impl Profile {
    /// The profile for `identity` given what it advertised.
    pub fn choose(identity: Identity, advertised: Advertised) -> Self {
        let order: &[GraphicsTier] = match identity.terminal {
            // tmux and screen keep Kitty APCs and OSC 1337 to themselves
            // unless passthrough is on, and tmux drops Sixel images that
            // text touches. Half blocks are text, which they keep.
            Terminal::Multiplexer => &[GraphicsTier::Text],
            // Kitty before 0.28 (Debian 12 ships 0.26.5) has no Unicode
            // placeholders, and the Kitty tier left pictures it had deleted on
            // its screen there: the launcher's glass after the launcher
            // closed, a cursor block under every typed character (Tiling;
            // Platforms run 49339846101). Text until that is fixed.
            Terminal::Kitty if identity.version.is_some_and(|version| version < (0, 28, 0)) => &[GraphicsTier::Text],
            _ => DEFAULT_ORDER,
        };
        let tier = order
            .iter()
            .copied()
            .find(|tier| match tier {
                GraphicsTier::Kitty => advertised.kitty,
                GraphicsTier::Iterm => advertised.iterm,
                GraphicsTier::Sixel => advertised.sixel,
                GraphicsTier::Text => true,
            })
            .unwrap_or(GraphicsTier::Text);
        let placeholders = match identity.terminal {
            // sw.kovidgoyal.net/kitty/changelog: placeholders since 0.28.0.
            Terminal::Kitty => identity.at_least((0, 28, 0)),
            Terminal::Ghostty => true,
            _ => false,
        };
        Self {
            tier,
            placeholders,
            preserve_wide_cells: identity.terminal != Terminal::WezTerm,
            unicode_14: identity.terminal == Terminal::WezTerm,
            kitty_receipts: identity.terminal != Terminal::WezTerm,
            backgrounds_cover_images: identity.terminal == Terminal::Konsole,
        }
    }
}

/// How the terminal shows desktop notifications.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NotifySupport {
    /// The notification OSC: 99, 777 or 9, or 0 for none.
    pub osc: u16,
    /// The OSC 99 support reply listed `p=icon`.
    pub icon: bool,
    /// The OSC 99 support reply listed `o=unfocused`.
    pub unfocused: bool,
}

/// Whether this release implements the GUI operations the guest forwards
/// (OSC 52 writes, notifications). Conservative release floors from actual
/// implementations, the guest's table. Sources:
/// sw.kovidgoyal.net/kitty/changelog/ and /desktop-notifications/
/// wezterm.org/escape-sequences.html
/// github.com/ghostty-org/ghostty/tree/v1.3.1/src/termio/stream_handler.zig
/// iterm2.com/documentation-escape-codes.html
/// github.com/KDE/konsole/blob/v25.08.0/src/Vt102Emulation.cpp
pub fn release_supported(identity: Identity) -> bool {
    let floor: Version = match identity.terminal {
        Terminal::Kitty => (0, 36, 0),
        Terminal::Ghostty => (1, 3, 1),
        Terminal::Iterm => (3, 7, 0),
        Terminal::Konsole => (25, 8, 0),
        Terminal::Windows => (1, 24, 0),
        Terminal::WezTerm => (20240203, 0, 0),
        _ => return false,
    };
    identity.at_least(floor)
}

/// The notification OSC an XTVERSION release implements: 99, 777, 9, or 0
/// for none.
pub fn notification_osc(identity: Identity) -> u16 {
    if !release_supported(identity) {
        return 0;
    }
    match identity.terminal {
        Terminal::Kitty | Terminal::Konsole => 99,
        Terminal::WezTerm | Terminal::Ghostty => 777,
        Terminal::Iterm => 9,
        _ => 0,
    }
}

/// `major[.minor[.patch]]`, ignoring a pre-release or build suffix and
/// trailing letters (`3.6a`).
pub fn version_tuple(version: &str) -> Option<Version> {
    let base = version.split(['-', '+']).next()?;
    let mut parts = base.split('.');
    let number = |part: &str| -> Option<u32> { part.trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().ok() };
    let major = number(parts.next()?)?;
    let minor = parts.next().map(number).unwrap_or(Some(0))?;
    let patch = parts.next().map(number).unwrap_or(Some(0))?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// WezTerm's `yyyymmdd-hhmmss-hash` release names, and the
/// `0-unstable-yyyy-mm-dd` names of nixpkgs builds, as `(yyyymmdd, 0, 0)`.
fn wezterm_version(version: &str) -> Option<Version> {
    if let Some(date) = version.strip_prefix("0-unstable-") {
        let mut fields = date.split('-');
        let (year, month, day) = (fields.next()?, fields.next()?, fields.next()?);
        let digits = |field: &str, len: usize| field.len() == len && field.bytes().all(|b| b.is_ascii_digit());
        if !(digits(year, 4) && digits(month, 2) && digits(day, 2)) {
            return None;
        }
        return Some((format!("{year}{month}{day}").parse().ok()?, 0, 0));
    }
    let date = version.split('-').next()?;
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((date.parse().ok()?, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(report: &str) -> Identity {
        Identity::from_xtversion(report)
    }

    #[test]
    fn xtversion_names_and_versions_of_measured_terminals() {
        for (report, terminal, version) in [
            ("kitty(0.48.2)", Terminal::Kitty, Some((0, 48, 2))),
            ("WezTerm 20240203-110809-5046fc22", Terminal::WezTerm, Some((20240203, 0, 0))),
            ("WezTerm 0-unstable-2026-03-31", Terminal::WezTerm, Some((20260331, 0, 0))),
            ("WezTerm nightly", Terminal::WezTerm, None),
            ("ghostty 1.3.1", Terminal::Ghostty, Some((1, 3, 1))),
            ("Konsole 26.04.3", Terminal::Konsole, Some((26, 4, 3))),
            ("XTerm(410)", Terminal::Xterm, Some((410, 0, 0))),
            ("foot(1.27.0)", Terminal::Foot, Some((1, 27, 0))),
            ("mlterm(3.9.4)", Terminal::Mlterm, Some((3, 9, 4))),
            ("VTE(7600)", Terminal::Vte, Some((7600, 0, 0))),
            ("tmux 3.6a", Terminal::Multiplexer, Some((3, 6, 0))),
            ("iTerm2 3.7.0", Terminal::Iterm, Some((3, 7, 0))),
            ("WindowsTerminal 1.24.0", Terminal::Windows, Some((1, 24, 0))),
            ("kitty", Terminal::Kitty, None),
            ("something else 1.0", Terminal::Unknown, None),
        ] {
            let found = identity(report);
            assert_eq!(found.terminal, terminal, "{report}");
            if terminal != Terminal::Unknown {
                assert_eq!(found.version, version, "{report}");
            }
        }
    }

    #[test]
    fn the_first_advertised_tier_in_the_terminal_order_wins() {
        let advertised = |kitty, iterm, sixel| Advertised { kitty, sixel, iterm };
        for (report, replies, tier) in [
            ("kitty(0.48.2)", advertised(true, false, false), GraphicsTier::Kitty),
            ("kitty(0.28.0)", advertised(true, false, false), GraphicsTier::Kitty),
            // Kitty before 0.28: text until its Kitty tier stops leaving deleted pictures.
            ("kitty(0.26.5)", advertised(true, false, false), GraphicsTier::Text),
            ("WezTerm 0-unstable-2026-03-31", advertised(true, true, true), GraphicsTier::Kitty),
            ("Konsole 26.04.3", advertised(true, true, true), GraphicsTier::Kitty),
            ("iTerm2 3.7.0", advertised(false, true, true), GraphicsTier::Iterm),
            ("XTerm(410)", advertised(false, false, true), GraphicsTier::Sixel),
            ("", advertised(false, false, false), GraphicsTier::Text),
            ("tmux 3.6a", advertised(true, true, true), GraphicsTier::Text),
            ("tmux 3.6a", advertised(false, false, true), GraphicsTier::Text),
        ] {
            assert_eq!(Profile::choose(identity(report), replies).tier, tier, "{report}");
        }
    }

    #[test]
    fn kitty_graphics_style_follows_the_terminal_and_its_version() {
        let kitty = Advertised { kitty: true, ..Advertised::default() };
        for (report, placeholders, preserve_wide_cells, unicode_14, receipts, covers) in [
            ("kitty(0.27.1)", false, true, false, true, false),
            ("kitty(0.28.0)", true, true, false, true, false),
            ("kitty", false, true, false, true, false),
            ("ghostty 1.0.0", true, true, false, true, false),
            ("WezTerm 20240203-110809-5046fc22", false, false, true, false, false),
            ("Konsole 26.04.3", false, true, false, true, true),
        ] {
            let profile = Profile::choose(identity(report), kitty);
            assert_eq!(profile.placeholders, placeholders, "{report}");
            assert_eq!(profile.preserve_wide_cells, preserve_wide_cells, "{report}");
            assert_eq!(profile.unicode_14, unicode_14, "{report}");
            assert_eq!(profile.kitty_receipts, receipts, "{report}");
            assert_eq!(profile.backgrounds_cover_images, covers, "{report}");
        }
    }

    #[test]
    fn only_mac_or_unnamed_terminals_read_option_characters_as_chords() {
        let program = Identity::from_term_program;
        for (found, expected) in [
            (identity("iTerm2 3.6.6"), true),
            (program("iTerm.app"), true),
            (program("Apple_Terminal"), true),
            (identity(""), true),
            (identity("kitty(0.48.2)"), false),
            (program("ghostty"), false),
            (identity("WezTerm 0-unstable-2026-03-31"), false),
            (identity("Konsole 26.04.3"), false),
            (identity("XTerm(410)"), false),
            (identity("WindowsTerminal 1.24.0"), false),
            (identity("tmux 3.6a"), false),
        ] {
            assert_eq!(found.terminal.option_characters(), expected, "{found:?}");
        }
    }

    #[test]
    fn notification_dialect_follows_the_release_floor() {
        for (version, osc) in [
            ("kitty(0.40.1)", 99),
            ("kitty(0.35.2)", 0),
            ("Konsole 25.08.0", 99),
            ("Konsole 24.12.0", 0),
            ("WezTerm 20240203-110809-5046fc22", 777),
            ("ghostty 1.3.1", 777),
            ("iTerm2 3.7.0", 9),
            ("WindowsTerminal 1.24.0", 0),
            ("VTE(7600)", 0),
        ] {
            assert_eq!(notification_osc(identity(version)), osc, "{version}");
        }
    }
}

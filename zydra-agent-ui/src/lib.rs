// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's agent chat (ZPKM v2 phase 1), written once for both
//! desktops: the guest's (`backend/src/ui`) and the native client's local
//! desktop (`zydra-client/src/mux`). It holds what the desktop and
//! `zydra agentd` say to each other ([`wire`]), the transcript per session
//! ([`chat`]), the composer, the transcript as `zydra-ui` widgets
//! ([`transcript`]), and the prompt box and side chat ([`prompt`],
//! [`side`]) drawn with `zydra-ui` and lowered to a [`Drawn`]. Each
//! desktop turns a [`Drawn`] into its own panel: scene
//! rows and the rich detail for its clients, and the guest's frames.

pub mod approvals;
pub mod chat;
pub mod composer;
pub mod context;
pub mod gate;
pub mod output;
pub mod prompt;
pub mod request;
pub mod rich_view;
pub mod side;
pub mod text;
pub mod transcript;
pub mod wire;

use zydra_desktop_paint::cells::{CellRow, CellStyle, KeycapColors, over};
use zydra_desktop_paint::palette::ThemeColors;
use zydra_desktop_paint::status::{glass_tint, panel_base, panel_hairline};
use zydra_proto::scene::{Decoration, HitTarget, TargetRole};
use zydra_proto::{CellPoint, Rect};

/// A panel of the chat as painted: where it goes on the screen, its rows,
/// its click targets and their roles (in the panel's own cells), the
/// shapes under its cells besides their backgrounds, and the caret.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drawn {
    /// [`prompt::PROMPT_PANEL`] or [`side::SIDE_PANEL`].
    pub id: u32,
    pub rect: Rect,
    pub rows: Vec<CellRow>,
    pub targets: Vec<HitTarget>,
    pub roles: Vec<TargetRole>,
    /// Drawn over the backgrounds the rows' cells give: pills, rules, the
    /// dock's seam. A desktop's rich detail keeps its rounded fills and
    /// these, not the square fill of every cell background.
    pub decorations: Vec<Decoration>,
    pub caret: Option<CellPoint>,
    /// The glass's tint under the panel, and what it comes to over the
    /// canvas (the background of every plain cell).
    pub tint: [u8; 4],
    pub base: [u8; 3],
    /// Pictures and video frames over some of its cells (rich output,
    /// [`rich_view`]).
    pub pictures: Vec<Picture>,
    /// The rows of open requests it shows, for the gate that decides on
    /// their answers ([`output::Sheet`]).
    pub seen: Vec<zydra_ui::surface::Seen>,
    /// The gate of the screen it is of.
    pub gate: gate::Gate,
}

/// A picture, or a video's frames, over cells of a panel: the desktop
/// draws `media` there where it can show pixels. The rows under it hold
/// its text substitute.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// Its visible part, in the panel's cells.
    pub rect: Rect,
    /// The whole picture in cells: it may be scrolled partly out, `skip`
    /// of its rows above `rect`.
    pub rows: u16,
    pub skip: u16,
    pub media: wire::Media,
    /// A video that is not paused.
    pub playing: bool,
}

impl Picture {
    /// The part of the media's frame `rect` shows: x, y, width, height in
    /// its pixels.
    pub fn source(&self) -> (u32, u32, u32, u32) {
        let (width, height) = (self.media.width, self.media.height);
        let rows = u64::from(self.rows.max(1));
        let y = ((u64::from(height) * u64::from(self.skip) / rows) as u32).min(height);
        let shown = (u64::from(height) * u64::from(self.rect.height) / rows) as u32;
        (0, y, width, shown.min(height - y).max(1))
    }
}

impl Drawn {
    /// The rows' text, graphics as their substitutes.
    pub fn text(&self) -> Vec<String> {
        self.rows.iter().map(CellRow::substitute_text).collect()
    }

    /// Panel `id` at `rect` as a `zydra-ui` tree painted it, over the
    /// panel's glass.
    pub fn painted(id: u32, rect: Rect, painted: zydra_ui::Painted, decorations: Vec<Decoration>, colors: &Colors) -> Self {
        let zydra_ui::Painted { rows, targets, roles, caret, seen, .. } = painted;
        Self { id, rect, rows, targets, roles, decorations, caret, tint: colors.tint, base: colors.base, pictures: Vec::new(), seen, gate: gate::Gate::default() }
    }

    /// For tests: a frame of only this panel arrived at once.
    #[doc(hidden)]
    pub fn presented(&self) {
        self.gate.frame(0, self.id, &self.seen);
    }
}

/// The panel colours both desktops' menus use (the guest's `ui/panel.rs`
/// `PanelColors`), as far as the chat needs them.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub base: [u8; 3],
    pub tint: [u8; 4],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub accent: [u8; 3],
    pub danger: [u8; 3],
    pub keycap: KeycapColors,
    /// The selection fill: the accent at the guest's `SELECT_ALPHA`.
    pub select: [u8; 4],
    /// Rules and edges.
    pub hairline: [u8; 4],
    /// The roles the `zydra-ui` screens paint with.
    pub ui: zydra_ui::Theme,
}

impl Colors {
    pub fn new(theme: &impl ThemeColors) -> Self {
        let base = panel_base(theme.canvas());
        let text = theme.foreground();
        let [r, g, b] = text;
        let accent = theme.ui_accent();
        Self {
            base,
            tint: glass_tint(theme.canvas()),
            text,
            muted: over([r, g, b, 150], base),
            accent,
            danger: theme.danger(),
            keycap: KeycapColors { text: [r, g, b, 235], face: [r, g, b, 18], border: [r, g, b, 64] },
            select: [accent[0], accent[1], accent[2], 64],
            hairline: panel_hairline(theme.canvas()),
            ui: zydra_ui::Theme::new(theme),
        }
    }

    pub fn plain(&self, fg: [u8; 3]) -> CellStyle {
        CellStyle::plain(fg, self.base)
    }
}

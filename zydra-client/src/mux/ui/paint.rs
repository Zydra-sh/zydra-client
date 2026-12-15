// SPDX-License-Identifier: AGPL-3.0-only
//! The panel colours of the guest's `ui/panel.rs` `PanelColors`, and the
//! roles of a panel's targets. Its rows and detail go to the client as
//! `crate::render::cell_rows` builds them.

use zydra_desktop_paint::cells::{CellStyle, KeycapColors, over};
use zydra_desktop_paint::palette::ThemeColors;
use zydra_desktop_paint::status::{glass_tint, panel_base, panel_hairline};
use zydra_proto::scene::{Role, TargetRole, Tone};

/// The guest's selection fill, its alpha (`SELECT_ALPHA`).
const SELECT_ALPHA: u8 = 64;

/// The guest's `PanelColors` for menus and the launcher.
#[derive(Clone, Copy, Debug)]
pub struct PanelColors {
    pub base: [u8; 3],
    pub tint: [u8; 4],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub accent: [u8; 3],
    pub danger: [u8; 3],
    pub keycap: KeycapColors,
    pub select: [u8; 4],
    /// Rules and edges (the guest's `PanelColors::hairline`).
    pub hairline: [u8; 4],
}

impl PanelColors {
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
            select: [accent[0], accent[1], accent[2], SELECT_ALPHA],
            hairline: panel_hairline(theme.canvas()),
        }
    }

    pub fn plain(&self, fg: [u8; 3]) -> CellStyle {
        CellStyle::plain(fg, self.base)
    }

    pub fn tone(&self, tone: Tone) -> [u8; 3] {
        match tone {
            Tone::DANGER => self.danger,
            Tone::ACCENT => self.accent,
            _ => self.text,
        }
    }
}

/// Every target of `targets` in the role `role`.
pub fn roles(targets: &[zydra_proto::scene::HitTarget], role: Role) -> Vec<TargetRole> {
    targets.iter().map(|target| TargetRole { action: target.action, role }).collect()
}

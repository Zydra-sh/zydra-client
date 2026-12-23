// SPDX-License-Identifier: AGPL-3.0-only
//! The local desktop's own surfaces, built in the server as scene data the
//! client draws: Tiling's status bar, Cosmoja's top bar and dock, the Alt+M
//! menu, the Alt+P launcher, the local settings file and the one-line cloud
//! pointers. They look like the guest's (`backend/src/ui/status.rs`,
//! `ui/menu.rs`, `client_cosmoja`). The server calls it with a [`View`]
//! of its windows.
//!
//! What the server sends for a surface: [`Surface::panel`] in the scene's panels,
//! [`Surface::detail`] in `Rich::details` for a `RICH_SCENE` client and
//! [`Surface::model`] as `SceneOp::Model` for a `PANEL_MODEL` one. A
//! `PanelAction` on [`STATUS_PANEL`] goes to [`bar_action`], one on
//! [`MENU_PANEL`] to [`Menu::action`], one on [`LAUNCHER_PANEL`] to
//! [`Launcher::action`].
//!
//! Under Cosmoja the `CosmojaSnapshot` carries [`cosmoja_layout`],
//! [`top_bar`] and [`dock`]; `CosmojaInput::TopBar` goes to
//! [`top_bar_action`] (the same [`BarAction`]s as the status bar) and
//! `CosmojaInput::Dock` to [`dock_action`].
// Cosmoja's top bar, dock and layout record wait for B-M3's Cosmoja, and
// hover selection for a `PanelSelect` input.
#![allow(dead_code, unused_imports)]

mod apps;
mod browser;
mod cloud;
mod cosmoja;
mod editor;
mod icons;
mod kill;
mod launcher;
mod list;
mod menu;
mod paint;
mod status;

pub use cloud::{CloudPointers, Unsupported, gui_program, open_url};
pub use cosmoja::{DockAction, TOP_BAR_CLOUD, TOP_BAR_LAUNCHER, cosmoja_layout, dock, dock_action, program_name, top_bar, top_bar_action};
pub use editor::{Edit, WorkspaceEditor};
pub use browser::{brain_command, calendar_command, on_path, tode_code_server, zpkm_view};
pub use kill::{KILL_PANEL, KillDialog};
pub use launcher::{Launcher, icon_side};
pub use menu::{Action, Menu, Outcome, Page};
pub use status::{BarAction, bar_action, status_bar};
use zydra_layout::cosmoja::LayoutMode;
use zydra_proto::scene::{Panel, PanelDetail, PanelModel};

/// The status bar's panel id.
pub const STATUS_PANEL: u32 = 1;

/// The rich scene's image id of the terminal icon (`desktop-paint`'s
/// `terminal_icon`, a line drawing like the cloud desktop's Terminal app
/// icon): every local window is a program in a terminal, so its title bar
/// and dock item show it.
pub const SHELL_ICON: u32 = 1;

/// The rich scene's images: the terminal icon in the theme's text colour.
pub fn images(theme: &zydra_desktop_paint::palette::Colors) -> Vec<zydra_proto::scene::Image> {
    let Some(icon) = zydra_desktop_paint::symbols::terminal_icon(theme.foreground) else { return Vec::new() };
    vec![zydra_proto::scene::Image { id: SHELL_ICON, width: icon.width as u16, height: icon.height as u16, rgba: icon.rgba.to_vec() }]
}
/// The Alt+M menu's panel id.
pub const MENU_PANEL: u32 = 2;
/// The Alt+P launcher's panel id.
pub const LAUNCHER_PANEL: u32 = 3;
/// The overview's key hint under its cards.
pub const OVERVIEW_PANEL: u32 = 4;

/// One window as the bars and menus show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowView {
    /// The scene's window handle.
    pub handle: u32,
    /// The program's title (OSC 0/2), else its name.
    pub title: String,
    /// The program's name, for its icon and the dock.
    pub program: String,
    pub accent: u8,
    /// Its tile shows on the screen now.
    pub on_screen: bool,
    pub focused: bool,
    /// Minimised under Cosmoja (`FloatState::Minimised`): the dock shows
    /// it dimmed and a click brings it back.
    pub minimised: bool,
}

/// One workspace row, its windows in column order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowView {
    pub name: String,
    pub accent: u8,
    pub windows: Vec<WindowView>,
}

/// What the surfaces are built from.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    pub rows: &'a [RowView],
    pub active_row: usize,
    pub layout: LayoutMode,
    pub screen: zydra_proto::Screen,
    /// The theme the surfaces draw with: the desktop's default theme over
    /// the attached terminal's colours.
    pub theme: zydra_desktop_paint::palette::Colors,
    /// For the clock.
    pub now_unix: u64,
    /// Boxy tiles under Tiling: the menus and the launcher dock square at
    /// the right edge ([`list::surface`]).
    pub boxy: bool,
}

impl View<'_> {
    /// The focused window of the active row.
    pub fn focused(&self) -> Option<&WindowView> {
        self.rows.get(self.active_row)?.windows.iter().find(|window| window.focused)
    }
}

/// A surface as the scene carries it: the panel (rows, targets, place),
/// what a rich client paints besides the rows, and the items a client that
/// draws menus itself (Cosmoja's dropdowns) reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Surface {
    pub panel: Panel,
    pub detail: PanelDetail,
    pub model: Option<PanelModel>,
}

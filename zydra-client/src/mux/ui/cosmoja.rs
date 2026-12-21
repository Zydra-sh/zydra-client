// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's surfaces as the guest's `client_cosmoja` fills them
//! (`backend/src/ui/cosmoja.rs`), for what a local desktop has: the top bar
//! (the focused app's name, the Cloud item, the clock), the dock (the
//! commands pinned in the settings, the active row's other windows, the
//! launcher) and the layout record (mode, work area, wallpaper, glass).
//! The client draws them from `CosmojaSnapshot` with its existing code;
//! its clicks come back as `CosmojaInput::TopBar` ([`top_bar_action`]) and
//! `CosmojaInput::Dock` ([`dock_action`]).

use zydra_layout::cosmoja::LayoutMode;
use zydra_proto::cosmoja::{
    self as wire, Dock, DockItem, DockKind, Layout, TOP_BAR_MENU, TopBar, TopBarItem, TopBarKind, Wallpaper, WindowAction, metrics,
};
use zydra_proto::scene::Tone;

use super::status::BarAction;
use super::{SHELL_ICON, View, WindowView};
use crate::settings::Settings;

/// The top bar's launcher item (the guest's `top_bar_action::LAUNCHER`).
pub const TOP_BAR_LAUNCHER: u32 = 4;
/// The top bar's Cloud item: `CosmojaInput::TopBar` with this action.
pub const TOP_BAR_CLOUD: u32 = 100;
/// The Cloud item's words.
pub const CLOUD_ITEM: &str = "Cloud";

/// What a top bar click (`CosmojaInput::TopBar`) does: the Zydra menu at
/// the left, the launcher, the Cloud item. The clock and the app's name
/// do nothing locally.
pub fn top_bar_action(action: u32) -> Option<BarAction> {
    match action {
        TOP_BAR_MENU => Some(BarAction::Menu),
        TOP_BAR_LAUNCHER => Some(BarAction::Launcher),
        TOP_BAR_CLOUD => Some(BarAction::Cloud),
        _ => None,
    }
}

/// The name a window goes by in the bars: its title, else its program.
fn shown_name(window: &WindowView) -> &str {
    if window.title.trim().is_empty() { &window.program } else { &window.title }
}

/// The top bar: the focused window's name, then the Cloud item and the
/// clock at the right (the guest's `cosmoja_top_bar`, whose other items,
/// agents, ports, recording, ping and updates, a local desktop has not).
pub fn top_bar(view: &View, settings: &Settings) -> TopBar {
    let _ = settings;
    let app = view.focused().map(|window| shown_name(window).to_owned()).unwrap_or_default();
    let items = vec![
        TopBarItem { kind: TopBarKind::TEXT, text: CLOUD_ITEM.into(), tone: Tone::PLAIN, action: TOP_BAR_CLOUD },
        TopBarItem { kind: TopBarKind::CLOCK, text: clock_short(view.now_unix), tone: Tone::PLAIN, action: 0 },
    ];
    TopBar { app, items }
}

/// The layout record of a `CosmojaSnapshot`: the mode the view shows, the
/// work area between the top bar and the dock (the whole screen under
/// Tiling), the wallpaper and glass from the settings and the built-in
/// wallpapers Settings offers. A local desktop has no picture of the
/// user's own.
pub fn cosmoja_layout(view: &View, settings: &Settings) -> Layout {
    let screen = view.screen;
    let (mode, work_area) = match view.layout {
        LayoutMode::Cosmoja => (wire::LayoutMode::COSMOJA, wire::work_area(screen.cols, screen.rows)),
        LayoutMode::Tiling => (wire::LayoutMode::TILING, zydra_proto::Rect { left: 0, top: 0, width: screen.cols, height: screen.rows }),
    };
    Layout {
        mode,
        work_area,
        // A dark terminal gets the dark wallpaper, as the guest picks it.
        wallpaper: Wallpaper { id: settings.wallpaper_id().to_owned(), dark: zydra_desktop_paint::status::dark(view.theme.canvas), image: 0 },
        glass: settings.glass_mode(),
        wallpapers: Settings::wallpapers(),
        picture: String::new(),
        client_mode: Some(mode),
        picture_error: String::new(),
    }
}

/// What a dock click does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockAction {
    /// The window's chrome action, as `CosmojaInput::Window` with it:
    /// `FOCUS`, `MINIMISE` (the focused window) or `RESTORE` (a minimised
    /// one).
    Window(u32, WindowAction),
    /// Alt+P's launcher.
    Launcher,
    /// A pinned command with no window open: start it (as the launcher's
    /// `Action::Run`).
    Run(String),
}

/// One dock entry and what it stands for.
struct Entry {
    item: DockItem,
    /// The windows it holds, in column order; empty for the launcher and
    /// a pinned command that is not running.
    windows: Vec<u32>,
    /// A pinned command.
    command: Option<String>,
}

/// The program a command line runs: its first word's file name
/// (`~/bin/htop -d 5` is `htop`). A window the launcher ran goes by it.
pub fn program_name(command: &str) -> &str {
    let first = command.split_whitespace().next().unwrap_or("");
    first.rsplit('/').next().unwrap_or(first)
}

/// How many items the dock holds across `cols` (the guest's
/// `dock_capacity`): three quarters of the screen, less the shelf's ends.
fn dock_capacity(cols: u16) -> usize {
    let stride = metrics::DOCK_ITEM_COLS + metrics::DOCK_ITEM_GAP;
    usize::from(((cols / 4 * 3).saturating_sub(2 * metrics::DOCK_SHELF_PAD) + metrics::DOCK_ITEM_GAP) / stride)
}

/// The dock's entries, as the guest's `dock_entries`: the pinned commands
/// first (each with its running windows), then the active row's other
/// windows one per entry, or one entry per program with how many when one
/// per window would not fit (the last slot taking the rest as "+n more"),
/// then the launcher.
fn entries(view: &View, settings: &Settings) -> Vec<Entry> {
    let windows: Vec<&WindowView> = view.rows.get(view.active_row).map(|row| row.windows.iter().collect()).unwrap_or_default();
    let group = |title: String, members: Vec<&WindowView>, kind: DockKind, command: Option<String>| {
        let shown = members.iter().find(|window| window.focused).or(members.last()).map_or(0, |window| window.handle);
        Entry {
            item: DockItem {
                id: 0,
                kind,
                window: shown,
                title,
                icon: SHELL_ICON,
                running: !members.is_empty(),
                focused: members.iter().any(|window| window.focused),
                minimised: !members.is_empty() && members.iter().all(|window| window.minimised),
            },
            windows: members.iter().map(|window| window.handle).collect(),
            command,
        }
    };
    let mut entries = Vec::new();
    let mut claimed = Vec::new();
    for command in &settings.pinned {
        let program = program_name(command);
        if program.is_empty() || entries.iter().any(|entry: &Entry| entry.command.as_deref().is_some_and(|other| program_name(other) == program)) {
            continue;
        }
        let members: Vec<&WindowView> = windows.iter().copied().filter(|window| window.program == program).collect();
        claimed.extend(members.iter().map(|window| window.handle));
        entries.push(group(program.to_owned(), members, DockKind::APP, Some(command.clone())));
    }
    let rest: Vec<&WindowView> = windows.into_iter().filter(|window| !claimed.contains(&window.handle)).collect();
    let fits = dock_capacity(view.screen.cols).saturating_sub(entries.len() + 1);
    if rest.len() <= fits {
        entries.extend(rest.into_iter().map(|window| group(shown_name(window).to_owned(), vec![window], DockKind::WINDOW, None)));
    } else {
        let mut groups: Vec<(String, Vec<&WindowView>)> = Vec::new();
        for window in rest {
            match groups.iter_mut().find(|(name, _)| *name == window.program) {
                Some((_, members)) => members.push(window),
                None => groups.push((window.program.clone(), vec![window])),
            }
        }
        let slots = fits.max(1);
        if groups.len() > slots {
            let more: Vec<&WindowView> = groups.drain(slots - 1..).flat_map(|(_, members)| members).collect();
            groups.push((format!("+{} more", more.len()), more));
        }
        for (name, members) in groups {
            let (title, kind) = match members.len() {
                1 if !name.starts_with('+') => (shown_name(members[0]).to_owned(), DockKind::WINDOW),
                _ if name.starts_with('+') => (name, DockKind::GROUP),
                count => (format!("{name} ({count})"), DockKind::GROUP),
            };
            entries.push(group(title, members, kind, None));
        }
    }
    entries.push(Entry { item: DockItem { kind: DockKind::LAUNCHER, title: "Launcher".into(), ..DockItem::default() }, windows: Vec::new(), command: None });
    for (index, entry) in entries.iter_mut().enumerate() {
        entry.item.id = u32::try_from(index + 1).unwrap_or(u32::MAX);
    }
    entries
}

/// The dock: pinned commands, the active row's windows, the launcher.
/// Item ids count from 1.
pub fn dock(view: &View, settings: &Settings) -> Dock {
    Dock { items: entries(view, settings).into_iter().map(|entry| entry.item).collect() }
}

/// What a click on dock item `item` does, as the guest's `cosmoja_dock`:
/// the launcher opens; a pinned command with no window starts; a
/// minimised window comes back; the focused one minimises; any other gets
/// focus. On an entry of several windows the focused one gives way to the
/// next.
pub fn dock_action(view: &View, settings: &Settings, item: u32) -> Option<DockAction> {
    let entry = entries(view, settings).into_iter().find(|entry| entry.item.id == item)?;
    if entry.item.kind == DockKind::LAUNCHER {
        return Some(DockAction::Launcher);
    }
    if entry.windows.is_empty() {
        return entry.command.map(DockAction::Run);
    }
    let window = |handle: u32| view.rows.get(view.active_row).and_then(|row| row.windows.iter().find(|window| window.handle == handle));
    let shown = entry.item.window;
    if entry.windows.len() > 1 && entry.item.focused {
        let at = entry.windows.iter().position(|handle| *handle == shown).unwrap_or(0);
        let next = entry.windows[(at + 1) % entry.windows.len()];
        let action = if window(next).is_some_and(|window| window.minimised) { WindowAction::RESTORE } else { WindowAction::FOCUS };
        return Some(DockAction::Window(next, action));
    }
    let action = if entry.item.minimised || window(shown).is_some_and(|window| window.minimised) {
        WindowAction::RESTORE
    } else if entry.item.focused {
        WindowAction::MINIMISE
    } else {
        WindowAction::FOCUS
    };
    Some(DockAction::Window(shown, action))
}

/// `unix` seconds as local `hh:mm`, as the guest's `clock_short`.
fn clock_short(unix: u64) -> String {
    let seconds = libc::time_t::try_from(unix).unwrap_or(0);
    // SAFETY: localtime_r writes only the `tm` it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&seconds, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::ui::RowView;
    use zydra_proto::Screen;

    fn window(handle: u32, title: &str, program: &str, focused: bool) -> WindowView {
        WindowView { handle, title: title.into(), program: program.into(), accent: 0, on_screen: true, focused, minimised: false }
    }

    fn view(rows: &[RowView], cols: u16) -> View<'_> {
        View { rows, active_row: 0, layout: LayoutMode::Cosmoja, screen: Screen { cols, rows: 40, ..Screen::default() }, theme: zydra_desktop_paint::palette::Colors::DEFAULT, now_unix: 1_765_000_000, boxy: false }
    }

    #[test]
    fn the_top_bar_names_the_focused_app_and_has_the_cloud_item_and_clock() {
        let rows = [RowView { name: "main".into(), accent: 0, windows: vec![window(4, "vim", "zsh", false), window(9, "", "zsh", true)] }];
        let view = view(&rows, 120);
        let bar = top_bar(&view, &Settings::default());
        assert_eq!(bar.app, "zsh", "an untitled window shows its program");
        assert_eq!(bar.items[0].text, "Cloud");
        assert_eq!(top_bar_action(bar.items[0].action), Some(BarAction::Cloud));
        assert_eq!(top_bar_action(TOP_BAR_MENU), Some(BarAction::Menu));
        assert_eq!(top_bar_action(TOP_BAR_LAUNCHER), Some(BarAction::Launcher));
        assert_eq!(top_bar_action(0), None);
        let clock = &bar.items[1];
        assert_eq!((clock.kind, clock.text.len(), clock.text.as_bytes()[2], clock.action), (TopBarKind::CLOCK, 5, b':', 0));
    }

    #[test]
    fn the_dock_has_pinned_commands_then_windows_then_the_launcher() {
        let rows = [RowView {
            name: "main".into(),
            accent: 0,
            windows: vec![window(4, "vim notes", "zsh", false), window(7, "", "htop", false), window(9, "", "zsh", true)],
        }];
        let view = view(&rows, 120);
        let settings = Settings { pinned: vec!["htop -d 5".into(), "lazygit".into()], ..Settings::default() };
        let dock = dock(&view, &settings);
        let shown: Vec<(u32, DockKind, u32, &str, bool, bool)> =
            dock.items.iter().map(|item| (item.id, item.kind, item.window, item.title.as_str(), item.running, item.focused)).collect();
        assert_eq!(
            shown,
            [
                (1, DockKind::APP, 7, "htop", true, false),
                (2, DockKind::APP, 0, "lazygit", false, false),
                (3, DockKind::WINDOW, 4, "vim notes", true, false),
                (4, DockKind::WINDOW, 9, "zsh", true, true),
                (5, DockKind::LAUNCHER, 0, "Launcher", false, false),
            ]
        );
        assert_eq!(dock_action(&view, &settings, 1), Some(DockAction::Window(7, WindowAction::FOCUS)));
        assert_eq!(dock_action(&view, &settings, 2), Some(DockAction::Run("lazygit".into())));
        assert_eq!(dock_action(&view, &settings, 3), Some(DockAction::Window(4, WindowAction::FOCUS)));
        assert_eq!(dock_action(&view, &settings, 4), Some(DockAction::Window(9, WindowAction::MINIMISE)), "the focused window minimises");
        assert_eq!(dock_action(&view, &settings, 5), Some(DockAction::Launcher));
        assert_eq!(dock_action(&view, &settings, 6), None);
        // A minimised window comes back.
        let mut rows = rows.clone();
        rows[0].windows[0].minimised = true;
        let view = View { rows: &rows, ..view };
        assert!(super::dock(&view, &settings).items[2].minimised);
        assert_eq!(dock_action(&view, &settings, 3), Some(DockAction::Window(4, WindowAction::RESTORE)));
    }

    #[test]
    fn a_crowded_dock_groups_windows_by_program_as_the_guest() {
        let windows: Vec<WindowView> = (1..=20).map(|handle| window(handle, "", if handle % 2 == 0 { "zsh" } else { "htop" }, handle == 2)).collect();
        let rows = [RowView { name: "main".into(), accent: 0, windows }];
        // 60 columns hold 7 items: 6 windows and the launcher.
        let view = view(&rows, 60);
        assert_eq!(dock_capacity(60), 7);
        let dock = dock(&view, &Settings::default());
        let titles: Vec<&str> = dock.items.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, ["htop (10)", "zsh (10)", "Launcher"]);
        assert_eq!((dock.items[1].kind, dock.items[1].window, dock.items[1].focused), (DockKind::GROUP, 2, true));
        // The focused window of a group gives way to the group's next one.
        assert_eq!(dock_action(&view, &Settings::default(), 2), Some(DockAction::Window(4, WindowAction::FOCUS)));
        assert_eq!(dock_action(&view, &Settings::default(), 1), Some(DockAction::Window(19, WindowAction::FOCUS)));
    }

    #[test]
    fn the_layout_record_carries_mode_work_area_wallpaper_and_glass() {
        let rows = [RowView::default()];
        let view = view(&rows, 120);
        let settings = Settings { wallpaper: "dusk".into(), ..Settings::default() };
        let layout = cosmoja_layout(&view, &settings);
        assert_eq!((layout.mode, layout.client_mode), (wire::LayoutMode::COSMOJA, Some(wire::LayoutMode::COSMOJA)));
        assert_eq!(layout.work_area, wire::work_area(120, 40));
        assert_eq!((layout.wallpaper.id.as_str(), layout.glass), ("dusk", wire::Glass::Frosted));
        assert_eq!(layout.wallpapers.iter().map(|choice| choice.id.as_str()).collect::<Vec<_>>(), ["jacaranda", "lavender", "dunes", "grid", "dusk", "contours"]);
        let tiling = cosmoja_layout(&View { layout: LayoutMode::Tiling, ..view }, &Settings { wallpaper: "none".into(), transparency: 0, ..Settings::default() });
        assert_eq!((tiling.mode, tiling.work_area.height, tiling.wallpaper.id.as_str(), tiling.glass), (wire::LayoutMode::TILING, 40, "", wire::Glass::Solid));
        assert_eq!(program_name("~/bin/htop -d 5"), "htop");
    }
}

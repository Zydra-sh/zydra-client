// SPDX-License-Identifier: AGPL-3.0-only
//! Tiling's status bar on the bottom row: the guest's own bar
//! (`zydra_desktop_paint::status::footer`, which the guest's
//! `ui/status.rs` builds its bar with) for what a local desktop has: the
//! workspace segment with the row's name, the focused window's title, the
//! key hints and the menu, plus the Cloud item at the right of the empty
//! middle. It goes out as the guest's `client_panels` sends its bar.

use std::ops::Range;

use unicode_width::UnicodeWidthStr;
use zydra_desktop_paint::cells::CellRow;
use zydra_desktop_paint::status::{AskInput, FooterColors, FooterContent, FooterEditor, FooterInput, FooterTarget, GAP, MARGIN, ask_bar, blank_middle, footer, glass_tint, place_ask};
use zydra_proto::Rect;
use zydra_proto::scene::{HitTarget, Panel, PanelKind, Role, TargetRole};

use crate::render::cell_rows;
use super::editor::WorkspaceEditor;
use super::{STATUS_PANEL, Surface, View};

/// The Cloud item's words.
pub const CLOUD_ITEM: &str = "Cloud";

/// What a click on one of the bar's targets does. The bar assigns the
/// targets' action numbers; [`bar_action`] reads them back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarAction {
    /// Alt+M's menu, its Main page.
    Menu,
    /// Alt+P's launcher.
    Launcher,
    /// The key list: the menu's Keys page.
    Keys,
    /// Alt+M on its Cloud desktop page.
    Cloud,
    /// The workspace's name: Alt+E's name editor.
    Rename,
    /// The overview hint: Alt+Space's overview.
    Overview,
    /// The centre's Ask item: the prompt box on the window it names.
    Ask,
}

const ACTIONS: [(u32, BarAction); 7] = [(1, BarAction::Menu), (2, BarAction::Launcher), (3, BarAction::Keys), (4, BarAction::Cloud), (5, BarAction::Rename), (6, BarAction::Overview), (7, BarAction::Ask)];


fn action_of(target: BarAction) -> u32 {
    ACTIONS.iter().find(|(_, action)| *action == target).map_or(0, |(number, _)| *number)
}

pub fn bar_action(action: u32) -> Option<BarAction> {
    ACTIONS.iter().find(|(number, _)| *number == action).map(|(_, target)| *target)
}

/// The keys the bar's hints show: the guest's default chords.
const MENU_KEYS: [&str; 2] = ["alt", "m"];
const LAUNCHER_KEYS: [&str; 2] = ["alt", "p"];
const BINDINGS_KEYS: [&str; 2] = ["alt", "/"];
const OVERVIEW_KEYS: [&str; 2] = ["alt", "space"];

/// The bar's row as the guest lays it out for the same windows, before the
/// Cloud item goes in.
pub fn guest_footer(view: &View, colors: &FooterColors, editor: Option<&WorkspaceEditor>) -> FooterContent {
    let row = view.rows.get(view.active_row);
    let input = FooterInput {
        cols: view.screen.cols,
        label: row.map_or("", |row| row.name.as_str()),
        editor: editor.map(|editor| editor as &dyn FooterEditor),
        focused: view.focused().map(|window| if window.title.trim().is_empty() { window.program.as_str() } else { window.title.as_str() }),
        focused_phone: false,
        name: None,
        avatar: None,
        maintenance: None,
        agent_warning: None,
        hint: None,
        menu_keys: &MENU_KEYS,
        launcher_keys: &LAUNCHER_KEYS,
        bindings_keys: &BINDINGS_KEYS,
        overview_keys: &OVERVIEW_KEYS,
        timeline: None,
        timeline_bar: None,
        agent: None,
        connection: None,
        update_waiting: false,
        covered: 0,
        published: None,
    };
    footer(&input, colors)
}

/// The bar, or None on a screen too small for one (as the guest);
/// `editor` renames the workspace in its segment; `ask` names the window
/// the centre's Ask item opens the prompt box on; `asking`, while the
/// prompt box is open, makes the bar its ask line.
pub fn status_bar(view: &View, editor: Option<&WorkspaceEditor>, ask: Option<&str>, asking: Option<&AskInput<'_>>) -> Option<Surface> {
    let screen = view.screen;
    if screen.rows == 0 || screen.cols <= MARGIN * 2 {
        return None;
    }
    let colors = FooterColors::new(&view.theme);
    let (content, cloud, ask) = match asking {
        // The prompt box open: the bar is its ask line; its segment is the
        // Ask item (a click keeps the box).
        Some(asking) => {
            let content = ask_bar(screen.cols, asking, &colors);
            let segment = content.label.clone();
            (content, None, Some(segment))
        }
        None => {
            let mut content = guest_footer(view, &colors, editor);
            let cloud = place_cloud(&mut content, &colors);
            // The workspace marks keep the middle (RC2); the Ask item takes
            // the empty columns left beside them.
            place_rows(&mut content, &colors, view);
            let ask = ask.and_then(|name| place_ask(&mut content, &colors, name));
            (content, cloud, ask)
        }
    };
    let mut targets = Vec::new();
    for (span, target) in [
        (Some(content.menu.clone()), BarAction::Menu),
        (Some(content.label.clone()).filter(|_| editor.is_none() && asking.is_none()), BarAction::Rename),
        (content.targets.span(FooterTarget::Apps), BarAction::Launcher),
        (content.bindings.clone(), BarAction::Keys),
        (content.overview.clone(), BarAction::Overview),
        (cloud, BarAction::Cloud),
        (ask, BarAction::Ask),
    ] {
        if let Some(span) = span.filter(|span| !span.is_empty()) {
            targets.push(HitTarget { rect: Rect { left: i32::from(span.start), top: 0, width: span.end - span.start, height: 1 }, action: action_of(target) });
        }
    }
    let roles: Vec<TargetRole> = targets.iter().map(|target| TargetRole { action: target.action, role: Role::PLAIN }).collect();
    let rows = std::slice::from_ref(&content.row);
    let detail = cell_rows::detail(STATUS_PANEL, rows, glass_tint(view.theme.canvas), colors.base, None, roles);
    let panel = Panel {
        id: STATUS_PANEL,
        kind: PanelKind::STATUS_BAR,
        rect: Rect { left: 0, top: i32::from(screen.rows - 1), width: screen.cols, height: 1 },
        rows: vec![cell_rows::row(&content.row)],
        targets,
        selected: None,
        caret: content.cursor.map(|col| zydra_proto::CellPoint { col, row: 0 }),
        glass: true,
    };
    Some(Surface { panel, detail, model: None })
}

/// Puts the Cloud item into the bar's empty middle, at its right end with
/// a gap before the key hints, only into empty columns, so it never covers
/// an item; without that room it is left out (as the guest's
/// `place_mail_item`, which puts the mailbox at the left end). Returns its
/// columns.
fn place_cloud(content: &mut FooterContent, colors: &FooterColors) -> Option<Range<u16>> {
    let width = CLOUD_ITEM.width() as u16;
    let cols = content.row.width();
    let blank = blank_middle(&content.row, cols)?;
    if blank.len() < usize::from(width + 2 * GAP) {
        return None;
    }
    let start = blank.end - GAP - width;
    let mut item = CellRow::default();
    item.text(CLOUD_ITEM, colors.plain(colors.label), width);
    Some(put(content, start, item))
}

/// The workspace marks in the bar's middle, where Alt+K and Alt+J go: the
/// active row's place among the rows between a mark for each way, filled
/// for a workspace there, hollow where going there opens a new one (the
/// row keeps a window, as `Plane::step_row` asks), none where it bounces.
/// Centred on the bar when the empty middle holds them there, else in its
/// middle; only into empty columns, and left out without room. Nothing on
/// a lone empty row.
fn place_rows(content: &mut FooterContent, colors: &FooterColors, view: &View) {
    let Some(active) = view.rows.get(view.active_row) else { return };
    let keeps = !active.windows.is_empty();
    let mark = |there: bool, filled: char, hollow: char| {
        if there {
            Some((filled, colors.label))
        } else if keeps {
            Some((hollow, colors.muted))
        } else {
            None
        }
    };
    let up = mark(view.active_row > 0, '\u{25B4}', '\u{25B5}');
    let down = mark(view.active_row + 1 < view.rows.len(), '\u{25BE}', '\u{25BF}');
    if up.is_none() && down.is_none() {
        return;
    }
    let mut item = CellRow::default();
    let glyph = |item: &mut CellRow, mark: Option<(char, [u8; 3])>| {
        let (glyph, color) = mark.unwrap_or((' ', colors.muted));
        item.text(&format!("{glyph} "), colors.plain(color), 2);
    };
    glyph(&mut item, up);
    let place = format!("{}/{}", view.active_row + 1, view.rows.len());
    item.text(&place, colors.plain(colors.muted), place.width() as u16);
    item.text(" ", colors.plain(colors.muted), 1);
    let (glyph, color) = down.unwrap_or((' ', colors.muted));
    item.text(&glyph.to_string(), colors.plain(color), 1);
    let width = item.width();
    let cols = content.row.width();
    let Some(blank) = blank_middle(&content.row, cols) else { return };
    if blank.len() < usize::from(width + 2 * GAP) {
        return;
    }
    let centred = (cols / 2).saturating_sub(width / 2);
    let start = if centred >= blank.start + GAP && centred + width + GAP <= blank.end { centred } else { blank.start + (blank.len() as u16 - width) / 2 };
    put(content, start, item);
}

/// Writes `item` over the bar's row from column `start`; returns its
/// columns.
fn put(content: &mut FooterContent, start: u16, mut item: CellRow) -> Range<u16> {
    let cols = content.row.width();
    let span = start..start + item.width();
    let mut row = CellRow::default();
    for (column, cell) in content.row.positioned() {
        if span.contains(&column) {
            if column == start {
                row.append(std::mem::take(&mut item));
            }
            continue;
        }
        row.push(cell.clone());
    }
    content.text = row.substitute_text().chars().skip(usize::from(MARGIN)).take(usize::from(cols.saturating_sub(2 * MARGIN))).collect();
    content.row = row;
    span
}

mod tests {
    use super::*;
    use crate::mux::ui::{RowView, WindowView};
    use zydra_layout::cosmoja::LayoutMode;
    use zydra_proto::Screen;
    use zydra_proto::scene::Graphic;

    fn rows() -> Vec<RowView> {
        let window = |handle: u32, title: &str, focused: bool| WindowView { handle, title: title.into(), program: "zsh".into(), accent: 0, on_screen: true, focused, minimised: false };
        vec![RowView { name: "main".into(), accent: 0, windows: vec![window(1, "vim notes.md", false), window(2, "~/src: cargo test", true), window(3, "", false)] }]
    }

    fn view(rows: &[RowView], cols: u16) -> View<'_> {
        View { rows, active_row: 0, layout: LayoutMode::Tiling, screen: Screen { cols, rows: 45, cell_width: 10, cell_height: 20 }, theme: zydra_desktop_paint::palette::Colors::DEFAULT, now_unix: 0, boxy: false }
    }

    fn text(surface: &Surface) -> String {
        surface.panel.rows[0].runs.iter().map(|run| run.text.as_str()).collect()
    }

    /// The bar's words with the Cloud item and the workspace marks
    /// (`place_rows`) blanked: what the guest's footer shows there.
    fn guest_words(shown: &str) -> String {
        let mut chars: Vec<char> = shown.replace(CLOUD_ITEM, "     ").chars().collect();
        let marks = [' ', '\u{25B4}', '\u{25B5}', '\u{25BE}', '\u{25BF}'];
        if let Some(slash) = (1..chars.len().saturating_sub(1)).find(|&at| chars[at] == '/' && chars[at - 1].is_ascii_digit() && chars[at + 1].is_ascii_digit()) {
            let start = (0..slash).rev().find(|&at| chars[at] == ' ').unwrap() - 1;
            let end = (slash..chars.len()).find(|&at| chars[at] == ' ').unwrap() + 1;
            assert!(marks.contains(&chars[start]) && marks.contains(&chars[end]), "{shown:?}");
            chars[start..=end].fill(' ');
        }
        chars.into_iter().collect()
    }

    #[test]
    fn the_bar_is_the_guests_with_the_cloud_item_on_the_right() {
        let rows = rows();
        let view = view(&rows, 160);
        let surface = status_bar(&view, None, None, None).unwrap();
        let shown = text(&surface);
        assert_eq!(shown.chars().count(), 160);
        assert!(shown.starts_with(" main "), "{shown:?}");
        assert!(shown.contains("\u{203A} ~/src: cargo test"), "the focused title: {shown:?}");
        assert!(shown.contains("Cloud  [alt][space] overview  [alt][/] keys  [alt][p] apps  [alt][m] menu"), "{shown:?}");
        assert_eq!((surface.panel.id, surface.panel.kind, surface.panel.rect), (STATUS_PANEL, PanelKind::STATUS_BAR, Rect { left: 0, top: 44, width: 160, height: 1 }));
        // Each target reads back as its action and covers its words.
        let at = |needle: &str| shown.find(needle).map(|byte| shown[..byte].chars().count() as u16).unwrap();
        for (needle, action) in [("Cloud", BarAction::Cloud), ("[alt][m] menu", BarAction::Menu), ("[alt][p] apps", BarAction::Launcher), ("[alt][/] keys", BarAction::Keys), ("[alt][space] overview", BarAction::Overview)] {
            let col = at(needle);
            let target = surface.panel.targets.iter().find(|target| target.rect.left <= i32::from(col) && i32::from(col) < target.rect.left + i32::from(target.rect.width)).unwrap();
            assert_eq!(bar_action(target.action), Some(action), "{needle}");
        }
        assert_eq!(bar_action(0), None);
        // A rich client gets the keycaps and the segment's arrow as shapes.
        let legends: Vec<&str> = surface.detail.graphics.iter().filter_map(|graphic| if let Graphic::Keycap { legend } = &graphic.graphic { Some(legend.as_str()) } else { None }).collect();
        assert_eq!(legends, ["alt", "space", "alt", "/", "alt", "p", "alt", "m"]);
        assert!(surface.detail.graphics.iter().any(|graphic| matches!(graphic.graphic, Graphic::Arrow { .. })));
        assert!(!surface.detail.decorations.is_empty(), "the segment's fill");
    }

    #[test]
    fn the_ask_item_sits_in_the_middle_names_its_window_and_never_covers_an_item() {
        let rows = rows();
        let view = view(&rows, 220);
        let plain = text(&status_bar(&view, None, None, None).unwrap());
        let surface = status_bar(&view, None, Some("~/src: cargo test"), None).unwrap();
        let shown = text(&surface);
        assert_eq!(shown.chars().count(), 220);
        let at = shown.find("\u{276F} Ask ~/src: cargo test").expect("the item");
        let col = shown[..at].chars().count() as i32;
        let width = "\u{276F} Ask ~/src: cargo test".chars().count() as i32;
        // The workspace marks keep the bar's centre (RC2); the item takes
        // the empty middle beside them.
        let marks = shown[..shown.find("1/1").expect("the marks")].chars().count() as i32;
        assert!(col + width < marks - 2 && col > 110 - 60, "in the middle, beside the marks: {shown:?}");
        // Only blank columns were taken: every other column is the bar's.
        for (index, (ours, before)) in shown.chars().zip(plain.chars()).enumerate() {
            if (index as i32) < col || index as i32 >= col + width {
                assert_eq!(ours, before, "column {index}: {shown:?}");
            }
        }
        let target = surface.panel.targets.iter().find(|target| bar_action(target.action) == Some(BarAction::Ask)).unwrap();
        assert_eq!((target.rect.left, target.rect.width), (col, width as u16));
        // A long name is cut; no room, no item.
        let long = text(&status_bar(&view, None, Some(&"x".repeat(80)), None).unwrap());
        assert!(long.contains(&format!("Ask {}\u{2026}", "x".repeat(23))), "{long:?}");
        let narrow = status_bar(&view_narrow(&rows), None, Some("~/src: cargo test"), None).unwrap();
        assert!(!text(&narrow).contains("Ask"), "{:?}", text(&narrow));
        assert!(!narrow.panel.targets.iter().any(|target| bar_action(target.action) == Some(BarAction::Ask)));
    }

    fn view_narrow(rows: &[RowView]) -> View<'_> {
        view(rows, 90)
    }

    #[test]
    fn without_the_cloud_item_the_rows_equal_the_guests() {
        let rows = rows();
        let view = view(&rows, 160);
        let colors = FooterColors::new(&view.theme);
        let guest = cell_rows::row(&guest_footer(&view, &colors, None).row);
        let ours = status_bar(&view, None, None, None).unwrap().panel.rows.remove(0);
        let words = |row: &zydra_proto::Row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>();
        assert_eq!(guest_words(&words(&ours)), words(&guest));
    }

    /// Under a terminal that reported its colours the bar is the guest's
    /// under that terminal: the workspace segment in the terminal's blue,
    /// not the grey of the default theme's white accent.
    #[test]
    fn the_bar_draws_in_the_terminals_colours() {
        use zydra_desktop_paint::palette::Colors;
        let rows = rows();
        let mut palette = Colors::DEFAULT.palette;
        palette[4] = [0x26, 0x8b, 0xd2];
        let theme = Colors::from_terminal([0x83, 0x94, 0x96], [0x00, 0x2b, 0x36], palette);
        let view = View { theme, ..view(&rows, 160) };
        let ours = status_bar(&view, None, None, None).unwrap().panel.rows.remove(0);
        let guest = cell_rows::row(&guest_footer(&view, &FooterColors::new(&theme), None).row);
        let segment = |row: &zydra_proto::Row| row.runs.iter().find(|run| run.text.contains("main")).map(|run| run.style).unwrap();
        assert_eq!(segment(&ours), segment(&guest));
        let plain = status_bar(&View { theme: Colors::DEFAULT, ..view }, None, None, None).unwrap().panel.rows.remove(0);
        assert_ne!(segment(&ours), segment(&plain), "the terminal's colours, not the defaults");
    }

    /// The bar's middle says where Alt+K and Alt+J go: the workspace's
    /// place among the rows, a filled mark for a workspace above or below,
    /// a hollow one where going that way opens a new one (the row keeps a
    /// window), none where it bounces. Owner, 2026-12-20: "its also not
    /// obvious you can go down to make a new workspace".
    #[test]
    fn the_bar_marks_the_workspaces_above_and_below() {
        let shown = |rows: &[RowView], active_row: usize| text(&status_bar(&View { active_row, ..view(rows, 160) }, None, None, None).unwrap());
        let mut rows = rows();
        let one = shown(&rows, 0);
        assert!(one.contains("\u{25B5} 1/1 \u{25BF}"), "both ways open a new one: {one:?}");
        let middle = one.find("1/1").map(|byte| one[..byte].chars().count()).unwrap();
        assert!((78..=81).contains(&middle), "in the middle of the bar: {middle}");
        rows.push(RowView { name: "Untitled".into(), accent: 1, windows: Vec::new() });
        let top = shown(&rows, 0);
        assert!(top.contains("\u{25B5} 1/2 \u{25BE}"), "a workspace below: {top:?}");
        let bottom = shown(&rows, 1);
        assert!(bottom.contains("\u{25B4} 2/2 ") && !bottom.contains("2/2 \u{25BF}") && !bottom.contains("2/2 \u{25BE}"), "an empty row bounces down: {bottom:?}");
        let alone = [RowView { name: "main".into(), accent: 0, windows: Vec::new() }];
        assert!(!shown(&alone, 0).contains("1/1"), "nowhere to go: no marks");
        // With the Ask item: the marks stay in the middle, the item beside
        // them, neither over the other.
        let rows = self::rows();
        let both = text(&status_bar(&view(&rows, 160), None, Some("shell"), None).unwrap());
        let marks = both.find("1/1").map(|byte| both[..byte].chars().count()).expect("the marks");
        assert!((78..=81).contains(&marks), "the marks keep the middle: {both:?}");
        assert!(both.contains("Ask shell") && both.contains("\u{25B5} 1/1 \u{25BF}"), "{both:?}");
    }

    #[test]
    fn a_narrow_bar_drops_the_cloud_item_and_a_tiny_screen_has_no_bar() {
        let rows = rows();
        let surface = status_bar(&view(&rows, 40), None, None, None).unwrap();
        assert_eq!(text(&surface).chars().count(), 40);
        assert!(!text(&surface).contains("Cloud") || surface.panel.targets.iter().any(|target| bar_action(target.action) == Some(BarAction::Cloud)));
        assert!(status_bar(&view(&rows, 2), None, None, None).is_none());
        let empty = View { screen: Screen { rows: 0, ..view(&rows, 80).screen }, ..view(&rows, 80) };
        assert!(status_bar(&empty, None, None, None).is_none());
    }

    /// The guest's Tiling scenes (A's fixtures, 160x45): each one's plane
    /// as the bar sees it. The bar sits on the last row, spans the screen,
    /// and is the guest's footer for that plane with the Cloud item in its
    /// empty middle.
    #[test]
    fn the_guests_tiling_scenes_get_the_guests_bar_with_the_cloud_item() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/guest-scenes");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|entry| entry.ok().map(|entry| entry.path())).collect();
        files.retain(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("tiling-") && name.ends_with(".json")));
        files.sort();
        assert!(files.len() >= 6, "the guest's Tiling scenes: {files:?}");
        let colors = FooterColors::new(&zydra_desktop_paint::palette::Colors::DEFAULT);
        for file in files {
            let scene: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let plane = &scene["plane"];
            let focused = plane["focused"].as_u64();
            let visible = |id: u64| scene["placed"].as_array().unwrap().iter().any(|placed| placed["id"].as_u64() == Some(id) && placed["content_visible"] == true);
            let rows: Vec<RowView> = plane["rows"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(index, row)| RowView {
                    name: if index == 0 { "main".into() } else { "Untitled".into() },
                    accent: index as u8,
                    windows: row["columns"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .flat_map(|column| column["windows"].as_array().unwrap().iter())
                        .map(|window| {
                            let id = window["app_id"].as_u64().unwrap();
                            WindowView { handle: id as u32, title: format!("window {id}"), program: "sh".into(), accent: 0, on_screen: visible(id), focused: Some(id) == focused, minimised: false }
                        })
                        .collect(),
                })
                .collect();
            let (cols, screen_rows) = (scene["size"]["cols"].as_u64().unwrap() as u16, scene["size"]["rows"].as_u64().unwrap() as u16);
            let view = View {
                rows: &rows,
                active_row: plane["active_row"].as_u64().unwrap() as usize,
                layout: LayoutMode::Tiling,
                screen: Screen { cols, rows: screen_rows, cell_width: 10, cell_height: 20 },
                theme: zydra_desktop_paint::palette::Colors::DEFAULT,
                now_unix: 0,
                boxy: false,
            };
            let name = file.display();
            let surface = status_bar(&view, None, None, None).unwrap();
            assert_eq!(surface.panel.rect, Rect { left: 0, top: i32::from(screen_rows - 1), width: cols, height: 1 }, "{name}");
            let shown = text(&surface);
            assert_eq!(shown.chars().count(), usize::from(cols), "{name}");
            let guest = cell_rows::row(&guest_footer(&view, &colors, None).row);
            let words = |row: &zydra_proto::Row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>();
            assert_eq!(guest_words(&shown), words(&guest), "{name}");
            assert!(shown.contains(CLOUD_ITEM) && surface.panel.targets.iter().any(|target| bar_action(target.action) == Some(BarAction::Cloud)), "{name}: {shown:?}");
            if let Some(focused) = view.focused() {
                assert!(shown.contains(&focused.title), "{name}: the focused title in {shown:?}");
            }
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The pane model (AgentHome v2 spec 8.2): splits with sizes, tabs, focus
//! and its history, docks, the boxy style, and placing all of it into a
//! screen rectangle.

use proptest::prelude::*;
use zydra_layout::panes::{
    Axis, DOCK_COLS, DOCK_MIN_COLS, DOCK_ROWS, Direction, Node, PaneId, Panes, Placement, Side, Style, TREE_MIN_COLS, TREE_MIN_ROWS,
};
use zydra_layout::{CornerMask, Rect};

/// Windows are `u32`s, dock panels `u8`s (the side chat is 1, the feed 2, a log 3).
type Desk = Panes<u32, u8>;

/// Cells of 8 by 16 pixels: a 16 px gap is 2 columns and 1 row.
const CELL: (u32, u32) = (8, 16);
const SQUARE: CornerMask = CornerMask { top_left: false, top_right: false, bottom_right: false, bottom_left: false, ..CornerMask::ALL };

fn area(cols: u16, rows: u16) -> Rect {
    Rect::new(0, 0, cols, rows)
}

fn placed(desk: &Desk, area: Rect) -> Placement<u32> {
    let mut out = Placement::default();
    desk.place(area, CELL, &mut out);
    out
}

/// The rectangle of the pane holding `window`.
fn rect_of(placement: &Placement<u32>, desk: &Desk, window: u32) -> Rect {
    let pane = desk.pane_of(window).expect("window is in a pane");
    placement.panes.iter().find(|placed| placed.pane == pane).expect("every pane is placed").rect
}

fn dock_rect(placement: &Placement<u32>, side: Side) -> Option<Rect> {
    placement.docks.iter().find(|dock| dock.side == side).map(|dock| dock.rect)
}

/// The tree as text: `H(..)`/`V(..)` splits with each child's `@share`, a
/// pane as its tabs with `*` before the shown one when it has several.
fn shape(desk: &Desk) -> String {
    fn write(node: &Node<u32>, out: &mut String) {
        match node {
            Node::Pane(pane) => {
                let tabs = pane.tabs.iter().enumerate().map(|(index, tab)| {
                    if pane.tabs.len() > 1 && index == pane.shown { format!("*{tab}") } else { tab.to_string() }
                });
                out.push_str(&tabs.collect::<Vec<_>>().join(","));
            }
            Node::Split { axis, children } => {
                out.push_str(if *axis == Axis::Horizontal { "H(" } else { "V(" });
                for (index, child) in children.iter().enumerate() {
                    if index != 0 {
                        out.push(' ');
                    }
                    write(&child.node, out);
                    out.push_str(&format!("@{}", child.share));
                }
                out.push(')');
            }
        }
    }
    let mut out = String::new();
    if let Some(root) = &desk.root {
        write(root, &mut out);
    }
    out
}

/// Windows 1 | (2 over 3): the first split goes right, the second down.
fn three(style: Style) -> Desk {
    let mut desk = Desk::new(style);
    assert!(desk.add_tab(1));
    assert!(desk.split(2, Direction::Right));
    assert!(desk.split(3, Direction::Down));
    assert_eq!(shape(&desk), "H(1@500 V(2@500 3@500)@500)");
    assert!(desk.is_valid());
    desk
}

#[test]
fn boxy_neighbours_share_one_border_and_fill_the_area() {
    let desk = three(Style::BOXY);
    let placement = placed(&desk, area(100, 40));

    assert_eq!(placement.tree, area(100, 40));
    assert_eq!(rect_of(&placement, &desk, 1), Rect::new(0, 0, 50, 40));
    // Column 49 is the border 1 and 2 share, row 19 the one 2 and 3 share.
    assert_eq!(rect_of(&placement, &desk, 2), Rect::new(49, 0, 51, 20));
    assert_eq!(rect_of(&placement, &desk, 3), Rect::new(49, 19, 51, 21));
    assert!(placement.panes.iter().all(|pane| pane.corners == SQUARE));
    let focused: Vec<PaneId> = placement.panes.iter().filter(|pane| pane.focused).map(|pane| pane.pane).collect();
    assert_eq!(focused, [desk.pane_of(3).unwrap()]);
}

#[test]
fn tiling_style_keeps_gaps_between_panes_and_at_the_edges() {
    let mut desk = Desk::new(Style::TILING);
    assert!(desk.add_tab(1));
    assert!(desk.split(2, Direction::Right));
    let placement = placed(&desk, area(100, 40));

    assert_eq!(placement.tree, Rect::new(2, 1, 96, 38));
    assert_eq!(rect_of(&placement, &desk, 1), Rect::new(2, 1, 47, 38));
    assert_eq!(rect_of(&placement, &desk, 2), Rect::new(51, 1, 47, 38));
    assert!(placement.panes.iter().all(|pane| pane.corners == CornerMask::ALL));
}

#[test]
fn tabs_remember_their_shown_window_and_closing_it_shows_the_most_recent() {
    let mut desk = Desk::new(Style::BOXY);
    assert!(desk.add_tab(1));
    assert!(desk.split(2, Direction::Right));
    assert!(desk.add_tab(3));
    assert!(desk.add_tab(4));
    assert_eq!(shape(&desk), "H(1@500 2,3,*4@500)");
    assert!(!desk.add_tab(4), "a window is in the tree once");

    assert!(desk.cycle_tab(1));
    assert_eq!(shape(&desk), "H(1@500 *2,3,4@500)");
    assert!(desk.remove(2));
    // 4 was shown after 2 more recently than 3.
    assert_eq!(shape(&desk), "H(1@500 3,*4@500)");
    assert_eq!(desk.focused_window(), Some(4));

    // Alt+Tab goes back and forth between the last two windows, here two
    // tabs of one pane.
    assert!(desk.alt_tab());
    assert_eq!(desk.focused_window(), Some(3));
    assert!(desk.alt_tab());
    assert_eq!(desk.focused_window(), Some(4));

    // Focusing the other pane keeps this pane's tab.
    assert!(desk.focus_window(1));
    assert!(!desk.focus_window(1), "already focused");
    let placement = placed(&desk, area(100, 40));
    let pane = placement.panes.iter().find(|pane| pane.pane == desk.pane_of(4).unwrap()).unwrap();
    assert_eq!((pane.shown, pane.tabs, pane.focused), (4, 2, false));
    assert!(desk.is_valid());
}

#[test]
fn closing_panes_collapses_and_flattens_splits() {
    let mut desk = three(Style::BOXY);
    assert!(desk.split(4, Direction::Right));
    assert_eq!(shape(&desk), "H(1@500 V(2@500 H(3@500 4@500)@500)@500)");

    // V keeps one child, an H inside an H: its panes join the outer row,
    // splitting the share they had.
    assert!(desk.remove(2));
    assert_eq!(shape(&desk), "H(1@500 3@250 4@250)");
    assert_eq!(desk.focused_window(), Some(4));
    assert!(desk.is_valid());

    // A closed pane's share goes to the pane before it, or after it when first.
    assert!(desk.remove(1));
    assert_eq!(shape(&desk), "H(3@750 4@250)");
    assert!(desk.remove(3));
    assert_eq!(shape(&desk), "4");
    assert!(desk.remove(4));
    assert_eq!(shape(&desk), "");
    assert_eq!(desk.focused_window(), None);
    assert!(!desk.remove(4));
    assert!(desk.is_valid());
}

#[test]
fn closing_the_focused_pane_focuses_the_most_recent_window_not_the_neighbour() {
    let mut desk = Desk::new(Style::BOXY);
    assert!(desk.add_tab(1));
    assert!(desk.split(2, Direction::Right));
    assert!(desk.split(3, Direction::Right));
    assert_eq!(shape(&desk), "H(1@500 2@250 3@250)");
    assert!(desk.focus_window(1));
    assert!(desk.focus_window(3));

    assert!(desk.remove(3));
    assert_eq!(shape(&desk), "H(1@500 2@500)");
    assert_eq!(desk.focused_window(), Some(1));
    assert!(desk.is_valid());
}

#[test]
fn a_left_dock_takes_its_columns_and_shares_the_border_when_boxy() {
    let mut desk = three(Style::BOXY);
    assert_eq!(desk.set_dock(Side::Left, 1, DOCK_COLS), None);
    let placement = placed(&desk, area(120, 40));

    assert_eq!(dock_rect(&placement, Side::Left), Some(Rect::new(0, 0, 40, 40)));
    assert_eq!(placement.tree, Rect::new(39, 0, 81, 40));
    assert_eq!(rect_of(&placement, &desk, 1).left, 39);
    assert_eq!(rect_of(&placement, &desk, 3).right(), 120);

    // Closing it gives the columns back.
    assert_eq!(desk.close_dock(Side::Left), Some(1));
    assert_eq!(placed(&desk, area(120, 40)).tree, area(120, 40));
}

#[test]
fn docks_keep_gaps_in_the_tiling_style() {
    let mut desk = three(Style::TILING);
    desk.set_dock(Side::Left, 1, DOCK_COLS);
    let placement = placed(&desk, area(120, 40));

    assert_eq!(dock_rect(&placement, Side::Left), Some(Rect::new(2, 1, 40, 38)));
    assert_eq!(placement.tree, Rect::new(44, 1, 74, 38));
    assert_eq!(placement.docks[0].corners, CornerMask::ALL);
}

#[test]
fn a_dock_is_at_most_sixty_percent_and_never_squeezes_the_windows() {
    let mut desk = three(Style::BOXY);
    desk.set_dock(Side::Left, 1, DOCK_COLS);
    assert!(desk.set_dock_size(Side::Left, 50));
    assert!(!desk.set_dock_size(Side::Left, 50));

    let placement = placed(&desk, area(60, 40));
    assert_eq!(dock_rect(&placement, Side::Left), Some(Rect::new(0, 0, 36, 40)));
    assert_eq!(placement.tree, Rect::new(35, 0, 25, 40));

    // 60% of 45 columns is under the dock's minimum: no room, no dock.
    let placement = placed(&desk, area(45, 40));
    assert_eq!(dock_rect(&placement, Side::Left), None);
    assert_eq!(placement.tree, area(45, 40));

    // A drag below the minimum stops at it.
    assert!(desk.set_dock_size(Side::Left, 5));
    assert_eq!(desk.dock(Side::Left).unwrap().cells, DOCK_MIN_COLS);
}

#[test]
fn the_bottom_dock_runs_between_the_side_docks() {
    let mut desk = three(Style::BOXY);
    desk.set_dock(Side::Left, 1, DOCK_COLS);
    desk.set_dock(Side::Right, 2, 30);
    desk.set_dock(Side::Bottom, 3, 10);
    let placement = placed(&desk, area(120, 40));

    assert_eq!(dock_rect(&placement, Side::Left), Some(Rect::new(0, 0, 40, 40)));
    assert_eq!(dock_rect(&placement, Side::Right), Some(Rect::new(90, 0, 30, 40)));
    assert_eq!(dock_rect(&placement, Side::Bottom), Some(Rect::new(39, 30, 52, 10)));
    assert_eq!(placement.tree, Rect::new(39, 0, 52, 31));
    // Replacing a side's panel hands back the old one.
    assert_eq!(desk.set_dock(Side::Right, 4, 30), Some(2));
}

#[test]
fn directional_focus_picks_the_adjacent_pane_last_focused() {
    let mut desk = three(Style::BOXY);
    let placement = placed(&desk, area(100, 40));

    assert!(desk.focus_toward(Direction::Left, &placement));
    assert_eq!(desk.focused_window(), Some(1));
    assert!(!desk.focus_toward(Direction::Left, &placement), "nothing left of 1");

    // Both 2 and 3 touch 1's right edge: the one focused last wins.
    assert!(desk.focus_window(2));
    assert!(desk.focus_window(1));
    assert!(desk.focus_toward(Direction::Right, &placement));
    assert_eq!(desk.focused_window(), Some(2));
    assert!(desk.focus_toward(Direction::Down, &placement));
    assert_eq!(desk.focused_window(), Some(3));
    assert!(desk.focus_window(1));
    assert!(desk.focus_toward(Direction::Right, &placement));
    assert_eq!(desk.focused_window(), Some(3));
    assert!(desk.focus_toward(Direction::Up, &placement));
    assert_eq!(desk.focused_window(), Some(2));
    assert!(!desk.focus_toward(Direction::Up, &placement));
}

#[test]
fn resizing_moves_share_between_neighbours_on_the_nearest_split_of_that_axis() {
    let mut desk = three(Style::BOXY);
    let one = desk.pane_of(1).unwrap();
    let three = desk.pane_of(3).unwrap();

    assert!(desk.resize(one, Axis::Horizontal, 100));
    assert_eq!(shape(&desk), "H(1@600 V(2@500 3@500)@400)");
    // 3's horizontal ancestor is the column; the last child grows into the one before it.
    assert!(desk.resize(three, Axis::Horizontal, 100));
    assert_eq!(shape(&desk), "H(1@500 V(2@500 3@500)@500)");
    // Never below the minimum share.
    assert!(desk.resize(three, Axis::Vertical, -1000));
    assert_eq!(shape(&desk), "H(1@500 V(2@950 3@50)@500)");
    assert!(!desk.resize(three, Axis::Vertical, -10));
    assert!(!desk.resize(one, Axis::Vertical, 10), "1 has no vertical split around it");
    assert!(desk.is_valid());
}

#[test]
fn moving_a_tab_into_another_pane_closes_the_emptied_pane() {
    let mut desk = three(Style::BOXY);
    let one = desk.pane_of(1).unwrap();

    assert!(desk.move_tab(3, one));
    assert_eq!(shape(&desk), "H(1,*3@500 2@500)");
    assert_eq!(desk.focused_window(), Some(3));
    assert!(!desk.move_tab(3, one), "already there");
    assert!(desk.is_valid());
}

/// Two rectangles overlap by at most `slack` cells on one axis.
fn meet_at_most(a: Rect, b: Rect, slack: isize) -> bool {
    let x = a.right().min(b.right()) - a.left.max(b.left);
    let y = a.bottom().min(b.bottom()) - a.top.max(b.top);
    x <= slack || y <= slack
}

fn inside(inner: Rect, outer: Rect) -> bool {
    inner.left >= outer.left && inner.top >= outer.top && inner.right() <= outer.right() && inner.bottom() <= outer.bottom()
}

fn direction(index: u8) -> Direction {
    [Direction::Left, Direction::Right, Direction::Up, Direction::Down][usize::from(index % 4)]
}

fn side(index: u8) -> Side {
    [Side::Left, Side::Right, Side::Bottom][usize::from(index % 3)]
}

/// Runs one generated command; returns whether the model says it changed.
fn run(desk: &mut Desk, (kind, window, pick, delta): (u8, u32, u8, i16), size: Rect) -> Option<bool> {
    let pane_ids: Vec<PaneId> = desk.panes().iter().map(|pane| pane.id).collect();
    let some_pane = (!pane_ids.is_empty()).then(|| pane_ids[usize::from(pick) % pane_ids.len()]);
    Some(match kind {
        0 => desk.add_tab(window),
        1 => desk.split(window, direction(pick)),
        2 => desk.remove(window),
        3 => desk.focus_window(window),
        4 => desk.cycle_tab(if pick % 2 == 0 { -1 } else { 1 }),
        5 => desk.alt_tab(),
        6 => desk.move_tab(window, some_pane?),
        7 => desk.resize(some_pane?, if pick % 2 == 0 { Axis::Horizontal } else { Axis::Vertical }, delta),
        8 => {
            let placement = placed(desk, size);
            desk.focus_toward(direction(pick), &placement)
        }
        9 => desk.set_dock_size(side(pick), delta.unsigned_abs()),
        10 => {
            desk.set_dock(side(pick), pick, delta.unsigned_abs());
            return None;
        }
        12 => desk.move_beside(window, some_pane?, direction(pick)),
        13 => desk.move_dock(side(pick), side(pick / 3)),
        _ => {
            desk.close_dock(side(pick));
            return None;
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, rng_seed: proptest::test_runner::RngSeed::Fixed(0x50414e45), ..ProptestConfig::default() })]
    /// Any sequence of commands keeps the tree valid, reports exactly when it
    /// changed anything, survives a save and load, and places every pane once,
    /// inside the tree, the docks and panes overlapping at most along a
    /// shared border.
    #[test]
    fn generated_commands_keep_the_tree_valid_and_placed_without_overlap(
        boxy in any::<bool>(),
        cols in 20_u16..200,
        rows in 5_u16..60,
        commands in prop::collection::vec((0_u8..14, 1_u32..13, any::<u8>(), -400_i16..400), 1..80),
    ) {
        let style = if boxy { Style::BOXY } else { Style::TILING };
        let slack = if boxy { 1 } else { 0 };
        let screen = Rect::new(3, 2, cols, rows);
        let mut desk = Desk::new(style);
        for command in commands {
            let before = desk.clone();
            if let Some(changed) = run(&mut desk, command, screen) {
                prop_assert_eq!(changed, desk != before, "{:?} on {:?}", command, before);
            }
            prop_assert!(desk.is_valid(), "{:?} left {:?}", command, desk);
            let saved = serde_json::to_string(&desk).unwrap();
            prop_assert_eq!(&serde_json::from_str::<Desk>(&saved).unwrap(), &desk);

            let placement = placed(&desk, screen);
            prop_assert!(inside(placement.tree, screen));
            let mut placed_ids: Vec<PaneId> = placement.panes.iter().map(|pane| pane.pane).collect();
            placed_ids.sort_unstable();
            let mut ids: Vec<PaneId> = desk.panes().iter().map(|pane| pane.id).collect();
            ids.sort_unstable();
            prop_assert_eq!(placed_ids, ids);
            for (index, pane) in placement.panes.iter().enumerate() {
                prop_assert!(inside(pane.rect, placement.tree), "{:?} outside {:?}", pane, placement.tree);
                prop_assert_eq!(pane.focused, desk.focused == Some(pane.pane));
                for other in &placement.panes[index + 1..] {
                    prop_assert!(meet_at_most(pane.rect, other.rect, slack), "{:?} overlaps {:?}", pane, other);
                }
            }
            for (index, dock) in placement.docks.iter().enumerate() {
                prop_assert!(inside(dock.rect, screen));
                prop_assert!(meet_at_most(dock.rect, placement.tree, slack));
                for other in &placement.docks[index + 1..] {
                    prop_assert!(meet_at_most(dock.rect, other.rect, slack));
                }
            }
            if placement.docks.iter().any(|dock| dock.side != Side::Bottom) {
                prop_assert!(placement.tree.width >= TREE_MIN_COLS);
            }
            if placement.docks.iter().any(|dock| dock.side == Side::Bottom) {
                prop_assert!(placement.tree.height >= TREE_MIN_ROWS);
            }
        }
    }
}

/// Cosmoja v2: a tab dropped on another pane's edge opens beside that pane;
/// the pane it left closes when empty, and the only tab of a pane cannot
/// be dropped beside its own pane.
#[test]
fn a_tab_dropped_on_a_pane_edge_opens_beside_that_pane() {
    let mut desk = three(Style::BOXY);
    // 2 goes left of 1: 2's old pane closes and 3 takes its place.
    let one = desk.pane_of(1).unwrap();
    assert!(desk.move_beside(2, one, Direction::Left));
    assert_eq!(shape(&desk), "H(2@250 1@250 3@500)");
    assert_eq!(desk.focused_window(), Some(2));
    assert!(desk.is_valid());

    // A lone tab beside its own pane changes nothing.
    let two = desk.pane_of(2).unwrap();
    let before = desk.clone();
    assert!(!desk.move_beside(2, two, Direction::Down));
    assert_eq!(desk, before);

    // A second tab of a pane can go below its own pane.
    assert!(desk.add_tab(4));
    assert_eq!(desk.pane_of(4), Some(two));
    assert!(desk.move_beside(4, two, Direction::Down));
    assert_ne!(desk.pane_of(4), Some(two));
    assert_eq!(desk.pane(two).unwrap().tabs, vec![2]);
    let placement = placed(&desk, area(120, 40));
    assert!(rect_of(&placement, &desk, 4).top > rect_of(&placement, &desk, 2).top);
    assert!(desk.is_valid());
}

/// Cosmoja v2's Dock menu: a dock moves to another side, swapping with the
/// dock there, and one that turns to the bottom takes the bottom's height.
#[test]
fn a_dock_moves_to_another_side_and_swaps_with_the_dock_there() {
    let mut desk = three(Style::BOXY);
    desk.set_dock(Side::Left, 1, 52);
    desk.set_dock(Side::Right, 2, DOCK_COLS);
    assert!(desk.move_dock(Side::Left, Side::Right));
    assert_eq!(desk.dock(Side::Right).map(|dock| (dock.panel, dock.cells)), Some((1, 52)));
    assert_eq!(desk.dock(Side::Left).map(|dock| (dock.panel, dock.cells)), Some((2, DOCK_COLS)));
    assert!(desk.move_dock(Side::Left, Side::Bottom));
    assert_eq!(desk.dock(Side::Bottom).map(|dock| (dock.panel, dock.cells)), Some((2, DOCK_ROWS)));
    assert!(desk.dock(Side::Left).is_none());
    assert!(!desk.move_dock(Side::Left, Side::Right), "no dock on the left");
    assert!(desk.is_valid());
    let placement = placed(&desk, area(160, 50));
    assert_eq!(dock_rect(&placement, Side::Bottom).map(|rect| rect.height), Some(DOCK_ROWS));
    assert_eq!(dock_rect(&placement, Side::Right).map(|rect| rect.width), Some(52));
}

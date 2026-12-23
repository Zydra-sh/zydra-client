// SPDX-License-Identifier: AGPL-3.0-only
//! The scene tests moved from the guest's `window_manager/layout.rs`
//! with assertions unchanged. The guest's `scene` is
//! [`place`], its `Viewport::for_workspace` of a Tiling workspace is
//! [`Viewport::for_rows`], its `ContentInset` is [`Inset`].

mod common;

use common::*;
use zydra_desktop_paint::layout::desktop_area;
use zydra_layout::camera::{horizontal_target, vertical_target};
use zydra_layout::{AppSize, CornerMask, Inset, LAYOUT_SCALE, Placed, Rect, Viewport, place, visible};

fn scene(workspace: &TestPlane, size: AppSize, horizontal: f64, vertical: f64) -> Vec<Placed<u32>> {
    let mut out = Vec::new();
    place(workspace, size, horizontal, vertical, &mut out);
    out
}

fn viewport(workspace: &TestPlane, size: AppSize) -> Viewport {
    Viewport::for_plane(workspace, size)
}

fn signed(value: u16) -> isize {
    isize::try_from(value).unwrap()
}

fn corners(top_left: bool, top_right: bool, bottom_right: bool, bottom_left: bool) -> CornerMask {
    CornerMask { top_left, top_right, bottom_right, bottom_left, edges: Default::default() }
}

#[test]
fn scene_packs_rows_columns_and_connected_stacks() {
    let workspace = plane(
        vec![
            row("first", 0, vec![column(0, 500, &[(1, 400), (2, 600)]), column(1, 250, &[(3, LAYOUT_SCALE)])]),
            row("second", 0, vec![column(0, LAYOUT_SCALE, &[(4, LAYOUT_SCALE)])]),
        ],
        1,
    );

    let windows = scene(&workspace, size(100, 40), 0.0, 0.0);

    assert_eq!(windows.iter().map(|window| window.id).collect::<Vec<_>>(), [1, 2, 3, 4]);
    assert_eq!(windows[0].rect.bottom(), windows[1].rect.top);
    assert_eq!(windows[2].rect.left - windows[0].rect.right(), signed(viewport(&workspace, size(100, 40)).gap_x));
    assert_eq!(windows[3].rect.top - windows[0].rect.top, signed(viewport(&workspace, size(100, 40)).row_stride));
    assert_eq!(
        windows.iter().map(|window| window.corners).collect::<Vec<_>>(),
        [corners(true, true, false, false), corners(false, false, true, true), corners(true, true, true, true), corners(true, true, true, true)]
    );
    assert_eq!(windows.iter().map(|window| window.separator_top).collect::<Vec<_>>(), [false, true, false, false]);
    assert!(windows.iter().all(|window| window.content_visible));
    assert!(windows.iter().all(|window| !window.title_only));
}

fn assert_scroll_coordinates(cols: u16, rows: u16, x: i16, y: i16) {
    let workspace = plane(
        vec![row("first", 0, vec![column(0, 1000, &[(1, 1000)])]), row("second", 0, vec![column(0, 1000, &[(2, 1000)])])],
        1,
    );
    let base = scene(&workspace, size(cols, rows), 0.0, 0.0);
    let shifted = scene(&workspace, size(cols, rows), f64::from(x), f64::from(y));
    for (base, shifted) in base.iter().zip(&shifted) {
        assert_eq!(shifted.rect.left, base.rect.left - x as isize);
        assert_eq!(shifted.rect.top, base.rect.top - y as isize);
        assert_eq!(shifted.rect.width, base.rect.width);
        assert_eq!(shifted.rect.height, base.rect.height);
    }
}

#[test]
fn scene_derives_accordion_visibility_and_geometry() {
    let workspace = plane(vec![row("main", 0, vec![column(0, LAYOUT_SCALE, &[(1, 250), (2, 250), (3, 250), (4, 250)])])], 3);

    let windows = scene(&workspace, size(40, 12), 0.0, 0.0);

    assert!(windows.iter().enumerate().all(|(index, window)| index == 2 || window.rect.height == 1));
    assert!(windows[2].rect.height > 1);
    assert_eq!(windows.iter().map(|window| window.content_visible).collect::<Vec<_>>(), [false, false, true, false]);
    assert_eq!(windows.iter().map(|window| window.title_only).collect::<Vec<_>>(), [true, true, false, true]);
    assert_eq!(windows.iter().map(|window| window.separator_top).collect::<Vec<_>>(), [false, true, true, true]);
    assert_eq!(
        windows.iter().map(|window| window.corners).collect::<Vec<_>>(),
        [corners(true, true, false, false), corners(false, false, false, false), corners(false, false, false, false), corners(false, false, true, true)]
    );
}

#[test]
fn scene_keeps_unfocused_accordion_columns_title_only() {
    let workspace = plane(
        vec![row(
            "main",
            0,
            vec![column(0, 500, &[(1, 250), (2, 250), (3, 250), (4, 250)]), column(1, 500, &[(5, 250), (6, 250), (7, 250), (8, 250)])],
        )],
        3,
    );

    let windows = scene(&workspace, size(80, 12), 0.0, 0.0);
    let unfocused = &windows[4..];

    assert_eq!(windows[..4].iter().map(|window| window.content_visible).collect::<Vec<_>>(), [false, false, true, false]);
    assert!(unfocused.iter().all(|window| !window.content_visible));
    assert!(unfocused.iter().all(|window| window.title_only));
    assert!(unfocused.iter().all(|window| window.rect.height == 1));
}

fn assert_stack_partition(weights: &[u16], focused: usize, rows: u16) {
    let members = weights.iter().enumerate().map(|(index, &height)| (index as u32 + 1, height)).collect::<Vec<_>>();
    let workspace = plane(vec![row("main", 0, vec![column(0, 1000, &members)])], focused as u32 + 1);
    let windows = scene(&workspace, size(60, rows), 0.0, 0.0);
    let viewport = viewport(&workspace, size(60, rows));
    let gutter = viewport.inset_y;
    let inner = viewport.rows;
    assert_eq!(windows.iter().map(|window| window.id).collect::<Vec<_>>(), members.iter().map(|&(id, _)| id).collect::<Vec<_>>());
    assert_eq!(windows[0].rect.top, isize::try_from(gutter).unwrap());
    assert_eq!(windows.last().unwrap().rect.bottom(), isize::try_from(desktop_area(size(60, rows)).rows - gutter).unwrap());
    for pair in windows.windows(2) {
        assert_eq!(pair[0].rect.bottom(), pair[1].rect.top);
    }
    for (index, window) in windows.iter().enumerate() {
        assert_eq!(window.separator_top, index != 0);
        assert_eq!(window.corners, corners(index == 0, index == 0, index + 1 == windows.len(), index + 1 == windows.len()));
        if weights.len() <= 3 {
            assert!(window.content_visible);
            assert!(!window.title_only);
            if usize::from(inner) >= weights.len() {
                assert!(window.rect.height >= 1);
            }
        } else {
            let content = index == focused && usize::from(inner) > weights.len();
            assert_eq!(window.content_visible, content);
            assert_eq!(window.title_only, !content);
            if !content {
                assert_eq!(window.rect.height, u16::from(index < usize::from(inner)));
            }
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config { cases: 128, rng_seed: proptest::test_runner::RngSeed::Fixed(0x4c41594f), ..proptest::test_runner::Config::default() })]
    #[test]
    fn generated_offsets_translate_independent_row_coordinates(
        cols in 0_u16..161, rows in 0_u16..81, x in -200_i16..201, y in -200_i16..201,
    ) {
        assert_scroll_coordinates(cols, rows, x, y);
    }

    #[test]
    fn generated_stacks_partition_the_container_and_reserve_visible_members(
        cuts in proptest::collection::btree_set(1_u16..1000, 0..10),
        focus in 0_usize..10,
        rows in 0_u16..81,
    ) {
        let mut previous = 0;
        let mut weights = Vec::new();
        for cut in cuts { weights.push(cut - previous); previous = cut; }
        weights.push(1000 - previous);
        assert_stack_partition(&weights, focus % weights.len(), rows);
    }
}

#[test]
fn stack_partition_and_negative_scroll_regression_seeds() {
    assert_scroll_coordinates(80, 24, 4, 5);
    // Skewed weights and the accordion threshold are retained regression seeds.
    assert_stack_partition(&[998, 1, 1], 1, 5);
    assert_stack_partition(&[998, 1, 1], 1, 7);
    assert_stack_partition(&[400, 600], 0, 20);
    assert_stack_partition(&[250, 250, 250, 250], 2, 12);
}

#[test]
fn focused_window_has_four_neighbor_peeks_and_no_trailing_scroll() {
    let workspace = plane(
        (0..3)
            .map(|r| row("row", 0, (0..3).map(|c| column(c, 1000, &[((r * 3 + c + 1) as u32, 1000)])).collect()))
            .collect(),
        5,
    );
    let size = size(100, 40);
    let base = scene(&workspace, size, 0.0, 0.0);
    let x = horizontal_target(&workspace, &base, 0.0, size);
    let y = vertical_target(&workspace, size);
    let presented = scene(&workspace, size, x, y);
    let focused = presented[4].rect;
    assert!(focused.left >= 0 && focused.top >= 0);
    let area = desktop_area(size);
    assert!(focused.right() <= signed(size.cols) && focused.bottom() <= signed(area.rows));
    for index in [1, 3, 5, 7] {
        assert!(visible(presented[index].rect, area).is_some());
    }
    let mut last = workspace.clone();
    assert!(last.focus(6));
    let last_x = horizontal_target(&last, &base, 10_000.0, size);
    let last_scene = scene(&last, size, last_x, y);
    assert_eq!(last_scene[5].rect.right(), signed(size.cols - viewport(&workspace, size).inset_x));
}

#[test]
fn gaps_and_peeks_convert_pixels_to_cells_with_equal_gaps_both_ways() {
    let workspace = plane(
        (0..2).map(|r| row("row", 0, (0..2).map(|c| column(c, 500, &[((r * 2 + c + 1) as u32, 1000)])).collect())).collect(),
        1,
    );
    // Cell width and height, then gap columns/rows and peek columns/rows.
    for (cell_width, cell_height, gap, peek) in [
        (8, 16, (2, 1), (3, 1)),
        (10, 20, (2, 1), (2, 1)),
        (7, 14, (2, 1), (3, 2)),
        (12, 24, (2, 1), (2, 1)),
        (4, 8, (4, 2), (6, 3)),
        (16, 16, (1, 1), (1, 1)),
    ] {
        let size = AppSize { cols: 200, rows: 60, pixel_width: 200 * cell_width, pixel_height: 60 * cell_height };
        let case = format!("{cell_width}x{cell_height}");
        assert_eq!(u32::from(gap.0) * u32::from(cell_width), u32::from(gap.1) * u32::from(cell_height), "{case} gaps differ in pixels");
        let windows = scene(&workspace, size, 0.0, 0.0);
        assert_eq!(windows[0].rect.left, signed(gap.0 + peek.0), "{case}");
        assert_eq!(windows[0].rect.top, signed(gap.1 + peek.1), "{case}");
        assert_eq!(windows[1].rect.left - windows[0].rect.right(), signed(gap.0), "{case}");
        assert_eq!(windows[2].rect.top - windows[0].rect.bottom(), signed(gap.1), "{case}");
        assert_eq!(signed(desktop_area(size).rows) - windows[0].rect.bottom(), signed(gap.1 + peek.1), "{case}");
    }
    // Unknown pixel sizes use 8x16 cells.
    let fallback = viewport(&workspace, size(200, 60));
    assert_eq!((fallback.inset_x, fallback.inset_y, fallback.gap_x), (5, 2, 2));
}

#[test]
fn a_single_row_keeps_only_the_gap_above_and_below_and_a_second_row_peeks() {
    // 9x20 cells: gaps of 2 columns (18 px) or 1 row (20 px), peeks of
    // 1 row. The bottom row is the status bar's.
    let size = AppSize { cols: 177, rows: 50, pixel_width: 177 * 9, pixel_height: 50 * 20 };
    let area = signed(desktop_area(size).rows);
    let one = |name: &str, id: u32| row(name, 0, vec![column(0, LAYOUT_SCALE, &[(id, LAYOUT_SCALE)])]);
    let single = scene(&plane(vec![one("main", 1)], 1), size, 0.0, 0.0)[0].rect;
    assert_eq!((single.top, area - single.bottom()), (1, 1));

    let two = scene(&plane(vec![one("first", 1), one("second", 2)], 1), size, 0.0, 0.0);
    let (first, second) = (two[0].rect, two[1].rect);
    assert_eq!((first.top, area - first.bottom()), (2, 2));
    assert_eq!(second.top - first.bottom(), 1, "the next row peeks past one gap row");
    assert_eq!(first.height, second.height, "rows share one tile height");
    assert_eq!(single.height, first.height + 2, "a lone row also takes the peek rows");
}

#[test]
fn cell_windows_keep_a_cell_clear_of_the_border_and_pixel_windows_fill_their_tile() {
    let shell = Rect::new(4, 2, 50, 30);
    assert_eq!(Inset::Cells.apply(shell), Rect::new(shell.left + 1, shell.top + 1, shell.width - 2, shell.height - 1));
    assert_eq!(Inset::Pixels.apply(shell), shell);
    // Under Cosmoja the title bar takes the top row of every frame.
    assert_eq!(Inset::Cells.cosmoja().apply(shell), Rect::new(5, 3, 48, 29));
    assert_eq!(Inset::Pixels.cosmoja().apply(shell), Rect::new(4, 3, 50, 29));
}

#[test]
fn cell_inset_leaves_axes_too_small_for_it_whole() {
    let inset = Inset::Cells;
    assert_eq!(inset.apply(Rect::new(4, 5, 3, 2)), Rect::new(5, 6, 1, 1));
    assert_eq!(inset.apply(Rect::new(4, 5, 2, 1)), Rect::new(4, 5, 2, 1));
}

#[test]
fn tiny_axes_drop_peeks_before_gaps_independently() {
    let workspace = plane(vec![row("main", 0, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)])])], 1);
    // 8x16 cells: gaps of 2 columns or 1 row, peeks of 3 columns or 1 row.
    // The bottom row is the status bar's.
    for (cols, rows, expected) in [
        (20, 11, Rect::new(5, 1, 10, 8)),
        (19, 10, Rect::new(2, 1, 15, 7)),
        (5, 4, Rect::new(2, 1, 1, 1)),
        (4, 3, Rect::new(0, 0, 4, 2)),
        (1, 1, Rect::new(0, 0, 1, 1)),
    ] {
        assert_eq!(scene(&workspace, size(cols, rows), 0.0, 0.0)[0].rect, expected, "{cols}x{rows}");
    }
}

#[test]
fn tiles_and_peeks_stay_above_the_status_row() {
    let workspace = plane(
        vec![
            row("first", 0, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)])]),
            row("second", 0, vec![column(0, LAYOUT_SCALE, &[(2, LAYOUT_SCALE)])]),
        ],
        1,
    );
    for size in [size(80, 24), AppSize { cols: 80, rows: 24, pixel_width: 800, pixel_height: 480 }] {
        let status = signed(size.rows - 1);
        let area = desktop_area(size);
        assert_eq!((area.rows, area.cols), (23, 80));
        assert_eq!(u32::from(area.pixel_height), u32::from(size.pixel_height) * 23 / 24);
        let viewport = viewport(&workspace, size);
        for row in 0..2 {
            let offset = f64::from(viewport.row_stride) * f64::from(row);
            let windows = scene(&workspace, size, 0.0, offset);
            let (focused, peek) = (windows[row as usize].rect, windows[1 - row as usize].rect);
            // The focused tile and its bottom gap end above the status row.
            assert!(focused.bottom() < status, "{size:?} row {row}: {focused:?}");
            // The neighbour peeks with its title row above the bar; only
            // the part inside the desktop area is drawn.
            let shown = visible(peek, area).expect("neighbour row peeks");
            assert!(u32::from(shown.top) + u32::from(shown.height) <= u32::from(area.rows));
            if row == 0 {
                assert!(peek.top - 1 < status && peek.top > focused.bottom());
            }
        }
    }
}

/// Boxy (owner, 2026-12-20: "remove rounding and margins around windows,
/// and they just sort of connect edge to edge with a thin border between
/// them"): no gaps, no peeks, no margin at the screen's edges, square
/// tiles, and every line two tiles share drawn by one of them only. The
/// focused tile draws all four of its edges, so its whole frame shows it.
#[test]
fn boxy_tiles_meet_edge_to_edge_with_one_line_between_neighbours() {
    use zydra_layout::Edges;
    let size = AppSize { cols: 120, rows: 40, pixel_width: 1200, pixel_height: 880 };
    let area = desktop_area(size);
    for focused in [1, 2, 3, 4] {
        let mut workspace = plane(
            vec![row(
                "main",
                0,
                vec![
                    column(0, 300, &[(1, LAYOUT_SCALE)]),
                    column(1, 400, &[(2, 500), (3, 500)]),
                    column(2, 300, &[(4, LAYOUT_SCALE)]),
                ],
            )],
            focused,
        );
        workspace.boxy = true;
        let viewport = viewport(&workspace, size);
        assert_eq!((viewport.inset_x, viewport.inset_y, viewport.gap_x), (0, 0, 0), "no margins or gaps");
        assert_eq!((viewport.cols, viewport.rows), (size.cols, area.rows), "the tiles fill the desktop area");
        let windows = scene(&workspace, size, 0.0, 0.0);
        let rect = |id: u32| windows.iter().find(|window| window.id == id).unwrap().rect;
        let edges = |id: u32| windows.iter().find(|window| window.id == id).unwrap().corners.edges;
        assert_eq!((rect(1).left, rect(1).top, rect(1).height), (0, 0, area.rows));
        assert_eq!(rect(2).left, rect(1).right(), "columns touch");
        assert_eq!(rect(3).top, rect(2).bottom(), "a stack's windows touch");
        assert_eq!(rect(4).left, rect(2).right());
        assert_eq!(rect(3).bottom(), signed(area.rows));
        for window in &windows {
            let corners = window.corners;
            assert!(!corners.top_left && !corners.top_right && !corners.bottom_right && !corners.bottom_left, "square: {window:?}");
            assert!(corners.is_boxy(), "{window:?}");
        }
        assert_eq!(edges(focused), Edges::ALL, "the focused tile draws its whole frame (focused {focused})");
        // Each shared line exactly once: the boundary between columns, and
        // between the stacked windows.
        let once = |a: bool, b: bool, what: &str| assert!(a ^ b, "{what} drawn {} times (focused {focused})", u8::from(a) + u8::from(b));
        for upper_left in [2, 3] {
            once(edges(1).has(Edges::RIGHT), edges(upper_left).has(Edges::LEFT), "1|2-3");
            once(edges(upper_left).has(Edges::RIGHT), edges(4).has(Edges::LEFT), "2-3|4");
        }
        once(edges(2).has(Edges::BOTTOM), edges(3).has(Edges::TOP), "2/3");
        // The screen's edges keep their line.
        assert!(edges(1).has(Edges::LEFT) && edges(4).has(Edges::RIGHT));
        assert!([1, 2, 4].iter().all(|&id| edges(id).has(Edges::TOP)));
        assert!([1, 3, 4].iter().all(|&id| edges(id).has(Edges::BOTTOM)));
    }
    // Off, the tiles keep their gaps and rounded corners.
    let workspace = plane(vec![row("main", 0, vec![column(0, 500, &[(1, LAYOUT_SCALE)]), column(1, 500, &[(2, LAYOUT_SCALE)])])], 1);
    let windows = scene(&workspace, size, 0.0, 0.0);
    assert!(windows[1].rect.left > windows[0].rect.right());
    assert!(windows.iter().all(|window| window.corners == CornerMask::ALL));
}

/// Boxy columns whose widths do not divide the screen's columns evenly
/// still fill it: each column ends where the running total of widths
/// rounds to, so a pair evened on 147 columns is 73 and 74 wide, not 73
/// and 73 with a stray column of the neighbour showing at the edge
/// (owner's 147-column Kitty, round 8 Boxy).
#[test]
fn boxy_columns_fill_the_screen_without_a_stray_column() {
    let size = AppSize { cols: 147, rows: 37, pixel_width: 1911, pixel_height: 1073 };
    let mut workspace = plane(
        vec![row("main", 0, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)]), column(1, 500, &[(2, LAYOUT_SCALE)]), column(2, 500, &[(3, LAYOUT_SCALE)])])],
        3,
    );
    workspace.boxy = true;
    let viewport = viewport(&workspace, size);
    let (start, end) = viewport.content_extent(&workspace.rows[0]);
    let scroll = horizontal_target(&workspace, &scene(&workspace, size, 0.0, 0.0), 0.0, size);
    let windows = scene(&workspace, size, scroll, 0.0);
    let rect = |id: u32| windows.iter().find(|window| window.id == id).unwrap().rect;
    assert_eq!(rect(3).left, rect(2).right());
    assert_eq!((rect(2).left, rect(3).right()), (0, signed(size.cols)), "the pair fills the screen: {:?} {:?}", rect(2), rect(3));
    assert_eq!(end - start, rect(3).right() - rect(1).left, "the extent is the tiles'");
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The plane tests moved from the guest's `window_manager/workspace_tests.rs`
//! and `workspace_properties.rs`, assertions unchanged.
//! The guest's `Uuid::from_u128(n)` ids are `n`; its app list, which only
//! `remove_app`'s last resort reads, is the tests' `Desk`.

mod common;

use common::*;
use proptest::prelude::*;
use zydra_layout::{LAYOUT_SCALE, MIN_COLUMN_WIDTH, Plane, Row, RowStep, StackWindow};

#[test]
fn vertical_move_extracts_only_the_focused_member_at_source_anchor() {
    for direction in [-1, 1] {
        let moved = 10;
        let mut workspace = plane(
            vec![
                row("up", 0, vec![column(0, LAYOUT_SCALE, &[(20, LAYOUT_SCALE)])]),
                row("source", 5, vec![column(5, 750, &[(10, 300), (11, 700)])]),
                row("down", 0, vec![column(0, LAYOUT_SCALE, &[(30, LAYOUT_SCALE)])]),
            ],
            10,
        );

        assert!(workspace.move_focused_to_row(direction));

        let (row_index, column_index, window_index) = workspace.locate(moved).unwrap();
        assert_eq!(row_index, if direction < 0 { 0 } else { 2 });
        let destination = &workspace.rows[row_index].columns[column_index];
        assert_eq!(destination.virtual_x, 5);
        assert_eq!(destination.width_milli, 750);
        assert_eq!(destination.windows[window_index], StackWindow { app_id: moved, height_milli: LAYOUT_SCALE });
        assert_eq!(workspace.rows[1].columns[0].windows, [StackWindow { app_id: 11, height_milli: LAYOUT_SCALE }]);
        assert_placed_once(&workspace, moved);
    }
}

#[test]
fn missing_focus_row_creates_an_empty_active_row_at_the_last_anchor() {
    let focused = 2;
    let mut workspace = plane(
        vec![row("source", 7, vec![column(-2, 500, &[(1, LAYOUT_SCALE)]), column(7, 750, &[(2, LAYOUT_SCALE)])])],
        2,
    );
    let before = workspace.clone();

    assert!(!workspace.focus_row(1));
    assert_eq!(workspace, before);
    assert!(workspace.create_row(1, false));

    assert_eq!(workspace.rows.len(), 2);
    assert_eq!(workspace.active_row, 1);
    assert!(!workspace.rows[1].established);
    assert_eq!(workspace.rows[1].anchor_x, 7);
    assert!(workspace.rows[1].columns.is_empty());
    assert_eq!(workspace.focused, Some(focused));
    assert_placed_once(&workspace, focused);
}

#[test]
fn missing_move_row_creates_it_and_moves_only_the_focused_member() {
    let moved = 2;
    let mut workspace =
        plane(vec![row("source", 7, vec![column(7, 500, &[(1, 250), (2, 750)]), column(9, 500, &[(3, LAYOUT_SCALE)])])], 2);
    let before = workspace.clone();

    assert!(!workspace.move_focused_to_row(1));
    assert_eq!(workspace, before);
    assert!(workspace.create_row(1, true));

    assert_eq!(workspace.rows.len(), 2);
    assert_eq!(workspace.active_row, 1);
    assert_eq!(workspace.rows[1].anchor_x, 7);
    assert_eq!(workspace.rows[1].columns[0].virtual_x, 7);
    assert_eq!(workspace.rows[1].columns[0].width_milli, 500);
    assert_eq!(workspace.rows[1].columns[0].windows, [StackWindow { app_id: moved, height_milli: LAYOUT_SCALE }]);
    assert_eq!(workspace.rows[0].columns[0].windows, [StackWindow { app_id: 1, height_milli: LAYOUT_SCALE }]);
    assert_placed_once(&workspace, moved);
}

#[test]
fn opening_in_an_empty_row_uses_its_last_virtual_anchor() {
    let opened = 9;
    let mut workspace = plane(vec![row("source", 7, vec![column(7, 750, &[(1, LAYOUT_SCALE)])])], 1);
    assert!(workspace.create_row(1, false));
    assert!(workspace.insert_near_focus(opened));

    assert_eq!(workspace.active_row, 1);
    assert_eq!(workspace.focused, Some(opened));
    assert_eq!(workspace.rows[1].columns.len(), 1);
    assert_eq!(workspace.rows[1].columns[0].virtual_x, 7);
    assert_eq!(workspace.rows[1].columns[0].width_milli, LAYOUT_SCALE);
    assert_eq!(workspace.rows[1].columns[0].windows, [StackWindow { app_id: opened, height_milli: LAYOUT_SCALE }]);
    assert_placed_once(&workspace, opened);
}

#[test]
fn normalize_focused_pair_changes_only_the_oversized_pair() {
    let partner = 1;
    let mut workspace = plane(
        vec![
            row(
                "main",
                13,
                vec![
                    column(-4, 700, &[(1, 600), (2, 400)]),
                    column(9, 800, &[(3, LAYOUT_SCALE)]),
                    column(15, 420, &[(4, LAYOUT_SCALE)]),
                ],
            ),
            row("other", -8, vec![column(-8, 900, &[(5, LAYOUT_SCALE)])]),
        ],
        3,
    );
    let mut expected = workspace.clone();
    expected.rows[0].columns[0].width_milli = 490;
    expected.rows[0].columns[1].width_milli = 490;

    assert!(workspace.normalize_focused_pair(Some(partner), resize_size()));

    assert_eq!(workspace, expected);
}

#[test]
fn normalize_focused_pair_rejects_unsupported_partners_byte_for_byte() {
    let workspace = plane(
        vec![
            row("main", 0, vec![column(0, 700, &[(1, 600), (2, 400)]), column(1, 700, &[(3, LAYOUT_SCALE)])]),
            row("other", 0, vec![column(0, 700, &[(4, LAYOUT_SCALE)])]),
        ],
        3,
    );
    let mut same_stack = workspace.clone();
    assert!(same_stack.focus(2));
    let mut already_fitting = workspace.clone();
    already_fitting.rows[0].columns[0].width_milli = 450;
    already_fitting.rows[0].columns[1].width_milli = 530;
    let cases = [
        ("missing", workspace.clone(), None),
        ("stale", workspace.clone(), Some(u32::MAX)),
        ("self", workspace.clone(), Some(3)),
        ("same stack", same_stack, Some(1)),
        ("different row", workspace.clone(), Some(4)),
        ("already fitting", already_fitting, Some(1)),
    ];

    for (case, mut workspace, partner) in cases {
        let before = workspace.clone();
        assert!(!workspace.normalize_focused_pair(partner, resize_size()), "{case} partner unexpectedly normalized");
        assert_eq!(workspace, before, "{case} partner mutated the workspace");
    }
}

#[test]
fn a_column_width_stays_between_the_narrowest_and_the_viewport() {
    let mut workspace = plane(vec![row("main", 0, vec![column(0, 610, &[(1, 1000)]), column(1, 350, &[(2, 1000)])])], 1);
    let first = 1;
    assert!(workspace.set_column_width(first, 700, resize_size()));
    assert_eq!(workspace.rows[0].columns[0].width_milli, 700);
    assert!(workspace.set_column_width(first, 0, resize_size()));
    assert_eq!(workspace.rows[0].columns[0].width_milli, MIN_COLUMN_WIDTH);
    assert!(workspace.set_column_width(first, u16::MAX, resize_size()));
    assert_eq!(workspace.rows[0].columns[0].width_milli, LAYOUT_SCALE);
    assert!(!workspace.set_column_width(first, LAYOUT_SCALE, resize_size()));
    // Its neighbour keeps its width.
    assert_eq!(workspace.rows[0].columns[1].width_milli, 350);
}

#[test]
fn a_column_pair_keeps_its_total_and_both_members_in_bounds() {
    let mut workspace = plane(
        vec![row("main", 0, vec![column(0, 610, &[(1, 1000)]), column(1, 350, &[(2, 1000)]), column(2, 500, &[(3, 1000)])])],
        1,
    );
    let widths = |workspace: &TestPlane| workspace.rows[0].columns.iter().map(|column| column.width_milli).collect::<Vec<_>>();
    let first = 1;
    assert!(workspace.set_column_pair(first, 400, resize_size()));
    assert_eq!(widths(&workspace), [400, 560, 500]);
    // Neither member goes below the narrowest width.
    assert!(workspace.set_column_pair(first, 0, resize_size()));
    assert_eq!(widths(&workspace), [MIN_COLUMN_WIDTH, 710, 500]);
    assert!(workspace.set_column_pair(first, u16::MAX, resize_size()));
    assert_eq!(widths(&workspace), [710, MIN_COLUMN_WIDTH, 500]);
    // A wide pair keeps each member within the viewport.
    assert!(workspace.set_column_width(2, LAYOUT_SCALE, resize_size()));
    assert!(workspace.set_column_pair(first, 900, resize_size()));
    assert_eq!(widths(&workspace), [900, 810, 500]);
    assert!(workspace.set_column_pair(first, 200, resize_size()));
    assert_eq!(widths(&workspace), [710, LAYOUT_SCALE, 500]);
    // The last column has no gap after it.
    let before = workspace.clone();
    assert!(!workspace.set_column_pair(3, 400, resize_size()));
    assert_eq!(workspace, before);
}

#[test]
fn a_stack_boundary_keeps_the_pair_total_and_a_visible_neighbor() {
    let mut workspace = plane(vec![row("main", 0, vec![column(0, LAYOUT_SCALE, &[(1, 400), (2, 300), (3, 300)])])], 1);
    let heights =
        |workspace: &TestPlane| workspace.rows[0].columns[0].windows.iter().map(|window| window.height_milli).collect::<Vec<_>>();
    assert!(workspace.set_stack_boundary(2, 350, resize_size()));
    assert_eq!(heights(&workspace), [400, 350, 250]);
    assert!(workspace.set_stack_boundary(1, 900, resize_size()));
    assert_eq!(heights(&workspace), [500, 250, 250]);
    assert!(workspace.set_stack_boundary(1, 0, resize_size()));
    assert_eq!(heights(&workspace), [250, 500, 250]);
    assert_placed_once(&workspace, 2);
}

#[test]
fn stacking_and_extracting_left_or_right_are_topology_inverses() {
    for direction in [-1, 1] {
        let moved = 2;
        let neighbor = if direction < 0 { 1 } else { 3 };
        let mut workspace = plane(
            vec![row(
                "main",
                1,
                vec![column(0, 500, &[(1, LAYOUT_SCALE)]), column(1, 500, &[(2, LAYOUT_SCALE)]), column(2, 500, &[(3, LAYOUT_SCALE)])],
            )],
            2,
        );
        let original_rows = workspace.rows.clone();

        assert!(workspace.stack_focused(direction));
        let (_, column_index, _) = workspace.locate(moved).unwrap();
        let stack = &workspace.rows[0].columns[column_index].windows;
        assert_eq!(
            stack.iter().map(|window| window.app_id).collect::<Vec<_>>(),
            if direction < 0 { vec![1, moved] } else { vec![moved, 3] }
        );
        assert_eq!(stack.iter().map(|window| window.height_milli).collect::<Vec<_>>(), [500, 500]);
        assert_placed_once(&workspace, moved);

        assert!(workspace.focus_stack_member(direction));
        assert_eq!(workspace.focused, Some(neighbor));
        assert_placed_once(&workspace, moved);
        assert!(workspace.focus_stack_member(-direction));
        assert_eq!(workspace.focused, Some(moved));
        assert_placed_once(&workspace, moved);

        assert!(workspace.extract_focused(-direction));
        assert_eq!(workspace.rows, original_rows);
        assert_eq!(workspace.focused, Some(moved));
        for app_id in [1, moved, 3] {
            assert_placed_once(&workspace, app_id);
        }
    }
}

#[test]
fn failed_mutations_leave_the_workspace_unchanged() {
    let focused = 1;
    let mut workspace = plane(vec![row("main", 0, vec![column(0, MIN_COLUMN_WIDTH, &[(1, LAYOUT_SCALE)])])], 1);

    let before = workspace.clone();
    assert!(!workspace.focus_row(-1));
    assert_eq!(workspace, before);
    assert!(!workspace.move_focused_to_row(-1));
    assert_eq!(workspace, before);
    assert!(!workspace.create_row(0, false));
    assert_eq!(workspace, before);
    assert!(!workspace.set_column_width(focused, MIN_COLUMN_WIDTH, resize_size()));
    assert_eq!(workspace, before);
    assert!(!workspace.set_column_pair(focused, 500, resize_size()));
    assert_eq!(workspace, before);
    assert!(!workspace.set_stack_boundary(focused, 500, resize_size()));
    assert_eq!(workspace, before);
    assert!(!workspace.stack_focused(-1));
    assert_eq!(workspace, before);
    assert!(!workspace.focus_stack_member(1));
    assert_eq!(workspace, before);
    assert!(!workspace.extract_focused(-1));
    assert_eq!(workspace, before);
    assert_placed_once(&workspace, focused);
}

#[test]
fn remove_app_chooses_a_survivor_from_the_source_row_not_global_order() {
    let mut stack = Desk::new(
        vec![2, 5, 1, 4, 3],
        plane(
            vec![
                row("source", 0, vec![column(0, 500, &[(1, 300), (2, 300), (3, 400)]), column(1, 500, &[(4, LAYOUT_SCALE)])]),
                row("other", 0, vec![column(0, LAYOUT_SCALE, &[(5, LAYOUT_SCALE)])]),
            ],
            2,
        ),
    );
    assert!(stack.remove(2));
    assert_eq!(stack.plane.focused, Some(3));
    assert_eq!(stack.plane.active_row, 0);
    assert_placed_once(&stack.plane, 3);

    let mut adjacent = Desk::new(
        vec![2, 5, 1, 3],
        plane(
            vec![
                row(
                    "source",
                    0,
                    vec![column(-1, 250, &[(1, LAYOUT_SCALE)]), column(0, 500, &[(2, LAYOUT_SCALE)]), column(1, 250, &[(3, LAYOUT_SCALE)])],
                ),
                row("other", 0, vec![column(0, LAYOUT_SCALE, &[(5, LAYOUT_SCALE)])]),
            ],
            2,
        ),
    );
    assert!(adjacent.remove(2));
    assert_eq!(adjacent.plane.focused, Some(3));
    assert_eq!(adjacent.plane.active_row, 0);
    assert_placed_once(&adjacent.plane, 3);
}

#[test]
fn remove_last_source_row_app_keeps_that_row_empty_when_no_survivor_exists() {
    let mut workspace = Desk::new(
        vec![5, 2],
        plane(
            vec![
                row("source", 7, vec![column(7, LAYOUT_SCALE, &[(2, LAYOUT_SCALE)])]),
                row("other", 0, vec![column(0, LAYOUT_SCALE, &[(5, LAYOUT_SCALE)])]),
            ],
            2,
        ),
    );

    assert!(workspace.remove(2));

    assert_eq!(workspace.plane.active_row, 0);
    assert_eq!(workspace.plane.rows[0].meta.name, "source");
    assert_eq!(workspace.plane.rows[0].anchor_x, 7);
    assert!(workspace.plane.rows[0].columns.is_empty());
    assert_eq!(workspace.plane.focused, Some(5));
}

#[test]
fn empty_rows_collapse_when_left_but_the_sole_row_stays() {
    let mut workspace = Desk::new(Vec::new(), Plane { rows: vec![row("saved", 0, Vec::new())], active_row: 0, focused: None, boxy: false });
    let active_row_id = |workspace: &Desk| workspace.plane.rows[workspace.plane.active_row].meta.id;
    let saved = active_row_id(&workspace);
    assert!(!workspace.plane.remove_empty_active_row());
    assert!(!workspace.plane.focus_row(1));
    // A row opened from an empty one takes its place.
    assert!(workspace.plane.create_row(1, false));
    let provisional = active_row_id(&workspace);
    assert_ne!(provisional, saved);
    assert_eq!(workspace.plane.rows.len(), 1);
    assert!(!workspace.plane.rows.iter().any(|row| row.meta.id == saved));
    workspace.plane.rows[0].meta.name = "Draft".into();
    assert!(!workspace.plane.rows[0].established);
    assert!(!workspace.insert(0));
    assert!(!workspace.plane.create_row(1, true));
    assert!(workspace.insert(9));
    assert!(workspace.plane.rows[0].established);
    // An unused new row goes as soon as focus leaves it.
    assert!(workspace.plane.create_row(1, false));
    assert_eq!(workspace.plane.rows.len(), 2);
    assert!(workspace.plane.focus_row(-1));
    assert_eq!(workspace.plane.rows.len(), 1);
    // So does a row whose last window closed, once focus leaves it.
    assert!(workspace.plane.create_row(1, false));
    assert!(workspace.insert(10));
    let emptied = active_row_id(&workspace);
    assert!(workspace.remove(10));
    // An emptied row stays while focused, so its placeholder shows.
    assert_eq!(active_row_id(&workspace), emptied);
    assert_eq!(workspace.plane.rows.len(), 2);
    assert!(workspace.plane.focus_row(-1));
    assert_eq!(workspace.plane.rows.len(), 1);
    assert_eq!(workspace.plane.rows[0].meta.name, "Draft");
    assert!(!workspace.plane.focus_row(1));
}

fn accent_row(name: &str, accent: u8, columns: Vec<zydra_layout::Column<u32>>) -> Row<u32, Meta> {
    let mut row = row(name, 0, columns);
    row.meta.accent = accent;
    row
}

fn names_and_accents(workspace: &TestPlane) -> Vec<(String, u8)> {
    workspace.rows.iter().map(|row| (row.meta.name.clone(), row.meta.accent)).collect()
}

#[test]
fn an_emptied_middle_row_collapses_once_focus_leaves_it() {
    for direction in [-1, 1] {
        let mut workspace = Desk::new(
            vec![1, 2, 3],
            plane(
                vec![
                    accent_row("top", 1, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)])]),
                    accent_row("middle", 2, vec![column(0, LAYOUT_SCALE, &[(2, LAYOUT_SCALE)])]),
                    accent_row("bottom", 3, vec![column(0, LAYOUT_SCALE, &[(3, LAYOUT_SCALE)])]),
                ],
                2,
            ),
        );
        assert!(workspace.remove(2));
        assert_eq!(workspace.plane.rows.len(), 3, "the focused empty row stays");
        assert!(workspace.plane.rows[1].columns.is_empty());
        assert!(workspace.plane.focus_row(direction));
        assert_eq!(names_and_accents(&workspace.plane), vec![("top".into(), 1), ("bottom".into(), 3)], "direction {direction}");
        let expected = if direction < 0 { 1 } else { 3 };
        assert_eq!(workspace.plane.focused, Some(expected));
        assert_eq!(workspace.plane.active_row, usize::from(direction > 0));
        assert!(workspace.plane.is_valid());
    }
}

#[test]
fn moving_the_last_window_out_of_a_middle_row_collapses_it() {
    let mut workspace = plane(
        vec![
            accent_row("top", 1, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)])]),
            accent_row("middle", 2, vec![column(0, LAYOUT_SCALE, &[(2, LAYOUT_SCALE)])]),
            accent_row("bottom", 3, vec![column(0, LAYOUT_SCALE, &[(3, LAYOUT_SCALE)])]),
        ],
        2,
    );
    assert!(workspace.move_focused_to_row(1));
    assert_eq!(names_and_accents(&workspace), vec![("top".into(), 1), ("bottom".into(), 3)]);
    assert_eq!(workspace.active_row, 1);
    assert_eq!(workspace.focused, Some(2));
    assert_eq!(workspace.rows[1].columns.len(), 2);
    assert!(workspace.is_valid());
}

#[test]
fn row_revisit_recalls_stack_focus_and_repairs_moved_memory() {
    let mut workspace = Desk::new(
        vec![1, 2, 3],
        plane(
            vec![
                row("source", 0, vec![column(0, 1000, &[(1, 500), (2, 500)])]),
                row("target", 0, vec![column(0, 1000, &[(3, 1000)])]),
            ],
            1,
        ),
    );
    assert!(workspace.plane.focus_stack_member(1));
    assert!(workspace.plane.focus_row(1));
    assert!(workspace.plane.focus_row(-1));
    assert_eq!(workspace.plane.focused, Some(2));
    assert!(workspace.plane.move_focused_to_row(1));
    assert!(workspace.plane.focus_row(-1));
    assert_eq!(workspace.plane.focused, Some(1));
    assert!(workspace.plane.focus_row(1));
    assert_eq!(workspace.plane.focused, Some(2));
    assert!(workspace.remove(2));
    assert!(workspace.plane.focus_row(-1));
    assert!(workspace.plane.focus_row(1));
    assert_eq!(workspace.plane.focused, Some(3));
}

#[test]
fn row_return_prefers_an_origin_in_the_target_row_over_its_last_app() {
    let workspace = plane(
        vec![
            row("top", 0, vec![column(0, 500, &[(1, 1000)]), column(1, 500, &[(2, 1000)])]),
            row("bottom", 0, vec![column(0, 1000, &[(3, 1000)])]),
        ],
        2,
    );
    let mut below = workspace.clone();
    assert!(below.focus_row(1));
    assert_eq!(below.rows[0].remembered_focus, Some(2));
    for (origin, expected) in [
        (Some(1), 1),
        // Gone or in another row: the row's last app.
        (Some(3), 2),
        (Some(9), 2),
        (None, 2),
    ] {
        let mut returning = below.clone();
        assert!(returning.focus_row_returning(-1, origin));
        assert_eq!(returning.focused, Some(expected));
        assert_eq!(returning.active_row, 0);
    }
}

#[test]
fn vertical_focus_compares_odd_width_centers_without_truncation() {
    let expected = 3;
    let mut workspace = plane(
        vec![
            row("source", 0, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)])]),
            row("target", 0, vec![column(0, 250, &[(2, LAYOUT_SCALE)]), column(0, 251, &[(3, LAYOUT_SCALE)])]),
        ],
        1,
    );

    assert!(workspace.focus_row(1));
    assert_eq!(workspace.focused, Some(expected));
    assert_placed_once(&workspace, expected);
}

#[test]
fn vertical_focus_enters_an_empty_row_and_returning_collapses_it() {
    let expected = 1;
    let mut workspace = plane(
        vec![
            row("source", 0, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)]), column(7, LAYOUT_SCALE, &[(2, LAYOUT_SCALE)])]),
            row("empty", 7, Vec::new()),
        ],
        1,
    );
    let source = workspace.rows[0].clone();
    assert!(workspace.focus_row(1));
    assert_eq!(workspace.active_row, 1);
    assert_eq!(workspace.rows.len(), 2, "the focused empty row stays");

    // Returning recalls the source focus, not the window nearest the empty
    // row anchor, and the empty row collapses.
    assert!(workspace.focus_row(-1));
    assert_eq!(workspace.focused, Some(expected));
    assert_eq!(workspace.active_row, 0);
    assert_eq!(workspace.rows, [source]);
    assert!(!workspace.focus_row(1));
    assert_placed_once(&workspace, expected);
}

#[test]
fn stack_boundaries_resize_only_stacks_of_two_or_three_with_room() {
    let mut workspace = plane(vec![row("main", 0, vec![column(0, 1000, &[(1, 950), (2, 50)])])], 1);
    // An underfilled member comes back up to the smallest height.
    assert!(workspace.set_stack_boundary(1, 990, resize_size()));
    assert_eq!(workspace.rows[0].columns[0].windows[1].height_milli, 250);
    // A terminal too short for two rows each does not resize the stack.
    let mut small = resize_size();
    small.rows = 4;
    let before = workspace.clone();
    assert!(!workspace.set_stack_boundary(1, 500, small));
    assert_eq!(workspace, before);
    // The lowest member has no boundary below it.
    assert!(!workspace.set_stack_boundary(2, 500, resize_size()));
    assert_eq!(workspace, before);
}

#[test]
fn accordion_stacks_do_not_resize() {
    let mut workspace = plane(vec![row("main", 0, vec![column(0, 1000, &[(1, 250), (2, 250), (3, 250), (4, 250)])])], 1);
    let before = workspace.clone();
    assert!(!workspace.set_stack_boundary(1, 400, resize_size()));
    assert_eq!(workspace, before);
}

/// The guest's `Workspace::default()`: three full-width columns, the first focused.
fn demo() -> TestPlane {
    plane(
        vec![row(
            "main",
            0,
            vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)]), column(1, LAYOUT_SCALE, &[(2, LAYOUT_SCALE)]), column(2, LAYOUT_SCALE, &[(3, LAYOUT_SCALE)])],
        )],
        1,
    )
}

#[test]
fn paired_insertion_rejects_invalid_apps_without_creating_a_row() {
    let original = demo();
    // The guest's nil left app is refused before the plane sees it.
    for (left, right, direction) in [(20, 20, 1), (20, 1, -1), (20, 21, 0)] {
        let mut workspace = original.clone();
        assert!(!workspace.insert_pair_in_new_row(direction, left, right));
        assert_eq!(workspace, original);
    }
    for direction in [-1, 1] {
        let mut workspace = original.clone();
        let (left, right) = (20, 21);
        assert!(workspace.insert_pair_in_new_row(direction, left, right));
        let row = &workspace.rows[workspace.active_row];
        assert_eq!(
            row.columns.iter().map(|column| (column.virtual_x, column.width_milli, column.windows[0].app_id)).collect::<Vec<_>>(),
            [(0, 500, left), (1, 500, right)]
        );
        assert_eq!(row.anchor_x, 1);
        assert_eq!(workspace.focused, Some(right));
        assert_eq!(workspace.rows[usize::from(direction < 0)], original.rows[0]);
    }
}

#[test]
fn stepping_rows_opens_one_past_the_edge_only_when_a_window_stays() {
    // Alt+J past the last row opens one; Alt+K past the first opens one
    // above, and the camera shifts by a row.
    let mut workspace = demo();
    assert_eq!(workspace.step_row(1, false, None), RowStep::Created { above: false });
    assert_eq!((workspace.rows.len(), workspace.active_row), (2, 1));
    // From the empty row nothing opens further down.
    assert_eq!(workspace.step_row(1, false, None), RowStep::Edge);
    assert_eq!(workspace.step_row(-1, false, None), RowStep::Moved);
    assert_eq!(workspace.rows.len(), 1, "the unused row went");
    assert_eq!(workspace.step_row(-1, false, None), RowStep::Created { above: true });
    // Carrying a row's only window into nothing bounces.
    let mut lone = plane(vec![row("main", 0, vec![column(0, LAYOUT_SCALE, &[(1, LAYOUT_SCALE)])])], 1);
    assert_eq!(lone.step_row(1, true, None), RowStep::Edge);
    let mut carried = demo();
    assert_eq!(carried.step_row(1, true, None), RowStep::Created { above: false });
    assert_eq!(carried.rows[1].windows().collect::<Vec<_>>(), [1]);
    assert_eq!(carried.focused, Some(1));
}

#[test]
fn focus_moves_sideways_to_the_nearest_stack_member_and_stops_at_the_ends() {
    let mut workspace = plane(
        vec![row(
            "main",
            0,
            vec![column(0, 500, &[(1, LAYOUT_SCALE)]), column(1, 500, &[(2, 300), (3, 400), (4, 300)]), column(2, 500, &[(5, LAYOUT_SCALE)])],
        )],
        1,
    );
    let size = resize_size();
    assert!(!workspace.focus_column(-1, size));
    assert!(workspace.focus_column(1, size));
    assert_eq!(workspace.focused, Some(3), "the middle member is nearest the full-height window's middle");
    assert!(workspace.focus_stack_member(1));
    assert!(workspace.focus_column(1, size));
    assert_eq!(workspace.focused, Some(5));
    assert!(!workspace.focus_column(1, size));
    assert!(workspace.move_column(-1));
    assert_eq!(workspace.rows[0].columns[1].windows[0].app_id, 5);
}

/// The guest's `workspace_properties.rs` model: identity and order, apart
/// from the plane's weights.
mod model {
    use super::*;

    #[derive(Clone, Debug)]
    struct Track {
        x: i64,
        width: u16,
        members: Vec<u32>,
    }

    #[derive(Clone, Debug)]
    struct ModelRow {
        id: usize,
        established: bool,
        remembered: Option<u32>,
        name: String,
        anchor: i64,
        tracks: Vec<Track>,
    }

    struct OrderModel {
        apps: Vec<u32>,
        focus: Option<u32>,
        active: usize,
        rows: Vec<ModelRow>,
    }

    impl OrderModel {
        fn location(&self, id: u32) -> Option<(usize, usize, usize)> {
            for (r, row) in self.rows.iter().enumerate() {
                for (c, track) in row.tracks.iter().enumerate() {
                    if let Some(w) = track.members.iter().position(|&member| member == id) {
                        return Some((r, c, w));
                    }
                }
            }
            None
        }

        fn detach(&mut self, r: usize, c: usize, w: usize) -> u32 {
            let id = self.rows[r].tracks[c].members.remove(w);
            if self.rows[r].tracks[c].members.is_empty() {
                self.rows[r].tracks.remove(c);
            }
            id
        }

        fn step(&mut self, op: u8, id: u32, direction: i8, name: String) -> bool {
            let departed = self.rows[self.active].id;
            let location = self.focus.and_then(|id| self.location(id));
            let active_location = location.filter(|&(r, _, _)| r == self.active);
            match op {
                0 => {
                    let Some((r, c, _)) = self.location(id) else {
                        return false;
                    };
                    self.focus = Some(id);
                    self.active = r;
                    self.rows[r].anchor = self.rows[r].tracks[c].x;
                }
                1 => {
                    if ![-1, 1].contains(&direction) {
                        return false;
                    }
                    let target = self.active as isize + direction as isize;
                    if target < 0 || target as usize >= self.rows.len() {
                        return false;
                    }
                    let center = active_location
                        .map(|(r, c, _)| {
                            let track = &self.rows[r].tracks[c];
                            track.x as f64 + f64::from(track.width) / 2000.0
                        })
                        .unwrap_or(self.rows[self.active].anchor as f64 + 0.5);
                    self.active = target as usize;
                    let remembered = self.rows[self.active]
                        .remembered
                        .and_then(|id| self.location(id).map(|(_, c, _)| (id, self.rows[self.active].tracks[c].x)));
                    let nearest = self.rows[self.active]
                        .tracks
                        .iter()
                        .enumerate()
                        .min_by(|(ai, a), (bi, b)| {
                            let distance = |track: &Track| (track.x as f64 + f64::from(track.width) / 2000.0 - center).abs();
                            distance(a).total_cmp(&distance(b)).then(ai.cmp(bi))
                        })
                        .map(|(_, track)| (track.members[0], track.x));
                    if let Some((id, x)) = remembered.or(nearest) {
                        self.focus = Some(id);
                        self.rows[self.active].anchor = x;
                    }
                }
                2 | 3 => {
                    if ![-1, 1].contains(&direction) {
                        return false;
                    }
                    if op == 3 && active_location.is_none() {
                        return false;
                    }
                    let anchor = active_location.map(|(r, c, _)| self.rows[r].tracks[c].x).unwrap_or(self.rows[self.active].anchor);
                    let tracks = if op == 3 {
                        let (r, c, w) = active_location.unwrap();
                        let width = self.rows[r].tracks[c].width;
                        let id = self.detach(r, c, w);
                        vec![Track { x: anchor, width, members: vec![id] }]
                    } else {
                        Vec::new()
                    };
                    let insertion = self.active + usize::from(direction > 0);
                    let row_id = self.rows.iter().map(|row| row.id).max().unwrap() + 1;
                    self.rows.insert(insertion, ModelRow { id: row_id, established: op == 3, remembered: None, name, anchor, tracks });
                    self.active = insertion;
                }
                4 => {
                    if id == 0 || self.apps.contains(&id) {
                        return false;
                    }
                    let (index, x) = if self.rows[self.active].tracks.is_empty() {
                        (0, self.rows[self.active].anchor)
                    } else {
                        let Some((r, c, _)) = active_location else {
                            return false;
                        };
                        (c + 1, self.rows[r].tracks[c].x + 1)
                    };
                    self.apps.push(id);
                    self.rows[self.active].tracks.insert(index, Track { x, width: 1000, members: vec![id] });
                    self.rows[self.active].anchor = x;
                    self.rows[self.active].established = true;
                    self.focus = Some(id);
                }
                5 => {
                    let Some(index) = self.apps.iter().position(|&app| app == id) else {
                        return false;
                    };
                    let (r, c, w) = self.location(id).unwrap();
                    let next_focus = if self.focus != Some(id) {
                        self.focus
                    } else if r == self.active {
                        let row = &self.rows[r];
                        let members = &row.tracks[c].members;
                        members
                            .get(w + 1)
                            .or_else(|| w.checked_sub(1).and_then(|i| members.get(i)))
                            .copied()
                            .or_else(|| row.tracks.get(c + 1).map(|t| t.members[0]))
                            .or_else(|| c.checked_sub(1).map(|i| row.tracks[i].members[0]))
                    } else {
                        None
                    };
                    self.detach(r, c, w);
                    self.apps.remove(index);
                    self.focus = next_focus.or_else(|| self.apps.get(index.min(self.apps.len().saturating_sub(1))).copied());
                    if !self.rows[self.active].tracks.is_empty() {
                        self.active = self.location(self.focus.unwrap()).unwrap().0;
                    }
                }
                6 => {
                    if ![-1, 1].contains(&direction) {
                        return false;
                    }
                    let Some((r, c, w)) = active_location else {
                        return false;
                    };
                    let track = &self.rows[r].tracks[c];
                    let (x, width) = (track.x, track.width);
                    if track.members.len() == 1 {
                        let next = c as isize + direction as isize;
                        if next < 0 || next as usize >= self.rows[r].tracks.len() {
                            return false;
                        }
                        let next = next as usize;
                        let next_x = self.rows[r].tracks[next].x;
                        self.rows[r].tracks.swap(c, next);
                        self.rows[r].tracks[c].x = x;
                        self.rows[r].tracks[next].x = next_x;
                        self.rows[r].anchor = next_x;
                    } else {
                        let id = self.detach(r, c, w);
                        let insertion = c + usize::from(direction > 0);
                        self.rows[r].tracks.insert(insertion, Track { x: x + i64::from(direction), width, members: vec![id] });
                        self.rows[r].anchor = x + i64::from(direction);
                    }
                }
                7 => {
                    if ![-1, 1].contains(&direction) {
                        return false;
                    }
                    let Some((r, c, w)) = active_location else {
                        return false;
                    };
                    let target = c as isize + direction as isize;
                    if target < 0 || target as usize >= self.rows[r].tracks.len() {
                        return false;
                    }
                    let target = target as usize;
                    let target_id = self.rows[r].tracks[target].members[0];
                    let id = self.detach(r, c, w);
                    let (_, target, _) = self.location(target_id).unwrap();
                    let track = &mut self.rows[r].tracks[target];
                    if direction < 0 {
                        track.members.push(id);
                    } else {
                        track.members.insert(0, id);
                    }
                    self.rows[r].anchor = self.rows[r].tracks[target].x;
                }
                _ => unreachable!(),
            }
            for (index, row) in self.rows.iter_mut().enumerate() {
                let contains = |id| row.tracks.iter().any(|track| track.members.contains(&id));
                row.remembered = if index == self.active && self.focus.is_some_and(contains) {
                    self.focus
                } else {
                    row.remembered.filter(|&id| contains(id))
                };
            }
            if let Some(index) = self.rows.iter().position(|row| row.id == departed)
                && index != self.active
                && self.rows[index].tracks.is_empty()
            {
                self.rows.remove(index);
                if index < self.active {
                    self.active -= 1;
                }
            }
            true
        }

        fn check(&self, workspace: &Desk) {
            assert_eq!(workspace.apps, self.apps);
            assert_eq!(workspace.plane.focused, self.focus);
            assert_eq!(workspace.plane.active_row, self.active);
            assert_eq!(workspace.plane.rows.len(), self.rows.len());
            let mut seen = std::collections::BTreeSet::new();
            for (actual, expected) in workspace.plane.rows.iter().zip(&self.rows) {
                assert_eq!(actual.meta.name, expected.name);
                assert_eq!(actual.established, expected.established);
                assert_eq!(actual.remembered_focus, expected.remembered);
                assert_eq!(actual.anchor_x, expected.anchor);
                assert_eq!(actual.columns.len(), expected.tracks.len());
                for (column, track) in actual.columns.iter().zip(&expected.tracks) {
                    assert_eq!(column.virtual_x, track.x);
                    assert_eq!(column.width_milli, track.width);
                    assert_eq!(column.windows.iter().map(|window| window.app_id).collect::<Vec<_>>(), track.members);
                    assert_eq!(column.windows.iter().map(|window| u32::from(window.height_milli)).sum::<u32>(), 1000);
                    for window in &column.windows {
                        assert!(window.height_milli > 0);
                        assert!(seen.insert(window.app_id));
                    }
                }
            }
            assert_eq!(seen, self.apps.iter().copied().collect());
        }
    }

    pub fn run_commands(tracks: &[i64], commands: &[(u8, u8, i8, u8)]) {
        let anchor = tracks.first().copied().unwrap_or(42);
        let ids = (1..=tracks.len() as u32).collect::<Vec<_>>();
        let mut global = ids.clone();
        global.reverse();
        let mut model = OrderModel {
            apps: global.clone(),
            focus: ids.first().copied(),
            active: 0,
            rows: vec![ModelRow {
                id: 0,
                established: true,
                remembered: ids.first().copied(),
                name: "start".into(),
                anchor,
                tracks: tracks.iter().zip(&ids).map(|(&x, &id)| Track { x, width: 500, members: vec![id] }).collect(),
            }],
        };
        let mut start = Row::empty(Meta::named("start"), anchor);
        start.columns = tracks.iter().zip(&ids).map(|(&virtual_x, &id)| column(virtual_x, 500, &[(id, 1000)])).collect();
        start.remembered_focus = ids.first().copied();
        let mut workspace = Desk::new(global, Plane { rows: vec![start], active_row: 0, focused: ids.first().copied(), boxy: false });
        model.check(&workspace);
        for (index, &(op, id, direction, accent)) in commands.iter().enumerate() {
            let id = u32::from(id);
            let name = "Untitled".to_owned();
            let before = workspace.clone();
            let expected = model.step(op, id, direction, name.clone());
            let actual = match op {
                0 => workspace.plane.focus(id),
                1 => workspace.plane.focus_row(direction),
                2 | 3 => workspace.plane.create_row(direction, op == 3),
                4 => workspace.insert(id),
                5 => workspace.remove(id),
                6 => workspace.plane.extract_focused(direction),
                7 => workspace.plane.stack_focused(direction),
                _ => unreachable!(),
            };
            assert_eq!(actual, expected, "command {index}: {op}, {id}, {direction}, {accent}");
            if !actual {
                assert_eq!(workspace, before);
            }
            model.check(&workspace);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, rng_seed: proptest::test_runner::RngSeed::Fixed(0x57534f52), ..ProptestConfig::default() })]
    #[test]
    fn generated_commands_preserve_identity_order_focus_and_failed_state(
        tracks in prop::collection::vec(-16_i64..17, 0..7),
        commands in prop::collection::vec((0_u8..8, 0_u8..16, -1_i8..2, 0_u8..7), 1..65),
    ) {
        model::run_commands(&tracks, &commands);
    }

    #[test]
    fn row_focus_uses_exact_centers_and_first_tie(
        source_x in -8_i64..9, source_width in 250_u16..1001,
        targets in prop::collection::vec((-8_i64..9, 250_u16..1001), 1..8),
    ) {
        let mut source = Row::empty(Meta::named("source"), source_x);
        source.columns = vec![column(source_x, source_width, &[(1, 1000)])];
        let mut target = Row::empty(Meta::named("target"), 0);
        target.columns = targets.iter().enumerate().map(|(i, &(x, width))| column(x, width, &[(i as u32 + 2, 1000)])).collect();
        let mut workspace = Plane { rows: vec![source, target], active_row: 0, focused: Some(1), boxy: false };
        let distance = |x: i64, width: u16| ((x - source_x) * 2000 + i64::from(width) - i64::from(source_width)).abs();
        let expected = targets.iter().enumerate().min_by_key(|(index, target)| {
            (distance(target.0, target.1), *index)
        }).unwrap().0;
        prop_assert!(workspace.focus_row(1));
        prop_assert_eq!(workspace.focused, Some(expected as u32 + 2));
    }
}

#[test]
fn track_reordering_and_row_insertion_regression_histories() {
    model::run_commands(&[], &[(2, 0, -1, 0), (2, 0, 1, 0)]);
    model::run_commands(&[], &[(2, 0, 1, 0), (2, 0, -1, 0)]);
    model::run_commands(&[4, 9], &[(0, 2, 0, 0), (6, 0, -1, 0), (6, 0, 1, 0)]);
    model::run_commands(&[0, 5, 11], &[(6, 0, 1, 0), (6, 0, 1, 0), (6, 0, -1, 0), (6, 0, -1, 0)]);
    model::run_commands(&[4, 7, 9], &[(2, 0, -1, 0), (2, 0, 1, 0), (0, 3, 0, 0), (2, 0, 1, 0), (2, 0, -1, 0)]);
}

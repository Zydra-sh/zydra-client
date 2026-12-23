// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use crate::wire::{Choice, Tool};

const PRESS: By = By::Key(KeyAction::Press);
const SLOW: Duration = Duration::from_secs(1);

fn asked(request: u64, detail: &str) -> Asked {
    let choice = |id: &str, kind: &str| Choice { id: id.into(), name: id.into(), kind: kind.into() };
    Asked { request, revision: 0, tool: Tool { detail: detail.into(), ..Tool::default() }, options: vec![choice("ok", "allow_once"), choice("no", "reject_once")], risk: None, expires: None }
}

fn part(gate: &Gate, asked: &Asked, rows: u32, from: u32, to: u32) -> Seen {
    Seen { key: gate.request("s", asked).key(), width: 40, rows, from, to, ..Seen::default() }
}

/// Rows `from..to` of `rows` of `asked`, 40 columns wide in a panel of 50.
fn show(gate: &Gate, asked: &Asked, rows: u32, from: u32, to: u32) {
    gate.frame(0, 1, &[part(gate, asked, rows, from, to)]);
}

#[test]
fn a_request_is_allowed_once_all_of_it_was_shown_for_a_moment() {
    let (gate, a) = (Gate::default(), asked(1, "ls"));
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early), "never shown");
    gate.pass(SLOW);
    show(&gate, &a, 3, 0, 3);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
    assert!(gate.next_change().is_some_and(|at| at > Instant::now()));
    gate.pass(DELAY);
    assert!(gate.open(gate.request("s", &a)));
    let answer = gate.answer(PRESS, "s", &a, 0).unwrap();
    assert_eq!((answer.request(), answer.option()), (1, "ok"));
    assert_eq!(gate.answer(PRESS, "s", &a, 9), Err(Verdict::No), "no such option");
}

#[test]
fn a_page_adds_and_a_jump_does_not() {
    let (gate, a) = (Gate::default(), asked(1, "long"));
    show(&gate, &a, 100, 0, 20);
    show(&gate, &a, 100, 80, 100);
    gate.pass(SLOW);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Unread));
    assert_eq!(gate.read(gate.request("s", &a)), 20);
    for from in [20, 39, 58, 77] {
        show(&gate, &a, 100, from, from + 20);
    }
    gate.pass(SLOW);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Unread), "three rows are left");
    show(&gate, &a, 100, 80, 100);
    gate.pass(SLOW);
    assert!(gate.answer(PRESS, "s", &a, 0).is_ok());
}

#[test]
fn another_width_is_read_anew_and_a_viewer_answers_only_what_it_was_shown() {
    let (gate, a) = (Gate::default(), asked(1, "x"));
    let narrow = |from, to| Seen { width: 20, ..part(&gate, &a, 6, from, to) };
    show(&gate, &a, 3, 0, 3);
    gate.pass(SLOW);
    gate.frame(0, 1, &[narrow(0, 4)]);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Unread));
    // Another viewer saw all of it, which is nothing to the first.
    gate.frame(7, 1, &[part(&gate, &a, 3, 0, 3)]);
    gate.pass(SLOW);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Unread));
    gate.screen(7, false, false);
    assert!(gate.open(gate.request("s", &a)));
    // One without it on screen changes nothing for either.
    gate.frame(9, 1, &[]);
    gate.pass(SLOW);
    gate.screen(9, false, false);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
    gate.screen(0, false, false);
    gate.frame(0, 1, &[narrow(2, 6)]);
    gate.pass(SLOW);
    assert!(gate.answer(PRESS, "s", &a, 0).is_ok());
    gate.pass(SLOW);
    // Back at the first width it is read already, but only just there.
    show(&gate, &a, 3, 0, 3);
    gate.pass(Duration::from_millis(200));
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
    // A screen that left takes what it was shown along.
    gate.pass(SLOW);
    gate.left(7);
    gate.screen(7, false, false);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
}

/// Who only watches answers nothing, a refusal neither.
#[test]
fn a_screen_that_watches_answers_nothing() {
    let (gate, a) = (Gate::default(), asked(1, "x"));
    show(&gate, &a, 1, 0, 1);
    gate.pass(SLOW);
    gate.screen(0, true, false);
    let click = By::Click { tag: gate.request("s", &a).tag(), mask: u32::MAX };
    assert!(!gate.open(gate.request("s", &a)));
    assert_eq!([PRESS, click].map(|by| gate.answer(by, "s", &a, 1)), [Err(Verdict::No), Err(Verdict::No)]);
    assert_eq!(gate.late_refusal(gate.request("s", &a).tag(), u32::MAX, 1, "s", std::slice::from_ref(&a)), None);
}

/// The delay starts when the last of it came, however it came.
#[test]
fn the_last_part_is_on_screen_for_a_moment_too() {
    let (gate, a) = (Gate::default(), asked(1, "x"));
    show(&gate, &a, 30, 0, 20);
    gate.pass(SLOW);
    show(&gate, &a, 30, 10, 30);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
    gate.pass(DELAY);
    assert!(gate.answer(PRESS, "s", &a, 0).is_ok());
}

/// A click on Reject that comes after its request was replaced or grew
/// refuses that request, wherever it is in the queue, and no other.
#[test]
fn a_late_refusal_finds_its_request() {
    let gate = Gate::default();
    let (a, grown, b) = (asked(1, "a"), asked(1, "a and more"), asked(2, "b"));
    let tag = gate.request("s", &a).tag();
    let late = |option, session: &str, open: &[Asked]| gate.late_refusal(tag, u32::MAX, option, session, open).map(|answer| (answer.request(), answer.option().to_owned()));
    let refused = Some((1, "no".to_owned()));
    assert_eq!(late(1, "s", &[b.clone(), a.clone()]), refused);
    assert_eq!(late(1, "s", &[grown]), refused);
    assert_eq!((late(1, "s", &[b]), late(0, "s", &[a.clone()]), late(1, "t", &[a])), (None, None, None));
}

#[test]
fn what_grew_or_took_its_place_starts_unseen() {
    let gate = Gate::default();
    let (a, grown, b) = (asked(1, "send_keys a"), asked(1, "send_keys a\nsend_keys rm"), asked(2, "send_keys a"));
    show(&gate, &a, 1, 0, 1);
    gate.pass(SLOW);
    for other in [&grown, &b] {
        assert_eq!(gate.answer(PRESS, "s", other, 0), Err(Verdict::Early));
        gate.pass(SLOW);
    }
    assert_eq!(gate.answer(PRESS, "t", &a, 0), Err(Verdict::Early), "another session's");
    // A click is for what was drawn under it, a refusal too.
    let click = |asked: &Asked| By::Click { tag: gate.request("s", asked).tag() & 0xFFFF, mask: 0xFFFF };
    show(&gate, &b, 1, 0, 1);
    gate.pass(SLOW);
    assert_eq!(gate.answer(click(&a), "s", &b, 0), Err(Verdict::No));
    assert_eq!(gate.answer(click(&a), "s", &b, 1), Err(Verdict::No));
    assert!(gate.answer(click(&b), "s", &b, 0).is_ok());
}

#[test]
fn off_the_screen_the_moment_starts_again() {
    let (gate, a) = (Gate::default(), asked(1, "x"));
    show(&gate, &a, 1, 0, 1);
    gate.pass(SLOW);
    gate.frame(0, 1, &[]);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
    gate.pass(SLOW);
    show(&gate, &a, 1, 0, 1);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
    gate.pass(SLOW);
    gate.hidden(0);
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Early));
}

/// A held Enter, on a terminal that says so and on one that sends presses:
/// it allows one request, never the next.
#[test]
fn a_held_key_allows_nothing_more() {
    for wait in [200u64, 500, 660] {
        let (gate, a, b) = (Gate::default(), asked(1, "a"), asked(2, "b"));
        show(&gate, &a, 1, 0, 1);
        gate.pass(SLOW);
        assert_eq!(gate.answer(By::Key(KeyAction::Repeat), "s", &a, 0), Err(Verdict::No));
        gate.pass(SLOW);
        assert!(gate.answer(PRESS, "s", &a, 0).is_ok());
        show(&gate, &b, 1, 0, 1);
        gate.pass(Duration::from_millis(wait));
        for _ in 0..200 {
            assert!(gate.answer(PRESS, "s", &b, 0).is_err(), "first repeat after {wait} ms");
            gate.pass(Duration::from_millis(33));
        }
        // Slow or uneven repeats look like presses: each keeps it shut.
        for gap in [100, 200, 90, 300, 110, 600, 119] {
            assert!(gate.answer(PRESS, "s", &b, 0).is_err(), "{gap} ms");
            gate.pass(Duration::from_millis(gap));
        }
        // Let go and pressed again.
        gate.pass(SLOW);
        assert!(gate.answer(PRESS, "s", &b, 0).is_ok());
    }
}

#[test]
fn a_refusal_is_always_taken() {
    let (gate, a) = (Gate::default(), asked(1, "x"));
    assert_eq!(gate.answer(PRESS, "s", &a, 1), Err(Verdict::Early), "a key for something else");
    show(&gate, &a, 9, 0, 1);
    gate.pass(SLOW);
    assert_eq!(gate.answer(PRESS, "s", &a, 1).unwrap().option(), "no");
    assert_eq!(Answer::from_phone(&a, "ok", false), None);
    assert!(Answer::from_phone(&a, "no", false).is_some() && Answer::from_phone(&a, "ok", true).is_some());
}

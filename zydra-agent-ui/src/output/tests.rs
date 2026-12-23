// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use crate::chat::Asked;
use crate::gate::{By, DELAY, Verdict};
use crate::wire::{Choice, Tool};
use zydra_proto::input::KeyAction;

const PRESS: By = By::Key(KeyAction::Press);

fn asked(request: u64) -> Asked {
    Asked { request, revision: 0, tool: Tool::default(), options: vec![Choice { id: "ok".into(), name: "Allow".into(), kind: "allow_once".into() }], risk: None, expires: None }
}

/// A panel at 5, 2 of 20 columns that shows rows 0 to 10 of `asked` from its
/// second row on, with a target there.
fn drawn(gate: &Gate, asked: &Asked) -> Drawn {
    let key = gate.request("s", asked).key();
    let target = HitTarget { rect: Rect { left: 1, top: 1, width: 4, height: 1 }, action: asked.request as u32 };
    Drawn {
        id: 9,
        rect: Rect { left: 5, top: 2, width: 20, height: 12 },
        targets: vec![target],
        seen: vec![Seen { key, width: 18, rows: 10, from: 0, to: 10, left: 1, top: 1, scrolls: true }],
        gate: gate.clone(),
        ..Drawn::default()
    }
}

/// A link of one second: you answer A, see nothing change and press Enter
/// again 800 ms later, and once more. B is allowed by none of them, however
/// long it was composed, until its frame was confirmed and there a moment.
#[test]
fn an_enter_pressed_before_a_request_arrived_never_allows_it() {
    let (gate, a, b) = (Gate::default(), asked(1), asked(2));
    let mut terminal = Output::default();
    let press = |asked: &Asked| gate.answer(PRESS, "s", asked, 0);
    terminal.sent(1, vec![drawn(&gate, &a).sheet(&[])], Instant::now());
    gate.pass(Duration::from_secs(1));
    assert_eq!(press(&a), Err(Verdict::Early), "A is on its way");
    terminal.arrived(1);
    gate.pass(Duration::from_secs(1));
    assert!(press(&a).is_ok());
    // B goes out at once and takes a second there and back.
    terminal.sent(2, vec![drawn(&gate, &b).sheet(&[])], Instant::now());
    gate.pass(Duration::from_millis(800));
    assert_eq!(press(&b), Err(Verdict::Early));
    assert_eq!(terminal.hit(6, 3), Some((9, Some(1))), "a click is still on A");
    gate.pass(Duration::from_secs(60));
    assert_eq!(press(&b), Err(Verdict::Early), "no wait is long enough");
    gate.pass(Duration::from_secs(1));
    terminal.arrived(2);
    assert_eq!(press(&b), Err(Verdict::Early));
    assert_eq!(terminal.hit(6, 3), Some((9, Some(2))));
    gate.pass(Duration::from_secs(1));
    assert!(press(&b).is_ok());
}

/// Rows under a card drawn later don't count, in the middle neither; those
/// beside it do.
#[test]
fn rows_under_another_card_are_not_seen() {
    let (gate, a) = (Gate::default(), asked(1));
    let panel = drawn(&gate, &a);
    let rows = |over: Rect| panel.sheet(&[over]).seen.iter().map(|seen| (seen.from, seen.to)).collect::<Vec<_>>();
    // Row 0 of the request is the screen's fourth.
    assert_eq!(rows(Rect { left: 0, top: 6, width: 80, height: 2 }), [(0, 3), (5, 10)]);
    assert_eq!(rows(Rect { left: 23, top: 10, width: 9, height: 9 }), [(0, 7)]);
    assert_eq!(rows(Rect { left: 24, top: 0, width: 9, height: 90 }), [(0, 10)], "beside its columns");
    assert_eq!(rows(Rect { left: 0, top: 0, width: 80, height: 90 }), []);
    let mut terminal = Output::default();
    terminal.sent(1, vec![panel.sheet(&[Rect { left: 0, top: 12, width: 80, height: 1 }])], Instant::now());
    terminal.arrived(1);
    gate.pass(Duration::from_secs(1));
    assert_eq!(gate.answer(PRESS, "s", &a, 0), Err(Verdict::Unread));
    terminal.sent(2, vec![panel.sheet(&[])], Instant::now());
    terminal.arrived(2);
    gate.pass(DELAY);
    assert!(gate.answer(PRESS, "s", &a, 0).is_ok());
}

#[test]
fn a_frame_lost_replaced_or_never_confirmed() {
    let (gate, a) = (Gate::default(), asked(1));
    let (sheets, now) = (|| vec![drawn(&gate, &a).sheet(&[])], Instant::now());
    let mut viewer = Output::default();
    assert_eq!(viewer.next(Vec::new(), now), None);
    assert_eq!(viewer.next(sheets(), now), Some(1));
    assert_eq!(viewer.next(sheets(), now), None, "sent already");
    // Dropped on its way: it goes again, and only that one counts.
    viewer.lost();
    viewer.arrived(1);
    assert_eq!(viewer.hit(6, 3), None);
    assert_eq!(viewer.next(sheets(), now), Some(2));
    viewer.arrived(2);
    gate.pass(Duration::from_secs(1));
    assert!(gate.open(gate.request("s", &a)));
    // It left: another screen there starts anew.
    viewer.left();
    assert!(!gate.open(gate.request("s", &a)) && viewer.hit(6, 3).is_none());
}

/// A terminal that answered when it came is waited for, and so is a client:
/// a link that stalls for ten seconds before the first frame allows
/// nothing, with an Enter from meanwhile read before the confirmation.
#[test]
fn a_screen_that_can_answer_is_never_taken_to_show_a_frame() {
    let (gate, a, now) = (Gate::default(), asked(1), Instant::now());
    let press = || gate.answer(PRESS, "s", &a, 0);
    for ask in [Some(true), None] {
        let mut screen = Output::default();
        ask.into_iter().for_each(|answered| screen.asked(answered));
        screen.sent(1, vec![drawn(&gate, &a).sheet(&[])], now);
        assert_eq!(screen.deadline(), None);
        screen.tick(now + 100 * SILENT);
        gate.pass(Duration::from_secs(12));
        assert_eq!((press(), screen.hit(6, 3)), (Err(Verdict::Early), None), "asked: {ask:?}");
        screen.arrived(1);
        gate.pass(Duration::from_secs(1));
        assert!(gate.open(gate.request("s", &a)));
        screen.left();
    }
}

/// A terminal that answered nothing is taken to show a frame after a long
/// wait. An Enter from before that doesn't allow, one after it does. Once it
/// answers anything, it is waited for, what it was taken to show included.
#[test]
fn a_silent_terminal_is_taken_to_show_a_frame_until_it_answers() {
    let (gate, a) = (Gate::default(), asked(1));
    let (sheets, start) = (|| vec![drawn(&gate, &a).sheet(&[])], Instant::now());
    let press = |terminal: &Output, at: Instant| {
        gate.pass(Duration::from_secs(1));
        gate.screen(0, false, terminal.waited(at));
        gate.answer(PRESS, "s", &a, 0)
    };
    let silent = |id| {
        let mut terminal = Output::default();
        terminal.asked(false);
        terminal.sent(id, sheets(), start);
        terminal.tick(start + SILENT - Duration::from_millis(1));
        assert_eq!((terminal.hit(6, 3), terminal.deadline()), (None, Some(start + SILENT)));
        assert_eq!(press(&terminal, start), Err(Verdict::Early));
        terminal.tick(start + SILENT);
        assert!(terminal.hit(6, 3).is_some() && terminal.deadline().is_none());
        terminal
    };
    let mut terminal = silent(1);
    assert_eq!(press(&terminal, start + SILENT), Err(Verdict::Early), "it waited in the input");
    assert!(press(&terminal, start + SILENT + Duration::from_millis(1)).is_ok());
    // The next frame waits as long.
    terminal.sent(2, sheets(), start + 2 * SILENT);
    assert_eq!(terminal.deadline(), Some(start + 3 * SILENT));
    terminal.left();

    let late = start + 9 * SILENT;
    let mut terminal = silent(1);
    terminal.asked(true);
    assert_eq!((press(&terminal, late), terminal.hit(6, 3)), (Err(Verdict::Early), None), "it answers: that frame has to be confirmed");
    terminal.arrived(1);
    assert!(press(&terminal, late).is_ok());
    terminal.sent(2, sheets(), late);
    terminal.asked(false);
    assert_eq!(terminal.deadline(), None, "for good");
    terminal.left();

    // One that confirms a frame loses it too.
    let mut terminal = silent(1);
    terminal.sent(2, sheets(), start);
    terminal.arrived(1);
    assert_eq!(terminal.deadline(), None);
    assert!(press(&terminal, start).is_ok(), "that one arrived");
}

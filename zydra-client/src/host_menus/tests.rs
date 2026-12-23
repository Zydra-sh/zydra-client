// SPDX-License-Identifier: AGPL-3.0-only
//! The routing against a real `client::Session` fed a Welcome and the host
//! menus as a server sends them: terminal bytes through the input parser,
//! pointer events on a frame's hits, and what goes on the wire.

use zydra_proto::client::Framing;
use zydra_proto::control::{DeviceKind, Hello, Limits, Welcome};
use zydra_proto::scene::{HitTarget, Panel};
use zydra_proto::view::{Act, Binding, Invoke, KeyMap, MenuItem, MenuPage, MenuTree, View};
use zydra_proto::{Capability, Control, Message, Screen};

use super::*;
use crate::frame::{Cell, SourceId};
use crate::term::input::{Parser, Pos};

const SCREEN: Screen = Screen { cols: 80, rows: 24, cell_width: 0, cell_height: 0 };
/// The main page's panel on screen.
const MENU: Rect = Rect { left: 10, top: 5, width: 24, height: 4 };
/// The window whose menu the tree holds, and one whose menu it does not.
const WINDOW: u32 = 9;
const OTHER: u32 = 10;

fn item(id: u32, act: Act, page: u32) -> MenuItem {
    MenuItem { id, act, page, key: String::new() }
}

/// A panel with one target per row, actions 1, 2, ...
fn panel(rect: Rect, rows: u32) -> Panel {
    let targets = (0..rows).map(|row| HitTarget { rect: Rect { left: 0, top: row as i32, width: rect.width, height: 1 }, action: row + 1 }).collect();
    Panel { rect, targets, ..Panel::default() }
}

/// The Zydra menu (Launch, Restart, Settings, a switch) and its Settings
/// page, and window 9's menu as a dialog: two rows, Cancel and "Do it".
fn tree() -> MenuTree {
    let main = MenuPage {
        id: page::MAIN,
        panel: panel(MENU, 4),
        items: vec![item(1, Act::INVOKE, 0), item(2, Act::HANDOFF, 0), item(3, Act::PAGE, page::SETTINGS), item(4, Act::TOGGLE, 0)],
        selected: 1,
        ..MenuPage::default()
    };
    let settings = MenuPage {
        id: page::SETTINGS,
        parent: page::MAIN,
        back_to: 3,
        panel: panel(MENU, 2),
        items: vec![item(1, Act::BACK, 0), item(2, Act::STAY, 0)],
        ..MenuPage::default()
    };
    let window = MenuPage {
        id: page::window(WINDOW),
        panel: panel(Rect { left: 30, top: 8, width: 20, height: 4 }, 4),
        items: vec![item(1, Act::INVOKE, 0), item(2, Act::INVOKE, 0), item(3, Act::CANCEL, 0), item(4, Act::DEFAULT, 0)],
        selected: 1,
        ..MenuPage::default()
    };
    MenuTree { rev: 3, pages: vec![main, settings, window], images: Vec::new() }
}

/// A session whose Hello offered `VIEW_MENUS`, past a Welcome that granted
/// it (or not), holding the key map and the tree.
fn session(granted: bool) -> Session {
    let mut session = Session::new(Framing::Stream);
    let hello = Hello {
        protocol: 1,
        client: "zydra".into(),
        version: "test".into(),
        device: DeviceKind::DESKTOP,
        viewer: SCREEN,
        capabilities: vec![Capability::VIEW_MENUS],
    };
    session.encode(Message::Control(Control::Hello(hello))).unwrap();
    let capabilities = if granted { vec![Capability::VIEW_MENUS] } else { Vec::new() };
    let limits = Limits { max_frame: 1 << 20, max_client_frame: 1 << 16, max_text: 4096, credit: 1 << 20, history_page: 1000 };
    let mut stream = Message::Control(Control::Welcome(Welcome { protocol: 1, viewer: 1, capabilities, limits })).to_frame().unwrap();
    let keys = KeyMap { bindings: vec![Binding { command: "menu".into(), chords: vec!["alt+m".into()], opens: page::MAIN }] };
    for view in [View::KeyMap(keys), View::Menus(tree())] {
        Message::View(view).encode(&mut stream).unwrap();
    }
    session.feed(&stream).unwrap();
    assert!(session.take_outgoing().is_empty());
    assert_eq!(session.local_menus(), granted);
    session
}

/// The last frame drawn: the top bar's Zydra item and app name, window 9's
/// and 10's title bars, a pane, and the open page's panel as the renderer
/// draws its hits.
fn drawn(session: &Session) -> Frame {
    let mut frame = Frame::new(SCREEN, &Cell::default());
    frame.hits.push(Rect { left: 0, top: 1, width: 80, height: 23 }, Hit::Pane { source: SourceId(0), window: WINDOW, pane: 1 });
    frame.hits.push(Rect { left: 0, top: 0, width: 80, height: 1 }, Hit::TopBar { action: 0 });
    frame.hits.push(Rect { left: 0, top: 0, width: 5, height: 1 }, Hit::TopBar { action: TOP_BAR_MENU });
    frame.hits.push(Rect { left: 6, top: 0, width: 8, height: 1 }, Hit::TopBar { action: TOP_BAR_APP });
    frame.hits.push(Rect { left: 40, top: 2, width: 20, height: 1 }, Hit::Chrome { source: SourceId(0), window: WINDOW, part: FrameHit::Title });
    frame.hits.push(Rect { left: 40, top: 20, width: 20, height: 1 }, Hit::Chrome { source: SourceId(0), window: OTHER, part: FrameHit::Title });
    if let Some(menu) = session.menus().drawn() {
        let rect = menu.panel.rect;
        frame.hits.push(rect, Hit::Panel { panel: PANEL, action: None });
        for target in &menu.panel.targets {
            let area = Rect { left: rect.left + target.rect.left, top: rect.top + target.rect.top, ..target.rect };
            frame.hits.push(area, Hit::Panel { panel: PANEL, action: Some(target.action) });
        }
    }
    frame
}

/// Terminal bytes as the input parser reads them (a lone ESC flushed).
fn typed(bytes: &[u8]) -> Vec<Event> {
    let mut parser = Parser::new();
    let mut events = Vec::new();
    parser.feed(bytes, &mut events);
    parser.flush(&mut events);
    events
}

fn mouse(col: u16, row: u16, button: Button, action: PointerAction) -> Event {
    Event::Mouse(Mouse { pos: Pos { col, row, pixel: None }, button, action, mods: 0 })
}

/// Routes `events` on the frame the session's state draws: whether each
/// was taken, and every frame sent.
fn route(host: &mut HostMenus, session: &mut Session, events: &[Event]) -> (Vec<Route>, Vec<Vec<u8>>) {
    let mut taken = Vec::new();
    let mut sent = Vec::new();
    for event in events {
        let frame = drawn(session);
        let (took, frames) = host.route(session, event, &frame);
        taken.push(took);
        sent.extend(frames);
    }
    (taken, sent)
}

fn invoke(seq: u32, page: u32, item: u32) -> Vec<u8> {
    Message::View(View::Invoke(Invoke { seq, rev: 3, page, item })).to_frame().unwrap()
}

#[test]
fn keys_reach_the_web_names_the_menus_compare() {
    // Alt+M as the legacy encoding sends it, Down, Shift+Tab, Enter,
    // Backspace: the parser already spells them as the web does.
    let key = |events: Vec<Event>| match &events[0] {
        Event::Key(key) => {
            let (name, code, modifiers) = menu_key(key);
            (name.to_owned(), code.to_owned(), modifiers)
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(key(typed(b"\x1bm")), ("m".into(), "KeyM".into(), mods::ALT));
    assert_eq!(key(typed(b"\x1b[B")), ("ArrowDown".into(), "ArrowDown".into(), 0));
    assert_eq!(key(typed(b"\x1b[Z")), ("Tab".into(), "Tab".into(), mods::SHIFT));
    assert_eq!(key(typed(b"\r")), ("Enter".into(), "Enter".into(), 0));
    assert_eq!(key(typed(b"\x7f")), ("Backspace".into(), "Backspace".into(), 0));
    assert_eq!(key(typed(b"\x1b")), ("Escape".into(), "Escape".into(), 0));
}

#[test]
fn the_chord_opens_keys_move_and_only_an_acting_item_goes_out() {
    let mut session = session(true);
    let mut host = HostMenus::default();
    // Alt+M: the press opens the menu, its release stays here too.
    let (taken, sent) = route(&mut host, &mut session, &typed(b"\x1bm"));
    assert!(!taken.is_empty() && taken.iter().all(|taken| *taken == Route::Menu), "{taken:?}");
    assert!(sent.is_empty(), "opening sends nothing");
    assert_eq!(session.menus().open_page(), Some((page::MAIN, 1)));
    // Down, Down, Up, Down: moves, nothing on the wire.
    let (taken, sent) = route(&mut host, &mut session, &typed(b"\x1b[B\x1b[B\x1b[A\x1b[B"));
    assert!(taken.iter().all(|taken| *taken == Route::Menu) && sent.is_empty());
    assert_eq!(session.menus().open_page(), Some((page::MAIN, 3)));
    // Right opens Settings in the client, Left goes back to its row.
    let (taken, sent) = route(&mut host, &mut session, &typed(b"\x1b[C"));
    assert!(taken.iter().all(|taken| *taken == Route::Menu) && sent.is_empty());
    assert_eq!(session.menus().open_page(), Some((page::SETTINGS, 1)));
    route(&mut host, &mut session, &typed(b"\x1b[D"));
    assert_eq!(session.menus().open_page(), Some((page::MAIN, 3)));
    // A letter on a page without keys or a model: the menu's, nothing sent.
    let (taken, sent) = route(&mut host, &mut session, &typed(b"q"));
    assert!(taken.iter().all(|taken| *taken == Route::Menu) && sent.is_empty());
    // Up and Enter on Restart (a hand-off): one Invoke, and the menu closes.
    let (taken, sent) = route(&mut host, &mut session, &typed(b"\x1b[A\r"));
    assert!(taken.iter().all(|taken| *taken == Route::Menu));
    assert_eq!(sent, [invoke(1, page::MAIN, 2)]);
    assert!(!session.menus().is_open());
    // Closed: keys go to the desktop again, and the session queued nothing.
    let (taken, sent) = route(&mut host, &mut session, &typed(b"a"));
    assert!(taken.iter().all(|taken| *taken == Route::Desktop) && sent.is_empty(), "{taken:?}");
    assert!(session.take_outgoing().is_empty());
}

#[test]
fn escape_closes_and_a_switch_flips_at_once() {
    let mut session = session(true);
    let mut host = HostMenus::default();
    route(&mut host, &mut session, &typed(b"\x1bm"));
    // End selects the switch; Enter flips it, sends its Invoke and stays.
    let (_, sent) = route(&mut host, &mut session, &typed(b"\x1b[F\r"));
    assert_eq!(sent, [invoke(1, page::MAIN, 4)]);
    assert_eq!(session.menus().open_page(), Some((page::MAIN, 4)));
    let (taken, sent) = route(&mut host, &mut session, &typed(b"\x1b"));
    assert!(taken.iter().all(|taken| *taken == Route::Menu) && sent.is_empty());
    assert!(!session.menus().is_open());
}

#[test]
fn without_the_grant_everything_goes_to_the_desktop_as_before() {
    let mut session = session(false);
    let mut host = HostMenus::default();
    let mut events = typed(b"\x1bm\x1b[B\r");
    events.push(mouse(1, 0, Button::Left, PointerAction::Press));
    events.push(mouse(45, 2, Button::Right, PointerAction::Press));
    let (taken, sent) = route(&mut host, &mut session, &events);
    assert!(taken.iter().all(|taken| *taken == Route::Desktop) && sent.is_empty(), "{taken:?}");
    assert!(!session.menus().is_open());
}

#[test]
fn the_pointer_opens_hovers_clicks_and_closes_in_the_client() {
    let mut session = session(true);
    let mut host = HostMenus::default();
    // The top bar's Zydra item opens the main page; its release stays here.
    let (taken, sent) = route(&mut host, &mut session, &[mouse(1, 0, Button::Left, PointerAction::Press), mouse(1, 0, Button::Left, PointerAction::Release)]);
    assert_eq!(taken, [Route::Menu, Route::Menu]);
    assert!(sent.is_empty());
    assert_eq!(session.menus().open_page(), Some((page::MAIN, 1)));
    // The pointer over row 3 selects it; the move reaches the renderer's
    // state (hover, the pointer's cell), not the windows under the menu.
    let (taken, sent) = route(&mut host, &mut session, &[mouse(12, 7, Button::None, PointerAction::Move)]);
    assert_eq!(taken, [Route::Local]);
    assert!(sent.is_empty());
    assert_eq!(session.menus().open_page(), Some((page::MAIN, 3)));
    // A click on Launch: one Invoke, closed.
    let (taken, sent) = route(&mut host, &mut session, &[mouse(12, 5, Button::Left, PointerAction::Press), mouse(12, 5, Button::Left, PointerAction::Release)]);
    assert_eq!(taken, [Route::Menu, Route::Menu]);
    assert_eq!(sent, [invoke(1, page::MAIN, 1)]);
    assert!(!session.menus().is_open());
    // Open again; a click outside closes it and goes nowhere.
    route(&mut host, &mut session, &typed(b"\x1bm"));
    let (taken, sent) = route(&mut host, &mut session, &[mouse(60, 15, Button::Left, PointerAction::Press), mouse(60, 15, Button::Left, PointerAction::Release)]);
    assert_eq!(taken, [Route::Menu, Route::Menu]);
    assert!(sent.is_empty());
    assert!(!session.menus().is_open());
    // The app name opens Workspaces, which this tree does not hold: the
    // click goes on as before.
    let (taken, _) = route(&mut host, &mut session, &[mouse(7, 0, Button::Left, PointerAction::Press)]);
    assert_eq!(taken, [Route::Desktop]);
    assert!(!session.menus().is_open());
}

#[test]
fn a_right_click_on_a_title_bar_opens_that_windows_menu_when_held() {
    let mut session = session(true);
    let mut host = HostMenus::default();
    let (taken, sent) = route(&mut host, &mut session, &[mouse(45, 2, Button::Right, PointerAction::Press), mouse(45, 2, Button::Right, PointerAction::Release)]);
    assert_eq!(taken, [Route::Menu, Route::Menu]);
    assert!(sent.is_empty());
    assert_eq!(session.menus().open_page(), Some((page::window(WINDOW), 1)));
    // Down to the second row, then "Do it" (the dialog's default button,
    // row 4): the selected row acts.
    route(&mut host, &mut session, &typed(b"\x1b[B"));
    let (_, sent) = route(&mut host, &mut session, &[mouse(31, 11, Button::Left, PointerAction::Press)]);
    assert_eq!(sent, [invoke(1, page::window(WINDOW), 2)]);
    assert!(!session.menus().is_open());
    // Window 10's menu is not in the tree: the click goes to the desktop.
    let (taken, _) = route(&mut host, &mut session, &[mouse(45, 20, Button::Right, PointerAction::Press)]);
    assert_eq!(taken, [Route::Desktop]);
}

#[test]
fn the_menus_cells_on_a_stale_frame_take_a_click_without_sending_it() {
    let mut session = session(true);
    let mut host = HostMenus::default();
    route(&mut host, &mut session, &typed(b"\x1bm"));
    let open = drawn(&session);
    session.menus_mut().close();
    let (taken, sent) = host.route(&mut session, &mouse(12, 5, Button::Left, PointerAction::Press), &open);
    assert!(taken == Route::Menu && sent.is_empty());
    assert!(!session.menus().is_open());
}

#[test]
fn the_log_times_local_and_guest_menus_from_the_input_read() {
    let at = Instant::now();
    let ms = |ms: u64| at + Duration::from_millis(ms);
    let mut latency = Latency::default();
    // Local: an open and a move, each logged on the frame that shows it.
    latency.read = Some(at);
    latency.local(None, Some((page::MAIN, 1)));
    assert_eq!(latency.presented(Shown { local: Some((page::MAIN, 1)), guest: None }, ms(3)), ["menu open 3.00 local"]);
    latency.read = Some(ms(10));
    latency.local(Some((page::MAIN, 1)), Some((page::MAIN, 2)));
    assert_eq!(latency.presented(Shown { local: Some((page::MAIN, 2)), guest: None }, ms(12)), ["menu move 2.00 local"]);
    latency.local(Some((page::MAIN, 2)), None);
    assert!(latency.presented(Shown::default(), ms(13)).is_empty(), "a close is not timed");
    // The old path: a key that went to the desktop, then the frames until
    // the guest's menu panel shows, then a move in it.
    latency.read = Some(ms(20));
    let press = typed(b"\x1bm").remove(0);
    latency.forwarded(&press);
    assert!(latency.presented(Shown::default(), ms(30)).is_empty());
    let guest = |selected| Shown { local: None, guest: Some(GuestMenu { panel: 7, selected: Some(selected), selection: None }) };
    assert_eq!(latency.presented(guest(1), ms(61)), ["menu open 41.00 guest"]);
    assert!(latency.presented(guest(1), ms(62)).is_empty(), "logged once");
    latency.read = Some(ms(70));
    latency.forwarded(&typed(b"\x1b[B").remove(0));
    assert_eq!(latency.presented(guest(2), ms(75)), ["menu move 5.00 guest"]);
    // A release, or a forwarded input long before, times nothing.
    latency.read = Some(ms(80));
    latency.forwarded(&typed(b"\x1b[B").remove(1));
    assert!(latency.presented(guest(3), ms(85)).is_empty());
    latency.forwarded(&press);
    assert!(latency.presented(guest(1), ms(80 + 2001)).is_empty());
}

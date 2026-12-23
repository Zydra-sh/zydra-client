// SPDX-License-Identifier: AGPL-3.0-only
//! The mixed view against provider scenes built here: where each source's
//! windows land, what each source is told, and where input goes.

use std::time::{Duration, Instant};

use zydra_proto::input::{Button, PointerAction};
use zydra_proto::pane::{Pane, PaneSnapshot};
use zydra_proto::provider::{ProviderCard, ProviderSnapshot};
use zydra_proto::scene::{ModelButton, Rich, RichSnapshot, Scene, SceneSnapshot, Theme, Window};
use zydra_proto::{GridSize, Message, Row, Run, Style as RunStyle};

use super::*;
use zydra_desktop_paint::palette::Colors as DeskColors;
use crate::term::input::Pos;

const SCREEN: Screen = Screen { cols: 81, rows: 25, cell_width: 10, cell_height: 20 };
const LOCAL: SourceId = SourceId(0);
const CLOUD: SourceId = SourceId(1);
const GREEN: Rgb = Rgb { r: 0x7c, g: 0xd3, b: 0x6a };
const BLUE: Rgb = Rgb { r: 0x6a, g: 0xa8, b: 0xf5 };

fn terminal(handle: u32, title: &str) -> ProvidedWindow {
    ProvidedWindow { handle, id: format!("id-{handle}"), app: "terminal".into(), title: title.into(), content: Content::Cells { pane: handle }, ..ProvidedWindow::default() }
}

fn browser(handle: u32) -> ProvidedWindow {
    ProvidedWindow { handle, id: format!("id-{handle}"), app: "browser".into(), title: "Firefox".into(), content: Content::Pixels, ..ProvidedWindow::default() }
}

fn provider(windows: Vec<ProvidedWindow>, cards: Vec<ProviderCard>) -> Message {
    Message::Provider(Provider::Snapshot(ProviderSnapshot { revision: 3, theme: Theme::default(), windows, cards, ..ProviderSnapshot::default() }))
}

fn pane(handle: u32, text: &str) -> Message {
    let row = Row { runs: vec![Run { style: RunStyle::default(), text: text.into(), cols: width(text), link: 0 }], wrapped: false };
    Message::Pane(Pane::Snapshot(PaneSnapshot { pane: handle, revision: 5, size: GridSize { cols: 80, rows: 24 }, rows: vec![row], ..PaneSnapshot::default() }))
}

fn mirror(messages: &[Message]) -> Mirror {
    let mut mirror = Mirror::new();
    for message in messages {
        assert!(mirror.apply(message).resync.is_empty(), "{message:?}");
    }
    mirror
}

fn part<'a>(source: SourceId, name: &'a str, color: Rgb, mirror: &'a Mirror, ui: &'a Ui) -> Part<'a> {
    Part { source, name, color, mirror, ui, live: true }
}

fn row_text(frame: &Frame, row: u16) -> String {
    frame.row(row).unwrap().iter().map(|cell| if cell.text.is_empty() { " " } else { cell.text.as_str() }).collect()
}

fn draw(mixed: &mut Mixed, parts: &[Part]) -> Frame {
    mixed.sync(parts, SCREEN);
    let mut frame = super::super::blank(SCREEN);
    mixed.draw(&mut frame, parts, false, &DeskColors::DEFAULT);
    frame
}

fn key(key: &str, code: &str, mods: u8) -> Key {
    Key { key: key.into(), code: code.into(), mods, text: String::new(), action: KeyAction::Press }
}

fn press(col: u16, row: u16) -> Mouse {
    Mouse { pos: Pos { col, row, pixel: None }, button: Button::Left, action: PointerAction::Press, mods: 0 }
}

/// The local terminal (handle 7) and the cloud's terminal with the same
/// handle, side by side.
fn two_terminals() -> (Mirror, Mirror) {
    let local = mirror(&[provider(vec![terminal(7, "local shell")], Vec::new()), pane(7, "local$ ls")]);
    let cloud = mirror(&[provider(vec![terminal(7, "cloud shell")], Vec::new()), pane(7, "cloud$ ls")]);
    (local, cloud)
}

fn provides(outs: &[Out]) -> Vec<(SourceId, u32, WindowSize)> {
    outs.iter()
        .filter_map(|out| match out {
            Out::Provider(source, Provider::Provide(provide)) => Some((*source, provide.window, provide.size)),
            _ => None,
        })
        .collect()
}

#[test]
fn two_sources_windows_of_one_handle_get_panes_of_their_own_in_their_sources_colours() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    assert_eq!(mixed.windows().len(), 2, "{:?}", mixed.windows());
    let placed = &mixed.placement.panes;
    assert_eq!(placed.len(), 2);
    let (left, right) = (cells(placed[0].rect), cells(placed[1].rect));
    assert!(left.left + i32::from(left.width) <= right.left, "side by side: {left:?} {right:?}");
    // Each pane shows its own source's text in its content.
    let content = |rect: Rect| row_text(&frame, u16::try_from(rect.top + 1).unwrap()).chars().skip(usize::try_from(rect.left + 1).unwrap()).collect::<String>();
    let (first, second) = (content(left), content(right));
    let local_first = placed[0].shown.source == LOCAL;
    let (local_text, cloud_text) = if local_first { (&first, &second) } else { (&second, &first) };
    assert!(local_text.starts_with("local$ ls"), "{local_text:?}");
    assert!(cloud_text.starts_with("cloud$ ls"), "{cloud_text:?}");
    // The borders come in the source's colour: the focused one full, the
    // other dimmed; never the same for the two sources.
    let border = |rect: Rect| frame.cell(rect.left, rect.top + 2).unwrap().fg;
    let colors: Vec<Rgb> = [left, right].iter().map(|rect| border(*rect)).collect();
    let expected: Vec<Rgb> = placed.iter().map(|placed| {
        let color = if placed.shown.source == LOCAL { GREEN } else { BLUE };
        if placed.focused { color } else { dim(color) }
    }).collect();
    assert_eq!(colors, expected);
    // The source's name sits on each pane's top border, from the client's
    // config.
    assert!(row_text(&frame, u16::try_from(left.top).unwrap()).contains(" local ") || row_text(&frame, u16::try_from(left.top).unwrap()).contains(" cloud "));
    // Their cells hit their own source's pane.
    let hit = |rect: Rect| frame.hits.at(u16::try_from(rect.left + 2).unwrap(), u16::try_from(rect.top + 2).unwrap()).map(|at| at.hit.source());
    assert_eq!(hit(left), Some(Some(placed[0].shown.source)));
    assert_eq!(hit(right), Some(Some(placed[1].shown.source)));
}

#[test]
fn each_source_is_told_its_windows_content_size_and_a_resize_tells_it_again() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    draw(&mut mixed, &parts);
    let now = Instant::now();
    let outs = mixed.sends(&parts, now);
    let sizes = provides(&outs);
    assert_eq!(sizes.len(), 2, "{outs:?}");
    for placed in &mixed.placement.panes {
        let content = content_rect(placed.rect, 1);
        let size = sizes.iter().find(|(source, window, _)| *source == placed.shown.source && *window == placed.shown.window).expect("provided").2;
        assert_eq!((size.cols, size.rows), (content.width, content.height));
        assert_eq!((size.width_px, size.height_px), (u32::from(content.width) * 10, u32::from(content.height) * 20));
    }
    // The focus goes to the focused window's source, none to the other.
    let focus: Vec<_> = outs.iter().filter_map(|out| match out {
        Out::Provider(source, Provider::Focus { window }) => Some((*source, *window)),
        _ => None,
    }).collect();
    let focused = mixed.focused().unwrap();
    assert!(focus.contains(&(focused.source, Some(7))) && focus.iter().any(|(source, window)| *source != focused.source && window.is_none()), "{focus:?}");
    // Unchanged, nothing goes again.
    assert!(mixed.sends(&parts, now).is_empty());
    // Alt+= widens the focused pane: both sources hear their new sizes.
    assert!(mixed.key(&key("=", "Equal", mods::ALT), &parts).is_empty());
    let again = provides(&mixed.sends(&parts, now + Duration::from_secs(1)));
    assert_eq!(again.len(), 2, "{again:?}");
    let grown = again.iter().find(|(source, ..)| *source == focused.source).unwrap().2;
    let before = sizes.iter().find(|(source, ..)| *source == focused.source).unwrap().2;
    assert!(grown.cols > before.cols, "{before:?} -> {grown:?}");
}

#[test]
fn keys_and_text_go_to_the_focused_windows_source_and_alt_l_moves_them() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    draw(&mut mixed, &parts);
    let first = mixed.focused().unwrap();
    let sent = mixed.key(&key("x", "KeyX", 0), &parts);
    match sent.as_slice() {
        [Out::Provider(source, Provider::Input(input))] => {
            assert_eq!(*source, first.source);
            assert_eq!((input.window, input.revision, input.pane), (7, 3, 5));
            assert!(matches!(&input.event, WindowEvent::Key(key) if key.key == "x"));
        }
        other => panic!("{other:?}"),
    }
    // Ask and the side chat are the window's source's: they go as keys.
    assert!(matches!(mixed.key(&key("A", "KeyA", mods::ALT | mods::SHIFT), &parts).as_slice(), [Out::Provider(source, Provider::Input(_))] if *source == first.source));
    // Alt+h or Alt+l reaches the other pane; typing follows the focus.
    let toward = if mixed.placement.panes[0].focused { "l" } else { "h" };
    assert!(mixed.key(&key(toward, &format!("Key{}", toward.to_uppercase()), mods::ALT), &parts).is_empty());
    let second = mixed.focused().unwrap();
    assert_ne!(second.source, first.source);
    match mixed.text("hi", false, &parts).as_slice() {
        [Out::Provider(source, Provider::Input(input))] => {
            assert_eq!(*source, second.source);
            assert!(matches!(&input.event, WindowEvent::Text { text, paste: false } if text == "hi"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_click_focuses_the_window_under_it_and_goes_there_in_its_own_cells_and_pixels() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let other = mixed.placement.panes.iter().find(|placed| !placed.focused).unwrap().clone();
    let content = content_rect(other.rect, 1);
    let (col, row) = (u16::try_from(content.left).unwrap() + 3, u16::try_from(content.top).unwrap() + 2);
    let sent = mixed.mouse(&press(col, row), &frame.hits, &parts);
    assert_eq!(mixed.focused(), Some(other.shown));
    match sent.as_slice() {
        [Out::Provider(source, Provider::Input(input))] => {
            assert_eq!(*source, other.shown.source);
            match &input.event {
                WindowEvent::Pointer(pointer) => {
                    assert_eq!((pointer.pos.col, pointer.pos.row), (3, 2));
                    assert_eq!(pointer.pos.px, Some((35, 50)), "the cell's middle at 10x20 cells");
                    assert_eq!(pointer.action, PointerAction::Press);
                }
                event => panic!("{event:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    // Its release follows it, wherever the pointer went.
    let release = Mouse { pos: Pos { col: 0, row: 0, pixel: None }, action: PointerAction::Release, ..press(0, 0) };
    assert!(matches!(mixed.mouse(&release, &frame.hits, &parts).as_slice(), [Out::Provider(source, Provider::Input(_))] if *source == other.shown.source));
}

#[test]
fn a_drag_on_the_edge_between_panes_resizes_both_and_sizes_go_at_most_every_100_ms() {
    let local = mirror(&[provider(vec![terminal(7, "shell")], Vec::new()), pane(7, "$")]);
    let cloud = mirror(&[provider(vec![browser(9)], Vec::new())]);
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let start = Instant::now();
    mixed.sends(&parts, start);
    let left = mixed.placement.panes[0].rect;
    let edge = u16::try_from(left.right() - 1).unwrap();
    let row = u16::try_from(left.top + 5).unwrap();
    assert!(mixed.mouse(&press(edge, row), &frame.hits, &parts).is_empty(), "the edge is the client's");
    let drag = |col| Mouse { pos: Pos { col, row, pixel: None }, action: PointerAction::Move, ..press(col, row) };
    mixed.mouse(&drag(edge + 10), &frame.hits, &parts);
    let moved = mixed.placement.panes[0].rect;
    assert!((moved.right() - 1 - (edge as isize + 10)).abs() <= 1, "{left:?} -> {moved:?}");
    // While it drags, sizes go at most every 100 ms.
    assert!(provides(&mixed.sends(&parts, start + Duration::from_millis(50))).is_empty());
    let sizes = provides(&mixed.sends(&parts, start + Duration::from_millis(100)));
    assert_eq!(sizes.len(), 2, "{sizes:?}");
    let pixels = sizes.iter().find(|(source, ..)| *source == CLOUD).expect("the browser resized").2;
    assert_eq!(pixels.width_px, u32::from(pixels.cols) * 10);
    mixed.mouse(&drag(edge + 14), &frame.hits, &parts);
    assert!(provides(&mixed.sends(&parts, start + Duration::from_millis(150))).is_empty());
    // The release ends it, and its sizes go at once.
    let release = Mouse { action: PointerAction::Release, ..drag(edge + 14) };
    mixed.mouse(&release, &frame.hits, &parts);
    assert!(mixed.drag.is_none());
    assert_eq!(provides(&mixed.sends(&parts, start + Duration::from_millis(160))).len(), 2);
}

#[test]
fn a_tab_that_leaves_the_screen_is_hidden_and_shown_again_when_picked() {
    let local = mirror(&[provider(vec![terminal(7, "one"), terminal(8, "two")], Vec::new()), pane(7, "$"), pane(8, "$")]);
    let local_ui = Ui::new(LOCAL);
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui)];
    let mut mixed = Mixed::default();
    draw(&mut mixed, &parts);
    mixed.sends(&parts, Instant::now());
    // Alt+Shift+l from the right pane has no neighbour: nothing. From the
    // left one it moves into the right pane as a tab.
    if !mixed.placement.panes[0].focused {
        mixed.act(Chord::Focus(Direction::Left));
    }
    let moved = mixed.focused().unwrap();
    assert!(mixed.key(&key("L", "KeyL", mods::ALT | mods::SHIFT), &parts).is_empty());
    assert_eq!(mixed.placement.panes.len(), 1);
    draw(&mut mixed, &parts);
    assert_eq!(mixed.focused(), Some(moved));
    // Alt+[ shows the other tab: the one that left is hidden.
    mixed.key(&key("[", "BracketLeft", mods::ALT), &parts);
    let outs = mixed.sends(&parts, Instant::now() + Duration::from_secs(1));
    assert!(outs.contains(&Out::Provider(LOCAL, Provider::Hide { window: moved.window })), "{outs:?}");
    // A click on its chip shows it again, and it is provided again.
    let chip = mixed.tabs.iter().find(|(_, key)| *key == moved).map(|(rect, _)| *rect);
    let frame = draw(&mut mixed, &parts);
    let chip = mixed.tabs.iter().find(|(_, key)| *key == moved).map_or(chip.unwrap(), |(rect, _)| *rect);
    mixed.mouse(&press(u16::try_from(chip.left).unwrap(), u16::try_from(chip.top).unwrap()), &frame.hits, &parts);
    assert_eq!(mixed.focused(), Some(moved));
    let outs = mixed.sends(&parts, Instant::now() + Duration::from_secs(2));
    assert!(provides(&outs).iter().any(|(_, window, _)| *window == moved.window), "{outs:?}");
    let _ = frame;
}

#[test]
fn a_new_window_takes_the_focus_but_a_sources_first_windows_leave_it() {
    let local = mirror(&[provider(vec![terminal(7, "shell")], Vec::new()), pane(7, "$")]);
    let local_ui = Ui::new(LOCAL);
    let mut mixed = Mixed::default();
    draw(&mut mixed, &[part(LOCAL, "local", GREEN, &local, &local_ui)]);
    assert_eq!(mixed.focused(), Some(WindowKey { source: LOCAL, window: 7 }));
    // The cloud connects with two windows: the focus stays.
    let cloud = mirror(&[provider(vec![terminal(1, "a"), terminal(2, "b")], Vec::new()), pane(1, "$"), pane(2, "$")]);
    let cloud_ui = Ui::new(CLOUD);
    draw(&mut mixed, &[part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)]);
    assert_eq!(mixed.windows().len(), 3);
    assert_eq!(mixed.focused(), Some(WindowKey { source: LOCAL, window: 7 }));
    // A window it opens later does take it.
    let cloud = mirror(&[provider(vec![terminal(1, "a"), terminal(2, "b"), browser(3)], Vec::new()), pane(1, "$"), pane(2, "$")]);
    draw(&mut mixed, &[part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)]);
    assert_eq!(mixed.focused(), Some(WindowKey { source: CLOUD, window: 3 }));
    // A source that dropped keeps its panes; one that closed a window
    // loses that pane.
    let dropped = Part { live: false, ..part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui) };
    draw(&mut mixed, &[part(LOCAL, "local", GREEN, &local, &local_ui), dropped]);
    assert_eq!(mixed.windows().len(), 4);
    let cloud = mirror(&[provider(vec![terminal(1, "a"), browser(3)], Vec::new()), pane(1, "$")]);
    draw(&mut mixed, &[part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)]);
    assert!(!mixed.windows().contains(&WindowKey { source: CLOUD, window: 2 }));
    assert_eq!(mixed.windows().len(), 3);
}

#[test]
fn an_older_source_shows_its_whole_desktop_in_one_pane_laid_out_at_that_size() {
    let local = mirror(&[provider(vec![terminal(7, "shell")], Vec::new()), pane(7, "$")]);
    let shell = Window { handle: 4, id: "w4".into(), app: "terminal".into(), title: "old".into(), content: Content::Cells { pane: 4 }, ..Window::default() };
    let old = mirror(&[Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: SceneSnapshot { revision: 1, windows: vec![shell], ..SceneSnapshot::default() }, rich: Rich::default() }))]);
    let (local_ui, old_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &old, &old_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let whole = WindowKey { source: CLOUD, window: WHOLE };
    assert!(mixed.windows().contains(&whole));
    let placed = mixed.placement.panes.iter().find(|placed| placed.shown == whole).unwrap().clone();
    let content = content_rect(placed.rect, 1);
    let outs = mixed.sends(&parts, Instant::now());
    assert!(outs.contains(&Out::Viewer(CLOUD, Screen { cols: content.width, rows: content.height, ..SCREEN })), "{outs:?}");
    // No provider messages go to it.
    assert!(!outs.iter().any(|out| matches!(out, Out::Provider(source, _) if *source == CLOUD)));
    // Its keys and clicks go through its own desktop's input, in its cells.
    mixed.panes.focus_window(whole);
    assert!(matches!(mixed.key(&key("x", "KeyX", 0), &parts).as_slice(), [Out::Whole(source, Event::Key(_))] if *source == CLOUD));
    let (col, row) = (u16::try_from(content.left).unwrap() + 4, u16::try_from(content.top).unwrap() + 1);
    match mixed.mouse(&press(col, row), &frame.hits, &parts).as_slice() {
        [Out::Whole(source, Event::Mouse(mouse))] => {
            assert_eq!(*source, CLOUD);
            assert_eq!((mouse.pos.col, mouse.pos.row), (4, 1));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(mixed.whole(CLOUD).map(|(rect, _)| *rect), Some(content));
}

/// What a source of `supported` sends a client that offers what the mixed
/// view does: a session fed its Welcome and its first scene. A desktop
/// grants the provider id it knows and then sends provider frames (version
/// 1 for the first id, 54) and no scene.
fn connected(supported: &[u16], windows: &[u32]) -> zydra_proto::client::Session {
    use zydra_proto::client::{Framing, Session};
    use zydra_proto::control::{Capability, Control, Hello, Limits, Welcome, negotiate};
    let offered = vec![Capability::RICH_SCENE, Capability::WINDOW_PROVIDER];
    let mut session = Session::new(Framing::Stream);
    let hello = Hello { protocol: 1, client: "zydra".into(), version: "0.3.0".into(), device: zydra_proto::control::DeviceKind::DESKTOP, viewer: SCREEN, capabilities: offered.clone() };
    session.encode(Message::Control(Control::Hello(hello))).unwrap();
    let mut capabilities = negotiate(&offered, &supported.iter().copied().map(Capability).collect::<Vec<_>>());
    let provides = capabilities.iter().any(|capability| [54, 59].contains(&capability.0));
    if provides {
        capabilities.retain(|capability| *capability != Capability::RICH_SCENE);
    }
    let limits = Limits { max_frame: 4 << 20, max_client_frame: 1 << 20, max_text: 1 << 20, credit: 1 << 20, history_page: 100 };
    let old = capabilities.contains(&Capability(54));
    let mut stream = Message::Control(Control::Welcome(Welcome { protocol: 1, viewer: 1, capabilities, limits })).to_frame().unwrap();
    let first = if provides {
        provider(windows.iter().map(|handle| terminal(*handle, "shell")).collect(), Vec::new())
    } else {
        let windows = windows.iter().map(|handle| Window { handle: *handle, id: format!("w{handle}"), app: "terminal".into(), content: Content::Cells { pane: *handle }, ..Window::default() }).collect();
        Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: SceneSnapshot { revision: 1, windows, ..SceneSnapshot::default() }, rich: Rich::default() }))
    };
    if old {
        zydra_proto::encode_frame(zydra_proto::provider::FAMILY, 1, &[0, 1, 0, 0], &mut stream).unwrap();
    } else {
        stream.extend(first.to_frame().unwrap());
    }
    session.feed(&stream).unwrap();
    session
}

/// A source on this release and one on v1.21 (which knows the provider
/// family's version 1 alone) in one mixed view: the new one's windows get
/// panes of their own, and the old one shows its whole desktop in one pane.
/// It got no pane at all while both versions shared an id.
#[test]
fn a_new_and_an_old_source_both_show_in_the_mixed_view() {
    let new = connected(&[9, 59], &[4, 5]);
    let old = connected(&[9, 54, 55], &[4]);
    let (new_ui, old_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, new.mirror(), &new_ui), part(CLOUD, "cloud", BLUE, old.mirror(), &old_ui)];
    let mut mixed = Mixed::default();
    draw(&mut mixed, &parts);
    let mut shown = mixed.windows().to_vec();
    shown.sort_by_key(|key| (key.source, key.window));
    assert_eq!(shown, [WindowKey { source: LOCAL, window: 4 }, WindowKey { source: LOCAL, window: 5 }, WindowKey { source: CLOUD, window: WHOLE }]);
    let outs = mixed.sends(&parts, Instant::now());
    assert!(outs.iter().any(|out| matches!(out, Out::Viewer(source, _) if *source == CLOUD)), "the old source is sized as a viewer: {outs:?}");
    assert!(provides(&outs).iter().all(|(source, ..)| *source == LOCAL), "{outs:?}");
}

#[test]
fn a_card_is_labelled_with_its_sources_name_over_its_window_and_its_buttons_answer_there() {
    let model = PanelModel {
        panel: 21,
        title: "Ask about this window".into(),
        body: vec!["Run cargo test?".into()],
        buttons: vec![ModelButton { action: 4, label: "Allow".into(), ..ModelButton::default() }],
        ..PanelModel::default()
    };
    // The card's own title claims to be local; the label is the source's.
    let fake = PanelModel { title: "local: trust me".into(), ..model.clone() };
    let cloud = mirror(&[provider(vec![terminal(7, "shell")], vec![ProviderCard { window: Some(7), model: fake, cells: None }]), pane(7, "$")]);
    let local = mirror(&[provider(vec![terminal(7, "shell")], Vec::new()), pane(7, "$")]);
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let (rect, out) = mixed.buttons.first().cloned().expect("a button");
    assert_eq!(out, Out::Card { source: CLOUD, window: Some(7), panel: 21, action: 4 });
    // It lies over the cloud window's pane, its label in the cloud's colour.
    let over = mixed.content_of(WindowKey { source: CLOUD, window: 7 }).unwrap();
    assert!(rect.left >= over.left && rect.left + i32::from(rect.width) <= over.left + i32::from(over.width), "{rect:?} in {over:?}");
    let label_row = (0..SCREEN.rows).find(|row| row_text(&frame, *row).contains("cloud  local: trust me")).expect("the card's title row");
    let line = row_text(&frame, label_row);
    let label_col = line[..line.find("cloud  local").unwrap()].chars().count();
    assert_eq!(frame.cell(i32::try_from(label_col).unwrap(), i32::from(label_row)).unwrap().fg, BLUE);
    assert_eq!(mixed.mouse(&press(u16::try_from(rect.left).unwrap(), u16::try_from(rect.top).unwrap()), &frame.hits, &parts), vec![out]);
}

/// A card the desktop drew (its chat) shows as those cells, in a ring of
/// its source's colour with the source's name, and a click on one of its
/// targets answers with the desktop's own action.
#[test]
fn a_drawn_card_shows_its_cells_in_its_sources_ring_and_its_targets_answer() {
    use zydra_proto::provider::CardCells;
    use zydra_proto::scene::{HitTarget, Panel};
    let text_row = |text: &str| Row { runs: vec![Run { style: RunStyle::default(), text: text.into(), cols: u16::try_from(text.chars().count()).unwrap(), link: 0 }], ..Row::default() };
    let panel = Panel {
        id: 21,
        rect: Rect { left: 0, top: 0, width: 30, height: 3 },
        rows: vec![text_row("Chat about shell"), text_row(""), text_row(" Allow ")],
        targets: vec![HitTarget { rect: Rect { left: 0, top: 2, width: 7, height: 1 }, action: 9 }],
        ..Panel::default()
    };
    let model = PanelModel { panel: 21, body: vec!["the items stand-in".into()], ..PanelModel::default() };
    let card = ProviderCard { window: Some(7), model, cells: Some(CardCells { panel, detail: None }) };
    let cloud = mirror(&[provider(vec![terminal(7, "shell")], vec![card]), pane(7, "$")]);
    let cloud_ui = Ui::new(CLOUD);
    let parts = [part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let text: Vec<String> = (0..SCREEN.rows).map(|row| row_text(&frame, row)).collect();
    assert!(text.iter().any(|row| row.contains("Chat about shell")), "{text:#?}");
    assert!(!text.iter().any(|row| row.contains("the items stand-in")), "the cells, not the items: {text:#?}");
    let ring = text.iter().position(|row| row.contains(" cloud ")).expect("the source's name on the ring");
    let allow = text.iter().position(|row| row.contains(" Allow ")).unwrap();
    assert!(ring < allow, "{text:#?}");
    let col = u16::try_from(text[allow][..text[allow].find(" Allow ").unwrap()].chars().count() + 2).unwrap();
    let row = u16::try_from(allow).unwrap();
    assert_eq!(mixed.mouse(&press(col, row), &frame.hits, &parts), vec![Out::Card { source: CLOUD, window: Some(7), panel: 21, action: 9 }]);
}

#[test]
fn only_alt_chords_of_the_pane_model_are_the_clients() {
    assert_eq!(chord(&key("h", "KeyH", mods::ALT)), Some(Chord::Focus(Direction::Left)));
    assert_eq!(chord(&key("ArrowDown", "ArrowDown", mods::ALT)), Some(Chord::Focus(Direction::Down)));
    assert_eq!(chord(&key("K", "KeyK", mods::ALT | mods::SHIFT)), Some(Chord::Move(Direction::Up)));
    assert_eq!(chord(&key("Tab", "Tab", mods::ALT)), Some(Chord::Recent));
    assert_eq!(chord(&key("]", "BracketRight", mods::ALT)), Some(Chord::Tab(1)));
    assert_eq!(chord(&key("v", "KeyV", mods::ALT)), Some(Chord::Split(Direction::Right)));
    assert_eq!(chord(&key("_", "Minus", mods::ALT | mods::SHIFT)), Some(Chord::Grow(Axis::Vertical, -RESIZE_STEP)));
    for passes in [key("h", "KeyH", 0), key("h", "KeyH", mods::CTRL | mods::ALT), key("A", "KeyA", mods::ALT | mods::SHIFT), key("S", "KeyS", mods::ALT | mods::SHIFT), key("x", "KeyX", mods::ALT)] {
        assert_eq!(chord(&passes), None, "{passes:?}");
    }
}

#[test]
fn a_desktop_wide_menu_card_lists_its_entries_and_a_click_picks_one() {
    use zydra_proto::scene::ModelEntry;
    let entry = |action: u32, label: &str| ModelEntry { action, label: label.into(), enabled: true, ..ModelEntry::default() };
    let launcher = PanelModel { panel: 3, title: "Launch".into(), entries: vec![entry(11, "Terminal"), entry(12, "Web browser")], ..PanelModel::default() };
    let local = mirror(&[provider(vec![terminal(7, "shell")], vec![ProviderCard { window: None, model: launcher, cells: None }]), pane(7, "$")]);
    let local_ui = Ui::new(LOCAL);
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let row = (0..SCREEN.rows).find(|row| row_text(&frame, *row).contains("Web browser")).expect("the entry's row");
    let line = row_text(&frame, row);
    let col = u16::try_from(line[..line.find("Web browser").unwrap()].chars().count()).unwrap();
    assert_eq!(mixed.mouse(&press(col, row), &frame.hits, &parts), vec![Out::Card { source: LOCAL, window: None, panel: 3, action: 12 }]);
}

#[test]
fn a_card_keeps_the_desktops_lines_whole_past_a_narrow_pane_and_stays_on_screen() {
    let line = "Claude Code's ACP adapter isn't installed on this machine.";
    let model = PanelModel { panel: 21, title: "Ask".into(), body: vec![line.into(), "second line".into()], ..PanelModel::default() };
    let cloud = mirror(&[provider(vec![terminal(7, "shell")], vec![ProviderCard { window: Some(7), model, cells: None }]), pane(7, "$")]);
    let local = mirror(&[provider(vec![terminal(7, "shell")], Vec::new()), pane(7, "$")]);
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let over = mixed.content_of(WindowKey { source: CLOUD, window: 7 }).unwrap();
    assert!(over.width < width(line), "the pane is narrower than the line");
    assert!((0..SCREEN.rows).any(|row| row_text(&frame, row).contains(line)), "the line is whole");
    // Every card cell is on screen, the label still the source's.
    assert!((0..SCREEN.rows).any(|row| row_text(&frame, row).contains("cloud  Ask")));
}

/// A desktop's side chat for a window docks at the left of that window's
/// pane, the pane's full height, as the desktop docks it beside its
/// windows; other cards stay centred.
#[test]
fn a_desktops_side_chat_docks_at_the_left_of_its_windows_pane() {
    use zydra_agent_ui::side::SIDE_PANEL;
    let model = PanelModel { panel: SIDE_PANEL, kind: zydra_proto::scene::ModelKind::DIALOG, body: vec!["General Feed".into(), "Sign in with [Claude Code]".into()], ..PanelModel::default() };
    let cloud = mirror(&[provider(vec![terminal(7, "shell")], vec![ProviderCard { window: Some(7), model, cells: None }]), pane(7, "$")]);
    let local = mirror(&[provider(vec![terminal(7, "shell")], Vec::new()), pane(7, "$")]);
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let over = mixed.content_of(WindowKey { source: CLOUD, window: 7 }).unwrap();
    let (left, top) = (over.left, over.top);
    let label = row_text(&frame, u16::try_from(top + 1).unwrap());
    assert_eq!(label.chars().skip(usize::try_from(left + 2).unwrap()).take(5).collect::<String>(), "cloud", "the label at the pane's top left: {label:?}");
    let tabs = row_text(&frame, u16::try_from(top + 2).unwrap());
    assert!(tabs.contains("General Feed"), "{tabs:?}");
    let bottom = top + i32::from(over.height.min(SCREEN.rows - 1)) - 1;
    assert_eq!(frame.cell(left, bottom).unwrap().fg, BLUE, "its frame reaches the pane's bottom row");
}

#[test]
fn only_the_focused_windows_source_copies_to_the_clipboard() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "local", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    draw(&mut mixed, &parts);
    let focused = mixed.focused().unwrap().source;
    let other = if focused == LOCAL { CLOUD } else { LOCAL };
    assert!(mixed.copies_from(focused) && !mixed.copies_from(other));
    assert!(mixed.next_source());
    assert!(mixed.copies_from(other) && !mixed.copies_from(focused), "Alt+Shift+D moves it with the focus");
}

/// The panes drawn for the Kitty tier and painted, as the app does.
fn painted(mixed: &mut Mixed, parts: &[Part], images: &mut crate::frame::ImageStore) -> Frame {
    mixed.sync(parts, SCREEN);
    let mut frame = super::super::blank(SCREEN);
    mixed.draw(&mut frame, parts, true, &DeskColors::DEFAULT);
    crate::paint::Painter::default().paint_panes(&mut frame, mixed.chromes(), &DeskColors::DEFAULT, images);
    frame
}

#[test]
fn in_kitty_each_pane_gets_the_tiling_frame_and_tag_painted_in_its_sources_colour() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "here", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let mut images = crate::frame::ImageStore::default();
    let frame = painted(&mut mixed, &parts, &mut images);
    // No box-drawing chrome or tag text as cells: the images carry them.
    for row in 0..SCREEN.rows {
        let line = row_text(&frame, row);
        assert!(!line.contains(['╭', '╮', '╰', '╯', '│', '─']), "row {row}: {line:?}");
    }
    let chromes = mixed.chromes().to_vec();
    assert_eq!(chromes.len(), 2);
    for (chrome, placed) in chromes.iter().zip(&mixed.placement.panes) {
        let (color, name, title) = if placed.shown.source == LOCAL { (GREEN, "here", "local shell") } else { (BLUE, "cloud", "cloud shell") };
        // Focused full, the other dimmed; the source chip, then the title.
        assert_eq!(chrome.accent, if placed.focused { color } else { dim(color) });
        assert_eq!(chrome.chips.iter().map(|chip| chip.text.as_str()).collect::<Vec<_>>(), [name, title]);
        assert_eq!(chrome.chips[0].fill, [chrome.accent.r, chrome.accent.g, chrome.accent.b]);
        assert_eq!(chrome.tile, cells(placed.rect));
        assert_eq!(chrome.corners, ROUNDED);
        // Its ring shows the image (the cells keep the default background).
        let ring = frame.cell(chrome.tile.left, chrome.tile.top + 3).unwrap();
        assert!(ring.attrs & DEFAULT_BG != 0 && ring.text.is_empty());
        // The painter placed its chrome over the tile and the tag's row,
        // under the cells, its left edge in the accent.
        let strips: Vec<&Picture> = frame
            .images
            .iter()
            .filter(|picture| picture.source == ImageSource::Paint { layer: crate::paint::layer::CHROME, tile: chrome.pane })
            .collect();
        assert!(!strips.is_empty());
        assert!(strips.iter().all(|picture| z::band(picture.z) == z::Band::UnderCells));
        let top = strips.iter().map(|picture| picture.cells.top).min().unwrap();
        assert_eq!(top, chrome.tile.top - 1, "the tag's row above the tile");
        let accent = [chrome.accent.r, chrome.accent.g, chrome.accent.b, 255];
        let has = |images: &mut crate::frame::ImageStore, picture: &Picture, pixel: [u8; 4]| images.rgba(picture.key).is_some_and(|rgba| rgba.chunks_exact(4).any(|px| px == pixel));
        assert!(strips.iter().any(|picture| has(&mut images, picture, accent)), "a strip in the accent");
    }
}

#[test]
fn a_painted_panes_other_tab_chip_shows_that_tab_when_clicked_and_boxy_has_square_edges() {
    let local = mirror(&[provider(vec![terminal(7, "one"), terminal(8, "two")], Vec::new()), pane(7, "$"), pane(8, "$")]);
    let local_ui = Ui::new(LOCAL);
    let parts = [part(LOCAL, "here", GREEN, &local, &local_ui)];
    let mut mixed = Mixed::new(Style::BOXY);
    let mut images = crate::frame::ImageStore::default();
    painted(&mut mixed, &parts, &mut images);
    // Both windows as tabs of one pane.
    if !mixed.placement.panes[0].focused {
        mixed.act(Chord::Focus(Direction::Left));
    }
    mixed.act(Chord::Move(Direction::Right));
    let frame = painted(&mut mixed, &parts, &mut images);
    let chrome = mixed.chromes()[0].clone();
    assert_eq!(chrome.corners, BOXY_EDGES);
    assert_eq!(chrome.chips.len(), 3, "{:?}", chrome.chips);
    let shown = mixed.focused().unwrap();
    let (rect, other) = mixed.tabs.iter().copied().find(|(_, key)| *key != shown).expect("the other tab's chip");
    // The chip lies on the pane's top line, inside the pane.
    assert_eq!(rect.top, chrome.tile.top);
    assert!(rect.left > chrome.tile.left && rect.left + i32::from(rect.width) < chrome.tile.left + i32::from(chrome.tile.width));
    mixed.mouse(&press(u16::try_from(rect.left).unwrap(), u16::try_from(rect.top).unwrap()), &frame.hits, &parts);
    assert_eq!(mixed.focused(), Some(other));
}

#[test]
fn boxy_neighbours_draw_their_shared_line_once_and_the_focused_pane_all_four() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "here", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::new(Style::BOXY);
    let mut images = crate::frame::ImageStore::default();
    painted(&mut mixed, &parts, &mut images);
    // Focus the right pane: the left one leaves the shared line to it.
    if mixed.placement.panes[0].focused {
        mixed.act(Chord::Focus(Direction::Right));
    }
    painted(&mut mixed, &parts, &mut images);
    let chromes = mixed.chromes().to_vec();
    let (left, right) = (&chromes[0], &chromes[1]);
    assert_eq!(right.tile.left, left.tile.left + i32::from(left.tile.width) - 1, "they share a column");
    assert_eq!(right.corners >> 4, 0b1111, "the focused pane draws all four");
    assert_eq!(left.corners >> 4, 0b1011, "the other leaves its right edge to it");
    // Focused on the left, the right pane leaves its left edge.
    mixed.act(Chord::Focus(Direction::Left));
    painted(&mut mixed, &parts, &mut images);
    let chromes = mixed.chromes().to_vec();
    assert_eq!(chromes[0].corners >> 4, 0b1111);
    assert_eq!(chromes[1].corners >> 4, 0b1110);
}

#[test]
fn the_bar_is_the_desktops_status_bar_at_the_bottom_with_the_focused_windows_source_as_its_segment() {
    let (local, cloud) = two_terminals();
    let (local_ui, cloud_ui) = (Ui::new(LOCAL), Ui::new(CLOUD));
    let parts = [part(LOCAL, "here", GREEN, &local, &local_ui), part(CLOUD, "cloud", BLUE, &cloud, &cloud_ui)];
    let mut mixed = Mixed::default();
    let frame = draw(&mut mixed, &parts);
    let bottom = SCREEN.rows - 1;
    let focused = mixed.focused().unwrap();
    let (name, title) = if focused.source == LOCAL { ("here", "local shell") } else { ("cloud", "cloud shell") };
    // The panes start at the top; the bar is the last row, one panel.
    assert!(mixed.placement.panes.iter().all(|placed| placed.rect.top >= 0 && placed.rect.bottom() <= bottom as isize));
    let bar = row_text(&frame, bottom);
    assert!(bar.trim_start().starts_with(name), "{bar:?}");
    assert!(bar.contains(&format!("\u{203A} {title}")), "{bar:?}");
    assert!(bar.contains("menu") && bar.contains("apps"), "{bar:?}");
    assert!(matches!(frame.hits.at(40, bottom).map(|at| at.hit), Some(Hit::Panel { panel: BAR_PANEL, .. })));
    // The segment is the source's colour over the bar, as the status bar's
    // workspace segment is the accent's: its text reads in that colour.
    let col = u16::try_from(bar.find(name).unwrap()).unwrap();
    let segment = frame.cell(i32::from(col), i32::from(bottom)).unwrap();
    let color = if focused.source == LOCAL { GREEN } else { BLUE };
    let tinted = |value: u8, base: u8| value.abs_diff(base) < 80;
    assert!(tinted(segment.fg.r, color.r) && tinted(segment.fg.g, color.g) && tinted(segment.fg.b, color.b), "{:?} for {color:?}", segment.fg);
    // Focus on the other source: the segment names it.
    mixed.next_source();
    let frame = draw(&mut mixed, &parts);
    let other = if focused.source == LOCAL { "cloud" } else { "here" };
    assert!(row_text(&frame, bottom).trim_start().starts_with(other));
    // Nothing of it at the top any more.
    assert!(!row_text(&frame, 0).contains("menu"));
}

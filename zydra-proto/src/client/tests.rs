// SPDX-License-Identifier: AGPL-3.0-only
//! Server streams encoded as the relay sends them on the SSH subsystem (one
//! byte stream, deflate from the byte after the Welcome), fed to a session
//! in chunks cut anywhere.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use super::{Events, FileEvent, Framing, SceneParts, Session};
use crate::common::{GridSize, PixelRect, Rect, Row, Run, Screen, Style};
use crate::control::{Close, Credit, DeviceKind, Hello, Limits, Resync, Welcome, close};
use crate::deflate::Compressor;
use crate::pane::{Cursor, HistoryPage, Pane, PaneDelta, PaneOp, PaneSnapshot};
use crate::scene::{
    Camera, Content, Edge, Image, Mode, Motion, Overview, Panel, PanelDetail, Past, Place, Rich, RichSnapshot, Scene,
    SceneDelta, SceneOp, SceneSnapshot, Strip, Window,
};
use crate::tile::{Damage, Tile, TileFormat};
use crate::{Capability, Control, FrameReader, Message};

const TERMINAL: u32 = 1;
const BROWSER: u32 = 2;
const PANE: u32 = 10;

fn hello(capabilities: Vec<Capability>) -> Message {
    Message::Control(Control::Hello(Hello {
        protocol: 1,
        client: "zydra".into(),
        version: "test".into(),
        device: DeviceKind::DESKTOP,
        viewer: Screen { cols: 120, rows: 40, cell_width: 9, cell_height: 18 },
        capabilities,
    }))
}

fn welcome(capabilities: Vec<Capability>) -> Message {
    Message::Control(Control::Welcome(Welcome {
        protocol: 1,
        viewer: 3,
        capabilities,
        limits: Limits { max_frame: 4 << 20, max_client_frame: 64 << 10, max_text: 32 << 10, credit: 4 << 20, history_page: 1000 },
    }))
}

/// A session whose Hello offered `capabilities`.
fn session(capabilities: Vec<Capability>) -> Session {
    let mut session = Session::new(Framing::Stream);
    session.encode(hello(capabilities)).unwrap();
    session
}

fn text_row(text: &str) -> Row {
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: text.chars().count() as u16, link: 0 }], wrapped: false }
}

fn window(handle: u32, content: Content) -> Window {
    Window {
        handle,
        id: format!("id-{handle}"),
        app: "app".into(),
        title: "app".into(),
        place: Place { rect: Rect { left: 1, top: 1, width: 80, height: 24 }, ..Place::default() },
        flags: 0,
        content,
    }
}

fn scene_snapshot(revision: u64) -> Message {
    Message::Scene(Scene::Snapshot(SceneSnapshot {
        revision,
        screen: Screen { cols: 120, rows: 40, cell_width: 9, cell_height: 18 },
        windows: vec![window(TERMINAL, Content::Cells { pane: PANE }), window(BROWSER, Content::Pixels)],
        focus: Some(TERMINAL),
        ..SceneSnapshot::default()
    }))
}

fn damage(commit: u64, keyframe: bool, last: bool, x: u32) -> Message {
    let rect = PixelRect { x, y: 0, width: 8, height: 8 };
    let data = vec![commit as u8 ^ x as u8; 8 * 8 * 4];
    Message::Tile(Tile::Damage(Damage { window: BROWSER, commit, keyframe, last, width: 64, height: 32, rect, format: TileFormat::Rgba, data }))
}

/// What the server sends after the Welcome, one relay write per entry:
/// snapshots, a tile keyframe over two writes, deltas, a ping, a history
/// page and a second commit.
fn script() -> Vec<Vec<Message>> {
    vec![
        vec![
            scene_snapshot(1),
            Message::Pane(Pane::Snapshot(PaneSnapshot {
                pane: PANE,
                revision: 1,
                size: GridSize { cols: 80, rows: 24 },
                top: 100,
                history: 100,
                rows: vec![text_row("$ echo hi"), text_row("hi")],
                cursor: Cursor { row: 2, col: 2, visible: true, ..Cursor::default() },
                ..PaneSnapshot::default()
            })),
            Message::Tile(Tile::Size { window: BROWSER, width: 64, height: 32 }),
        ],
        vec![damage(1, true, false, 0)],
        vec![
            damage(1, true, true, 8),
            Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops: vec![SceneOp::Focus(Some(BROWSER))] })),
            Message::Pane(Pane::Delta(PaneDelta {
                pane: PANE,
                revision: 2,
                ops: vec![PaneOp::Rows { first: 3, rows: vec![text_row("a"), text_row("b")] }],
            })),
            Message::Control(Control::Ping(7)),
        ],
        vec![Message::Pane(Pane::History(HistoryPage {
            pane: PANE,
            revision: 2,
            start: 90,
            first_existing: 0,
            rows: (0..10).map(|index| text_row(&format!("old {index}"))).collect(),
        }))],
        vec![damage(2, false, true, 16)],
    ]
}

fn frames(messages: &[Message]) -> Vec<u8> {
    let mut out = Vec::new();
    for message in messages {
        message.encode(&mut out).unwrap();
    }
    out
}

/// The server's bytes: the Welcome raw, then the script through one deflate
/// stream, sync-flushed per write.
fn deflated_stream(script: &[Vec<Message>]) -> Vec<u8> {
    let mut stream = welcome(vec![Capability::DEFLATE, Capability::TILE_RGBA]).to_frame().unwrap();
    let mut compressor = Compressor::new();
    for messages in script {
        compressor.compress(&frames(messages), &mut stream);
    }
    stream
}

/// Decodes the frames a session queued.
fn decode_outgoing(session: &mut Session) -> Vec<Message> {
    let mut messages = Vec::new();
    for frame in session.take_outgoing() {
        let mut bytes = &frame[..];
        let mut reader = FrameReader::new();
        let decoded = reader.read(&mut bytes).unwrap().expect("one whole frame per entry");
        messages.push(Message::decode(&decoded).unwrap().unwrap());
        assert!(bytes.is_empty(), "one frame per entry");
    }
    messages
}

/// What a client draws and sends after a stream, independent of how the
/// stream was cut: events within a feed coalesce, so this keeps the state
/// they lead to, not the events themselves.
#[derive(Debug, Default, PartialEq)]
struct Drawn {
    welcomes: usize,
    scene: Option<SceneSnapshot>,
    pane_revision: Option<u64>,
    rows: Vec<Option<Row>>,
    history_applied: usize,
    /// The browser's frames since its last keyframe, and the newest commit.
    tile: Vec<Damage>,
    commit: u64,
    pongs_sent: Vec<u64>,
    credit: [u64; 4],
    errors: usize,
    closes: usize,
}

impl Drawn {
    fn take(&mut self, events: Events, session: &mut Session) {
        self.welcomes += usize::from(events.welcome.is_some());
        self.history_applied += events.history.iter().filter(|page| page.applied).count();
        for ready in events.tiles {
            if ready.keyframe {
                self.tile.clear();
            }
            self.tile.extend(ready.rects);
            self.commit = ready.commit;
        }
        self.errors += usize::from(events.error.is_some());
        self.closes += usize::from(events.close.is_some());
        for message in decode_outgoing(session) {
            match message {
                Message::Control(Control::Pong(value)) => self.pongs_sent.push(value),
                Message::Control(Control::Credit(Credit { channel, bytes })) => self.credit[usize::from(channel)] += u64::from(bytes),
                other => panic!("unexpected outgoing {other:?}"),
            }
        }
    }

    fn finish(mut self, session: &Session) -> Self {
        self.scene = session.mirror().scene().cloned();
        let pane = session.mirror().pane(PANE);
        self.pane_revision = pane.map(|held| held.revision());
        self.rows = (90..104).map(|index| pane.and_then(|held| held.row(index)).cloned()).collect();
        self
    }
}

fn drawn(chunks: &[&[u8]]) -> Drawn {
    let mut session = session(vec![Capability::DEFLATE, Capability::TILE_RGBA]);
    let mut drawn = Drawn::default();
    for chunk in chunks {
        let events = session.feed(chunk).unwrap();
        drawn.take(events, &mut session);
    }
    drawn.finish(&session)
}

#[test]
fn a_deflated_stream_cut_anywhere_draws_the_same() {
    let stream = deflated_stream(&script());
    // In one chunk the Welcome and the first deflated bytes arrive together.
    let whole = drawn(&[&stream]);
    assert_eq!(whole.welcomes, 1);
    assert_eq!(whole.errors, 0);
    assert_eq!(whole.scene.as_ref().map(|scene| (scene.revision, scene.focus)), Some((2, Some(BROWSER))));
    assert_eq!(whole.pane_revision, Some(2));
    assert_eq!(whole.rows[0], Some(text_row("old 0")), "the history page applied");
    assert_eq!(whole.rows[10], Some(text_row("$ echo hi")));
    assert_eq!(whole.history_applied, 1);
    assert_eq!(whole.tile.iter().map(|damage| damage.rect.x).collect::<Vec<_>>(), [0, 8, 16]);
    assert_eq!(whole.commit, 2);
    assert_eq!(whole.pongs_sent, [7]);

    for cut in 0..=stream.len() {
        let (head, tail) = stream.split_at(cut);
        assert_eq!(drawn(&[head, tail]), whole, "cut at byte {cut}");
    }
    let bytes: Vec<&[u8]> = stream.chunks(1).collect();
    assert_eq!(drawn(&bytes), whole, "one byte per chunk");
}

#[test]
fn credit_returns_each_familys_inflated_bytes_on_its_channel() {
    let script = script();
    let stream = deflated_stream(&script);
    let mut per_family = [0u64; 4];
    for message in script.iter().flatten() {
        let family = usize::from(message.family());
        if family < 4 {
            per_family[family] += message.to_frame().unwrap().len() as u64;
        }
    }
    assert!(per_family[1..].iter().all(|bytes| *bytes > 0));
    for chunk in [stream.len(), 7, 1] {
        let pieces: Vec<&[u8]> = stream.chunks(chunk).collect();
        let credit = drawn(&pieces).credit;
        assert_eq!(credit[0], 0, "control frames take no credit (chunks of {chunk})");
        assert_eq!(credit[1..], per_family[1..], "chunks of {chunk}");
    }
}

#[test]
fn deflate_granted_but_not_offered_closes_with_protocol_error() {
    let mut session = session(vec![Capability::TILE_RGBA]);
    let mut stream = welcome(vec![Capability::DEFLATE, Capability::TILE_RGBA]).to_frame().unwrap();
    stream.extend(frames(&[scene_snapshot(1)]));
    let events = session.feed(&stream).unwrap();
    assert_eq!(events.error.map(|fatal| fatal.code), Some(close::PROTOCOL_ERROR));
    assert!(events.scene.is_none(), "nothing after the bad Welcome is read");
    assert!(session.failed());
    match &decode_outgoing(&mut session)[..] {
        [Message::Control(Control::Close(sent))] => assert_eq!(sent.code, close::PROTOCOL_ERROR),
        other => panic!("expected one Close, got {other:?}"),
    }
    assert!(session.feed(&[0]).is_err(), "a failed session takes nothing more");
}

#[test]
fn bytes_after_the_servers_close_are_ignored() {
    for deflate in [false, true] {
        let mut session = session(vec![Capability::DEFLATE, Capability::TILE_RGBA]);
        let granted = if deflate { vec![Capability::DEFLATE] } else { Vec::new() };
        let mut stream = welcome(granted).to_frame().unwrap();
        let closing = Message::Control(Control::Close(Close { code: close::GOING_AWAY, reason: "restarting".into() }));
        let after = [scene_snapshot(1), closing, Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops: vec![] }))];
        let bytes = frames(&after);
        if deflate {
            Compressor::new().compress(&bytes, &mut stream);
        } else {
            // Garbage in the same chunk as the Close. A deflated chunk
            // inflates as a whole before its frames are read, so there
            // only frames follow the Close in its chunk.
            stream.extend(bytes);
            stream.extend([0xff; 16]);
        }
        let events = session.feed(&stream).unwrap();
        assert!(events.error.is_none(), "deflate {deflate}: {:?}", events.error);
        assert_eq!(events.close.map(|sent| (sent.code, sent.reason)), Some((close::GOING_AWAY, String::from("restarting"))));
        assert_eq!(events.scene.map(|change| change.revision), Some(1), "deflate {deflate}");
        assert!(events.error.is_none(), "deflate {deflate}");
        assert!(session.closed() && !session.failed());
        assert!(decode_outgoing(&mut session).is_empty(), "no credit once closed (deflate {deflate})");
        let later = session.feed(&[0xff; 64]).unwrap();
        assert!(later.error.is_none() && later.scene.is_none() && later.close.is_none());
        assert_eq!(session.outgoing(), 0);
        assert_eq!(session.mirror().scene().map(|scene| scene.revision), Some(1));
    }
}

#[test]
fn messages_framing_wants_the_welcome_alone_in_its_message() {
    let stream = deflated_stream(&script());
    let mut session = Session::new(Framing::Messages);
    session.encode(hello(vec![Capability::DEFLATE, Capability::TILE_RGBA])).unwrap();
    let events = session.feed(&stream).unwrap();
    assert!(events.welcome.is_some());
    assert_eq!(events.error.map(|fatal| fatal.code), Some(close::PROTOCOL_ERROR));
}

const PANEL: u32 = 7;

/// The scene of `scene_snapshot` with one panel, as a `RICH_SCENE` client
/// gets it.
fn rich_snapshot(revision: u64) -> Message {
    let Message::Scene(Scene::Snapshot(mut scene)) = scene_snapshot(revision) else { unreachable!() };
    scene.panels = vec![Panel { id: PANEL, ..Panel::default() }];
    Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() }))
}

fn scene_delta(revision: u64, ops: Vec<SceneOp>) -> Message {
    Message::Scene(Scene::Delta(SceneDelta { revision, ops }))
}

/// A session past a Welcome without deflate, fed `first` with it.
fn welcomed(capabilities: Vec<Capability>, first: &[Message]) -> (Session, Events) {
    let mut session = session(capabilities.clone());
    let mut stream = welcome(capabilities).to_frame().unwrap();
    stream.extend(frames(first));
    let events = session.feed(&stream).unwrap();
    (session, events)
}

#[test]
fn a_rich_scene_reports_its_parts_its_motion_and_the_last_bounce() {
    let (mut session, events) = welcomed(vec![Capability::RICH_SCENE], &[rich_snapshot(1)]);
    let change = events.scene.unwrap();
    assert!(change.snapshot);
    assert_eq!(change.parts, SceneParts::ALL);
    assert_eq!((change.motion, change.bounce), (Motion::Snap, None), "a snapshot is shown at once");
    assert!(session.mirror().rich().is_some());

    // A pan: the camera and a window's place ease to where they rest.
    let place = Place { rect: Rect { left: -39, top: 1, width: 80, height: 24 }, ..Place::default() };
    let ops = vec![SceneOp::Camera(Camera { x: 40, y: 0 }), SceneOp::Place { window: TERMINAL, place }];
    let change = session.feed(&frames(&[scene_delta(2, ops)])).unwrap().scene.unwrap();
    assert!(!change.snapshot);
    assert_eq!(change.parts, SceneParts::CAMERA | SceneParts::WINDOWS);
    assert_eq!(change.windows, [TERMINAL]);
    assert_eq!((change.motion, change.bounce), (Motion::Animate, None));

    let ops = vec![
        SceneOp::Motion(Motion::Snap),
        SceneOp::PanelDetail(PanelDetail { panel: PANEL, ..PanelDetail::default() }),
        SceneOp::PanelDetail(PanelDetail { panel: 99, ..PanelDetail::default() }),
        SceneOp::Image(Image { id: 1, width: 1, height: 1, rgba: vec![0; 4] }),
        SceneOp::Strip(Some(Strip::default())),
        SceneOp::Overview(Some(Overview::default())),
        SceneOp::ReducedMotion(true),
        SceneOp::Bounce(Edge::Left),
        SceneOp::Bounce(Edge::Top),
    ];
    let change = session.feed(&frames(&[scene_delta(3, ops)])).unwrap().scene.unwrap();
    let parts =
        SceneParts::PANELS | SceneParts::IMAGES | SceneParts::STRIP | SceneParts::OVERVIEW | SceneParts::REDUCED_MOTION;
    assert_eq!(change.parts, parts);
    assert_eq!(change.panels, [PANEL], "a detail for a panel the scene does not hold reports nothing");
    assert!(change.windows.is_empty());
    assert_eq!((change.motion, change.bounce), (Motion::Snap, Some(Edge::Top)));

    // Two deltas in one feed: one that snaps makes the batch snap, and the
    // batch's last bounce stands.
    let first = vec![SceneOp::Motion(Motion::Snap), SceneOp::Bounce(Edge::Right), SceneOp::Focus(None)];
    let second = vec![SceneOp::Motion(Motion::Animate), SceneOp::Camera(Camera::default())];
    let change = session.feed(&frames(&[scene_delta(4, first), scene_delta(5, second)])).unwrap().scene.unwrap();
    assert_eq!(change.revision, 5);
    assert_eq!(change.parts, SceneParts::FOCUS | SceneParts::CAMERA);
    assert_eq!((change.motion, change.bounce), (Motion::Snap, Some(Edge::Right)));

    // The viewer goes to the past and a phone takes a window.
    let ops = vec![
        SceneOp::Mode(Mode::Past(Past { branch: 1, time: 1_800_000_000_000_000, playing: true })),
        SceneOp::PhoneWindows(vec![TERMINAL]),
    ];
    let change = session.feed(&frames(&[scene_delta(6, ops)])).unwrap().scene.unwrap();
    assert_eq!(change.parts, SceneParts::MODE | SceneParts::PHONE_WINDOWS);
    assert!(change.windows.is_empty() && change.panels.is_empty());
    assert_eq!((change.motion, change.bounce), (Motion::Animate, None));

    // A delta that does not apply (a gap) reports neither.
    let ops = vec![SceneOp::Motion(Motion::Snap), SceneOp::Bounce(Edge::Bottom)];
    let events = session.feed(&frames(&[scene_delta(9, ops)])).unwrap();
    assert!(events.scene.is_none());
    assert_eq!(events.resyncs, [Resync::Scene]);
}

#[test]
fn a_rich_op_on_a_plain_scene_reports_no_change_and_asks_resync() {
    let (mut session, events) = welcomed(Vec::new(), &[scene_snapshot(1)]);
    let change = events.scene.unwrap();
    assert_eq!((change.snapshot, change.motion, change.bounce), (true, Motion::Snap, None));
    assert!(session.mirror().rich().is_none());

    let ops = vec![SceneOp::Focus(Some(BROWSER)), SceneOp::Camera(Camera { x: 1, y: 0 })];
    let events = session.feed(&frames(&[scene_delta(2, ops)])).unwrap();
    assert!(events.scene.is_none());
    assert_eq!(events.resyncs, [Resync::Scene]);
    assert!(session.mirror().scene().is_none());

    let change = session.feed(&frames(&[scene_snapshot(3)])).unwrap().scene.unwrap();
    assert_eq!((change.revision, change.snapshot), (3, true));
    assert!(session.mirror().rich().is_none());
}

#[test]
fn a_client_control_encodes_to_the_bytes_of_controls_own_encoding() {
    use crate::control::{FAMILY, HostConfirmAnswer, HostEntryAnswer, SwitchUpdate, TerminalColors, VERSION};
    let Message::Control(hello) = hello(vec![Capability::DEFLATE]) else { unreachable!() };
    let sent = [
        hello,
        Control::Ping(7),
        Control::Pong(u64::MAX),
        Control::Credit(Credit { channel: 2, bytes: 300 }),
        Control::Resync(Resync::Pane(PANE)),
        Control::Close(Close { code: close::NORMAL, reason: "bye".into() }),
        Control::HostConfirmAnswer(HostConfirmAnswer { id: 9, action: 2 }),
        Control::HostEntryAnswer(HostEntryAnswer { id: 3, action: 2, text: "sk-0123456789abcdef".into() }),
        Control::TerminalColors(TerminalColors { foreground: [1, 2, 3], background: [4, 5, 6], palette: [[7, 8, 9]; 16] }),
        Control::Switch(SwitchUpdate::Cancel),
        Control::TileShown(crate::control::TileShown { window: 4, commit: 1 << 40 }),
        Control::FileAccept(1 << 50),
    ];
    for control in sent {
        let own = crate::body_frame(&control, FAMILY, VERSION).unwrap();
        assert_eq!(crate::body_frame(&super::Sent(&control), FAMILY, VERSION).unwrap(), own, "{control:?}");
    }
    assert!(postcard::to_allocvec(&super::Sent(&Control::HostConfirmClosed(1))).is_err(), "a server's control has no client encoding");
}

/// The batch keeps the newest `InputAck`, only where the Welcome granted
/// `PREDICT`; a client never sends one.
#[test]
fn the_batch_keeps_the_newest_input_ack_when_predict_was_granted() {
    let acks = [Message::Control(Control::InputAck(2)), Message::Control(Control::InputAck(7))];
    let (mut session, events) = welcomed(vec![Capability::PREDICT], &acks);
    assert_eq!(events.ack, Some(7));
    assert_eq!(session.feed(&frames(&[scene_snapshot(1)])).unwrap().ack, None, "a batch without one");
    assert_eq!(session.encode(Message::Control(Control::InputAck(1))), Err(super::SendError::NotSent));
    let (_, events) = welcomed(vec![Capability::TILE_RGBA], &acks);
    assert_eq!(events.ack, None, "not granted");
}

/// The batch keeps the newest switch phase, only where the Welcome granted
/// `SWITCH_PHASES`; a phase whose reason breaks the limit is dropped; the
/// client sends `Cancel` only once granted, and never a phase.
#[test]
fn the_batch_keeps_the_newest_switch_phase_when_switch_phases_was_granted() {
    use crate::control::{MAX_SWITCH_REASON, SwitchPhase, SwitchUpdate};
    let phase = |phase: SwitchPhase| Message::Control(Control::Switch(SwitchUpdate::Phase(phase)));
    let phases = [phase(SwitchPhase::Fetching { percent: 20 }), phase(SwitchPhase::Restoring { at: 9 })];
    let (mut session, events) = welcomed(vec![Capability::SWITCH_PHASES], &phases);
    assert_eq!(events.switch, Some(SwitchPhase::Restoring { at: 9 }));
    let long = phase(SwitchPhase::Failed { reason: "x".repeat(MAX_SWITCH_REASON + 1) });
    assert_eq!(session.feed(&frames(&[long])).unwrap().switch, None, "over the limit");
    assert!(session.encode(Message::Control(Control::Switch(SwitchUpdate::Cancel))).is_ok());
    assert!(session.encode(Message::Control(Control::Switch(SwitchUpdate::Phase(SwitchPhase::Done)))).is_err());
    let (mut session, events) = welcomed(vec![Capability::TILE_RGBA], &phases);
    assert_eq!(events.switch, None, "not granted");
    assert_eq!(session.encode(Message::Control(Control::Switch(SwitchUpdate::Cancel))), Err(super::SendError::NotSent));
}

/// File offers (`FILE_OFFER`) reach the app only where the Welcome granted
/// it, an offer whose name is a path or whose hash is no SHA-256 is
/// dropped, a chunk past the limit too; the client may answer only then.
#[test]
fn file_offers_count_only_when_granted_and_within_the_limits() {
    use crate::control::{FileChunk, FileOffer, MAX_FILE_CHUNK};
    let offer = FileOffer { id: 1, name: "report.pdf".into(), size: 3, sha256: "a".repeat(64), source: "this computer".into() };
    let path = FileOffer { id: 2, name: "../.bashrc".into(), ..offer.clone() };
    let control = FileOffer { id: 3, name: "a\u{1B}[2J".into(), ..offer.clone() };
    let hash = FileOffer { id: 4, sha256: "zz".into(), ..offer.clone() };
    let messages = [
        Message::Control(Control::FileOffer(offer.clone())),
        Message::Control(Control::FileOffer(path)),
        Message::Control(Control::FileOffer(control)),
        Message::Control(Control::FileOffer(hash)),
        Message::Control(Control::FileChunk(FileChunk { id: 1, offset: 0, bytes: vec![1, 2, 3] })),
        Message::Control(Control::FileChunk(FileChunk { id: 1, offset: 3, bytes: vec![0; MAX_FILE_CHUNK + 1] })),
        Message::Control(Control::FileDone(1)),
    ];
    let (mut granted, events) = welcomed(vec![Capability::FILE_OFFER], &messages);
    assert_eq!(
        events.files,
        [FileEvent::Offer(offer), FileEvent::Chunk(FileChunk { id: 1, offset: 0, bytes: vec![1, 2, 3] }), FileEvent::Done(1)]
    );
    assert!(granted.encode(Message::Control(Control::FileAccept(1))).is_ok());
    let (mut plain, events) = welcomed(vec![], &messages);
    assert!(events.files.is_empty());
    assert!(plain.encode(Message::Control(Control::FileAccept(1))).is_err());
}

/// A session granted `VIEW_MENUS` keeps the menus the server sends, opens
/// one on its chord and sends one `Invoke` for an item that acts, in the
/// family's own bytes; without the grant view messages are dropped and
/// nothing view goes out.
#[cfg(feature = "view")]
#[test]
fn the_host_menus_run_in_the_session_where_they_were_granted() {
    use crate::view::{Act, Binding, Invoke, KeyMap, MenuItem, MenuPage, MenuTree, View, page};
    let tree = View::Menus(MenuTree {
        rev: 3,
        pages: vec![MenuPage {
            id: page::MAIN,
            panel: Panel { targets: vec![crate::scene::HitTarget { rect: Rect::default(), action: 8 }], ..Panel::default() },
            items: vec![MenuItem { id: 8, act: Act::INVOKE, page: 0, key: String::new() }],
            selected: 8,
            ..MenuPage::default()
        }],
        images: Vec::new(),
    });
    let keys = View::KeyMap(KeyMap { bindings: vec![Binding { command: "menu".into(), chords: vec!["alt+m".into()], opens: page::MAIN }] });
    let first = [Message::View(keys.clone()), Message::View(tree.clone())];
    let (mut session, events) = welcomed(vec![Capability::VIEW_MENUS], &first);
    assert!(events.menus && session.local_menus());
    assert_eq!(session.menus().rev(), 3);
    let step = session.menus_mut().key("m", "KeyM", crate::input::mods::ALT);
    assert!(step.handled && session.menus().is_open());
    let step = session.menus_mut().key("Enter", "Enter", 0);
    let frames = session.menu_frames(step);
    let invoke = Message::View(View::Invoke(Invoke { seq: 1, rev: 3, page: page::MAIN, item: 8 }));
    assert_eq!(frames, vec![invoke.to_frame().unwrap()]);
    // Golden: len 7, family 6, version 1, variant 5, seq 1, rev 3, page 1, item 8.
    assert_eq!(frames[0], [7, 6, 1, 5, 1, 3, 1, 8]);
    assert_eq!(session.encode(Message::View(View::Resync)).unwrap(), [3, 6, 1, 6]);
    assert_eq!(session.encode(Message::View(tree.clone())), Err(super::SendError::NotSent), "a server's view");
    assert!(postcard::to_allocvec(&super::SentView(&tree)).is_err(), "a server's view has no client encoding");
    // Not granted: dropped, and nothing to send.
    let (mut plain, events) = welcomed(vec![Capability::RICH_SCENE], &first);
    assert!(!events.menus && plain.menus().pages().is_empty());
    assert_eq!(plain.encode(Message::View(View::Resync)), Err(super::SendError::NotSent));
    assert!(plain.menu_frames(crate::menus::Step { resync: true, ..crate::menus::Step::default() }).is_empty());
}

/// A delta whose base the session does not hold asks for the tree once.
#[cfg(feature = "view")]
#[test]
fn a_menu_delta_past_a_gap_queues_a_view_resync() {
    use crate::view::{MenuDelta, View};
    let gap = [Message::View(View::MenuDelta(MenuDelta { base: 4, rev: 5, ..MenuDelta::default() }))];
    let (mut session, _) = welcomed(vec![Capability::VIEW_MENUS], &gap);
    assert_eq!(decode_outgoing(&mut session), vec![Message::View(View::Resync)]);
}

/// The surface a client draws from a batch's commits as the tile family
/// says: per commit ready, a keyframe starts from blank, its copies read
/// the surface as the commit before left it, then its other rects go on.
fn compose(surface: &mut [u8], width: u32, commits: &[super::CommitReady]) {
    let stride = width as usize * 4;
    let rows = |pixels: &[u8], rect: PixelRect| -> Vec<u8> {
        (0..rect.height as usize).flat_map(|row| pixels[(rect.y as usize + row) * stride + rect.x as usize * 4..][..rect.width as usize * 4].to_vec()).collect()
    };
    let put = |surface: &mut [u8], rect: PixelRect, data: &[u8]| {
        for (row, line) in data.chunks_exact(rect.width as usize * 4).enumerate() {
            surface[(rect.y as usize + row) * stride + rect.x as usize * 4..][..line.len()].copy_from_slice(line);
        }
    };
    for commit in commits {
        if commit.keyframe {
            surface.fill(0);
        }
        let before = surface.to_vec();
        for damage in commit.rects.iter().filter(|damage| damage.format == TileFormat::Copy) {
            let from = crate::tile::CopyFrom::decode(&damage.data).unwrap();
            put(surface, damage.rect, &rows(&before, PixelRect { x: from.x, y: from.y, ..damage.rect }));
        }
        for damage in commit.rects.iter().filter(|damage| damage.format == TileFormat::Rgba) {
            put(surface, damage.rect, &damage.data);
        }
    }
}

/// Commits that arrive in one read are handed over so that drawing them
/// gives the desktop's picture: a scroll's copy reads what the commit
/// before it left, though that commit came in the same batch (merged with
/// it, the copy read the surface from before both).
#[test]
fn a_copy_in_the_same_batch_reads_the_commit_before_it() {
    let (width, height) = (16, 4);
    let rgba = |commit: u64, keyframe: bool, rect: PixelRect, value: u8| {
        Message::Tile(Tile::Damage(Damage { window: BROWSER, commit, keyframe, last: true, width, height, rect, format: TileFormat::Rgba, data: vec![value; (rect.width * rect.height * 4) as usize] }))
    };
    let row = |y: u32| PixelRect { x: 0, y, width, height: 1 };
    let copy = Message::Tile(Tile::Damage(Damage {
        window: BROWSER,
        commit: 3,
        keyframe: false,
        last: true,
        width,
        height,
        rect: row(1),
        format: TileFormat::Copy,
        data: crate::tile::CopyFrom { x: 0, y: 0 }.encode(),
    }));
    let batch = [
        scene_snapshot(1),
        Message::Tile(Tile::Size { window: BROWSER, width, height }),
        rgba(1, true, PixelRect { x: 0, y: 0, width, height }, 10),
        // The page's top row changes, then the page scrolls down a row.
        rgba(2, false, row(0), 20),
        copy,
    ];
    let (_, events) = welcomed(vec![Capability::TILE_COPY], &batch);
    let mut surface = vec![0; (width * height * 4) as usize];
    compose(&mut surface, width, &events.tiles);
    let expected: Vec<u8> = [20, 20, 10, 10].iter().flat_map(|value| vec![*value; width as usize * 4]).collect();
    assert_eq!(surface, expected, "rows 0 to 3 as the desktop has them");
}

/// A session granted `WINDOW_PROVIDER` keeps the provider scene, reports
/// its changes, returns credit for its frames on the scene channel and
/// sends sizes, hides, window input and focus in the family's own bytes.
#[cfg(feature = "provider")]
#[test]
fn a_provider_session_keeps_the_provider_scene_and_credits_it_on_the_scene_channel() {
    use crate::provider::{Provide, ProvidedWindow, Provider, ProviderDelta, ProviderOp, ProviderSnapshot, WindowSize};
    let window = |handle| ProvidedWindow { handle, content: Content::Pixels, ..ProvidedWindow::default() };
    let snapshot = Message::Provider(Provider::Snapshot(ProviderSnapshot { revision: 1, windows: vec![window(TERMINAL), window(BROWSER)], ..ProviderSnapshot::default() }));
    let size = WindowSize { cols: 40, rows: 10, width_px: 360, height_px: 180 };
    let delta = Message::Provider(Provider::Delta(ProviderDelta { revision: 2, ops: vec![ProviderOp::Size { window: BROWSER, size }, ProviderOp::Focus(Some(BROWSER))] }));
    let (mut session, events) = welcomed(vec![Capability::WINDOW_PROVIDER], &[snapshot.clone()]);
    let change = events.provider.expect("the snapshot");
    assert_eq!((change.revision, change.snapshot, change.windows), (1, true, vec![TERMINAL, BROWSER]));
    assert_eq!(decode_outgoing(&mut session), vec![Message::Control(Control::Credit(Credit { channel: crate::control::channel::SCENE, bytes: snapshot.to_frame().unwrap().len() as u32 }))]);
    let events = session.feed(&frames(&[delta])).unwrap();
    let change = events.provider.expect("the delta");
    assert_eq!((change.revision, change.snapshot, change.windows), (2, false, vec![BROWSER]));
    assert_eq!(session.mirror().provider().unwrap().window(BROWSER).unwrap().size, size);
    assert_eq!(session.mirror().provider().unwrap().focus, Some(BROWSER));

    let provide = Message::Provider(Provider::Provide(Provide { window: BROWSER, size }));
    assert_eq!(session.encode(provide.clone()).unwrap(), provide.to_frame().unwrap());
    // Golden: len 10, family 7, version 2, variant 2, window 2, cols 40, rows 10, 360 and 180 as varints.
    assert_eq!(session.encode(provide).unwrap(), [10, 7, 2, 2, 2, 40, 10, 0xe8, 0x02, 0xb4, 0x01]);
    assert_eq!(session.encode(Message::Provider(Provider::Focus { window: None })).unwrap(), [4, 7, 2, 5, 0]);
    assert_eq!(session.encode(snapshot), Err(super::SendError::NotSent), "a server's provider scene");
    let too_big = Message::Provider(Provider::Provide(Provide { window: BROWSER, size: WindowSize { cols: 0, ..size } }));
    assert!(matches!(session.encode(too_big), Err(super::SendError::Invalid(_))));
}

/// Only `WINDOW_PROVIDER`, offered and granted, makes a provider session.
/// The relay's own id (`WINDOW_PROVIDER_DESKTOP`) in a Welcome, or a grant
/// of an id the client never offered, leaves an ordinary session: provider
/// frames are dropped (still credited, so the window never closes) and the
/// client's own provider messages are not sent.
#[cfg(feature = "provider")]
#[test]
fn only_an_offered_and_granted_window_provider_makes_a_provider_session() {
    use crate::provider::{Provider, ProviderSnapshot};
    let snapshot = Message::Provider(Provider::Snapshot(ProviderSnapshot { revision: 1, ..ProviderSnapshot::default() }));
    for (offered, granted, why) in [
        (vec![Capability::WINDOW_PROVIDER], vec![Capability::WINDOW_PROVIDER_DESKTOP], "the relay's id granted"),
        (vec![Capability::WINDOW_PROVIDER_DESKTOP], vec![Capability::WINDOW_PROVIDER_DESKTOP], "the relay's id offered and granted"),
        (vec![Capability::RICH_SCENE], vec![Capability::WINDOW_PROVIDER], "granted but never offered"),
        (vec![Capability::WINDOW_PROVIDER], vec![], "offered, not granted"),
    ] {
        let mut session = session(offered);
        let mut stream = welcome(granted).to_frame().unwrap();
        stream.extend(frames(&[snapshot.clone()]));
        let events = session.feed(&stream).unwrap();
        assert!(events.provider.is_none() && session.mirror().provider().is_none(), "{why}");
        assert!(events.error.is_none(), "{why}");
        let focus = Message::Provider(Provider::Focus { window: None });
        assert_eq!(session.encode(focus), Err(super::SendError::NotSent), "{why}");
    }
    let mut before = session(vec![Capability::WINDOW_PROVIDER]);
    assert_eq!(before.encode(Message::Provider(Provider::Hide { window: 1 })), Err(super::SendError::BeforeWelcome));
}

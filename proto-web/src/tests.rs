// SPDX-License-Identifier: AGPL-3.0-only
//! Recorded server streams, encoded with zydra-proto as the guest and the
//! relay send them, fed through a session: the JSON events, the mirror
//! reads and the bytes the session sends back.

use serde_json::{Value, json};
use zydra_proto::common::{GridSize, PixelRect, Rect, Row, Run, Screen, Style};
use zydra_proto::control::{ConfirmAction, ConfirmRole, Credit, HostConfirm, HostConfirmAnswer, Limits, Resync, Welcome, close};
use zydra_proto::deflate::Compressor;
use zydra_proto::pane::{Cursor, HistoryPage, Hyperlink, Pane, PaneDelta, PaneOp, PaneSnapshot};
use zydra_proto::scene::{
    Camera, Content, Decoration, Edge, Graphic, Image, Limb, Mode, Motion, Overview, Panel, PanelDetail, PanelGraphic,
    PanelKind, Past, Place, Rich, RichSnapshot, Role, Scene, SceneDelta, SceneOp, SceneSnapshot, Strip, StripColors,
    Symbol, TargetRole, Tone, Tree, Window,
};
use zydra_proto::tile::{Damage, Tile, TileFormat};
use zydra_proto::{Capability, ClipboardMessage, ClipboardTarget, Control, FrameReader, Message};

use crate::Session;

const TERMINAL: u32 = 1;
const BROWSER: u32 = 2;
const PANE: u32 = 10;

/// The server's side of one connection: frames as the relay sends them,
/// one WebSocket message per call, compressed after the Welcome when
/// `DEFLATE` was accepted.
struct Server {
    compressor: Option<Compressor>,
}

impl Server {
    /// The server and its Welcome message.
    fn welcome(deflate: bool) -> (Self, Vec<u8>) {
        let mut capabilities = vec![Capability::TILE_RGBA];
        if deflate {
            capabilities.insert(0, Capability::DEFLATE);
        }
        let welcome = Message::Control(Control::Welcome(Welcome {
            protocol: 1,
            viewer: 3,
            capabilities,
            limits: Limits {
                max_frame: 4 << 20,
                max_client_frame: 64 << 10,
                max_text: 32 << 10,
                credit: 4 << 20,
                history_page: 1000,
            },
        }));
        (Self { compressor: deflate.then(Compressor::new) }, welcome.to_frame().unwrap())
    }

    /// One WebSocket message carrying these messages' frames.
    fn message(&mut self, messages: &[Message]) -> Vec<u8> {
        let frames = raw(messages);
        match &mut self.compressor {
            Some(compressor) => {
                let mut out = Vec::new();
                compressor.compress(&frames, &mut out);
                out
            }
            None => frames,
        }
    }
}

fn raw(messages: &[Message]) -> Vec<u8> {
    let mut frames = Vec::new();
    for message in messages {
        message.encode(&mut frames).unwrap();
    }
    frames
}

fn hello_json(deflate: bool) -> Vec<u8> {
    let capabilities = if deflate { json!([1, 2]) } else { json!([2]) };
    json!({ "Hello": {
        "protocol": 1,
        "client": "zydra-web",
        "version": "test",
        "device": 0,
        "viewer": { "cols": 120, "rows": 40, "cell_width": 18, "cell_height": 36 },
        "capabilities": capabilities,
    }})
    .to_string()
    .into_bytes()
}

fn text_row(text: &str) -> Row {
    Row {
        runs: vec![Run { style: Style::default(), text: text.into(), cols: text.chars().count() as u16, link: 0 }],
        wrapped: false,
    }
}

fn window(handle: u32, app: &str, content: Content) -> Window {
    Window {
        handle,
        id: format!("id-{handle}"),
        app: app.into(),
        title: app.into(),
        place: Place { rect: Rect { left: 1, top: 1, width: 80, height: 24 }, ..Place::default() },
        flags: 0,
        content,
    }
}

fn scene_snapshot(revision: u64) -> Message {
    Message::Scene(Scene::Snapshot(SceneSnapshot {
        revision,
        screen: Screen { cols: 120, rows: 40, cell_width: 18, cell_height: 36 },
        windows: vec![window(TERMINAL, "terminal", Content::Cells { pane: PANE }), window(BROWSER, "browser", Content::Pixels)],
        focus: Some(TERMINAL),
        panels: vec![Panel {
            id: 1,
            kind: PanelKind::STATUS_BAR,
            rect: Rect { left: 0, top: 39, width: 120, height: 1 },
            rows: vec![text_row("status")],
            glass: true,
            ..Panel::default()
        }],
        ..SceneSnapshot::default()
    }))
}

fn scene_delta(revision: u64, ops: Vec<SceneOp>) -> Message {
    Message::Scene(Scene::Delta(SceneDelta { revision, ops }))
}

fn pane_snapshot(revision: u64) -> Message {
    Message::Pane(Pane::Snapshot(PaneSnapshot {
        pane: PANE,
        revision,
        size: GridSize { cols: 80, rows: 24 },
        top: 100,
        history: 100,
        rows: vec![text_row("$ echo hi"), text_row("hi")],
        cursor: Cursor { row: 2, col: 2, visible: true, ..Cursor::default() },
        ..PaneSnapshot::default()
    }))
}

fn pane_delta(revision: u64, ops: Vec<PaneOp>) -> Message {
    Message::Pane(Pane::Delta(PaneDelta { pane: PANE, revision, ops }))
}

fn damage(commit: u64, keyframe: bool, last: bool, rect: PixelRect) -> Message {
    let pixels = (rect.width * rect.height) as usize;
    // Fill byte from the commit, so frames of different commits differ.
    let (format, data) = if pixels <= 64 * 64 && commit % 2 == 1 {
        (TileFormat::Rgba, vec![commit as u8; pixels * 4])
    } else {
        (TileFormat::Png, b"\x89PNG not decoded here".to_vec())
    };
    Message::Tile(Tile::Damage(Damage { window: BROWSER, commit, keyframe, last, width: 64, height: 32, rect, format, data }))
}

fn rect(x: u32, y: u32, width: u32, height: u32) -> PixelRect {
    PixelRect { x, y, width, height }
}

/// A session's messages after the Welcome: snapshots, deltas, a history
/// page, a tile keyframe split over two messages, two commits in one
/// message, a ping and a scene gap.
fn script() -> Vec<Vec<Message>> {
    vec![
        vec![scene_snapshot(1), pane_snapshot(1), Message::Tile(Tile::Size { window: BROWSER, width: 64, height: 32 })],
        vec![damage(1, true, false, rect(0, 0, 32, 32))],
        vec![
            damage(1, true, true, rect(32, 0, 32, 32)),
            scene_delta(2, vec![SceneOp::Title { window: TERMINAL, title: "vim".into() }, SceneOp::Focus(Some(BROWSER))]),
            pane_delta(
                2,
                vec![
                    PaneOp::Rows { first: 3, rows: vec![text_row("a"), text_row("b")] },
                    PaneOp::Cells { row: 5, col: 0, runs: vec![text_row("c").runs.remove(0)] },
                    PaneOp::Cells { row: 9, col: 0, runs: vec![text_row("d").runs.remove(0)] },
                    PaneOp::Cursor(Cursor { row: 5, col: 1, visible: true, ..Cursor::default() }),
                ],
            ),
            Message::Control(Control::Ping(7)),
        ],
        vec![
            pane_delta(3, vec![PaneOp::Scroll { top: 0, bottom: 24, lines: 2, history: true }]),
            Message::Pane(Pane::History(HistoryPage {
                pane: PANE,
                revision: 3,
                start: 90,
                first_existing: 0,
                rows: (0..10).map(|index| text_row(&format!("old {index}"))).collect(),
            })),
        ],
        vec![damage(2, false, true, rect(0, 0, 8, 8)), damage(3, false, true, rect(8, 8, 8, 8))],
        vec![scene_delta(4, vec![SceneOp::Focus(None)])],
    ]
}

/// Feeds the Welcome and the script; answers every batch as JSON.
fn run(deflate: bool, split: bool) -> (Session, Vec<Value>, Vec<Message>) {
    run_to(deflate, split, usize::MAX)
}

/// Feeds the Welcome and the script's first `count` messages.
fn run_to(deflate: bool, split: bool, count: usize) -> (Session, Vec<Value>, Vec<Message>) {
    let mut session = Session::new();
    session.encode(&hello_json(deflate)).unwrap();
    let (mut server, welcome) = Server::welcome(deflate);
    let mut batches = vec![feed(&mut session, &welcome)];
    let mut sent = outgoing(&mut session);
    for messages in script().into_iter().take(count) {
        let bytes = server.message(&messages);
        if split {
            // Every message in two, mid-frame.
            let (head, tail) = bytes.split_at(bytes.len() / 2);
            batches.push(feed(&mut session, head));
            sent.extend(outgoing(&mut session));
            batches.push(feed(&mut session, tail));
        } else {
            batches.push(feed(&mut session, &bytes));
        }
        sent.extend(outgoing(&mut session));
    }
    (session, batches, sent)
}

fn feed(session: &mut Session, bytes: &[u8]) -> Value {
    serde_json::from_str(&session.feed(bytes).unwrap()).unwrap()
}

/// The session's outgoing messages, decoded.
fn outgoing(session: &mut Session) -> Vec<Message> {
    let Some(list) = session.take_outgoing() else { return Vec::new() };
    let mut messages = Vec::new();
    let mut rest = &list[..];
    while !rest.is_empty() {
        let len = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let mut frame_bytes = &rest[4..4 + len];
        let mut reader = FrameReader::new();
        let frame = reader.read(&mut frame_bytes).unwrap().expect("one whole frame per message");
        assert!(frame_bytes.is_empty(), "one frame per message");
        messages.push(Message::decode(&frame).unwrap().unwrap());
        rest = &rest[4 + len..];
    }
    messages
}

fn events(batch: &Value) -> &Vec<Value> {
    batch["events"].as_array().unwrap()
}

fn event<'a>(batch: &'a Value, kind: &str) -> Option<&'a Value> {
    events(batch).iter().find(|event| event["type"] == kind)
}

fn credit(sent: &[Message], channel: u8) -> u64 {
    sent.iter()
        .filter_map(|message| match message {
            Message::Control(Control::Credit(Credit { channel: held, bytes })) if *held == channel => Some(u64::from(*bytes)),
            _ => None,
        })
        .sum()
}

/// Bytes of the script's frames on a channel, before compression.
fn script_bytes(family: u8) -> u64 {
    script()
        .iter()
        .flatten()
        .filter(|message| message.family() == family)
        .map(|message| message.to_frame().unwrap().len() as u64)
        .sum()
}

#[test]
fn snapshot_and_deltas_give_events_and_state() {
    let (session, batches, _) = run(false, false);
    let welcome = event(&batches[0], "welcome").unwrap();
    assert_eq!(welcome["welcome"]["viewer"], 3);
    assert_eq!(welcome["welcome"]["capabilities"], json!([2]));

    let first = &batches[1];
    let scene = event(first, "scene").unwrap();
    assert_eq!(scene["snapshot"], true);
    assert_eq!(scene["revision"], 1);
    let pane = event(first, "pane").unwrap();
    assert_eq!((pane["pane"].clone(), pane["full"].clone(), pane["rows"].clone()), (json!(PANE), json!(true), json!([[0, 24]])));
    assert_eq!(event(first, "tile_size").unwrap()["width"], 64);

    let deltas = &batches[3];
    let scene = event(deltas, "scene").unwrap();
    assert_eq!(scene["snapshot"], false);
    assert_eq!(scene["changed"], json!(["windows", "focus"]));
    assert_eq!(scene["windows"], json!([TERMINAL]));
    let pane = event(deltas, "pane").unwrap();
    assert_eq!(pane["revision"], 2);
    assert_eq!(pane["full"], false);
    // Rows 3 and 4, then the Cells rows 5 and 9: 3 to 5 merge.
    assert_eq!(pane["rows"], json!([[3, 3], [9, 1]]));
    assert_eq!(pane["changed"], json!(["cursor"]));

    let scene: Value = serde_json::from_str(&session.scene_json()).unwrap();
    assert_eq!(scene["revision"], 2);
    assert_eq!(scene["focus"], BROWSER);
    assert_eq!(scene["windows"][0]["title"], "vim");
    assert_eq!(scene["windows"][0]["content"], json!({ "Cells": { "pane": PANE } }));
    assert_eq!(scene["windows"][1]["content"], "Pixels");
    assert_eq!(scene["panels"][0]["rows"][0]["runs"][0]["text"], "status");
    assert_eq!(scene["panels"][0]["rows"][0]["runs"][0]["style"]["fg"], "Default");
}

#[test]
fn scroll_into_history_and_a_history_page() {
    let (session, batches, _) = run(false, false);
    let batch = &batches[4];
    let pane = event(batch, "pane").unwrap();
    assert_eq!(pane["rows"], json!([[0, 24]]));
    assert_eq!(pane["changed"], json!(["top", "history", "marks"]));
    let history = event(batch, "history").unwrap();
    assert_eq!(history, &json!({ "type": "history", "pane": PANE, "start": 90, "count": 10, "first_existing": 0, "applied": true }));

    let state: Value = serde_json::from_str(&session.pane_json(PANE).unwrap()).unwrap();
    assert_eq!(state["revision"], 3);
    assert_eq!(state["top"], 102);
    assert_eq!(state["history"], 102);
    assert_eq!(state["first_existing"], 0);
    assert_eq!(state["cursor"]["row"], 5);
    assert!(state.get("rows").is_none());

    // 90 to 99 from the page, 100 ("$ echo hi") and 101 ("hi") moved into
    // history by the scroll, then the screen from 102.
    let rows: Value = serde_json::from_str(&session.rows_json(PANE, 89, 15).unwrap()).unwrap();
    let texts: Vec<Value> = rows.as_array().unwrap().iter().map(|row| row["runs"][0]["text"].clone()).collect();
    assert_eq!(rows[0], Value::Null, "row 89 was never fetched");
    assert_eq!(texts[1], "old 0");
    assert_eq!(texts[10], "old 9");
    assert_eq!(texts[11], "$ echo hi");
    assert_eq!(texts[12], "hi");
    // Screen row 1 (index 103) is old row 3: "a".
    assert_eq!(texts[14], "a");
    assert_eq!(session.rows_json(99, 0, 1), None);
}

#[test]
fn links_have_their_own_read() {
    let (mut session, _, _) = run(false, false);
    let link = |id, uri: &str| PaneOp::Link(Hyperlink { id, uri: uri.into() });
    let delta = pane_delta(4, vec![link(1, "https://a"), link(2, "https://b"), link(1, "https://c")]);
    let batch = feed(&mut session, &raw(&[delta]));
    assert_eq!(event(&batch, "pane").unwrap()["changed"], json!(["links"]));
    let links: Value = serde_json::from_str(&session.links_json(PANE).unwrap()).unwrap();
    assert_eq!(links, json!([{ "id": 1, "uri": "https://c" }, { "id": 2, "uri": "https://b" }]));
    let state: Value = serde_json::from_str(&session.pane_json(PANE).unwrap()).unwrap();
    assert!(state.get("links").is_none(), "the pane state leaves the link table out");
    assert_eq!(state["revision"], 4);
    assert_eq!(session.links_json(99), None);
}

#[test]
fn history_page_for_another_revision_does_not_apply() {
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    let (mut server, welcome) = Server::welcome(false);
    feed(&mut session, &welcome);
    feed(&mut session, &server.message(&[scene_snapshot(1), pane_snapshot(4)]));
    let page = Message::Pane(Pane::History(HistoryPage { pane: PANE, revision: 3, start: 99, first_existing: 0, rows: vec![text_row("x")] }));
    let batch = feed(&mut session, &server.message(&[page]));
    assert_eq!(event(&batch, "history").unwrap()["applied"], false);
    let rows: Value = serde_json::from_str(&session.rows_json(PANE, 99, 1).unwrap()).unwrap();
    assert_eq!(rows, json!([null]));
}

#[test]
fn tile_commit_split_over_messages_shows_once_whole() {
    // Up to the message that finishes commits 2 and 3, whose frames the
    // session serves until the next feed.
    let (session, batches, _) = run_to(false, false, 5);
    assert!(event(&batches[2], "tile").is_none(), "half a commit draws nothing");
    let tile = event(&batches[3], "tile").unwrap();
    assert_eq!(tile["window"], BROWSER);
    assert_eq!(tile["commit"], 1);
    assert_eq!(tile["keyframe"], true);
    assert_eq!(
        tile["frames"],
        json!([
            { "rect": { "x": 0, "y": 0, "width": 32, "height": 32 }, "format": "Rgba", "bytes": 32 * 32 * 4 },
            { "rect": { "x": 32, "y": 0, "width": 32, "height": 32 }, "format": "Rgba", "bytes": 32 * 32 * 4 },
        ])
    );
    // Two commits in one message: both, in order.
    let tile = event(&batches[5], "tile").unwrap();
    assert_eq!(tile["commit"], 3);
    assert_eq!(tile["keyframe"], false);
    assert_eq!(tile["frames"].as_array().unwrap().len(), 2);
    assert_eq!(tile["frames"][0]["format"], "Png");
    assert_eq!(session.tile_data(BROWSER, 0), Some(&b"\x89PNG not decoded here"[..]));
    assert_eq!(session.tile_data(BROWSER, 1).unwrap()[0], 3);
    assert_eq!(session.tile_data(BROWSER, 2), None);
    assert_eq!(session.tile_data(TERMINAL, 0), None);
}

#[test]
fn deflate_on_and_off_and_split_messages_decode_the_same() {
    let plain = run(false, false);
    let deflated = run(true, false);
    let split = run(true, true);
    // The Welcome differs only in the accepted capabilities.
    assert_eq!(event(&deflated.1[0], "welcome").unwrap()["welcome"]["capabilities"], json!([1, 2]));
    assert_eq!(plain.1[1..], deflated.1[1..]);
    assert_eq!(plain.0.scene_json(), split.0.scene_json());
    assert_eq!(plain.0.pane_json(PANE), split.0.pane_json(PANE));
    assert_eq!(plain.0.rows_json(PANE, 92, 40), split.0.rows_json(PANE, 92, 40));
    assert_eq!(plain.0.tile_data(BROWSER, 1), split.0.tile_data(BROWSER, 1));
    // Split halves still produce every event, a feed later.
    let kinds = |batches: &[Value]| -> Vec<Value> { batches.iter().flat_map(|batch| events(batch).iter().map(|event| event["type"].clone())).collect() };
    let mut plain_kinds = kinds(&plain.1);
    let mut split_kinds = kinds(&split.1);
    plain_kinds.sort_by_key(|kind| kind.to_string());
    split_kinds.sort_by_key(|kind| kind.to_string());
    assert_eq!(plain_kinds, split_kinds);
    for (_, batches, _) in [&plain, &deflated, &split] {
        assert!(batches.iter().all(|batch| batch["error"].is_null()));
    }
}

#[test]
fn credit_counts_inflated_frame_sizes_per_channel() {
    for deflate in [false, true] {
        let (_, _, sent) = run(deflate, deflate);
        assert_eq!(credit(&sent, 1), script_bytes(1), "deflate {deflate}");
        assert_eq!(credit(&sent, 2), script_bytes(2), "deflate {deflate}");
        assert_eq!(credit(&sent, 3), script_bytes(3), "deflate {deflate}");
        assert!(script_bytes(3) > 8192);
    }
    // One credit per channel per feed: the first script message has a
    // frame on each channel.
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (mut server, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    assert!(outgoing(&mut session).is_empty(), "nothing to return for the Welcome");
    let script = script();
    let first = &script[0];
    let batch = feed(&mut session, &server.message(first));
    assert_eq!(batch["outgoing"], 3);
    let sent = outgoing(&mut session);
    let channels: Vec<u8> = sent
        .iter()
        .map(|message| match message {
            Message::Control(Control::Credit(credit)) => credit.channel,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(channels, [1, 2, 3]);
    assert_eq!(credit(&sent, 1), raw(&first[..1]).len() as u64);
}

#[test]
fn ping_gets_a_pong() {
    let (_, batches, sent) = run(true, false);
    assert!(sent.contains(&Message::Control(Control::Pong(7))));
    assert_eq!(batches[3]["error"], Value::Null);
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    let (mut server, welcome) = Server::welcome(false);
    feed(&mut session, &welcome);
    let ping = session.encode(br#"{"Ping": 41}"#).unwrap();
    assert_eq!(ping, Message::Control(Control::Ping(41)).to_frame().unwrap());
    let batch = feed(&mut session, &server.message(&[Message::Control(Control::Pong(41))]));
    assert_eq!(event(&batch, "pong").unwrap()["value"], 41);
}

fn copy(target: ClipboardTarget, text: impl Into<String>) -> Message {
    Message::Clipboard(ClipboardMessage::Copy { target, text: text.into() })
}

/// A session whose Hello offered `capabilities`, past an uncompressed Welcome.
fn welcomed(capabilities: Value) -> (Session, Server) {
    let mut hello: Value = serde_json::from_slice(&hello_json(false)).unwrap();
    hello["Hello"]["capabilities"] = capabilities;
    let mut session = Session::new();
    session.encode(hello.to_string().as_bytes()).unwrap();
    let (server, welcome) = Server::welcome(false);
    feed(&mut session, &welcome);
    (session, server)
}

fn clipboard_events(batch: &Value) -> Vec<&Value> {
    events(batch).iter().filter(|event| event["type"] == "clipboard").collect()
}

#[test]
fn a_copy_is_a_clipboard_event_when_offered_newest_per_target() {
    let (mut session, mut server) = welcomed(json!([2, 7]));
    let batch = feed(
        &mut session,
        &server.message(&[
            copy(ClipboardTarget::Clipboard, "older"),
            copy(ClipboardTarget::Primary, "selected"),
            copy(ClipboardTarget::Clipboard, "héllo\n<b>copy</b>"),
        ]),
    );
    assert_eq!(batch["error"], Value::Null);
    assert_eq!(
        clipboard_events(&batch),
        [
            &json!({ "type": "clipboard", "target": "Primary", "text": "selected" }),
            &json!({ "type": "clipboard", "target": "Clipboard", "text": "héllo\n<b>copy</b>" }),
        ],
        "one event per target, the newest copy's text"
    );
    assert!(outgoing(&mut session).is_empty(), "the clipboard family takes no credit");

    // Past MAX_TEXT the copy is dropped; the stream goes on.
    let long = "x".repeat(zydra_proto::clipboard::MAX_TEXT + 1);
    let batch = feed(&mut session, &server.message(&[copy(ClipboardTarget::Clipboard, long), Message::Control(Control::Pong(5))]));
    assert!(clipboard_events(&batch).is_empty());
    assert_eq!(batch["error"], Value::Null);
    assert_eq!(event(&batch, "pong").unwrap()["value"], 5);

    // A client that did not offer CLIPBOARD is given no copy.
    let (mut session, mut server) = welcomed(json!([2]));
    let batch = feed(&mut session, &server.message(&[copy(ClipboardTarget::Clipboard, "unasked")]));
    assert!(clipboard_events(&batch).is_empty());
    assert_eq!(batch["error"], Value::Null);
}

fn host_confirm(id: u32, title: &str) -> Message {
    Message::Control(Control::HostConfirm(HostConfirm {
        id,
        title: title.into(),
        body: "n8n in n8n\nAnyone with the link can open it.".into(),
        actions: vec![
            ConfirmAction { id: 0, label: "Cancel".into(), role: ConfirmRole::CANCEL },
            ConfirmAction { id: 1, label: "Publish".into(), role: ConfirmRole::DEFAULT },
        ],
    }))
}

/// A session whose Hello offered `HOST_CONFIRM`, past a Welcome that
/// grants it or not.
fn confirming(granted: bool) -> (Session, Server) {
    let mut hello: Value = serde_json::from_slice(&hello_json(false)).unwrap();
    hello["Hello"]["capabilities"] = json!([2, 8]);
    let mut session = Session::new();
    session.encode(hello.to_string().as_bytes()).unwrap();
    let (server, welcome) = Server::welcome(false);
    let mut welcome = Message::decode(&FrameReader::new().read(&mut &welcome[..]).unwrap().unwrap()).unwrap().unwrap();
    if let (Message::Control(Control::Welcome(welcome)), true) = (&mut welcome, granted) {
        welcome.capabilities.push(Capability::HOST_CONFIRM);
    }
    feed(&mut session, &welcome.to_frame().unwrap());
    (session, server)
}

#[test]
fn host_confirmations_reach_the_page_only_when_granted_and_answers_go_back() {
    let answer = json!({ "HostConfirmAnswer": { "id": 1, "action": 1 } }).to_string();
    let (mut session, mut server) = confirming(true);
    let batch = feed(
        &mut session,
        &server.message(&[
            host_confirm(1, "Make port 5678 public?"),
            // Breaks the limits (an empty title): dropped, the stream goes on.
            host_confirm(2, ""),
            Message::Control(Control::HostConfirmClosed(3)),
            // Same id: replaces the first.
            host_confirm(1, "Make port 3000 public?"),
        ]),
    );
    assert_eq!(batch["error"], Value::Null);
    let confirms: Vec<&Value> = events(&batch).iter().filter(|event| event["type"].as_str().unwrap().starts_with("confirm")).collect();
    assert_eq!(confirms.len(), 2, "{confirms:?}");
    assert_eq!(confirms[0], &json!({ "type": "confirm_closed", "id": 3 }));
    assert_eq!(confirms[1]["confirm"]["id"], 1);
    assert_eq!(confirms[1]["confirm"]["title"], "Make port 3000 public?");
    assert_eq!(confirms[1]["confirm"]["actions"][1], json!({ "id": 1, "label": "Publish", "role": 1 }));
    let frame = session.encode(answer.as_bytes()).unwrap();
    let decoded = Message::decode(&FrameReader::new().read(&mut &frame[..]).unwrap().unwrap()).unwrap();
    assert_eq!(decoded, Some(Message::Control(Control::HostConfirmAnswer(HostConfirmAnswer { id: 1, action: 1 }))));

    // Offered but not granted: the server's confirmations are not the
    // host's, and the page has nothing to answer.
    let (mut session, mut server) = confirming(false);
    let batch = feed(&mut session, &server.message(&[host_confirm(1, "Make port 22 public?"), Message::Control(Control::HostConfirmClosed(1))]));
    assert_eq!(batch["error"], Value::Null);
    assert!(events(&batch).iter().all(|event| !event["type"].as_str().unwrap().starts_with("confirm")), "{batch}");
    assert!(session.encode(answer.as_bytes()).is_err());
}

#[test]
fn gaps_ask_for_resync() {
    let (session, batches, sent) = run(false, false);
    let last = batches.last().unwrap();
    assert_eq!(event(last, "resync").unwrap()["target"], "Scene");
    assert!(event(last, "scene").is_none(), "a delta after a gap does not apply");
    assert!(sent.contains(&Message::Control(Control::Resync(Resync::Scene))));
    let scene: Value = serde_json::from_str(&session.scene_json()).unwrap();
    assert_eq!(scene["revision"], 2);

    // A pane delta past a gap and a tile commit past a gap.
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    let (mut server, welcome) = Server::welcome(false);
    feed(&mut session, &welcome);
    feed(&mut session, &server.message(&script()[0]));
    feed(&mut session, &server.message(&[damage(1, true, true, rect(0, 0, 64, 32))]));
    outgoing(&mut session);
    let batch = feed(&mut session, &server.message(&[pane_delta(3, vec![]), damage(3, false, true, rect(0, 0, 8, 8))]));
    let targets: Vec<Value> = events(&batch).iter().filter(|event| event["type"] == "resync").map(|event| event["target"].clone()).collect();
    assert_eq!(targets, [json!({ "Pane": PANE }), json!({ "Tile": BROWSER })]);
    assert!(event(&batch, "pane").is_none() && event(&batch, "tile").is_none());
    let sent = outgoing(&mut session);
    assert!(sent.contains(&Message::Control(Control::Resync(Resync::Pane(PANE)))));
    assert!(sent.contains(&Message::Control(Control::Resync(Resync::Tile(BROWSER)))));
    // Commit 1 finished in an earlier feed: its frames are gone.
    assert_eq!(session.tile_data(BROWSER, 0), None);
}

#[test]
fn a_size_drops_the_shown_frames() {
    let (mut session, _, _) = run_to(false, false, 5);
    let mut server = Server { compressor: None };
    // A commit, then a Size in the same message: only the size reaches the page.
    let size = Message::Tile(Tile::Size { window: BROWSER, width: 10, height: 10 });
    let batch = feed(&mut session, &server.message(&[damage(4, false, true, rect(0, 0, 8, 8)), size]));
    assert_eq!(event(&batch, "tile_size").unwrap()["width"], 10);
    assert!(event(&batch, "tile").is_none());
    assert_eq!(session.tile_data(BROWSER, 0), None);
}

#[test]
fn tile_frames_last_one_batch() {
    let (mut session, batches, _) = run_to(false, false, 5);
    assert_eq!(event(batches.last().unwrap(), "tile").unwrap()["commit"], 3);
    assert!(session.tile_data(BROWSER, 1).is_some());
    let mut server = Server { compressor: None };
    let batch = feed(&mut session, &server.message(&[Message::Control(Control::Pong(1))]));
    assert!(event(&batch, "tile").is_none());
    assert_eq!(session.tile_data(BROWSER, 0), None, "a later feed drops the frames");
    assert_eq!(session.tile_data(BROWSER, 1), None);
}

#[test]
fn ops_on_unknown_handles_report_nothing_and_stay_fast() {
    let (mut session, _, _) = run_to(false, false, 1);
    let mut server = Server { compressor: None };
    // 100,000 distinct unknown windows and panels in one delta, plus one
    // title change on a held window.
    let mut ops = Vec::new();
    for handle in 1000..26_000u32 {
        ops.push(SceneOp::Title { window: handle, title: String::new() });
        ops.push(SceneOp::RemoveWindow(handle));
        ops.push(SceneOp::PanelSelect { panel: handle, selected: None });
        ops.push(SceneOp::RemovePanel(handle));
    }
    ops.push(SceneOp::Title { window: TERMINAL, title: "top".into() });
    // And 20,000 deltas for one unknown pane: one resync.
    let mut messages = vec![scene_delta(2, ops)];
    messages.extend((0..20_000).map(|revision| Message::Pane(Pane::Delta(PaneDelta { pane: 77, revision, ops: vec![] }))));
    let bytes = server.message(&messages);
    let started = std::time::Instant::now();
    let batch = feed(&mut session, &bytes);
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
    let scene = event(&batch, "scene").unwrap();
    assert_eq!(scene["revision"], 2);
    assert_eq!(scene["windows"], json!([TERMINAL]));
    assert_eq!(scene["panels"], json!([]));
    assert_eq!(scene["changed"], json!(["windows"]));
    let targets: Vec<&Value> = events(&batch).iter().filter(|event| event["type"] == "resync").collect();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["target"], json!({ "Pane": 77 }));

    // Removing a held window and a held panel reports them.
    let ops = vec![SceneOp::RemoveWindow(BROWSER), SceneOp::RemovePanel(1), SceneOp::RemovePanel(5)];
    let batch = feed(&mut session, &server.message(&[scene_delta(3, ops)]));
    let scene = event(&batch, "scene").unwrap();
    assert_eq!(scene["windows"], json!([BROWSER]));
    assert_eq!(scene["panels"], json!([1]));
    assert_eq!(scene["changed"], json!(["windows", "panels"]));
}

#[test]
fn a_message_inflating_past_the_cap_closes() {
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (mut server, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    // Three 3 MiB frames (unknown family 9, skipped) in one message.
    let mut frames = Vec::new();
    for _ in 0..3 {
        zydra_proto::encode_frame(9, 1, &vec![0; 3 << 20], &mut frames).unwrap();
    }
    let mut compressed = Vec::new();
    server.compressor.as_mut().unwrap().compress(&frames, &mut compressed);
    let batch = feed(&mut session, &compressed);
    assert_eq!(batch["error"]["code"], close::PROTOCOL_ERROR);
}

#[test]
fn removing_a_window_drops_its_pane_and_tile() {
    let (mut session, _, _) = run(false, false);
    let mut server = Server { compressor: None };
    // The script's last message was a gap; a fresh snapshot without the
    // browser repairs it.
    let snapshot = Message::Scene(Scene::Snapshot(SceneSnapshot {
        revision: 9,
        windows: vec![window(TERMINAL, "terminal", Content::Cells { pane: PANE })],
        ..SceneSnapshot::default()
    }));
    let batch = feed(&mut session, &server.message(&[snapshot, scene_delta(10, vec![SceneOp::RemoveWindow(TERMINAL)])]));
    let scene = event(&batch, "scene").unwrap();
    assert_eq!(scene["snapshot"], true);
    assert_eq!(scene["revision"], 10);
    assert_eq!(scene["windows"], json!([TERMINAL]));
    assert_eq!(session.tile_data(BROWSER, 0), None);
    assert_eq!(session.pane_json(PANE), None);
}

#[test]
fn server_close_ends_the_stream() {
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (mut server, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let closing = Message::Control(Control::Close(zydra_proto::control::Close { code: close::GOING_AWAY, reason: "restarting".into() }));
    let batch = feed(&mut session, &server.message(&[closing, scene_snapshot(1)]));
    assert_eq!(event(&batch, "close").unwrap(), &json!({ "type": "close", "code": 8, "reason": "restarting" }));
    assert!(event(&batch, "scene").is_none(), "nothing after Close is read");
    assert!(outgoing(&mut session).is_empty(), "no credit after Close");
    assert_eq!(session.scene_json(), "null");

    // Close instead of a Welcome (an unpaired browser).
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let unauthorized = Message::Control(Control::Close(zydra_proto::control::Close { code: close::UNAUTHORIZED, reason: String::new() }));
    let batch = feed(&mut session, &unauthorized.to_frame().unwrap());
    assert_eq!(event(&batch, "close").unwrap()["code"], 5);
}

#[test]
fn protocol_errors_close_with_a_code() {
    // Not a Welcome first.
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    let batch = feed(&mut session, &raw(&[scene_snapshot(1)]));
    assert_eq!(batch["error"]["code"], close::PROTOCOL_ERROR);
    let sent = outgoing(&mut session);
    assert!(matches!(&sent[..], [Message::Control(Control::Close(close))] if close.code == 1 && !close.reason.is_empty()));
    assert!(session.feed(&[0]).is_err(), "a failed session takes nothing more");

    // DEFLATE accepted without being offered.
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    let (_, welcome) = Server::welcome(true);
    let batch = feed(&mut session, &welcome);
    assert_eq!(batch["error"]["code"], close::PROTOCOL_ERROR);

    // A corrupt deflate stream.
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (_, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let batch = feed(&mut session, &[0xff; 16]);
    assert_eq!(batch["error"]["code"], close::PROTOCOL_ERROR);

    // A frame announcing more than 4 MiB.
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    let (_, welcome) = Server::welcome(false);
    feed(&mut session, &welcome);
    let batch = feed(&mut session, &[0x80, 0x80, 0x80, 0x04]);
    assert_eq!(batch["error"]["code"], close::FRAME_TOO_LARGE);
}

#[test]
fn encode_follows_the_handshake_and_validation() {
    let mut session = Session::new();
    let input = br#"{"scene": 1, "pane": 0, "event": {"Focus": {"window": 2}}}"#;
    assert!(session.encode(input).is_err(), "no input before the Welcome");
    assert!(session.encode(br#"{"Ping": 1}"#).is_err(), "no ping before the Welcome");
    let hello = session.encode(&hello_json(true)).unwrap();
    assert!(matches!(Message::decode(&FrameReader::new().read(&mut &hello[..]).unwrap().unwrap()), Ok(Some(Message::Control(Control::Hello(_))))));
    assert!(session.encode(&hello_json(true)).is_err(), "Hello once");
    let (_, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let frame = session.encode(input).unwrap();
    assert_eq!(frame[1..3], [4, 1], "an input frame of family 4, version 1");
    let key = br#"{"scene": 1, "pane": 2, "event": {"Key": {"key": "a", "code": "KeyA", "mods": 4, "text": "", "action": "Press"}}}"#;
    assert!(session.encode(key).is_ok());
    let pointer = br#"{"scene": 1, "pane": 0, "event": {"Pointer": {"pos": {"col": 3, "row": 4, "px": [10, 20]}, "button": "Left", "action": "Press", "mods": 0}}}"#;
    assert!(session.encode(pointer).is_ok());
    let bad = br#"{"scene": 1, "pane": 0, "event": {"Text": {"text": "\u0007", "paste": false}}}"#;
    assert!(session.encode(bad).is_err(), "control characters fail validation");
    assert!(session.encode(br#"{"Credit": {"channel": 1, "bytes": 5}}"#).is_err(), "the module returns credit itself");
    // A server's control is not parsed at all (ClientControl).
    assert!(session.encode(br#"{"HostConfirmClosed": 1}"#).is_err(), "a server's control");
    let answer = json!({ "Recipes": { "serial": 1, "verb": 0, "recipe": "", "ok": true, "message": "", "installed": null, "lines": [] } });
    assert!(session.encode(answer.to_string().as_bytes()).is_err(), "a server's recipe answer");
    assert!(session.encode(br#"{"Close": {"code": 0, "reason": "bye"}}"#).is_ok());
    assert!(session.encode(b"not json").is_err());
}

/// The launcher input has no fields: its JSON is the bare name, as
/// `"Previous"` and `"Next"` are for a workspace command, and its frame is
/// the one zydra-proto pins (`tests/protocol.rs`).
#[test]
fn the_launcher_input_encodes_from_its_bare_name() {
    use zydra_proto::input::{Input, InputEvent};
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (_, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let frame = session.encode(br#"{"scene": 301, "pane": 41, "event": "Launcher"}"#).unwrap();
    assert_eq!(frame, [6, 4, 1, 0xad, 0x02, 0x29, 9]);
    let decoded = Message::decode(&FrameReader::new().read(&mut &frame[..]).unwrap().unwrap()).unwrap();
    assert_eq!(decoded, Some(Message::Input(Input { scene: 301, pane: 41, event: InputEvent::Launcher })));
    assert!(session.encode(br#"{"scene": 301, "pane": 41, "event": "Launch"}"#).is_err(), "an input the module does not know");
}

/// The recipe launch's JSON is `{ "LaunchRecipe": { "recipe": "<id>" } }`,
/// as `frontend/src/app/proto/types.ts` writes it, both ways, and its frame
/// is the one zydra-proto pins (`tests/protocol.rs`). An id the server
/// would drop does not encode.
#[test]
fn the_recipe_launch_encodes_from_its_json_and_back() {
    use zydra_proto::input::{Input, InputEvent};
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (_, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let json = json!({ "scene": 301, "pane": 41, "event": { "LaunchRecipe": { "recipe": "full-bot" } } });
    let frame = session.encode(json.to_string().as_bytes()).unwrap();
    assert_eq!(frame, [0x0f, 4, 1, 0xad, 0x02, 0x29, 11, 8, b'f', b'u', b'l', b'l', b'-', b'b', b'o', b't']);
    let decoded = Message::decode(&FrameReader::new().read(&mut &frame[..]).unwrap().unwrap()).unwrap();
    let input = Input { scene: 301, pane: 41, event: InputEvent::LaunchRecipe { recipe: "full-bot".into() } };
    assert_eq!(decoded, Some(Message::Input(input.clone())));
    assert_eq!(serde_json::to_value(&input).unwrap(), json);
    for bad in ["Full-Bot", "a", "../etc"] {
        let json = json!({ "scene": 301, "pane": 41, "event": { "LaunchRecipe": { "recipe": bad } } });
        assert!(session.encode(json.to_string().as_bytes()).is_err(), "{bad}");
    }
}

/// A recipe management ask's JSON is `{ "Recipes": { "serial", "verb",
/// "recipe" } }` both ways, and its frame is the one the web spec pins
/// (Fix131Web PROGRESS.md, "Wire spec"). An ask the server would drop does
/// not encode.
#[test]
fn a_recipe_ask_encodes_from_its_json_and_back() {
    use zydra_proto::input::{Input, InputEvent, RecipeAsk, RecipeVerb};
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (_, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let json = json!({ "scene": 301, "pane": 41, "event": { "Recipes": { "serial": 7, "verb": 1, "recipe": "full-bot" } } });
    let frame = session.encode(json.to_string().as_bytes()).unwrap();
    assert_eq!(frame, [0x11, 4, 1, 0xad, 0x02, 0x29, 13, 7, 1, 8, b'f', b'u', b'l', b'l', b'-', b'b', b'o', b't']);
    let decoded = Message::decode(&FrameReader::new().read(&mut &frame[..]).unwrap().unwrap()).unwrap();
    let ask = RecipeAsk { serial: 7, verb: RecipeVerb::STOP, recipe: "full-bot".into() };
    let input = Input { scene: 301, pane: 41, event: InputEvent::Recipes(ask) };
    assert_eq!(decoded, Some(Message::Input(input.clone())));
    assert_eq!(serde_json::to_value(&input).unwrap(), json);
    let list = json!({ "scene": 1, "pane": 0, "event": { "Recipes": { "serial": 8, "verb": 0, "recipe": "" } } });
    assert!(session.encode(list.to_string().as_bytes()).is_ok());
    for (verb, recipe) in [(0, "full-bot"), (1, ""), (2, "Full-Bot"), (5, "full-bot")] {
        let json = json!({ "scene": 1, "pane": 0, "event": { "Recipes": { "serial": 9, "verb": verb, "recipe": recipe } } });
        assert!(session.encode(json.to_string().as_bytes()).is_err(), "{verb} {recipe:?}");
    }
}

fn recipes_answer(serial: u32, message: &str) -> Message {
    use zydra_proto::control::{InstalledRecipe, RecipesAnswer};
    use zydra_proto::input::RecipeVerb;
    Message::Control(Control::Recipes(RecipesAnswer {
        serial,
        verb: RecipeVerb::LOGS,
        recipe: "full-bot".into(),
        ok: true,
        message: message.into(),
        installed: Some(vec![InstalledRecipe { id: "full-bot".into(), state: "running".into(), health: "healthy".into(), approved: true }]),
        lines: vec!["started".into()],
    }))
}

/// A session whose Hello offered `RECIPE_MANAGE`, past a Welcome that
/// grants it or not.
fn managing(granted: bool) -> (Session, Server) {
    let mut hello: Value = serde_json::from_slice(&hello_json(false)).unwrap();
    hello["Hello"]["capabilities"] = json!([2, 8, 16, 19]);
    let mut session = Session::new();
    session.encode(hello.to_string().as_bytes()).unwrap();
    let (server, welcome) = Server::welcome(false);
    let mut welcome = Message::decode(&FrameReader::new().read(&mut &welcome[..]).unwrap().unwrap()).unwrap().unwrap();
    if let (Message::Control(Control::Welcome(welcome)), true) = (&mut welcome, granted) {
        welcome.capabilities.extend([Capability::HOST_CONFIRM, Capability::LAUNCH_RECIPE, Capability::RECIPE_MANAGE]);
    }
    feed(&mut session, &welcome.to_frame().unwrap());
    (session, server)
}

/// The relay's answer reaches the page as a `recipes` event only when
/// `RECIPE_MANAGE` was granted, and one that breaks the limits is dropped.
#[test]
fn recipe_answers_reach_the_page_only_when_granted() {
    let (mut session, mut server) = managing(true);
    let batch = feed(&mut session, &server.message(&[recipes_answer(7, ""), recipes_answer(8, "two\nlines")]));
    assert_eq!(batch["error"], Value::Null);
    let answers: Vec<&Value> = events(&batch).iter().filter(|event| event["type"] == "recipes").collect();
    assert_eq!(
        answers,
        [&json!({ "type": "recipes", "answer": {
            "serial": 7, "verb": 3, "recipe": "full-bot", "ok": true, "message": "",
            "installed": [{ "id": "full-bot", "state": "running", "health": "healthy", "approved": true }],
            "lines": ["started"],
        } })],
        "the one within the limits"
    );
    let (mut session, mut server) = managing(false);
    let batch = feed(&mut session, &server.message(&[recipes_answer(7, "")]));
    assert_eq!(batch["error"], Value::Null);
    assert!(events(&batch).iter().all(|event| event["type"] != "recipes"), "{batch}");
}

/// Recipe work: the ask's JSON is `{ "RecipeWork": { "serial", "verb",
/// "recipe", "text" } }`, an ask the server would drop does not encode,
/// and the answer reaches the page as a `recipe_work` event only where the
/// Welcome granted `RECIPE_AUTHOR`.
#[test]
fn recipe_work_encodes_from_json_and_its_answers_reach_the_page_only_when_granted() {
    use zydra_proto::control::RecipeWorkAnswer;
    use zydra_proto::input::WorkVerb;
    let authoring = |granted: bool| {
        let mut hello: Value = serde_json::from_slice(&hello_json(false)).unwrap();
        hello["Hello"]["capabilities"] = json!([2, 8, 16, 19, 22]);
        let mut session = Session::new();
        session.encode(hello.to_string().as_bytes()).unwrap();
        let (server, welcome) = Server::welcome(false);
        let mut welcome = Message::decode(&FrameReader::new().read(&mut &welcome[..]).unwrap().unwrap()).unwrap().unwrap();
        if let (Message::Control(Control::Welcome(welcome)), true) = (&mut welcome, granted) {
            welcome.capabilities.extend([Capability::HOST_CONFIRM, Capability::LAUNCH_RECIPE, Capability::RECIPE_MANAGE, Capability::RECIPE_AUTHOR]);
        }
        feed(&mut session, &welcome.to_frame().unwrap());
        (session, server)
    };
    let (mut session, mut server) = authoring(true);
    let ask = json!({ "scene": 1, "pane": 0, "event": { "RecipeWork": { "serial": 3, "verb": 9, "recipe": "mine/paper", "text": "keep" } } });
    assert!(session.encode(ask.to_string().as_bytes()).is_ok());
    let bad = json!({ "scene": 1, "pane": 0, "event": { "RecipeWork": { "serial": 4, "verb": 9, "recipe": "mine/paper", "text": "maybe" } } });
    assert!(session.encode(bad.to_string().as_bytes()).is_err());

    let answer = |message: &str| Message::Control(Control::RecipeWork(RecipeWorkAnswer::new(3, WorkVerb::REMOVE, "mine/paper".into(), true, message.into())));
    let batch = feed(&mut session, &server.message(&[answer("Removed Paper."), answer("two\nlines")]));
    assert_eq!(batch["error"], Value::Null);
    let answers: Vec<&Value> = events(&batch).iter().filter(|event| event["type"] == "recipe_work").collect();
    assert_eq!(answers.len(), 1, "the one within the limits: {batch}");
    assert_eq!(answers[0]["answer"]["message"], "Removed Paper.");
    assert_eq!(answers[0]["answer"]["mine"], Value::Null);
    let (mut session, mut server) = authoring(false);
    let batch = feed(&mut session, &server.message(&[answer("Removed Paper.")]));
    assert!(events(&batch).iter().all(|event| event["type"] != "recipe_work"), "{batch}");
}

/// The frame zydra-proto pins for a piece of a data paste
/// (`tests/protocol.rs`): scene 301, pane 41, paste 7, image/png, as a key,
/// 300 bytes in all, the four bytes from 256 on.
const PASTE_FRAME: [u8; 28] = [
    0x1b, 0x04, 0x01, 0xad, 0x02, 0x29, 0x0a, 0x07, 0x09, b'i', b'm', b'a', b'g', b'e', b'/', b'p', b'n', b'g', 0x00, 0xac,
    0x02, 0x80, 0x02, 0x04, 0x01, 0x02, 0x03, 0x04,
];

/// A piece of a data paste in JSON carries its bytes as a sequence of
/// numbers (what the fixture's input log writes) and encodes to the frame
/// zydra-proto pins, as does the piece the page hands over with its bytes
/// as they are; a piece the server would close the connection for does
/// not encode.
#[test]
fn a_data_paste_piece_encodes_to_the_pinned_frame() {
    use zydra_proto::input::{Input, InputEvent, PasteAs, PasteData};
    let mut session = Session::new();
    session.encode(&hello_json(true)).unwrap();
    let (_, welcome) = Server::welcome(true);
    feed(&mut session, &welcome);
    let piece = |data: Value| {
        json!({ "scene": 301, "pane": 41, "event": { "PasteData": {
            "id": 7, "mime": "image/png", "how": 0, "size": 300, "offset": 256, "data": data,
        } } })
        .to_string()
    };
    let frame = session.encode(piece(json!([1, 2, 3, 4])).as_bytes()).unwrap();
    assert_eq!(frame, PASTE_FRAME);
    let decoded = Message::decode(&FrameReader::new().read(&mut &frame[..]).unwrap().unwrap()).unwrap();
    let paste = PasteData { id: 7, mime: "image/png".into(), how: PasteAs::KEY, size: 300, offset: 256, data: vec![1, 2, 3, 4] };
    assert_eq!(decoded, Some(Message::Input(Input { scene: 301, pane: 41, event: InputEvent::PasteData(paste.clone()) })));
    // The page's way, the bytes as they are: the same frame, naming no pane.
    let mut direct = PASTE_FRAME;
    direct[5] = 0;
    assert_eq!(session.encode_paste(301, paste.clone()).unwrap(), direct);
    assert!(session.encode_paste(301, PasteData { data: vec![0; 32769], size: 40000, offset: 0, ..paste.clone() }).is_err(), "a piece over 32 KiB");
    assert!(Session::new().encode_paste(301, paste).is_err(), "no input before the Welcome");
    assert!(session.encode(piece(json!([])).as_bytes()).is_err(), "a piece without bytes");
    assert!(session.encode(piece(json!(vec![0; 45])).as_bytes()).is_err(), "a piece that ends past the size");
    assert!(session.encode(piece(json!([1, 2, 256])).as_bytes()).is_err(), "a number that is not a byte");
}

#[test]
fn resync_from_the_page_waits_for_the_welcome_and_stops_after_close() {
    let mut session = Session::new();
    session.encode(&hello_json(false)).unwrap();
    assert!(!session.resync(Resync::Tile(BROWSER)), "nothing before the Welcome");
    assert!(outgoing(&mut session).is_empty());
    let (mut server, welcome) = Server::welcome(false);
    feed(&mut session, &welcome);
    outgoing(&mut session);
    assert!(session.resync(Resync::Tile(BROWSER)));
    assert_eq!(outgoing(&mut session), [Message::Control(Control::Resync(Resync::Tile(BROWSER)))]);
    let closing = Message::Control(Control::Close(zydra_proto::control::Close { code: close::GOING_AWAY, reason: String::new() }));
    feed(&mut session, &server.message(&[closing]));
    assert!(!session.resync(Resync::Tile(BROWSER)), "nothing after the server's Close");
    assert!(outgoing(&mut session).is_empty());
}

const ICON: u32 = 5;
/// Where the rich script's viewer is in the recording at first: a time
/// with a last digit that a float of less than 53 bits would lose.
const PAST: Past = Past { branch: 2, time: 1_800_000_000_000_301, playing: true };

fn strip_colors() -> StripColors {
    StripColors {
        line: [1, 2, 3],
        branch: [4, 5, 6],
        played: [7, 8, 9],
        snapshot: [10, 11, 12],
        playhead: [13, 14, 15],
        gap: [16, 17, 18],
    }
}

/// The status bar's detail with every graphic and every decoration.
fn panel_detail() -> PanelDetail {
    let graphic = |row, col, cols, rows, graphic| PanelGraphic { row, col, cols, rows, graphic };
    let rect = Rect { left: -1, top: 2, width: 30, height: 4 };
    let (fill, track) = ([1, 2, 3, 255], [4, 5, 6, 64]);
    let limb = Limb {
        x: 200,
        from: 0,
        to: 32,
        bend: 216,
        end: 640,
        pieces: vec![(201, 500)],
        dots: vec![260],
        played: 300,
        head: Some(301),
        lit: true,
    };
    PanelDetail {
        panel: 1,
        graphics: vec![
            graphic(0, 1, 5, 2, Graphic::Keycap { legend: "Ctrl".into() }),
            graphic(1, 0, 2, 1, Graphic::Icon { symbol: Symbol::GEAR }),
            graphic(1, 2, 2, 1, Graphic::Image { image: ICON, round: true }),
            graphic(2, 0, 2, 1, Graphic::Check { checked: true }),
            graphic(3, 0, 10, 1, Graphic::Progress { percent: Some(40), phase: 0, fill, track }),
            graphic(4, 0, 10, 1, Graphic::Progress { percent: None, phase: 15, fill, track }),
            graphic(5, 0, 3, 1, Graphic::Signal { bars: 2, of: 4, fill, track }),
            graphic(6, 0, 1, 1, Graphic::Arrow { fill: [9, 8, 7, 250] }),
            graphic(7, 0, 4, 3, Graphic::Phone { color: [200, 201, 202, 203] }),
            graphic(8, 0, 2, 1, Graphic::BranchMark { color: [70, 80, 90] }),
            graphic(9, 0, 12, 4, Graphic::Tree(Tree { limbs: vec![limb], colors: strip_colors() })),
        ],
        decorations: vec![
            Decoration::Fill { rect, color: [10, 20, 30, 40], radius: 6 },
            Decoration::Outline { rect, color: [11, 21, 31, 41], radius: 7 },
            Decoration::Edge { row: 1, left: 2, right: 12, color: [12, 22, 32, 42] },
            Decoration::Rule { row: 3, left: 4, right: 13, color: [13, 23, 33, 43] },
            Decoration::Divider { col: 5, top: 6, bottom: 14, color: [14, 24, 34, 44] },
            Decoration::Seam { col: 7, top: 8, bottom: 15, color: [15, 25, 35, 45] },
            Decoration::Caret { row: 9, col: 10, color: [16, 26, 36, 46] },
            Decoration::Dots { row: 11, right: 28, colors: vec![[1, 1, 1], [2, 2, 2]], edge: [17, 27, 37, 47] },
            Decoration::Qr { rect, span: 4, modules: vec![0b1010_0101, 0xff] },
            Decoration::Selection { rect, tone: Tone::ACCENT, pressed: true },
        ],
        roles: vec![TargetRole { action: 1, role: Role::ROW }, TargetRole { action: 300, role: Role::DANGER }],
        base: [18, 28, 38, 48],
    }
}

fn strip() -> Strip {
    Strip {
        left: 2,
        columns: 116,
        pieces: vec![(0, 400), (420, 928)],
        played: 900,
        dots: vec![80, 300],
        head: Some(901),
        live: false,
        colors: strip_colors(),
    }
}

/// The scene of `scene_snapshot` as a `RICH_SCENE` client gets it.
fn rich_snapshot(revision: u64) -> Message {
    let Message::Scene(Scene::Snapshot(scene)) = scene_snapshot(revision) else { unreachable!() };
    let rich = Rich {
        details: vec![panel_detail()],
        images: vec![Image { id: ICON, width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 128] }],
        camera: Camera { x: -200, y: 51 },
        strip: Some(strip()),
        overview: Some(Overview { selected: Some(BROWSER) }),
        reduced_motion: true,
        mode: Mode::Past(PAST),
        phone_windows: vec![BROWSER, 99],
    };
    Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich }))
}

/// A rich session's messages after the Welcome: the snapshot, a pan that
/// bounces, then a delta that snaps and changes every other part.
fn rich_script() -> Vec<Vec<Message>> {
    let place = Place { rect: Rect { left: 41, top: 1, width: 80, height: 24 }, ..Place::default() };
    vec![
        vec![rich_snapshot(1)],
        vec![scene_delta(
            2,
            vec![
                SceneOp::Camera(Camera { x: -240, y: 51 }),
                SceneOp::Place { window: TERMINAL, place },
                SceneOp::Bounce(Edge::Left),
            ],
        )],
        vec![scene_delta(
            3,
            vec![
                SceneOp::Motion(Motion::Snap),
                SceneOp::PanelDetail(PanelDetail { panel: 1, ..PanelDetail::default() }),
                SceneOp::Image(Image { id: ICON, width: 1, height: 1, rgba: vec![9, 8, 7, 6] }),
                SceneOp::Strip(None),
                SceneOp::Overview(None),
                SceneOp::ReducedMotion(false),
                SceneOp::Mode(Mode::Past(Past { time: PAST.time + 1, playing: false, ..PAST })),
                SceneOp::PhoneWindows(vec![TERMINAL]),
            ],
        )],
    ]
}

/// `rich_json()` after `rich_snapshot`: every rich type as serde_json
/// prints it, which `frontend/src/app/proto/types.ts` spells out.
fn rich_snapshot_json() -> Value {
    let rect = json!({ "left": -1, "top": 2, "width": 30, "height": 4 });
    let colors = json!({
        "line": [1, 2, 3],
        "branch": [4, 5, 6],
        "played": [7, 8, 9],
        "snapshot": [10, 11, 12],
        "playhead": [13, 14, 15],
        "gap": [16, 17, 18],
    });
    let limb = json!({
        "x": 200, "from": 0, "to": 32, "bend": 216, "end": 640,
        "pieces": [[201, 500]], "dots": [260], "played": 300, "head": 301, "lit": true,
    });
    let (fill, track) = (json!([1, 2, 3, 255]), json!([4, 5, 6, 64]));
    let graphic = |row: u16, col: u16, cols: u16, rows: u16, graphic: Value| {
        json!({ "row": row, "col": col, "cols": cols, "rows": rows, "graphic": graphic })
    };
    json!({
        "details": [{
            "panel": 1,
            "graphics": [
                graphic(0, 1, 5, 2, json!({ "Keycap": { "legend": "Ctrl" } })),
                graphic(1, 0, 2, 1, json!({ "Icon": { "symbol": 4 } })),
                graphic(1, 2, 2, 1, json!({ "Image": { "image": ICON, "round": true } })),
                graphic(2, 0, 2, 1, json!({ "Check": { "checked": true } })),
                graphic(3, 0, 10, 1, json!({ "Progress": { "percent": 40, "phase": 0, "fill": fill, "track": track } })),
                graphic(4, 0, 10, 1, json!({ "Progress": { "percent": null, "phase": 15, "fill": fill, "track": track } })),
                graphic(5, 0, 3, 1, json!({ "Signal": { "bars": 2, "of": 4, "fill": fill, "track": track } })),
                graphic(6, 0, 1, 1, json!({ "Arrow": { "fill": [9, 8, 7, 250] } })),
                graphic(7, 0, 4, 3, json!({ "Phone": { "color": [200, 201, 202, 203] } })),
                graphic(8, 0, 2, 1, json!({ "BranchMark": { "color": [70, 80, 90] } })),
                graphic(9, 0, 12, 4, json!({ "Tree": { "limbs": [limb], "colors": colors } })),
            ],
            "decorations": [
                { "Fill": { "rect": rect, "color": [10, 20, 30, 40], "radius": 6 } },
                { "Outline": { "rect": rect, "color": [11, 21, 31, 41], "radius": 7 } },
                { "Edge": { "row": 1, "left": 2, "right": 12, "color": [12, 22, 32, 42] } },
                { "Rule": { "row": 3, "left": 4, "right": 13, "color": [13, 23, 33, 43] } },
                { "Divider": { "col": 5, "top": 6, "bottom": 14, "color": [14, 24, 34, 44] } },
                { "Seam": { "col": 7, "top": 8, "bottom": 15, "color": [15, 25, 35, 45] } },
                { "Caret": { "row": 9, "col": 10, "color": [16, 26, 36, 46] } },
                { "Dots": { "row": 11, "right": 28, "colors": [[1, 1, 1], [2, 2, 2]], "edge": [17, 27, 37, 47] } },
                { "Qr": { "rect": rect, "span": 4, "modules": [165, 255] } },
                { "Selection": { "rect": rect, "tone": 1, "pressed": true } },
            ],
            "roles": [{ "action": 1, "role": 7 }, { "action": 300, "role": 4 }],
            "base": [18, 28, 38, 48],
        }],
        "images": [{ "id": ICON, "width": 2, "height": 1 }],
        "camera": { "x": -200, "y": 51 },
        "strip": {
            "left": 2, "columns": 116, "pieces": [[0, 400], [420, 928]], "played": 900,
            "dots": [80, 300], "head": 901, "live": false, "colors": colors,
        },
        "overview": { "selected": BROWSER },
        "reduced_motion": true,
        // A window the scene does not hold stays in the list: the page
        // marks only the windows it draws.
        "mode": { "Past": { "branch": 2, "time": 1_800_000_000_000_301_u64, "playing": true } },
        "phone_windows": [BROWSER, 99],
    })
}

/// Feeds an uncompressed Welcome and the first `count` rich messages.
fn run_rich(count: usize) -> (Session, Vec<Value>) {
    let (mut session, mut server) = welcomed(json!([2, 9]));
    let batches = rich_script().into_iter().take(count).map(|messages| feed(&mut session, &server.message(&messages))).collect();
    (session, batches)
}

fn rich_of(session: &Session) -> Value {
    serde_json::from_str(&session.rich_json()).unwrap()
}

#[test]
fn a_rich_snapshot_reads_as_json_and_its_images_as_bytes() {
    assert_eq!(Session::new().rich_json(), "null");
    let (session, batches) = run_rich(1);
    let scene = event(&batches[0], "scene").unwrap();
    assert_eq!(scene["snapshot"], true);
    let parts = json!([
        "screen", "theme", "workspaces", "windows", "order", "focus", "panels", "pointer", "notifications",
        "camera", "strip", "overview", "reduced_motion", "images", "mode", "phone_windows", "cosmoja",
    ]);
    assert_eq!(scene["changed"], parts);
    assert_eq!((scene["motion"].clone(), scene["bounce"].clone()), (json!("Snap"), Value::Null));

    assert_eq!(rich_of(&session), rich_snapshot_json());
    assert_eq!(session.image_data(ICON), Some(&[255, 0, 0, 255, 0, 0, 255, 128][..]));
    assert_eq!(session.image_data(6), None);
    // The scene read is the plain scene: what a client without rich draws.
    let scene: Value = serde_json::from_str(&session.scene_json()).unwrap();
    assert_eq!(scene["panels"][0]["kind"], PanelKind::STATUS_BAR.0);
    assert!(scene.get("rich").is_none() && scene.get("details").is_none());
}

#[test]
fn rich_deltas_name_their_parts_their_motion_and_the_bounce() {
    let (mut session, batches) = run_rich(3);
    let pan = event(&batches[1], "scene").unwrap();
    assert_eq!(pan["changed"], json!(["windows", "camera"]));
    assert_eq!(pan["windows"], json!([TERMINAL]));
    assert_eq!((pan["snapshot"].clone(), pan["motion"].clone(), pan["bounce"].clone()), (json!(false), json!("Animate"), json!("Left")));

    let snap = event(&batches[2], "scene").unwrap();
    let parts = json!(["panels", "strip", "overview", "reduced_motion", "images", "mode", "phone_windows"]);
    assert_eq!(snap["changed"], parts);
    assert_eq!(snap["panels"], json!([1]));
    assert_eq!((snap["motion"].clone(), snap["bounce"].clone()), (json!("Snap"), Value::Null));
    let rich = rich_of(&session);
    assert_eq!(rich["details"], json!([{ "panel": 1, "graphics": [], "decorations": [], "roles": [], "base": [0, 0, 0, 0] }]));
    assert_eq!(rich["images"], json!([{ "id": ICON, "width": 1, "height": 1 }]));
    assert_eq!(rich["camera"], json!({ "x": -240, "y": 51 }));
    assert_eq!((rich["strip"].clone(), rich["overview"].clone(), rich["reduced_motion"].clone()), (Value::Null, Value::Null, json!(false)));
    // The playhead stopped one microsecond on.
    let paused = json!({ "Past": { "branch": 2, "time": 1_800_000_000_000_302_u64, "playing": false } });
    assert_eq!((rich["mode"].clone(), rich["phone_windows"].clone()), (paused, json!([TERMINAL])));
    assert_eq!(session.image_data(ICON), Some(&[9, 8, 7, 6][..]), "the image was replaced");

    // Each edge by name, the last of a batch.
    let mut server = Server { compressor: None };
    for (revision, edge, name) in [(4, Edge::Right, "Right"), (5, Edge::Top, "Top"), (6, Edge::Bottom, "Bottom")] {
        let ops = vec![SceneOp::Bounce(Edge::Left), SceneOp::Bounce(edge)];
        let batch = feed(&mut session, &server.message(&[scene_delta(revision, ops)]));
        let scene = event(&batch, "scene").unwrap();
        assert_eq!((scene["bounce"].clone(), scene["changed"].clone()), (json!(name), json!([])));
    }

    // Back at the live desktop, and the phone shows no window.
    let ops = vec![SceneOp::Mode(Mode::Live), SceneOp::PhoneWindows(Vec::new())];
    let batch = feed(&mut session, &server.message(&[scene_delta(7, ops)]));
    assert_eq!(event(&batch, "scene").unwrap()["changed"], json!(["mode", "phone_windows"]));
    let rich = rich_of(&session);
    assert_eq!((rich["mode"].clone(), rich["phone_windows"].clone()), (json!("Live"), json!([])));

    // A plain snapshot leaves no rich state and no images.
    let batch = feed(&mut session, &server.message(&[scene_snapshot(8)]));
    assert_eq!(event(&batch, "scene").unwrap()["motion"], "Snap");
    assert_eq!(session.rich_json(), "null");
    assert_eq!(session.image_data(ICON), None);
}

#[test]
fn a_plain_scene_has_no_rich_state_and_its_deltas_animate() {
    let (session, batches, _) = run(false, false);
    let deltas = event(&batches[3], "scene").unwrap();
    assert_eq!((deltas["motion"].clone(), deltas["bounce"].clone()), (json!("Animate"), Value::Null));
    assert_eq!(event(&batches[1], "scene").unwrap()["motion"], "Snap");
    assert_eq!(session.rich_json(), "null");
    assert_eq!(session.image_data(ICON), None);
}

#[test]
fn a_rich_scene_past_a_cap_asks_for_resync_and_reads_as_null() {
    let (mut session, _) = run_rich(1);
    let mut server = Server { compressor: None };
    // An image whose bytes are not its size.
    let image = Image { id: 6, width: 2, height: 2, rgba: vec![0; 15] };
    let batch = feed(&mut session, &server.message(&[scene_delta(2, vec![SceneOp::Image(image)])]));
    assert_eq!(event(&batch, "resync").unwrap()["target"], "Scene");
    assert!(event(&batch, "scene").is_none());
    assert_eq!((session.scene_json(), session.rich_json()), ("null".to_string(), "null".to_string()));
    assert_eq!(session.image_data(ICON), None);
    assert!(outgoing(&mut session).contains(&Message::Control(Control::Resync(Resync::Scene))));
}

/// A session whose Hello offered `PREDICT` (29), granted by the Welcome
/// when `granted` says so.
fn predicting(granted: bool) -> (Session, Server) {
    let mut hello: Value = serde_json::from_slice(&hello_json(false)).unwrap();
    hello["Hello"]["capabilities"] = json!([2, 29]);
    let mut session = Session::new();
    session.encode(hello.to_string().as_bytes()).unwrap();
    let (server, welcome) = Server::welcome(false);
    let mut welcome = Message::decode(&FrameReader::new().read(&mut &welcome[..]).unwrap().unwrap()).unwrap().unwrap();
    if let (Message::Control(Control::Welcome(welcome)), true) = (&mut welcome, granted) {
        welcome.capabilities.push(Capability::PREDICT);
    }
    feed(&mut session, &welcome.to_frame().unwrap());
    (session, server)
}

/// Predict: the newest `InputAck` of a batch is one `ack` event, the last
/// of the batch even when a pane frame came after it; the pane state reads
/// the PTY's line mode, null after a snapshot. Without the grant no ack
/// event comes.
#[test]
fn an_input_ack_is_the_last_event_and_the_pane_reads_its_line_mode() {
    use zydra_proto::pane::LineMode;
    let (mut session, mut server) = predicting(true);
    let line = LineMode { echo: false, canonical: true };
    let batch = feed(
        &mut session,
        &server.message(&[
            scene_snapshot(1),
            pane_snapshot(1),
            Message::Control(Control::InputAck(3)),
            pane_delta(2, vec![PaneOp::Line(line)]),
            Message::Control(Control::InputAck(5)),
            pane_delta(3, vec![PaneOp::Cells { row: 0, col: 0, runs: vec![text_row("x").runs[0].clone()] }]),
        ]),
    );
    assert_eq!(batch["error"], Value::Null);
    let all = events(&batch);
    assert_eq!(all.last(), Some(&json!({ "type": "ack", "inputs": 5 })), "{batch}");
    assert_eq!(all.iter().filter(|event| event["type"] == "ack").count(), 1);
    let pane = event(&batch, "pane").unwrap();
    assert!(pane["changed"].as_array().unwrap().contains(&json!("line")), "{pane}");
    let state: Value = serde_json::from_str(&session.pane_json(PANE).unwrap()).unwrap();
    assert_eq!(state["line"], json!({ "echo": false, "canonical": true }));

    let batch = feed(&mut session, &server.message(&[pane_snapshot(7)]));
    assert!(events(&batch).iter().all(|event| event["type"] != "ack"), "{batch}");
    let state: Value = serde_json::from_str(&session.pane_json(PANE).unwrap()).unwrap();
    assert_eq!(state["line"], Value::Null, "a snapshot clears it");

    let (mut session, mut server) = predicting(false);
    let batch = feed(&mut session, &server.message(&[Message::Control(Control::InputAck(4))]));
    assert_eq!(batch["error"], Value::Null);
    assert!(events(&batch).iter().all(|event| event["type"] != "ack"), "{batch}");
}

/// Writes the deflated script as a fixture for the Node smoke
/// (`frontend/tests/proto-web-smoke.mjs`): each WebSocket message as a u32
/// little-endian length and its bytes, the Welcome first, and the batches
/// this session answered beside it as JSON. The rich script goes beside it
/// the same way, as `rich.bin` and the `rich` key. Runs only with
/// `PROTO_WEB_FIXTURE=<dir>`.
#[test]
fn write_fixture() {
    let Some(dir) = std::env::var_os("PROTO_WEB_FIXTURE") else { return };
    let dir = std::path::PathBuf::from(dir);
    let (session, batches, _) = run(true, false);
    let stream = |welcome: Vec<u8>, mut server: Server, script: Vec<Vec<Message>>| {
        let mut stream = Vec::new();
        for message in std::iter::once(welcome).chain(script.iter().map(|messages| server.message(messages))) {
            stream.extend_from_slice(&(message.len() as u32).to_le_bytes());
            stream.extend_from_slice(&message);
        }
        stream
    };
    let (server, welcome) = Server::welcome(true);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stream.bin"), stream(welcome, server, script())).unwrap();
    // The rich stream is its own connection, uncompressed: the smoke feeds
    // it to a fresh instance.
    let (rich, rich_batches) = run_rich(usize::MAX);
    let (server, welcome) = Server::welcome(false);
    std::fs::write(dir.join("rich.bin"), stream(welcome, server, rich_script())).unwrap();
    let expected = json!({
        "batches": batches,
        "scene": serde_json::from_str::<Value>(&session.scene_json()).unwrap(),
        "pane": serde_json::from_str::<Value>(&session.pane_json(PANE).unwrap()).unwrap(),
        "rows": serde_json::from_str::<Value>(&session.rows_json(PANE, 90, 40).unwrap()).unwrap(),
        "hello": String::from_utf8(hello_json(true)).unwrap(),
        "rich": {
            "batches": rich_batches,
            "rich": rich_of(&rich),
            "image": { "id": ICON, "rgba": rich.image_data(ICON).unwrap() },
        },
    });
    std::fs::write(dir.join("expected.json"), expected.to_string()).unwrap();
}

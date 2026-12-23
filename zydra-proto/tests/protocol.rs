// SPDX-License-Identifier: AGPL-3.0-only
//! Round trips, golden bytes, framing and validation.

mod common;

use common::*;
use zydra_proto::common::{CellPoint, Color, Rect, Style, attrs};
use zydra_proto::control::{
    Capability, Close, ConfirmAction, ConfirmRole, Control, Credit, Hello, HostConfirm, HostConfirmAnswer, close,
    negotiate,
};
use zydra_proto::frame::{FrameError, FrameReader, MAX_FRAME, encode_frame, put_varint};
use zydra_proto::input::{
    HistoryRequest, Input, InputEvent, Key, KeyAction, PasteAs, PasteData, Pointer, PointerPos, Scroll,
    WorkspaceCommand, mods,
};
use zydra_proto::pane::Hyperlink;
use zydra_proto::scene::{
    Camera, Chrome, Content, Edge, HitTarget, Image, Mode, Motion, Notification, Overview, Panel, PanelDetail,
    PanelKind, Past, Place, PointerShape, Rich, RichSnapshot, Role, Scene, SceneDelta, SceneOp, SceneSnapshot,
    TargetRole, Theme, Window, Workspace,
};
use zydra_proto::tile::{Damage, Tile, TileFormat};
use zydra_proto::validate::{self, ValidationError};
use zydra_proto::{
    ClientError, ClientHandshake, ClipboardMessage, ClipboardTarget, CreditWindow, DecodeError, EncodeError, Frame,
    Message, OrderError, PixelRect, Row, Run, Screen, ServerError, ServerHandshake,
};

/// Reads every frame of `stream`, fed in `chunks`, and decodes it; unknown
/// families and versions come back as `None`.
fn read_all(chunks: &[&[u8]]) -> Vec<Option<Message>> {
    let mut reader = FrameReader::new();
    let mut messages = Vec::new();
    for chunk in chunks {
        let mut input = *chunk;
        while let Some(frame) = reader.read(&mut input).unwrap() {
            messages.push(Message::decode(&frame).unwrap());
        }
        assert!(input.is_empty());
    }
    assert_eq!(reader.buffered(), 0);
    messages
}

#[test]
fn every_message_round_trips_through_a_frame() {
    for message in all() {
        let frame = message.to_frame().unwrap();
        assert_eq!(read_all(&[&frame]), vec![Some(message)]);
    }
}

fn assert_golden(messages: &[Message], expected: &str) {
    let actual = hex(&frames(messages));
    assert_eq!(actual, expected, "golden bytes changed; variant order or field layout moved");
}

// The golden strings pin each family's variant order and field layout: a
// reordered variant or field changes them. Changing them is a wire break
// that needs a new family version.

#[test]
fn control_golden_bytes() {
    assert_golden(&control(), GOLDEN_CONTROL);
}

#[test]
fn scene_golden_bytes() {
    assert_golden(&scene(), GOLDEN_SCENE);
}

#[test]
fn rich_scene_golden_bytes() {
    assert_golden(&rich_scene(), GOLDEN_RICH_SCENE);
}

#[test]
fn pane_golden_bytes() {
    assert_golden(&pane(), GOLDEN_PANE);
}

#[test]
fn tile_golden_bytes() {
    assert_golden(&tile(), GOLDEN_TILE);
}

#[test]
fn input_golden_bytes() {
    assert_golden(&input(), GOLDEN_INPUT);
}

#[test]
fn clipboard_golden_bytes() {
    assert_golden(&clipboard(), GOLDEN_CLIPBOARD);
}

#[cfg(feature = "view")]
#[test]
fn view_golden_bytes() {
    assert_golden(&view(), GOLDEN_VIEW);
}

#[cfg(feature = "provider")]
#[test]
fn provider_golden_bytes() {
    assert_golden(&provider(), GOLDEN_PROVIDER);
}

#[test]
fn hand_checked_frames() {
    // len 4 | family 0 | version 1 | Ping tag 2 | varint 5
    assert_eq!(hex(&Message::Control(Control::Ping(5)).to_frame().unwrap()), "0400010205");
    // len 17 | family 4 | version 1 | scene 301 | pane 41 | Key tag 0 |
    // "a" | "KeyA" | mods 0 | "a" | Press
    let key = Input {
        scene: 301,
        pane: 41,
        event: InputEvent::Key(Key {
            key: "a".into(),
            code: "KeyA".into(),
            mods: 0,
            text: "a".into(),
            action: KeyAction::Press,
        }),
    };
    assert_eq!(hex(&Message::Input(key).to_frame().unwrap()), "110401ad0229000161044b65794100016100");
    // len 5 | family 5 | version 1 | Copy tag 0 | Primary 1 | "" (count 0)
    let copy = ClipboardMessage::Copy { target: ClipboardTarget::Primary, text: String::new() };
    assert_eq!(hex(&Message::Clipboard(copy).to_frame().unwrap()), "050501000100");
    // len 13 | family 0 | version 1 | HostConfirm tag 7 | id 1 | "T" | "" |
    // 1 action: id 1 | "OK" | role DEFAULT 1
    let confirm = |role| {
        let actions = vec![ConfirmAction { id: 1, label: "OK".into(), role }];
        hex(&Message::Control(Control::HostConfirm(HostConfirm { id: 1, title: "T".into(), body: String::new(), actions })).to_frame().unwrap())
    };
    assert_eq!(confirm(ConfirmRole::DEFAULT), "0d000107010154000101024f4b01");
    // The same with the action a rich client gets for one that publishes,
    // creates or deletes: role DANGER 3.
    assert_eq!(confirm(ConfirmRole::DANGER), "0d000107010154000101024f4b03");
    // len 6 | family 0 | version 1 | HostConfirmAnswer tag 8 | id 300 | action 1
    let answer = HostConfirmAnswer { id: 300, action: 1 };
    assert_eq!(hex(&Message::Control(Control::HostConfirmAnswer(answer)).to_frame().unwrap()), "06000108ac0201");
    // len 5 | family 0 | version 1 | HostConfirmClosed tag 9 | id 300
    assert_eq!(hex(&Message::Control(Control::HostConfirmClosed(300)).to_frame().unwrap()), "05000109ac02");
}

/// The launcher input came after version 1 of the input family shipped. It
/// is the last variant, so every older input keeps its bytes, and it has
/// no fields to check. A server that does not know a variant cannot decode
/// the body and closes with a protocol error, so a client sends this one
/// only to a server that granted `RICH_SCENE`.
#[test]
fn the_launcher_input_is_the_last_variant_and_an_unknown_one_closes() {
    // len 6 | family 4 | version 1 | scene 301 | pane 41 | Launcher tag 9
    let launcher = Message::Input(Input { scene: 301, pane: 41, event: InputEvent::Launcher });
    let bytes = launcher.to_frame().unwrap();
    assert_eq!(hex(&bytes), "060401ad022909");
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)), Ok(Some(launcher.clone())));
    assert_eq!(common::input().last(), Some(&launcher), "new variants go after every existing one");
    // The golden bytes of the inputs before it are the ones version 1
    // shipped with.
    assert!(GOLDEN_INPUT.ends_with("0a0401ad02290801840764060401ad022909"));
    // The same frame with a tag after the last one.
    let unknown = Frame { family: 4, version: 1, body: &[0xad, 0x02, 0x29, 12] };
    let error = Message::decode_from_client(&unknown).unwrap_err();
    assert!(matches!(error, ClientError::Decode(DecodeError::Body(_))), "{error:?}");
    assert_eq!(error.close_code(), Some(close::PROTOCOL_ERROR));
    // A server never sends it.
    assert_eq!(Message::decode_from_server(&as_frame(&bytes)), Err(ServerError::NotFromServer));
}

/// The data paste came after the launcher input, as the variant after it:
/// every older input keeps its bytes. A server that does not know it cannot
/// decode the body and closes, so a client sends it only after the Welcome
/// granted `DATA_PASTE`.
#[test]
fn the_data_paste_input_follows_the_launcher_and_pieces_are_bounded() {
    // len 27 | family 4 | version 1 | scene 301 | pane 41 | PasteData tag 10 |
    // id 7 | "image/png" | how KEY 0 | size 300 | offset 256 | 4 bytes
    let piece = PasteData { id: 7, mime: "image/png".into(), how: PasteAs::KEY, size: 300, offset: 256, data: vec![1, 2, 3, 4] };
    let paste = Message::Input(Input { scene: 301, pane: 41, event: InputEvent::PasteData(piece) });
    let bytes = paste.to_frame().unwrap();
    assert_eq!(hex(&bytes), "1b0401ad02290a0709696d6167652f706e6700ac0280020401020304");
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)), Ok(Some(paste.clone())));
    assert_eq!(common::data_paste().first(), Some(&paste));
    // It is not among the inputs version 1 shipped with, whose bytes stay.
    assert!(common::input().iter().all(|message| !matches!(message, Message::Input(Input { event: InputEvent::PasteData(_), .. }))));
    // A server never sends it.
    assert_eq!(Message::decode_from_server(&as_frame(&bytes)), Err(ServerError::NotFromServer));
    // The largest piece, with the longest type and the largest numbers,
    // fits in a frame the server reads from a client.
    let largest = PasteData {
        id: u32::MAX,
        mime: "image/jpeg".into(),
        how: PasteAs::PATH,
        size: validate::MAX_PASTE as u32,
        offset: (validate::MAX_PASTE - validate::MAX_PASTE_PIECE) as u32,
        data: vec![0xff; validate::MAX_PASTE_PIECE],
    };
    let bytes = Message::Input(Input { scene: u64::MAX, pane: u64::MAX, event: InputEvent::PasteData(largest) }).to_frame().unwrap();
    let mut reader = FrameReader::with_max(validate::MAX_CLIENT_FRAME);
    let mut input = &bytes[..];
    let frame = reader.read(&mut input).unwrap().unwrap();
    assert!(matches!(Message::decode_from_client(&frame), Ok(Some(Message::Input(_)))));
}

#[test]
fn data_paste_limits() {
    let piece = |change: &dyn Fn(&mut PasteData)| {
        let mut piece = PasteData { id: 1, mime: "image/png".into(), how: PasteAs::KEY, size: 10, offset: 0, data: vec![0; 10] };
        change(&mut piece);
        check(InputEvent::PasteData(piece))
    };
    assert_eq!(piece(&|_| {}), Ok(()));
    for mime in validate::PASTE_TYPES {
        assert_eq!(piece(&|p| p.mime = (*mime).into()), Ok(()), "{mime}");
    }
    assert_eq!(piece(&|p| p.how = PasteAs::PATH), Ok(()));
    // An upload: a tar archive, and only as an upload.
    assert_eq!(PasteAs::UPLOAD, PasteAs(2));
    assert_eq!(piece(&|p| (p.mime, p.how) = (validate::UPLOAD_TYPE.into(), PasteAs::UPLOAD)), Ok(()));
    let whole = validate::MAX_PASTE as u32;
    let most = validate::MAX_PASTE_PIECE;
    assert_eq!(piece(&|p| (p.size, p.data) = (whole, vec![0; most])), Ok(()));
    assert_eq!(piece(&|p| (p.size, p.offset, p.data) = (whole, whole - most as u32, vec![0; most])), Ok(()));
    // The fatal ones: a client that keeps to the limits never sends them.
    let closes = |result: Result<(), ValidationError>| result.is_err_and(|error| !error.is_droppable());
    assert!(closes(piece(&|p| (p.size, p.data) = (whole, vec![0; most + 1]))));
    assert!(closes(piece(&|p| p.data.clear())));
    assert!(out_of_range(piece(&|p| p.size = 0), "paste size"));
    assert!(out_of_range(piece(&|p| p.size = whole + 1), "paste size"));
    assert!(out_of_range(piece(&|p| p.size = 9), "paste offset"));
    assert!(out_of_range(piece(&|p| p.offset = 1), "paste offset"));
    assert!(out_of_range(piece(&|p| (p.size, p.offset) = (u32::MAX, u32::MAX)), "paste size"));
    // A type or a way of pasting this server does not know: a newer client
    // sends it in good faith, so only that piece is dropped.
    for change in [
        &(|p: &mut PasteData| p.mime = "image/svg+xml".into()) as &dyn Fn(&mut PasteData),
        &|p| p.mime = "text/html".into(),
        &|p| p.mime = String::new(),
        &|p| p.how = PasteAs::UPLOAD,
        &|p| p.mime = validate::UPLOAD_TYPE.into(),
        &|p| (p.mime, p.how) = (validate::UPLOAD_TYPE.into(), PasteAs::PATH),
        &|p| p.how = PasteAs(3),
    ] {
        let result = piece(change);
        assert_eq!(result, Err(ValidationError::UnknownPaste));
        assert!(result.unwrap_err().is_droppable());
    }
    // A fatal failure wins over a droppable one.
    assert!(closes(piece(&|p| (p.mime, p.size) = ("image/svg+xml".into(), 0))));
    let bytes = input_frame(InputEvent::PasteData(PasteData { id: 1, mime: "image/bmp".into(), how: PasteAs::KEY, size: 1, offset: 0, data: vec![0] }));
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)).unwrap_err().close_code(), None);
    let bytes = input_frame(InputEvent::PasteData(PasteData { id: 1, mime: "image/png".into(), how: PasteAs::KEY, size: 1, offset: 0, data: Vec::new() }));
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)).unwrap_err().close_code(), Some(close::INVALID_INPUT));
}

#[test]
fn data_paste_has_a_capability_for_the_client_and_one_for_the_desktop() {
    assert_eq!(Capability::DATA_PASTE, Capability(11));
    assert_eq!(Capability::DATA_PASTE_DESKTOP, Capability(12));
    // A desktop supports only its own id: a `Hello` that an older relay
    // passed on with the client's id gets no grant from it.
    let desktop = [Capability::CLIPBOARD, Capability::RICH_SCENE, Capability::DATA_PASTE_DESKTOP];
    assert!(negotiate(&[Capability::RICH_SCENE, Capability::DATA_PASTE], &desktop).iter().all(|c| *c != Capability::DATA_PASTE));
    assert_eq!(negotiate(&[Capability::DATA_PASTE_DESKTOP], &desktop), vec![Capability::DATA_PASTE_DESKTOP]);
}

/// The recipe launch came after the data paste, as the variant after it:
/// every older input keeps its bytes. Only the host's relay takes it, so it
/// grants `LAUNCH_RECIPE` itself. An id not of a recipe id's form is
/// dropped, not closed on: the page takes ids from links.
#[test]
fn the_recipe_launch_follows_the_data_paste_and_a_bad_id_drops() {
    // len 15 | family 4 | version 1 | scene 301 | pane 41 | LaunchRecipe
    // tag 11 | "full-bot"
    let launch = Message::Input(Input { scene: 301, pane: 41, event: InputEvent::LaunchRecipe { recipe: "full-bot".into() } });
    let bytes = launch.to_frame().unwrap();
    assert_eq!(hex(&bytes), "0f0401ad02290b0866756c6c2d626f74");
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)), Ok(Some(launch.clone())));
    assert_eq!(common::launch_recipe().first(), Some(&launch));
    assert!(common::input().iter().all(|message| !matches!(message, Message::Input(Input { event: InputEvent::LaunchRecipe { .. }, .. }))));
    assert_eq!(Message::decode_from_server(&as_frame(&bytes)), Err(ServerError::NotFromServer));
    assert_eq!(Capability::LAUNCH_RECIPE, Capability(16));

    let id = |recipe: &str| check(InputEvent::LaunchRecipe { recipe: recipe.into() });
    for good in ["ab", "full-bot", "a1-b2", "x".repeat(validate::MAX_RECIPE_ID).as_str()] {
        assert_eq!(id(good), Ok(()), "{good}");
    }
    for bad in ["", "a", "Full-bot", "full_bot", "full bot", "../x", "x;rm", "bot\n", "é-bot", "x".repeat(validate::MAX_RECIPE_ID + 1).as_str()] {
        let result = id(bad);
        assert_eq!(result, Err(ValidationError::BadRecipeId), "{bad:?}");
        assert!(result.unwrap_err().is_droppable());
    }
    let bytes = input_frame(InputEvent::LaunchRecipe { recipe: "Bad".into() });
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)).unwrap_err().close_code(), None);
}

#[test]
fn host_confirms_go_only_from_server_to_client_and_answers_only_back() {
    let welcome = control().remove(1).to_frame().unwrap();
    let confirm = Message::Control(Control::HostConfirm(host_confirm())).to_frame().unwrap();
    let closed = Message::Control(Control::HostConfirmClosed(300)).to_frame().unwrap();
    let answer = Message::Control(Control::HostConfirmAnswer(HostConfirmAnswer { id: 300, action: 1 })).to_frame().unwrap();
    let mut client = ClientHandshake::new();
    client.receive(&as_frame(&welcome)).unwrap();
    assert_eq!(client.receive(&as_frame(&confirm)), Ok(Some(Message::Control(Control::HostConfirm(host_confirm())))));
    assert_eq!(client.receive(&as_frame(&closed)), Ok(Some(Message::Control(Control::HostConfirmClosed(300)))));
    assert_eq!(client.receive(&as_frame(&answer)), Err(ServerError::NotFromServer));

    let mut server = ServerHandshake::new();
    server.receive(&as_frame(&hello().to_frame().unwrap())).unwrap();
    assert_eq!(
        server.receive(&as_frame(&answer)),
        Ok(Some(Message::Control(Control::HostConfirmAnswer(HostConfirmAnswer { id: 300, action: 1 }))))
    );
    for bytes in [&confirm, &closed] {
        let error = server.receive(&as_frame(bytes)).unwrap_err();
        assert_eq!(error, ClientError::Invalid(ValidationError::NotFromClient));
        assert_eq!(error.close_code(), Some(close::PROTOCOL_ERROR));
    }
}

#[test]
fn host_confirm_limits() {
    let with = |change: &dyn Fn(&mut HostConfirm)| {
        let mut confirm = host_confirm();
        change(&mut confirm);
        confirm.is_consistent()
    };
    let action = |id, role| ConfirmAction { id, label: "Go".into(), role };
    assert!(with(&|_| {}));
    assert!(with(&|c| c.title = "é".repeat(120)));
    assert!(!with(&|c| c.title = "é".repeat(121)));
    assert!(!with(&|c| c.title = String::new()));
    assert!(!with(&|c| c.title = "two\nlines".into()));
    assert!(with(&|c| c.body = String::new()));
    assert!(with(&|c| c.body = vec!["x"; 16].join("\n")));
    assert!(!with(&|c| c.body = vec!["x"; 17].join("\n")));
    assert!(with(&|c| c.body = "x".repeat(2048)));
    assert!(!with(&|c| c.body = "x".repeat(2049)));
    assert!(!with(&|c| c.body = "tab\there".into()));
    assert!(!with(&|c| c.body = "escape\u{1b}[2J".into()));
    assert!(!with(&|c| c.actions.clear()));
    assert!(with(&|c| c.actions = (1..=4).map(|id| action(id, ConfirmRole::NORMAL)).collect()));
    assert!(!with(&|c| c.actions = (1..=5).map(|id| action(id, ConfirmRole::NORMAL)).collect()));
    assert!(!with(&|c| c.actions = vec![action(1, ConfirmRole::NORMAL), action(1, ConfirmRole::CANCEL)]));
    assert!(!with(&|c| c.actions = vec![action(1, ConfirmRole::DEFAULT), action(2, ConfirmRole::DEFAULT)]));
    assert!(!with(&|c| c.actions = vec![action(1, ConfirmRole::CANCEL), action(2, ConfirmRole::CANCEL)]));
    // A dangerous default takes the default's place: one of either.
    assert!(with(&|c| c.actions = vec![action(1, ConfirmRole::CANCEL), action(2, ConfirmRole::DANGER)]));
    assert!(!with(&|c| c.actions = vec![action(1, ConfirmRole::DANGER), action(2, ConfirmRole::DANGER)]));
    assert!(!with(&|c| c.actions = vec![action(1, ConfirmRole::DEFAULT), action(2, ConfirmRole::DANGER)]));
    // An unknown role is kept and counts as neither default nor cancel.
    assert!(with(&|c| c.actions = vec![action(1, ConfirmRole(9)), action(2, ConfirmRole(9))]));
    assert!(with(&|c| c.actions[0].label = "x".repeat(40)));
    assert!(!with(&|c| c.actions[0].label = "x".repeat(41)));
    assert!(!with(&|c| c.actions[0].label = String::new()));
    assert!(!with(&|c| c.actions[0].label = "a\rb".into()));
    // More than four actions do not even decode, so a claimed count never
    // sizes the decoder's list.
    let mut five = host_confirm();
    five.actions = (1..=5).map(|id| action(id, ConfirmRole::NORMAL)).collect();
    let frame = Message::Control(Control::HostConfirm(five)).to_frame().unwrap();
    assert!(matches!(Message::decode(&as_frame(&frame)), Err(DecodeError::Body(_))));
}

fn recipes_answer() -> zydra_proto::control::RecipesAnswer {
    use zydra_proto::control::{InstalledRecipe, RecipesAnswer};
    use zydra_proto::input::RecipeVerb;
    RecipesAnswer {
        serial: 7,
        verb: RecipeVerb::LOGS,
        recipe: "full-bot".into(),
        ok: true,
        message: String::new(),
        installed: Some(vec![InstalledRecipe { id: "full-bot".into(), state: "running".into(), health: String::new(), approved: true }]),
        lines: vec!["started".into()],
    }
}

/// Recipe management (capability 19): the ask is the input family's
/// variant 13 and drops when it does not fit its verb; the answer is the
/// control family's variant 11, server to client only, with bounded lists.
#[test]
fn recipe_management_asks_go_to_the_server_and_answers_back_bounded() {
    use zydra_proto::control::{InstalledRecipe, MAX_INSTALLED_RECIPES, MAX_RECIPE_LOG_LINES};
    use zydra_proto::input::{RecipeAsk, RecipeVerb};
    assert_eq!(Capability::RECIPE_MANAGE, Capability(19));
    // len 17 | family 4 | version 1 | scene 301 | pane 41 | Recipes tag 13 |
    // serial 7 | verb STOP 1 | "full-bot"
    let ask = Message::Input(Input { scene: 301, pane: 41, event: InputEvent::Recipes(RecipeAsk { serial: 7, verb: RecipeVerb::STOP, recipe: "full-bot".into() }) });
    let bytes = ask.to_frame().unwrap();
    assert_eq!(hex(&bytes), "110401ad02290d07010866756c6c2d626f74");
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)), Ok(Some(ask)));
    let asked = |verb, recipe: &str| check(InputEvent::Recipes(RecipeAsk { serial: 1, verb, recipe: recipe.into() }));
    assert_eq!(asked(RecipeVerb::LIST, ""), Ok(()));
    assert_eq!(asked(RecipeVerb::REMOVE, "full-bot"), Ok(()));
    for (verb, recipe) in [(RecipeVerb::LIST, "full-bot"), (RecipeVerb::LOGS, ""), (RecipeVerb::RESTART, "../x"), (RecipeVerb(5), "full-bot")] {
        let refused = asked(verb, recipe).unwrap_err();
        assert!(refused.is_droppable(), "{verb:?} {recipe:?}: {refused}");
    }

    let answer = Message::Control(Control::Recipes(recipes_answer())).to_frame().unwrap();
    let mut client = ClientHandshake::new();
    client.receive(&as_frame(&control().remove(1).to_frame().unwrap())).unwrap();
    assert_eq!(client.receive(&as_frame(&answer)), Ok(Some(Message::Control(Control::Recipes(recipes_answer())))));
    let mut server = ServerHandshake::new();
    server.receive(&as_frame(&hello().to_frame().unwrap())).unwrap();
    let error = server.receive(&as_frame(&answer)).unwrap_err();
    assert_eq!(error.close_code(), Some(close::PROTOCOL_ERROR));

    let with = |change: &dyn Fn(&mut zydra_proto::control::RecipesAnswer)| {
        let mut answer = recipes_answer();
        change(&mut answer);
        answer.is_consistent()
    };
    assert!(with(&|_| {}));
    assert!(with(&|a| a.installed = None));
    assert!(with(&|a| a.message = "é".repeat(200)));
    assert!(!with(&|a| a.message = "é".repeat(201)));
    assert!(!with(&|a| a.message = "two\nlines".into()));
    assert!(!with(&|a| a.installed.as_mut().unwrap()[0].id = "Bad".into()));
    assert!(!with(&|a| a.installed.as_mut().unwrap()[0].state = "x".repeat(41)));
    assert!(!with(&|a| a.lines[0] = "x".repeat(161)));
    assert!(!with(&|a| a.lines[0] = "escape\u{1b}[2J".into()));
    // Longer lists do not even decode.
    let entry = InstalledRecipe { id: "full-bot".into(), state: "running".into(), health: String::new(), approved: false };
    let mut long = recipes_answer();
    long.installed = Some(vec![entry; MAX_INSTALLED_RECIPES + 1]);
    let frame = Message::Control(Control::Recipes(long)).to_frame().unwrap();
    assert!(matches!(Message::decode(&as_frame(&frame)), Err(DecodeError::Body(_))));
    let mut long = recipes_answer();
    long.lines = vec!["x".into(); MAX_RECIPE_LOG_LINES + 1];
    let frame = Message::Control(Control::Recipes(long)).to_frame().unwrap();
    assert!(matches!(Message::decode(&as_frame(&frame)), Err(DecodeError::Body(_))));
}

fn work_answer() -> zydra_proto::control::RecipeWorkAnswer {
    use zydra_proto::control::{ApprovalPart, ApprovalView, CheckItem, CommunityItem, InputField, MyRecipe, PortItem, RecipeWorkAnswer, TemplateItem};
    use zydra_proto::input::WorkVerb;
    RecipeWorkAnswer {
        mine: Some(vec![MyRecipe {
            recipe: "mine/paper-mc".into(),
            name: "Paper".into(),
            version: "1.2".into(),
            source: "mine".into(),
            state: "running".into(),
            health: "healthy".into(),
            approved: true,
            origin: "community/ann-paper-mc".into(),
            author: "ann".into(),
            published: String::new(),
            ports: vec![PortItem { name: "game".into(), port: 25565, protocol: "tcp".into(), publish: "game".into() }],
        }]),
        templates: vec![TemplateItem { name: "web".into(), title: "A website".into() }],
        community: vec![CommunityItem { slug: "ann-paper-mc".into(), author: "ann".into(), name: "Paper".into(), summary: "A Minecraft server.".into(), version: "1".into() }],
        approval: Some(ApprovalView { sections: vec![ApprovalPart { title: "Source".into(), lines: vec!["Your recipe".into()] }] }),
        checks: vec![CheckItem { name: "Packages".into(), ok: true, detail: String::new() }],
        text: "zydra-recipe: 2\nid: paper-mc\n\tname: Paper\n".into(),
        inputs: vec![InputField {
            id: "motd".into(),
            label: "Message of the day".into(),
            kind: "choice".into(),
            value: "hi".into(),
            choices: vec!["hi".into(), "yo".into()],
            min: None,
            max: Some(9),
            help: String::new(),
        }],
        ..RecipeWorkAnswer::new(9, WorkVerb::SHOW, "mine/paper-mc".into(), true, String::new())
    }
}

/// Recipe work (capabilities 22 and 23): the ask is the input family's
/// variant 14 and drops when its recipe or text does not fit its verb; the
/// answer is the control family's variant 12, server to client only, with
/// bounded lists at every level.
#[test]
fn recipe_work_asks_go_to_the_server_and_answers_back_bounded() {
    use zydra_proto::control::{MAX_APPROVAL_LINES, MAX_COMMUNITY_ITEMS, MAX_INPUT_CHOICES, MAX_RECIPE_PORTS, MAX_WORK_INPUTS};
    use zydra_proto::input::{RecipeWork, WorkVerb};
    assert_eq!((Capability::RECIPE_AUTHOR, Capability::RECIPE_COMMUNITY), (Capability(22), Capability(23)));
    // len 20 | family 4 | version 1 | scene 301 | pane 41 | RecipeWork tag
    // 14 | serial 7 | verb SHOW 4 | "mine/paper" | text ""
    let ask = Message::Input(Input {
        scene: 301,
        pane: 41,
        event: InputEvent::RecipeWork(RecipeWork { serial: 7, verb: WorkVerb::SHOW, recipe: "mine/paper".into(), text: String::new() }),
    });
    let bytes = ask.to_frame().unwrap();
    assert_eq!(hex(&bytes), "140401ad02290e07040a6d696e652f706170657200");
    assert_eq!(Message::decode_from_client(&as_frame(&bytes)), Ok(Some(ask)));
    assert_eq!(Message::decode_from_server(&as_frame(&bytes)), Err(ServerError::NotFromServer));

    let work = |verb, recipe: &str, text: &str| check(InputEvent::RecipeWork(RecipeWork { serial: 1, verb, recipe: recipe.into(), text: text.into() }));
    let yaml = "zydra-recipe: 2\nid: x\n";
    for (verb, recipe, text) in [
        (WorkVerb::MINE_LIST, "", ""),
        (WorkVerb::TEMPLATES, "", ""),
        (WorkVerb::NEW, "mine/paper", r#"{"template":"web"}"#),
        (WorkVerb::SAVE, "mine/paper", yaml),
        (WorkVerb::SHOW, "paper-mc", ""),
        (WorkVerb::SHOW, "community/ann-paper", ""),
        (WorkVerb::TEST, "mine/paper", ""),
        (WorkVerb::INSTALL, "", "https://example.com/paper/zydra-recipe.yaml"),
        (WorkVerb::INSTALL, "", "community/ann-paper"),
        (WorkVerb::CONFIG, "paper-mc", r#"{"motd":"hi"}"#),
        (WorkVerb::UPGRADE, "mine/paper", ""),
        (WorkVerb::REMOVE, "mine/paper", "keep"),
        (WorkVerb::REMOVE, "paper-mc", "delete"),
        (WorkVerb::EDIT, "mine/paper", ""),
        (WorkVerb::PUBLISH, "mine/paper", ""),
        (WorkVerb::UNPUBLISH, "community/ann-paper", ""),
        (WorkVerb::COMMUNITY_LIST, "", ""),
        (WorkVerb::COMMUNITY_LIST, "", "minecraft server"),
        (WorkVerb::COMMUNITY_SHOW, "community/ann-paper", ""),
        (WorkVerb::REPORT, "community/ann-paper", "It mines coins."),
    ] {
        assert_eq!(work(verb, recipe, text), Ok(()), "{verb:?} {recipe:?} {text:?}");
    }
    let long = "x".repeat(validate::MAX_WORK_TEXT + 1);
    for (verb, recipe, text) in [
        (WorkVerb(16), "", ""),
        (WorkVerb::MINE_LIST, "mine/paper", ""),
        (WorkVerb::TEMPLATES, "", "web"),
        (WorkVerb::NEW, "paper-mc", r#"{"template":"web"}"#),
        (WorkVerb::NEW, "mine/paper", ""),
        (WorkVerb::SAVE, "community/ann-paper", yaml),
        (WorkVerb::SAVE, "mine/paper", &long),
        (WorkVerb::SHOW, "mine/Paper", ""),
        (WorkVerb::SHOW, "mine/../x", ""),
        (WorkVerb::SHOW, "theirs/paper", ""),
        (WorkVerb::SHOW, "paper-mc", "extra"),
        (WorkVerb::INSTALL, "mine/paper", "https://example.com/x.yaml"),
        (WorkVerb::INSTALL, "", ""),
        (WorkVerb::INSTALL, "", "https://example.com/\nx"),
        (WorkVerb::CONFIG, "community/ann-paper", "{}"),
        (WorkVerb::REMOVE, "mine/paper", "maybe"),
        (WorkVerb::REMOVE, "community/ann-paper", "keep"),
        (WorkVerb::EDIT, "paper-mc", ""),
        (WorkVerb::PUBLISH, "community/ann-paper", ""),
        (WorkVerb::UNPUBLISH, "mine/paper", ""),
        (WorkVerb::COMMUNITY_LIST, "", "two\nlines"),
        (WorkVerb::COMMUNITY_SHOW, "community/a", ""),
        (WorkVerb::REPORT, "community/ann-paper", ""),
    ] {
        let refused = work(verb, recipe, text).unwrap_err();
        assert_eq!(refused, ValidationError::BadRecipeWork, "{verb:?} {recipe:?}");
        assert!(refused.is_droppable());
    }
    assert!(WorkVerb::REPORT.is_community() && !WorkVerb::SHOW.is_community());
    // A launch names a catalog id or one of the person's own; a community
    // recipe is installed first.
    let launch = |recipe: &str| check(InputEvent::LaunchRecipe { recipe: recipe.into() });
    assert_eq!(launch("mine/paper"), Ok(()));
    assert_eq!(launch("community/ann-paper"), Err(ValidationError::BadRecipeId));
    assert_eq!(launch("mine/"), Err(ValidationError::BadRecipeId));

    let answer = Message::Control(Control::RecipeWork(work_answer())).to_frame().unwrap();
    let mut client = ClientHandshake::new();
    client.receive(&as_frame(&control().remove(1).to_frame().unwrap())).unwrap();
    assert_eq!(client.receive(&as_frame(&answer)), Ok(Some(Message::Control(Control::RecipeWork(work_answer())))));
    let mut server = ServerHandshake::new();
    server.receive(&as_frame(&hello().to_frame().unwrap())).unwrap();
    assert_eq!(server.receive(&as_frame(&answer)).unwrap_err().close_code(), Some(close::PROTOCOL_ERROR));

    let with = |change: &dyn Fn(&mut zydra_proto::control::RecipeWorkAnswer)| {
        let mut answer = work_answer();
        change(&mut answer);
        answer.is_consistent()
    };
    assert!(with(&|_| {}));
    assert!(with(&|a| a.mine = None));
    assert!(!with(&|a| a.message = "two\nlines".into()));
    assert!(!with(&|a| a.recipe = "mine/Bad".into()));
    assert!(!with(&|a| a.mine.as_mut().unwrap()[0].recipe = "community/ann-paper".into()));
    assert!(!with(&|a| a.mine.as_mut().unwrap()[0].origin = "mine/x".into()));
    assert!(!with(&|a| a.mine.as_mut().unwrap()[0].ports[0].publish = "x".repeat(41)));
    assert!(!with(&|a| a.community[0].slug = "Bad slug".into()));
    assert!(!with(&|a| a.approval.as_mut().unwrap().sections[0].lines[0] = "\u{1b}[2J".into()));
    assert!(!with(&|a| a.approval.as_mut().unwrap().sections[0].lines[0] = "x".repeat(201)));
    assert!(!with(&|a| a.checks[0].detail = "x".repeat(201)));
    assert!(!with(&|a| a.inputs[0].choices[0] = "a\u{85}b".into()));
    assert!(!with(&|a| a.text = "bell\u{7}".into()));
    assert!(!with(&|a| a.text = "x".repeat(zydra_proto::control::MAX_WORK_ANSWER_TEXT + 1)));
    // Longer lists do not even decode, at any level.
    let refused = |change: &dyn Fn(&mut zydra_proto::control::RecipeWorkAnswer)| {
        let mut answer = work_answer();
        change(&mut answer);
        let frame = Message::Control(Control::RecipeWork(answer)).to_frame().unwrap();
        matches!(Message::decode(&as_frame(&frame)), Err(DecodeError::Body(_)))
    };
    assert!(refused(&|a| a.community = vec![a.community[0].clone(); MAX_COMMUNITY_ITEMS + 1]));
    assert!(refused(&|a| a.inputs = vec![a.inputs[0].clone(); MAX_WORK_INPUTS + 1]));
    assert!(refused(&|a| a.inputs[0].choices = vec![String::new(); MAX_INPUT_CHOICES + 1]));
    assert!(refused(&|a| a.mine.as_mut().unwrap()[0].ports = vec![a.mine.as_ref().unwrap()[0].ports[0].clone(); MAX_RECIPE_PORTS + 1]));
    assert!(refused(&|a| a.approval.as_mut().unwrap().sections[0].lines = vec![String::new(); MAX_APPROVAL_LINES + 1]));
    assert!(!refused(&|a| a.community = vec![a.community[0].clone(); MAX_COMMUNITY_ITEMS]));
}

#[test]
fn host_confirm_is_its_own_capability() {
    assert_eq!(Capability::HOST_CONFIRM, Capability(8));
    let supported = [Capability::CLIPBOARD, Capability::HOST_CONFIRM];
    assert_eq!(negotiate(&[Capability::HOST_CONFIRM], &supported), vec![Capability::HOST_CONFIRM]);
    assert!(negotiate(&[Capability::CLIPBOARD], &supported).iter().all(|c| *c != Capability::HOST_CONFIRM));
}

#[test]
fn rich_scene_is_its_own_capability() {
    assert_eq!(Capability::RICH_SCENE, Capability(9));
    let supported = [Capability::DEFLATE, Capability::RICH_SCENE];
    assert_eq!(negotiate(&[Capability::RICH_SCENE], &supported), vec![Capability::RICH_SCENE]);
    assert!(negotiate(&[Capability::DEFLATE, Capability::HOST_CONFIRM], &supported).iter().all(|c| *c != Capability::RICH_SCENE));
}

/// The timeline's symbols follow the globe; the numbers are wire contract.
#[test]
fn the_timeline_symbols_follow_the_globe() {
    use zydra_proto::scene::{Graphic, Symbol};
    let numbers = [Symbol::PLAY, Symbol::PAUSE, Symbol::PREVIOUS, Symbol::NEXT, Symbol::BRANCH, Symbol::BACK, Symbol::HISTORY];
    assert_eq!(numbers.map(|symbol| symbol.0), [13, 14, 15, 16, 17, 18, 19]);
    assert_eq!(Symbol::GLOBE.0 + 1, Symbol::PLAY.0);
    // An icon of a symbol a client does not know still decodes: it draws
    // the row's text substitute.
    for symbol in numbers.into_iter().chain([Symbol(400)]) {
        let bytes = postcard::to_allocvec(&Graphic::Icon { symbol }).unwrap();
        assert_eq!(postcard::from_bytes::<Graphic>(&bytes).unwrap(), Graphic::Icon { symbol });
    }
}

#[test]
fn hand_checked_rich_frames() {
    // len 92 | family 1 | version 1 | RichSnapshot tag 2 | a default scene:
    // revision, the screen's 4 sizes, 4 colours and 16 palette colours of
    // 3 bytes, then 0 accents, 0 workspaces, active 0, 0 windows, no focus,
    // 0 panels, pointer 0, 0 notifications | 0 details | 0 images | camera
    // x 1 (zigzag 2), y -1 (zigzag 1) | no strip | no overview | reduced
    // motion | mode Past 1: branch 3, time 300, playing | 2 phone windows:
    // 7, 300
    let snapshot = RichSnapshot {
        scene: SceneSnapshot::default(),
        rich: Rich {
            camera: Camera { x: 1, y: -1 },
            reduced_motion: true,
            mode: Mode::Past(Past { branch: 3, time: 300, playing: true }),
            phone_windows: vec![7, 300],
            ..Rich::default()
        },
    };
    let expected = ["5c010102", &"00".repeat(73), "00000201000001", "0103ac0201", "0207ac02"].concat();
    assert_eq!(hex(&Message::Scene(Scene::RichSnapshot(snapshot)).to_frame().unwrap()), expected);

    // len 51 | family 1 | version 1 | Delta tag 1 | revision 2 | 11 ops
    let delta = SceneDelta {
        revision: 2,
        ops: vec![
            SceneOp::Motion(Motion::Snap),
            SceneOp::PanelDetail(PanelDetail {
                panel: 4,
                roles: vec![TargetRole { action: 1, role: Role::ROW }],
                base: [9, 8, 7, 255],
                ..PanelDetail::default()
            }),
            SceneOp::Image(Image { id: 5, width: 1, height: 1, rgba: vec![1, 2, 3, 4] }),
            SceneOp::Camera(Camera { x: -3, y: 80 }),
            SceneOp::Strip(None),
            SceneOp::Overview(Some(Overview { selected: Some(2) })),
            SceneOp::ReducedMotion(true),
            SceneOp::Bounce(Edge::Bottom),
            SceneOp::Mode(Mode::Past(Past { branch: 1, time: 2, playing: false })),
            SceneOp::Mode(Mode::Live),
            SceneOp::PhoneWindows(vec![5]),
        ],
    };
    let expected = concat!(
        "33010101020b",
        // Motion tag 22 | Snap 1
        "1601",
        // PanelDetail tag 16 | panel 4 | 0 graphics | 0 decorations |
        // 1 role: action 1 | ROW 7 | base 9, 8, 7, 255
        "10040000010107090807ff",
        // Image tag 17 | id 5 | 1 by 1 | 4 bytes
        "110501010401020304",
        // Camera tag 18 | x -3 (zigzag 5) | y 80 (zigzag 160)
        "1205a001",
        // Strip tag 19 | None
        "1300",
        // Overview tag 20 | Some | selected Some 2
        "14010102",
        // ReducedMotion tag 21 | true
        "1501",
        // Bounce tag 23 | Bottom 3
        "1703",
        // Mode tag 24 | Past 1 | branch 1 | time 2 | not playing
        "1801010200",
        // Mode tag 24 | Live 0
        "1800",
        // PhoneWindows tag 25 | 1 handle: 5
        "190105",
    );
    assert_eq!(hex(&Message::Scene(Scene::Delta(delta)).to_frame().unwrap()), expected);
}

/// A scene snapshot and a delta holding every op a client without
/// `RICH_SCENE` gets.
fn plain_scene() -> [Message; 2] {
    let bold = Style { fg: Color::Indexed(3), bg: Color::Rgb([10, 20, 30]), attrs: attrs::BOLD };
    let bar = Panel {
        id: 1,
        kind: PanelKind::STATUS_BAR,
        rect: Rect { left: 0, top: 39, width: 120, height: 1 },
        rows: vec![row(vec![run(bold, "zydra"), run(PLAIN, " 12:00")])],
        targets: vec![HitTarget { rect: Rect { left: 0, top: 0, width: 5, height: 1 }, action: 7 }],
        selected: None,
        caret: None,
        glass: false,
    };
    let launcher = Panel {
        id: 300,
        kind: PanelKind::LAUNCHER,
        rect: Rect { left: 30, top: 8, width: 60, height: 12 },
        rows: vec![row(vec![run(PLAIN, "> term")]), Row { runs: vec![run(bold, "Terminal")], wrapped: true }],
        targets: vec![
            HitTarget { rect: Rect { left: 1, top: 1, width: 58, height: 1 }, action: 1 },
            HitTarget { rect: Rect { left: 1, top: 2, width: 58, height: 1 }, action: 200 },
        ],
        selected: Some(200),
        caret: Some(CellPoint { row: 0, col: 6 }),
        glass: true,
    };
    let framed = Place {
        rect: Rect { left: -20, top: 1, width: 58, height: 36 },
        workspace: 1,
        column: 2,
        stack: 1,
        chrome: Some(Chrome { tile: Rect { left: -21, top: 0, width: 60, height: 38 }, corners: 5, separator: true, accent: 1 }),
    };
    let bare = Place { rect: Rect { left: 40, top: 0, width: 80, height: 39 }, workspace: 0, column: 0, stack: 0, chrome: None };
    let window = |handle: u32, app: &str, title: &str, place: Place, flags: u32, content: Content| Window {
        handle,
        id: format!("window-{handle}"),
        app: app.into(),
        title: title.into(),
        place,
        flags,
        content,
    };
    let theme = |shade: u8| Theme {
        foreground: [shade, 201, 202],
        background: [shade, 11, 12],
        cursor: [shade, 254, 253],
        selection: [shade, 61, 62],
        palette: core::array::from_fn(|index| [shade, index as u8, 255 - index as u8]),
        accents: vec![[shade, 1, 2], [shade, 3, 4], [shade, 5, 6]],
    };
    let note = |id: u64, window: Option<u32>| Notification {
        id,
        window,
        app: "make".into(),
        title: "Done".into(),
        body: "2 warnings".into(),
    };
    let snapshot = SceneSnapshot {
        revision: 70_000,
        screen: Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 },
        theme: theme(7),
        workspaces: vec![Workspace { name: "code".into(), accent: 0 }, Workspace { name: "web".into(), accent: 2 }],
        active_workspace: 1,
        windows: vec![
            window(1, "terminal", "fish", framed, 0, Content::Cells { pane: 400 }),
            window(2, "browser", "Zydra", bare, 2, Content::Pixels),
            window(3, "files", "", bare, 1, Content::Empty),
        ],
        focus: Some(2),
        panels: vec![bar.clone(), launcher.clone()],
        pointer: PointerShape::GRAB,
        notifications: vec![note(5, Some(1)), note(6, None)],
    };
    let delta = SceneDelta {
        revision: 70_001,
        ops: vec![
            SceneOp::Screen(Screen { cols: 90, rows: 30, cell_width: 0, cell_height: 0 }),
            SceneOp::Theme(theme(9)),
            SceneOp::Workspaces { workspaces: vec![Workspace { name: "one".into(), accent: 1 }], active: 0 },
            SceneOp::Window(window(4, "terminal", "htop", framed, 3, Content::Cells { pane: 401 })),
            SceneOp::RemoveWindow(300),
            SceneOp::Title { window: 2, title: "Zydra docs".into() },
            SceneOp::Place { window: 1, place: bare },
            SceneOp::ZOrder(vec![4, 2, 1, 300]),
            SceneOp::Focus(Some(4)),
            SceneOp::Panel(launcher),
            SceneOp::RemovePanel(300),
            SceneOp::PanelRows { panel: 1, first: 0, rows: vec![row(vec![run(bold, "zydra"), run(PLAIN, " 12:01")])] },
            SceneOp::PanelSelect { panel: 300, selected: Some(1) },
            SceneOp::Pointer(PointerShape::HIDDEN),
            SceneOp::Notify(note(70_000, Some(4))),
            SceneOp::Dismiss(5),
            SceneOp::Focus(None),
            SceneOp::PanelSelect { panel: 1, selected: None },
            SceneOp::Panel(bar),
        ],
    };
    [Message::Scene(Scene::Snapshot(snapshot)), Message::Scene(Scene::Delta(delta))]
}

// The two strings below are what the code before the rich scene (commit
// c290cabf) encoded for `plain_scene()`. A client that does not advertise
// `RICH_SCENE` gets only these messages, so its bytes are the same as
// before: these strings never change.
const BASE_PLAIN_SNAPSHOT: &str = concat!(
    "e402010100f0a20478280a1407c9ca070b0c07fefd073d3e0700ff0701fe0702fd0703fc0704fb0705fa0706f90707f8070",
    "8f70709f6070af5070bf4070cf3070df2070ef1070ff0030701020703040705060204636f64650003776562020103010877",
    "696e646f772d31087465726d696e616c046669736827023a240102010129003c2605010100019003020877696e646f772d3",
    "20762726f77736572055a7964726150005027000000000202030877696e646f772d330566696c6573005000502700000000",
    "01000102020101004e780101020103020a141e01057a796472610500000000062031323a303006000001000005010700000",
    "0ac02033c103c0c0201000000063e207465726d060000010103020a141e01085465726d696e616c0800010202023a010102",
    "043a01c80101c801010006010302050101046d616b6504446f6e650a32207761726e696e67730600046d616b6504446f6e6",
    "50a32207761726e696e6773",
);
const BASE_PLAIN_DELTA: &str = concat!(
    "e402010101f1a20413005a1e00000109c9ca090b0c09fefd093d3e0900ff0901fe0902fd0903fc0904fb0905fa0906f9090",
    "7f80908f70909f6090af5090bf4090cf3090df2090ef1090ff0030901020903040905060201036f6e65010003040877696e",
    "646f772d34087465726d696e616c0468746f7027023a240102010129003c260501010301910304ac0205020a5a796472612",
    "0646f6373060150005027000000000704040201ac0208010409ac02033c103c0c0201000000063e207465726d0600000101",
    "03020a141e01085465726d696e616c0800010202023a010102043a01c80101c801010006010aac020b010001020103020a1",
    "41e01057a796472610500000000062031323a30310600000cac0201010d0a0ef0a2040104046d616b6504446f6e650a3220",
    "7761726e696e67730f0508000c0100090101004e780101020103020a141e01057a796472610500000000062031323a30300",
    "60000010000050107000000",
);

#[test]
fn a_client_without_rich_scene_gets_the_bytes_of_before() {
    let [snapshot, delta] = plain_scene();
    assert_eq!(hex(&snapshot.to_frame().unwrap()), BASE_PLAIN_SNAPSHOT);
    assert_eq!(hex(&delta.to_frame().unwrap()), BASE_PLAIN_DELTA);
    // And they read back as the same messages.
    let stream = [snapshot.to_frame().unwrap(), delta.to_frame().unwrap()].concat();
    assert_eq!(read_all(&[&stream]), vec![Some(snapshot), Some(delta)]);
}

/// The frame in `bytes`, which hold exactly one.
fn as_frame(bytes: &[u8]) -> Frame<'_> {
    let header = bytes.iter().position(|byte| byte & 0x80 == 0).unwrap() + 1;
    Frame { family: bytes[header], version: bytes[header + 1], body: &bytes[header + 2..] }
}

#[test]
fn frame_size_counts_every_byte_on_the_wire() {
    for message in all() {
        let bytes = message.to_frame().unwrap();
        assert_eq!(as_frame(&bytes).size(), bytes.len());
    }
    // Around the one-byte and two-byte varint boundaries.
    for body in [0, 125, 126, 127, 16_381, 16_382] {
        let mut bytes = Vec::new();
        encode_frame(1, 1, &vec![0; body], &mut bytes).unwrap();
        assert_eq!(as_frame(&bytes).size(), bytes.len(), "body {body}");
    }
}

fn stream_with_unknown_frames() -> (Vec<u8>, Vec<Option<Message>>) {
    let mut stream = Vec::new();
    let mut expected = Vec::new();
    for (index, message) in all().into_iter().enumerate() {
        message.encode(&mut stream).unwrap();
        expected.push(Some(message));
        match index {
            // A family from a newer peer, a newer version of the clipboard
            // family and of the control family: all skipped by length.
            2 => encode_frame(9, 1, b"future", &mut stream).unwrap(),
            5 => encode_frame(zydra_proto::CLIPBOARD_FAMILY, 2, &[1, 2, 3], &mut stream).unwrap(),
            8 => encode_frame(0, 2, &[0xff; 300], &mut stream).unwrap(),
            _ => continue,
        }
        expected.push(None);
    }
    (stream, expected)
}

#[test]
fn frames_split_at_every_offset_decode_the_same() {
    let (stream, expected) = stream_with_unknown_frames();
    for split in 0..=stream.len() {
        let (a, b) = stream.split_at(split);
        assert_eq!(read_all(&[a, b]), expected, "split at {split}");
    }
    let bytes: Vec<&[u8]> = stream.chunks(1).collect();
    assert_eq!(read_all(&bytes), expected);
    let packets: Vec<&[u8]> = stream.chunks(7).collect();
    assert_eq!(read_all(&packets), expected);
}

#[test]
fn reader_holds_only_the_unfinished_frame() {
    let first = Message::Control(Control::Ping(1)).to_frame().unwrap();
    let second = Message::Control(Control::Ping(2)).to_frame().unwrap();
    let stream = [first.clone(), second].concat();
    let mut reader = FrameReader::new();
    let mut input = &stream[..first.len() + 2];
    assert!(reader.read(&mut input).unwrap().is_some());
    assert!(reader.read(&mut input).unwrap().is_none());
    // The second frame's length byte is parsed, one more byte waits.
    assert_eq!(reader.buffered(), 1);
    let mut rest = &stream[first.len() + 2..];
    let frame = reader.read(&mut rest).unwrap().unwrap();
    assert_eq!(Message::decode(&frame).unwrap(), Some(Message::Control(Control::Ping(2))));
}

#[test]
fn oversized_frame_fails_before_its_body_is_buffered() {
    let mut header = Vec::new();
    put_varint(&mut header, 101);
    let stream = [header, vec![0; 101]].concat();
    let mut reader = FrameReader::with_max(100);
    let mut input = &stream[..];
    assert_eq!(reader.read(&mut input), Err(FrameError::TooLarge { len: 101, max: 100 }));
    assert_eq!(reader.buffered(), 0);
    // Only the length was consumed, and the reader stays failed.
    assert_eq!(input.len(), 101);
    assert_eq!(reader.read(&mut input), Err(FrameError::TooLarge { len: 101, max: 100 }));

    // The default reader refuses one byte over 4 MiB from the varint alone.
    let mut header = Vec::new();
    put_varint(&mut header, MAX_FRAME as u32 + 1);
    let mut reader = FrameReader::new();
    let mut input = &header[..];
    assert!(matches!(reader.read(&mut input), Err(FrameError::TooLarge { .. })));
    assert_eq!(reader.buffered(), 0);
}

#[test]
fn malformed_lengths_fail() {
    for stream in [&[0x00][..], &[0x01, 0x00], &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80]] {
        let mut input = stream;
        assert_eq!(FrameReader::new().read(&mut input), Err(FrameError::Malformed), "{stream:?}");
    }
}

#[test]
fn a_frame_over_the_maximum_is_not_encoded() {
    let damage = Damage {
        window: 1,
        width: 4096,
        height: 4096,
        rect: PixelRect { x: 0, y: 0, width: 4096, height: 4096 },
        format: TileFormat::Png,
        data: vec![0; MAX_FRAME],
        ..Damage::default()
    };
    let mut out = vec![7];
    let result = Message::Tile(Tile::Damage(damage)).encode(&mut out);
    assert!(matches!(result, Err(EncodeError::TooLarge(FrameError::TooLarge { .. }))));
    assert_eq!(out, vec![7]);
    assert!(encode_frame(1, 1, &vec![0; MAX_FRAME - 1], &mut out).is_err());
    assert!(encode_frame(1, 1, &vec![0; MAX_FRAME - 2], &mut out).is_ok());
}

#[test]
fn bodies_with_trailing_bytes_are_refused() {
    let frame = Frame { family: 0, version: 1, body: &[2, 5, 0] };
    assert_eq!(Message::decode(&frame), Err(DecodeError::TrailingBytes(1)));
}

#[test]
fn negotiation_keeps_shared_capabilities_once_in_client_order() {
    let offered = [Capability::DEFLATE, Capability(900), Capability::DEFLATE, Capability::TILE_RGBA];
    let supported = [Capability::TILE_RGBA, Capability::DEFLATE, Capability::VIDEO_H264];
    assert_eq!(negotiate(&offered, &supported), vec![Capability::DEFLATE, Capability::TILE_RGBA]);
}

#[test]
fn client_samples_validate_and_server_messages_are_refused() {
    for message in [control(), input()].concat() {
        let expected = match &message {
            Message::Control(Control::Welcome(_) | Control::HostConfirm(_) | Control::HostConfirmClosed(_)) => {
                Err(ValidationError::NotFromClient)
            }
            _ => Ok(()),
        };
        assert_eq!(message.validate_from_client(), expected, "{message:?}");
    }
    for message in [scene(), rich_scene(), pane(), tile(), clipboard()].concat() {
        assert_eq!(message.validate_from_client(), Err(ValidationError::NotFromClient));
    }
}

#[test]
fn server_families_from_a_client_are_refused_without_decoding() {
    // A scene frame whose body would not even decode.
    let frame = Frame { family: 1, version: 1, body: &[0xff; 8] };
    assert_eq!(Message::decode_from_client(&frame), Err(ClientError::Invalid(ValidationError::NotFromClient)));
    assert_eq!(Message::decode_from_client(&frame).unwrap_err().close_code(), Some(close::PROTOCOL_ERROR));
    let frame = Frame { family: 9, version: 1, body: &[] };
    assert_eq!(Message::decode_from_client(&frame), Ok(None));
    let ping = Message::Control(Control::Ping(3)).to_frame().unwrap();
    assert_eq!(Message::decode_from_client(&as_frame(&ping)), Ok(Some(Message::Control(Control::Ping(3)))));
    let invalid = input_frame(InputEvent::Text { text: String::new(), paste: false });
    let frame = as_frame(&invalid);
    assert_eq!(Message::decode_from_client(&frame), Err(ClientError::Invalid(ValidationError::Empty { field: "text" })));
    assert_eq!(Message::decode_from_client(&frame).unwrap_err().close_code(), Some(close::INVALID_INPUT));
    let undecodable = Frame { family: 4, version: 1, body: &[0xff] };
    assert_eq!(Message::decode_from_client(&undecodable).unwrap_err().close_code(), Some(close::PROTOCOL_ERROR));
    // A clipboard frame from a client, of any version, decodable or not.
    for frame in [Frame { family: 5, version: 1, body: &[0xff] }, Frame { family: 5, version: 2, body: &[] }] {
        assert_eq!(Message::decode_from_client(&frame), Err(ClientError::Invalid(ValidationError::NotFromClient)));
        assert_eq!(Message::decode_from_client(&frame).unwrap_err().close_code(), Some(close::PROTOCOL_ERROR));
    }
    let copy = clipboard().remove(0).to_frame().unwrap();
    assert_eq!(ServerHandshake::new().receive(&as_frame(&copy)).unwrap_err().close_code(), Some(close::PROTOCOL_ERROR));
}

#[test]
fn clipboard_copies_over_the_limit_are_dropped_and_unknown_variants_close() {
    let copy = |text: String| ClipboardMessage::Copy { target: ClipboardTarget::Clipboard, text };
    assert!(copy("x".repeat(zydra_proto::clipboard::MAX_TEXT)).is_consistent());
    assert!(!copy("x".repeat(zydra_proto::clipboard::MAX_TEXT + 1)).is_consistent());
    // The largest copy fits in a frame; one past the frame is not encoded.
    assert!(Message::Clipboard(copy("x".repeat(zydra_proto::clipboard::MAX_TEXT))).to_frame().is_ok());
    let mut out = Vec::new();
    let result = Message::Clipboard(copy("x".repeat(MAX_FRAME))).encode(&mut out);
    assert!(matches!(result, Err(EncodeError::TooLarge(FrameError::TooLarge { .. }))));
    assert!(out.is_empty());

    // After the Welcome a client takes a copy; a variant or a target that
    // protocol version 1 does not have is a broken server and closes.
    let welcome = control().remove(1).to_frame().unwrap();
    let mut client = ClientHandshake::new();
    client.receive(&as_frame(&welcome)).unwrap();
    let sample = clipboard().remove(0);
    let bytes = sample.to_frame().unwrap();
    assert_eq!(client.receive(&as_frame(&bytes)), Ok(Some(sample)));
    for body in [&[1, 0, 0][..], &[0, 2, 0], &[0, 0, 5, b'a']] {
        let frame = Frame { family: 5, version: 1, body };
        let error = client.receive(&frame).unwrap_err();
        assert!(matches!(error, ServerError::Decode(DecodeError::Body(_))), "{body:?}: {error:?}");
        assert_eq!(error.close_code(), close::PROTOCOL_ERROR);
    }
    // A newer clipboard version is skipped like any unknown frame.
    assert_eq!(client.receive(&Frame { family: 5, version: 2, body: &[9, 9] }), Ok(None));
}

fn input_frame(event: InputEvent) -> Vec<u8> {
    Message::Input(Input { scene: 1, pane: 1, event }).to_frame().unwrap()
}

#[test]
fn unknown_keys_and_off_desktop_pointers_drop_the_event_not_the_connection() {
    let dropped = [
        key("MediaEject", 0, ""),
        key("F25", mods::SHIFT, ""),
        InputEvent::Pointer(Pointer { pos: PointerPos { col: 1024, row: 0, px: None }, ..Default::default() }),
        InputEvent::Pointer(Pointer { pos: PointerPos { col: 0, row: 0, px: Some((40_000, 0)) }, ..Default::default() }),
        InputEvent::Scroll(Scroll { dy: 5000, ..Default::default() }),
    ];
    for event in dropped {
        let bytes = input_frame(event.clone());
        let error = Message::decode_from_client(&as_frame(&bytes)).unwrap_err();
        assert_eq!(error.close_code(), None, "{event:?}");
    }
    // A well formed key with bad modifier bits still closes, even when its
    // name is unknown too.
    let bytes = input_frame(key("F25", 16, ""));
    let error = Message::decode_from_client(&as_frame(&bytes)).unwrap_err();
    assert_eq!(error, ClientError::Invalid(ValidationError::UnknownModifiers(16)));
    assert_eq!(error.close_code(), Some(close::INVALID_INPUT));
}

fn check(event: InputEvent) -> Result<(), ValidationError> {
    Input { scene: 1, pane: 1, event }.validate()
}

fn text(text: &str, paste: bool) -> InputEvent {
    InputEvent::Text { text: text.into(), paste }
}

fn key(key: &str, mods: u8, text: &str) -> InputEvent {
    key_with_code(key, "", mods, text)
}

fn key_with_code(key: &str, code: &str, mods: u8, text: &str) -> InputEvent {
    InputEvent::Key(Key { key: key.into(), code: code.into(), mods, text: text.into(), action: KeyAction::Press })
}

fn out_of_range(result: Result<(), ValidationError>, field: &str) -> bool {
    matches!(result, Err(ValidationError::OutOfRange { field: name, .. }) if name == field)
}

fn off_desktop(result: Result<(), ValidationError>, field: &str) -> bool {
    matches!(&result, Err(error @ ValidationError::PointerOutOfRange { field: name, .. }) if *name == field && error.is_droppable())
}

#[test]
fn text_limits() {
    assert_eq!(check(text(&"x".repeat(validate::MAX_TEXT), true)), Ok(()));
    assert!(matches!(check(text(&"x".repeat(validate::MAX_TEXT + 1), true)), Err(ValidationError::TooLong { .. })));
    assert_eq!(check(text("", false)), Err(ValidationError::Empty { field: "text" }));
    assert_eq!(check(text("a\tb\r\nc", true)), Ok(()));
    // An escape could end a bracketed paste early; C1 controls likewise.
    assert_eq!(check(text("a\x1b[201~rm -rf", true)), Err(ValidationError::ControlCharacter { field: "text" }));
    assert_eq!(check(text("\u{9b}201~", true)), Err(ValidationError::ControlCharacter { field: "text" }));
    assert_eq!(check(text("\x7f", false)), Err(ValidationError::ControlCharacter { field: "text" }));
}

#[test]
fn key_limits() {
    // Browser values, layout characters and multi-character key strings.
    let known = [
        "F24", "Enter", "a", "A", "!", "é", " ", "Shift", "AltGraph", "Dead", "Unidentified", "Process", "Compose",
        "Clear", "MediaPlayPause", "AudioVolumeMute", "BrowserBack", "e\u{301}", "ab!",
    ];
    for name in known {
        assert_eq!(check(key(name, 0, "")), Ok(()), "{name}");
    }
    for name in ["ab", "F25", "enter", "Hyper2"] {
        let result = check(key(name, 0, ""));
        assert_eq!(result, Err(ValidationError::UnknownKey), "{name:?}");
        assert!(result.unwrap_err().is_droppable());
    }
    assert_eq!(check(key("", 0, "")), Err(ValidationError::Empty { field: "key" }));
    assert_eq!(check(key("\x1b", 0, "")), Err(ValidationError::ControlCharacter { field: "key" }));
    assert!(matches!(check(key(&"é".repeat(17), 0, "")), Err(ValidationError::TooLong { field: "key", .. })));
    for code in ["", "KeyA", "Digit1", "AltRight", "IntlBackslash", "SomeFutureCode9"] {
        assert_eq!(check(key_with_code("a", code, 0, "a")), Ok(()), "{code}");
    }
    for code in ["Key A", "Key-A", "Клавиша", "Key\x00"] {
        assert_eq!(check(key_with_code("a", code, 0, "a")), Err(ValidationError::BadKeyCode), "{code:?}");
    }
    let long = "K".repeat(validate::MAX_KEY_NAME + 1);
    assert!(matches!(check(key_with_code("a", &long, 0, "a")), Err(ValidationError::TooLong { field: "key code", .. })));
    // Malformed parts close the connection even when the name is unknown.
    assert_eq!(check(key_with_code("F25", "Key A", 0, "")), Err(ValidationError::BadKeyCode));
    assert_eq!(check(key("a", 16, "a")), Err(ValidationError::UnknownModifiers(16)));
    assert_eq!(check(key("a", 15, "A")), Ok(()));
    assert_eq!(check(key("Enter", 0, "\r")), Err(ValidationError::ControlCharacter { field: "key text" }));
    assert!(matches!(check(key("a", 0, &"a".repeat(33))), Err(ValidationError::TooLong { .. })));
    for error in [ValidationError::BadKeyCode, ValidationError::Empty { field: "key" }, ValidationError::UnknownModifiers(16)] {
        assert!(!error.is_droppable(), "{error:?}");
    }
}

#[test]
fn pointer_and_scroll_limits() {
    let pointer = |col, row, px| InputEvent::Pointer(Pointer { pos: PointerPos { col, row, px }, ..Default::default() });
    assert_eq!(check(pointer(1023, 511, Some((32767, 0)))), Ok(()));
    assert!(off_desktop(check(pointer(1024, 0, None)), "col"));
    assert!(off_desktop(check(pointer(0, 512, None)), "row"));
    assert!(off_desktop(check(pointer(0, 0, Some((0, 32768)))), "px y"));
    let scroll = |dy| InputEvent::Scroll(Scroll { dy, ..Default::default() });
    assert_eq!(check(scroll(-1000)), Ok(()));
    assert!(off_desktop(check(scroll(1001)), "dy"));
    assert!(off_desktop(check(scroll(i16::MIN)), "dy"));
    // Unknown modifier bits are not droppable, and win over a bad position.
    let bad_mods = InputEvent::Scroll(Scroll { dy: 5000, mods: 32, ..Default::default() });
    assert_eq!(check(bad_mods), Err(ValidationError::UnknownModifiers(32)));
}

fn hello() -> Message {
    control().remove(0)
}

#[test]
fn the_server_wants_hello_first() {
    let not_hello = [
        Message::Control(Control::Ping(1)).to_frame().unwrap(),
        Message::Control(Control::Credit(Credit { channel: 1, bytes: 10 })).to_frame().unwrap(),
        input_frame(key("a", 0, "a")),
    ];
    for bytes in not_hello {
        let error = ServerHandshake::new().receive(&as_frame(&bytes)).unwrap_err();
        assert_eq!(error, ClientError::Order(OrderError::NotHandshake));
        assert_eq!(error.close_code(), Some(close::PROTOCOL_ERROR));
    }
    // An unknown family, and a Hello body sent as control version 2: Hello
    // is frozen at control version 1, so neither is a handshake.
    let hello_bytes = hello().to_frame().unwrap();
    let hello_v2 = Frame { version: 2, ..as_frame(&hello_bytes) };
    for frame in [Frame { family: 9, version: 1, body: &[] }, hello_v2] {
        assert_eq!(ServerHandshake::new().receive(&frame), Err(ClientError::Order(OrderError::NotHandshake)));
    }
    // An invalid Hello is invalid input.
    let mut long = hello();
    let Message::Control(Control::Hello(fields)) = &mut long else { unreachable!() };
    fields.client = "c".repeat(65);
    let bytes = long.to_frame().unwrap();
    let error = ServerHandshake::new().receive(&as_frame(&bytes)).unwrap_err();
    assert_eq!(error.close_code(), Some(close::INVALID_INPUT));
    // A client may close before saying Hello.
    let close_frame = Message::Control(Control::Close(Close { code: close::NORMAL, reason: String::new() })).to_frame().unwrap();
    assert!(matches!(ServerHandshake::new().receive(&as_frame(&close_frame)), Ok(Some(Message::Control(Control::Close(_))))));
}

#[test]
fn the_server_takes_one_hello_then_ordinary_messages() {
    let mut server = ServerHandshake::new();
    let hello_bytes = hello().to_frame().unwrap();
    assert_eq!(server.receive(&as_frame(&hello_bytes)), Ok(Some(hello())));
    assert!(server.has_hello());
    for message in input() {
        let bytes = message.to_frame().unwrap();
        assert_eq!(server.receive(&as_frame(&bytes)), Ok(Some(message)));
    }
    assert_eq!(server.receive(&Frame { family: 9, version: 1, body: &[] }), Ok(None));
    let error = server.receive(&as_frame(&hello_bytes)).unwrap_err();
    assert_eq!(error, ClientError::Order(OrderError::Repeated));
    assert_eq!(error.close_code(), Some(close::PROTOCOL_ERROR));
    let welcome = control().remove(1).to_frame().unwrap();
    let error = server.receive(&as_frame(&welcome)).unwrap_err();
    assert_eq!(error, ClientError::Invalid(ValidationError::NotFromClient));
    assert_eq!(error.close_code(), Some(close::PROTOCOL_ERROR));
}

#[test]
fn the_client_wants_welcome_first_and_once() {
    let welcome = control().remove(1).to_frame().unwrap();
    let snapshot = scene().remove(0).to_frame().unwrap();
    let ping = Message::Control(Control::Ping(1)).to_frame().unwrap();
    for bytes in [&snapshot, &ping] {
        let error = ClientHandshake::new().receive(&as_frame(bytes)).unwrap_err();
        assert_eq!(error, ServerError::Order(OrderError::NotHandshake));
        assert_eq!(error.close_code(), close::PROTOCOL_ERROR);
    }
    let unknown = Frame { family: 9, version: 1, body: &[] };
    assert_eq!(ClientHandshake::new().receive(&unknown), Err(ServerError::Order(OrderError::NotHandshake)));
    // A server that cannot serve the client closes instead of welcoming.
    let refusal = Message::Control(Control::Close(Close { code: close::UNAVAILABLE, reason: "parked".into() }));
    let refusal_bytes = refusal.to_frame().unwrap();
    assert_eq!(ClientHandshake::new().receive(&as_frame(&refusal_bytes)), Ok(Some(refusal)));

    let mut client = ClientHandshake::new();
    assert!(matches!(client.receive(&as_frame(&welcome)), Ok(Some(Message::Control(Control::Welcome(_))))));
    assert!(client.has_welcome());
    assert!(matches!(client.receive(&as_frame(&snapshot)), Ok(Some(Message::Scene(_)))));
    assert_eq!(client.receive(&unknown), Ok(None));
    assert_eq!(client.receive(&as_frame(&welcome)), Err(ServerError::Order(OrderError::Repeated)));
    // Messages only a client sends are refused from the server, input
    // without decoding its body.
    let answer = Message::Control(Control::HostConfirmAnswer(HostConfirmAnswer { id: 1, action: 1 }));
    for bytes in [
        hello().to_frame().unwrap(),
        control().remove(4).to_frame().unwrap(),
        control().remove(5).to_frame().unwrap(),
        answer.to_frame().unwrap(),
    ] {
        assert_eq!(client.receive(&as_frame(&bytes)), Err(ServerError::NotFromServer));
    }
    assert_eq!(client.receive(&Frame { family: 4, version: 1, body: &[0xff] }), Err(ServerError::NotFromServer));
}

#[test]
fn a_frame_may_overshoot_the_credit_window_once() {
    let mut window = CreditWindow::new(1000);
    assert!(window.may_send());
    window.sent(999);
    assert!(window.may_send());
    assert_eq!(window.available(), 1);
    // A frame five times the whole window still goes out, and then the
    // channel waits.
    window.sent(5000);
    assert!(!window.may_send());
    assert_eq!(window.available(), 0);
    window.returned(5000);
    assert!(window.may_send());
    assert_eq!(window.in_flight(), 999);
    window.returned(999);
    assert_eq!(window.available(), 1000);
}

#[test]
fn credit_returned_beyond_bytes_sent_is_ignored() {
    let mut window = CreditWindow::new(1000);
    window.sent(100);
    // A client looping Credit cannot grant itself more than the grant.
    for _ in 0..100 {
        window.returned(validate::MAX_CREDIT);
    }
    assert_eq!(window.in_flight(), 0);
    assert_eq!(window.available(), 1000);
    window.sent(1000);
    assert!(!window.may_send());
}

#[test]
fn credit_counts_saturate() {
    let mut window = CreditWindow::new(u32::MAX);
    window.sent(usize::MAX);
    window.sent(usize::MAX);
    assert_eq!(window.in_flight(), u64::MAX);
    assert!(!window.may_send());
    window.returned(u32::MAX);
    assert!(!window.may_send());
}

#[test]
fn only_http_https_and_mailto_links_are_safe() {
    let link = |uri: &str| Hyperlink { id: 1, uri: uri.into() };
    for uri in ["https://zydra.sh/docs", "http://example.com", "HTTPS://EXAMPLE.COM", "HtTp://x", "mailto:a@b.c"] {
        assert!(link(uri).is_safe_scheme(), "{uri}");
    }
    let unsafe_uris = [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        " javascript:alert(1)",
        "\tjavascript:alert(1)",
        "java\tscript:alert(1)",
        "\x01https://x",
        " https://zydra.sh",
        "https://zydra.sh/\n",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox",
        "file:///etc/passwd",
        "zydra.sh/docs",
        "//evil.example",
        ":https://x",
        "https",
        "",
    ];
    for uri in unsafe_uris {
        assert!(!link(uri).is_safe_scheme(), "{uri:?}");
    }
}

#[test]
fn row_width_does_not_overflow() {
    let wide = Run { cols: u16::MAX, ..Run::default() };
    let row = Row { runs: vec![wide; 70_000], wrapped: false };
    assert_eq!(row.cols(), 70_000 * u64::from(u16::MAX));
}

#[test]
fn resize_workspace_and_history_limits() {
    let resize = |cols, rows, cell| InputEvent::Resize(Screen { cols, rows, cell_width: cell, cell_height: cell });
    assert_eq!(check(resize(1, 1, 0)), Ok(()));
    assert_eq!(check(resize(1024, 512, 256)), Ok(()));
    assert!(out_of_range(check(resize(0, 10, 8)), "cols"));
    assert!(out_of_range(check(resize(10, 513, 8)), "rows"));
    assert!(out_of_range(check(resize(10, 10, 257)), "cell width"));
    assert_eq!(check(InputEvent::Workspace(WorkspaceCommand::Activate(255))), Ok(()));
    assert!(out_of_range(check(InputEvent::Workspace(WorkspaceCommand::Activate(256))), "workspace"));
    let history = |count| InputEvent::History(HistoryRequest { pane: 1, start: 0, count });
    assert_eq!(check(history(1000)), Ok(()));
    assert!(out_of_range(check(history(0)), "history count"));
    assert!(out_of_range(check(history(1001)), "history count"));
}

#[test]
fn control_limits() {
    let control = |control: Control| Message::Control(control).validate_from_client();
    let hello = |client: &str, capabilities: usize| {
        Control::Hello(Hello {
            protocol: 1,
            client: client.into(),
            version: "1".into(),
            device: zydra_proto::control::DeviceKind(77),
            viewer: viewer(),
            capabilities: vec![Capability(1); capabilities],
        })
    };
    assert_eq!(control(hello(&"c".repeat(64), 64)), Ok(()));
    assert!(matches!(control(hello(&"c".repeat(65), 1)), Err(ValidationError::TooLong { field: "client", .. })));
    assert!(matches!(control(hello("c", 65)), Err(ValidationError::TooMany { field: "capabilities", .. })));
    assert_eq!(control(hello("c\n", 1)), Err(ValidationError::ControlCharacter { field: "client" }));
    for channel in [1, 2, 3] {
        assert_eq!(control(Control::Credit(Credit { channel, bytes: validate::MAX_CREDIT })), Ok(()));
    }
    for channel in [0, 4, 5] {
        assert_eq!(control(Control::Credit(Credit { channel, bytes: 1 })), Err(ValidationError::UnknownChannel(channel)));
    }
    assert!(out_of_range(control(Control::Credit(Credit { channel: 1, bytes: validate::MAX_CREDIT + 1 })), "credit"));
    let close = |reason: String| Control::Close(Close { code: 0, reason });
    assert_eq!(control(close("x".repeat(256))), Ok(()));
    assert!(matches!(control(close("x".repeat(257))), Err(ValidationError::TooLong { field: "reason", .. })));
}

const GOLDEN_CONTROL: &str = concat!(
    "1a00010001057a7964726105302e312e3000c80132091202018407160001010103010180808002808004808002808040e80",
    "704000102050400010305070001040280800404000105000400010501050001050207050001050308080001060803627965",
    // HostConfirm, HostConfirmAnswer and HostConfirmClosed (publishing).
    "7a000107ac02164d616b6520706f72742035363738207075626c69633f496e386e20696e206e386e20282f6e69782f73746f",
    "72652f782f62696e2f6e386e207374617274290a416e796f6e65207769746820746865206c696e6b2063616e206f70656e20",
    "69742e0201075075626c69736801020643616e63656c0206000108ac020105000109ac02",
);
const GOLDEN_SCENE: &str = concat!(
    "fb02010100ac02c801320912dcdcdc101010ffc8003c3c5a000000010101020202030303040404050505060606070707080",
    "8080909090a0a0a0b0b0b0c0c0c0d0d0d0e0e0e0f0f0f02ff000000ff0001046d61696e010003012430623663316432652d",
    "336634302d343135322d383336342d373538363937613862396361087465726d696e616c046669736802044e1f020100010",
    "00250210f0002000101022430623663316432652d336634302d343135322d383336342d3735383639376138623963610874",
    "65726d696e616c046669736802044e1f02010001000250210f00020002032430623663316432652d336634302d343135322",
    "d383336342d373538363937613862396361087465726d696e616c046669736802044e1f02010001000250210f0002000001",
    "0101040204020c02020102010203010801044f70656e0400000100000004517569740400000100000c01010101010004010",
    "10109010105636172676f0e4275696c642066696e69736865640830206572726f7273aa02010101ad021000c80132091201",
    "dcdcdc101010ffc8003c3c5a0000000101010202020303030404040505050606060707070808080909090a0a0a0b0b0b0c0",
    "c0c0d0d0d0e0e0e0f0f0f02ff000000ff00020103776562000003052430623663316432652d336634302d343135322d3833",
    "36342d373538363937613862396361087465726d696e616c046669736802044e1f02010001000250210f000200010204030",
    "5010376696d060102044e1f02010001000250210f00020703020105080009040204020c02020102010203010801044f7065",
    "6e0400000100000004517569740400000100000c01010101010004010a040b0401010100000004457869740400000c04000",
    "d020e09010105636172676f0e4275696c642066696e69736865640830206572726f72730f09",
);
const GOLDEN_RICH_SCENE: &str = concat!(
    "d603010102ac02c801320912000000000000000000000000000000000000000000000000000000000000000000000000000",
    "000000000000000000000000000000000000000000000000000000001040b04020c02020102010203010801044f70656e04",
    "00000100000004517569740400000100000c0101010101000401000001040b0001050200044374726c01000201010401020",
    "20102ac020102000201030103000a0104012800010203ff0405064004000a0104000f010203ff0405064005000301050204",
    "010203ff040506400600010106090807fa0700040307c8c9cacb080002010846505a09000c040902c8010020d801800502c",
    "901f40388048005018402ac0201ad020190032140a003e0030000900300000102030405060708090a0b0c0d0e0f1011120a",
    "0001041e040a141e28060101041e040b151f29070201020c0c16202a0303040d0d17212b0405060e0e18222c0507080f0f1",
    "9232d06090a101a242e070b1c02010101020202111b252f0801041e040402a5ff0901041e040101020107ac0204121c2630",
    "01ac02020108ff0000ff0000ff808f03660102c40102009003a403a00c84070250ac02018507000102030405060708090a0",
    "b0c0d0e0f101112010102010102ac82e2c4f2a29903010202ac02f902010101ad0212160110040b0001050200044374726c",
    "0100020101040102020102ac020102000201030103000a0104012800010203ff0405064004000a0104000f010203ff04050",
    "64005000301050204010203ff040506400600010106090807fa0700040307c8c9cacb080002010846505a09000c040902c8",
    "010020d801800502c901f40388048005018402ac0201ad020190032140a003e0030000900300000102030405060708090a0",
    "b0c0d0e0f1011120a0001041e040a141e28060101041e040b151f29070201020c0c16202a0303040d0d17212b0405060e0e",
    "18222c0507080f0f19232d06090a101a242e070b1c02010101020202111b252f0801041e040402a5ff0901041e040101020",
    "107ac0204121c263011ac02020108ff0000ff0000ff8012a00163130102c40102009003a403a00c84070250ac0201850700",
    "0102030405060708090a0b0c0d0e0f101112130014010014001500160017001701170217031801ac028080e2c4f2a299030",
    "01800190202ac021900",
);
const GOLDEN_PANE: &str = concat!(
    "6b02010001285018e807e80703020000000424206c7304000104000404646f63730401000100000006e697a5e69cac02000",
    "10000030703000101e80700e907030001011568747470733a2f2f7a796472612e73682f646f637301e80700010001010a2f",
    "686f6d652f757365726302010101290f00641e01020101000000026f6b0200000203020100000005636172676f050003001",
    "e0401040307010001050006020b66696c653a2f2f2f746d70070108ea0701026c7308eb07020109f4030a0001000b000403",
    "070200010403070001001502010201298407f0060101000000036f6c64030000",
);
const GOLDEN_TILE: &str = concat!(
    "0803010002c002c8011603010102070100c002c8010000c00264000489504e471603010102070101c002c8010064c002640",
    "00489504e471903010102080001c002c8010a1401020108010203ff040506ff",
);
const GOLDEN_CLIPBOARD: &str = "12050100000d68c3a96c6c6f0a09776f726c64050501000100";
#[cfg(feature = "view")]
const GOLDEN_VIEW: &str = concat!(
    "1106010001046d656e750105616c742b6d015206010101010100000002060214040101000000064c61756e636806000001020212010101",
    "010001000007010100016c020200000303000004040201730505000006060000070000000101010101040102030451060102010201898080",
    "800800000002060214040101000000064c61756e636806000001020212010101010001000007010100016c02020000030300000404020173",
    "05050000060600000700000001010300050601030503050601040402070601050402010103060106"
);
#[cfg(feature = "provider")]
const GOLDEN_PROVIDER: &str = concat!(
    "8c0207020001dcdcdc101010ffc8003c3c5a0000000101010202020303030404040505050606060707070808080909090a0a0a0b0b0b0c",
    "0c0c0d0d0d0e0e0e0f0f0f02ff000000ff0003010670616e652d31087465726d696e616c00037a73680001045018d005b0030000000001",
    "021070616e652d312d706963747572652d320770696374757265000000020a045a48000101020304030670616e652d330762726f777365",
    "720766697265666f78055a796472610102641e84079c04011405b4015a0000000001010101090101087465726d696e616c04646f6e6504",
    "6d616b65010101280006416c6c6f773f0114436c617564652077616e747320746f2074797065000000010101010401020304dd01070201",
    "020d00030670616e652d330762726f777365720766697265666f78055a796472610102641e84079c04011405b4015a0000000001020201",
    "0376696d03033c149c04e80204010005010306dcdcdc101010ffc8003c3c5a000000010101020202030303040404050505060606070707",
    "0808080909090a0a0a0b0b0b0c0c0c0d0d0d0e0e0e0f0f0f02ff000000ff00070208090101087465726d696e616c04646f6e65046d616b",
    "6509090a0101280006416c6c6f773f0114436c617564652077616e747320746f20747970650000000b0101280c01010104010203040a07",
    "0202033c149c04e802040702030111070204030200000161044b6579410400000c07020403020001036c730a010f070204030200020304",
    "011e4b0101000d0702040302000301020000050105070205010304070205000707020601012802"
);
const GOLDEN_INPUT: &str = concat!(
    "110401ad0229000161044b657951000161001c0401ad02290004446561640b427261636b65744c6566740102c2a8011b040",
    "1ad02290005456e7465720b4e756d706164456e7465720400020f0401ad0229010768c3a96c6c6f0a010e0401ad02290228",
    "0a01643c0000010e0401ad022902280a01643c0101010e0401ad022902280a01643c0202010e0401ad022902280a01643c0",
    "301010e0401ad022902280a01643c0401010c0401ad022902280a000501000e0401ad022903280a01643c000500070401ad",
    "022904020a0401ad02290578280000080401ad0229060401080401ad0229070002070401ad02290701070401ad022907020",
    "a0401ad02290801840764060401ad022909",
);

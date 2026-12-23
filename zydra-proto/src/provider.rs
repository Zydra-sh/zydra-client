// SPDX-License-Identifier: AGPL-3.0-only
//! Family 7: a desktop's windows without placement, for a client that
//! places them itself (ZPKM v2 spec 8.1, phase 5b mixed panes: windows from
//! the local desktop, an own server and the cloud in one client layout).
//!
//! Only on a connection granted [`crate::Capability::WINDOW_PROVIDER`]. Such
//! a connection is a provider connection: the desktop sends it no scene
//! (family 1) but the provider scene ([`Provider::Snapshot`] at the start
//! and on `Resync(Scene)`, [`Provider::Delta`] after): every window with its
//! stable id, handle, title, app, icon, content kind, real size, minimum
//! size, transient parent and flags, plus the focus, the theme the panes are
//! drawn in, the pointer shape, notifications and the desktop's cards as
//! items. No rects, no chrome, no bars, dock, panels or Cosmoja: the client
//! draws its own. Panes (family 2) and pixel windows (family 3) come as on
//! any connection, under the windows' handles, for the windows the client
//! shows.
//!
//! The client tells the desktop which windows it shows and at what size
//! ([`Provider::Provide`]), which it stopped showing ([`Provider::Hide`]),
//! sends keys, text, pointer and scroll to one window in that window's own
//! cells and pixels ([`Provider::Input`]) and says which window has the
//! keyboard ([`Provider::Focus`]). The desktop gives a provided window that
//! size, as it does for the viewer whose layout is in place: the terminal
//! gets a PTY resize, a Wayland app a configure, and the real size comes
//! back in a [`ProviderOp::Size`]. It runs none of its own hit tests or
//! chords for this connection. A card's button goes back as
//! [`Provider::CardAction`] with the card's window and panel, a pane's
//! history as the input family's `History`; the input family's other
//! events mean nothing on a provider connection and the desktop drops
//! them. Keys and text typed into a window's card go to that window as
//! [`Provider::Input`]: the desktop gives them to the card while it is up.
//!
//! Server frames of this family count against the scene channel's credit:
//! the client returns `Credit { channel: channel::SCENE }` for them, and
//! the desktop paces them with that channel's window.
//!
//! Every handle a client sends that the desktop does not hold (a window
//! that closed meanwhile) is ignored, never an error.
//!
//! Docks ([`crate::Capability::PROVIDER_DOCKS`], Cosmoja v2): on a
//! connection granted that too, the desktop sends its docked panels (the
//! side chat, the Feed) as [`ProviderOp::Dock`] drawn panels instead of
//! cards, each under a handle of its own from [`DOCK_HANDLES`]. The client
//! places them in its own docks and names them as it names windows:
//! [`Provider::Provide`] is the size the desktop draws the panel at,
//! [`Provider::Input`] its keys, text, clicks and wheel in panel cells,
//! [`Provider::Focus`] gives it the keyboard and [`Provider::Hide`] closes
//! it. Docks never travel in a [`Provider::Snapshot`] (the field is not on
//! the wire): the desktop sends them as ops right after one.
//!
//! The chat as data ([`crate::Capability::CHAT_MODEL`], with docks): the
//! desktop sends the side chat's dock as a [`ProviderOp::Chat`] as well, a
//! [`crate::chat::ChatModel`] under the dock's handle, after its
//! [`ProviderOp::Dock`] and again whenever what the chat shows changes.
//! Models never travel in a snapshot either, and a dock's
//! [`ProviderOp::RemoveDock`] drops its model.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::CellPoint;
use crate::input::{Key, Pointer, Scroll};
use crate::scene::{Content, Image, Notification, Panel, PanelDetail, PanelModel, PointerShape, Theme};

pub const FAMILY: u8 = 7;
/// 2 since v1.22 / client 0.3.0: `ProviderCard` carries the card's cells
/// (`cells`). The capability ids name the version
/// ([`crate::Capability::WINDOW_PROVIDER`]): a version the other side
/// doesn't speak is never granted, and its frames are skipped (`Ok(None)`)
/// if one comes all the same. The next version needs ids of its own.
pub const VERSION: u8 = 2;

/// Windows, notifications, cards and images one provider scene holds. A
/// client's mirror refuses a scene past one and asks `Resync(Scene)`.
pub const MAX_WINDOWS: usize = 1024;
pub const MAX_NOTIFICATIONS: usize = 256;
pub const MAX_CARDS: usize = 256;
pub const MAX_IMAGES: usize = crate::scene::MAX_IMAGES;
/// The images' bytes together, at most.
pub const MAX_IMAGE_BYTES: usize = crate::scene::MAX_IMAGE_BYTES;
/// Docks one provider scene holds.
pub const MAX_DOCKS: usize = 8;
/// A dock's handle is `DOCK_HANDLES + kind` ([`dock_kind`]): far above any
/// window's or overlay's.
pub const DOCK_HANDLES: u32 = 0xFFFF_FF00;

/// What a dock holds; the client picks its default side and size by it.
pub mod dock_kind {
    /// The side chat (spec 4.4).
    pub const SIDE_CHAT: u16 = 1;
    /// The Feed: jobs, approvals and runs (spec 7).
    pub const FEED: u16 = 2;
}

/// The handle of the dock of `kind`.
pub const fn dock_handle(kind: u16) -> u32 {
    DOCK_HANDLES + kind as u32
}

/// A client's [`Provider::CardAction`] with `window: None` and this
/// `panel` opens the dock of kind `action`, or closes it when open.
pub const DOCK_TOGGLE: u32 = DOCK_HANDLES;

/// A client's [`Provider::CardAction`] with `window: Some(w)` and this
/// `panel` closes window `w` as Alt+W does (a tab's close button,
/// [`crate::Capability::PROVIDER_DOCKS`] only).
pub const WINDOW_CLOSE: u32 = DOCK_HANDLES + 0x80;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Provider {
    /// Server: the whole provider scene, replacing everything held.
    Snapshot(ProviderSnapshot),
    /// Server: changes on top of the previous revision.
    Delta(ProviderDelta),
    /// Client: show the window at this size, or change the size it is
    /// shown at.
    Provide(Provide),
    /// Client: the window left the client's screen. The desktop stops
    /// sending its content and lets the other viewers size it again.
    Hide { window: u32 },
    /// Client: input to one window.
    Input(WindowInput),
    /// Client: the window that has the keyboard, or none when the client's
    /// focus is on another source's window or on its own chrome.
    Focus { window: Option<u32> },
    /// Client: a click on a card's button: the card's `window` and
    /// `model.panel`, and the button's or entry's `action`.
    CardAction { window: Option<u32>, panel: u32, action: u32 },
}

impl Provider {
    /// Whether a client sends it.
    pub fn from_client(&self) -> bool {
        matches!(self, Self::Provide(_) | Self::Hide { .. } | Self::Input(_) | Self::Focus { .. } | Self::CardAction { .. })
    }
}

/// Everything a provider connection holds of the desktop.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderSnapshot {
    /// Counts up by one per delta, as the scene revision does; input names
    /// the revision the client drew.
    pub revision: u64,
    /// The colours the desktop's panes are drawn in.
    pub theme: Theme,
    /// Oldest first; a new window goes to the end.
    pub windows: Vec<ProvidedWindow>,
    /// The window the desktop gives the keyboard on this connection.
    pub focus: Option<u32>,
    /// The shape the window under the client's last pointer input asks for.
    pub pointer: PointerShape,
    pub notifications: Vec<Notification>,
    /// The desktop's cards (a permission request, a confirmation, a
    /// window's prompt box) as items, which the client draws labelled with
    /// this source. One card per (`window`, `model.panel`).
    pub cards: Vec<ProviderCard>,
    /// Icons and the cards' images, by id.
    pub images: Vec<Image>,
    /// The docked panels ([`crate::Capability::PROVIDER_DOCKS`]), by
    /// handle. Not on the wire in a snapshot (the encoding of a snapshot is
    /// that of a desktop without docks): they come as [`ProviderOp::Dock`]
    /// after it.
    #[serde(skip)]
    pub docks: Vec<ProvidedDock>,
    /// The docks' chats as data ([`crate::Capability::CHAT_MODEL`]), by
    /// handle. Not on the wire in a snapshot either: they come as
    /// [`ProviderOp::Chat`] after it.
    #[serde(skip)]
    pub chats: Vec<crate::chat::ChatModel>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderDelta {
    pub revision: u64,
    pub ops: Vec<ProviderOp>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ProviderOp {
    /// Insert, or replace the window with the same handle in place.
    Window(ProvidedWindow),
    RemoveWindow(u32),
    Title { window: u32, title: String },
    /// The window's real size changed.
    Size { window: u32, size: WindowSize },
    /// The window's [`window_flags`] changed.
    Flags { window: u32, flags: u32 },
    Focus(Option<u32>),
    Theme(Theme),
    Pointer(PointerShape),
    /// Insert, or replace the notification with the same id.
    Notify(Notification),
    Dismiss(u64),
    /// Insert, or replace the card with the same `window` and
    /// `model.panel`.
    Card(ProviderCard),
    RemoveCard { window: Option<u32>, panel: u32 },
    /// Insert, or replace the image with the same id. Images stay until
    /// the next snapshot.
    Image(Image),
    /// Insert, or replace the dock with the same handle
    /// ([`crate::Capability::PROVIDER_DOCKS`] only).
    Dock(Box<ProvidedDock>),
    /// Removes the dock and its chat model.
    RemoveDock(u32),
    /// Insert, or replace the chat model with the same handle: a dock's
    /// chat as data ([`crate::Capability::CHAT_MODEL`] only). A mirror
    /// refuses one past [`crate::chat::ChatModel::fits`]. It stays the
    /// last variant: postcard numbers the variants in order.
    Chat(Box<crate::chat::ChatModel>),
}

/// A docked panel as the desktop drew it at the size the client provided
/// for its handle: its cells, click targets and painted detail, at 0, 0.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProvidedDock {
    /// [`dock_handle`] of `kind`.
    pub handle: u32,
    /// [`dock_kind`].
    pub kind: u16,
    pub title: String,
    pub panel: Panel,
    pub detail: Option<PanelDetail>,
    /// The desktop gives it the keys (the side chat after Alt+Shift+S, or
    /// a click in it): the client sends its keys and text to its handle.
    pub focused: bool,
}

/// One window, as a provider connection sees it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProvidedWindow {
    /// Assigned by the server; panes, tiles and input refer to it.
    pub handle: u32,
    /// Stable across connections and restarts (the pane's UUID).
    pub id: String,
    /// App kind as the workspace names it, e.g. `terminal` or `browser`.
    pub app: String,
    /// The Wayland app id, empty for a terminal.
    pub app_id: String,
    pub title: String,
    /// An image id of this scene, or 0 for none.
    pub icon: u32,
    pub content: Content,
    /// The size the window has now, which a [`Provide`] asks to change.
    pub size: WindowSize,
    /// The smallest size the app takes, where it says.
    pub min: Option<WindowSize>,
    /// A transient window's parent (a file chooser's): the client floats it
    /// over that window. An [`window_flags::OVERLAY`] window's pane.
    pub parent: Option<u32>,
    /// An overlay's top-left cell in its parent's content; 0, 0 for others.
    pub at: CellPoint,
    /// [`window_flags`] bits.
    pub flags: u32,
}

/// One of the desktop's cards, as items and, for a card the desktop drew
/// itself, as cells.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderCard {
    /// The window the card belongs to (its prompt box, its side chat tab):
    /// the client draws it over that window's pane and sends the keys and
    /// text typed into it to that window as [`Provider::Input`]. None for
    /// a card of the whole desktop (a menu, a dialog).
    pub window: Option<u32>,
    /// `model.panel` is the desktop's own panel id; a window's cards and
    /// the desktop's may share one.
    pub model: PanelModel,
    /// The card as the desktop drew it (the agent's side chat and prompt
    /// box): a client paints these cells in place of the items, so the
    /// card looks as it does on the desktop. None for a card only its
    /// items stand for.
    pub cells: Option<CardCells>,
}

/// A card's cells. `panel.rect` is the size the desktop drew it at (the
/// client places it), `panel.targets` carry the actions a click sends back
/// as [`Provider::CardAction`], and `detail` paints the shapes and fills
/// under the cells, its roles by those actions.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CardCells {
    pub panel: Panel,
    pub detail: Option<PanelDetail>,
}

pub mod window_flags {
    /// The app asks for attention (a terminal bell, an urgent Wayland
    /// window).
    pub const ATTENTION: u32 = 1;
    /// The content is not shown, for example while it loads.
    pub const CONTENT_HIDDEN: u32 = 2;
    /// Pictures a program drew over a pane's text (Kitty graphics in a local
    /// pane): a pixel window over window `parent`'s content at `at`, `size`
    /// cells large, drawn right after it and moved with it. The client
    /// never provides or focuses it.
    pub const OVERLAY: u32 = 4;
}

/// A window's size: its cells and its surface in pixels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct WindowSize {
    /// The grid of a terminal, or the cells a pixel window covers at the
    /// client's cell size (`Hello.viewer`).
    pub cols: u16,
    pub rows: u16,
    /// The surface in pixels; 0 where the side does not know them (a cells
    /// client asking for a terminal's size).
    pub width_px: u32,
    pub height_px: u32,
}

/// Show window `window` at `size`: the content rect of the client's pane
/// for it, border and tab row left out. A terminal takes `cols` and `rows`;
/// a pixel window takes `width_px` and `height_px`, or `cols` and `rows` at
/// the client's cell size when they are 0.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Provide {
    pub window: u32,
    pub size: WindowSize,
}

/// Input to one window. Positions are in the window's own cells (0, 0 at
/// its content's top-left) and its surface pixels: the client's layout
/// never reaches the desktop.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WindowInput {
    pub window: u32,
    /// The provider scene revision the client drew.
    pub revision: u64,
    /// The window's pane revision the client drew, or 0.
    pub pane: u64,
    pub event: WindowEvent,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WindowEvent {
    Key(Key),
    /// Typed or composed text, or a paste.
    Text { text: String, paste: bool },
    Pointer(Pointer),
    Scroll(Scroll),
}

impl ProviderSnapshot {
    pub fn window(&self, handle: u32) -> Option<&ProvidedWindow> {
        self.windows.iter().find(|window| window.handle == handle)
    }

    pub fn card(&self, window: Option<u32>, panel: u32) -> Option<&ProviderCard> {
        self.cards.iter().find(|card| card.window == window && card.model.panel == panel)
    }

    pub fn image(&self, id: u32) -> Option<&Image> {
        self.images.iter().find(|image| image.id == id)
    }

    pub fn dock(&self, handle: u32) -> Option<&ProvidedDock> {
        self.docks.iter().find(|dock| dock.handle == handle)
    }

    pub fn chat(&self, handle: u32) -> Option<&crate::chat::ChatModel> {
        self.chats.iter().find(|chat| chat.handle == handle)
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use super::*;
    use crate::control::Resync;
    use crate::input::{Button, KeyAction, PointerAction, PointerPos};
    use crate::mirror::Mirror;
    use crate::pane::{Pane, PaneSnapshot};
    use crate::scene::{ModelEntry, Scene, SceneSnapshot, Window};
    use crate::chat::{
        Change, ChatAsk, ChatBar, ChatBlock, ChatComposer, ChatDiff, ChatEntry, ChatModel, ChatOption, ChatPage, ChatSpan, ChatTab, ChatTool, DiffLine, OptionKind, PlanState,
        ToolBody, ToolState, span,
    };
    use crate::tile::Tile;
    use crate::{ClientError, Frame, FrameReader, Message, ServerError, ValidationError};

    const TERMINAL: u32 = 1;
    const BROWSER: u32 = 2;
    const PANE: u32 = 10;

    fn terminal() -> ProvidedWindow {
        ProvidedWindow {
            handle: TERMINAL,
            id: "6f1c".to_string(),
            app: "terminal".to_string(),
            title: "zsh".to_string(),
            content: Content::Cells { pane: PANE },
            size: WindowSize { cols: 80, rows: 24, width_px: 720, height_px: 432 },
            ..ProvidedWindow::default()
        }
    }

    fn browser() -> ProvidedWindow {
        ProvidedWindow {
            handle: BROWSER,
            id: "9a2e".to_string(),
            app: "browser".to_string(),
            app_id: "firefox".to_string(),
            title: "Zydra".to_string(),
            icon: 5,
            content: Content::Pixels,
            size: WindowSize { cols: 100, rows: 30, width_px: 900, height_px: 540 },
            min: Some(WindowSize { cols: 20, rows: 5, width_px: 180, height_px: 90 }),
            ..ProvidedWindow::default()
        }
    }

    fn snapshot(revision: u64, windows: Vec<ProvidedWindow>) -> Message {
        Message::Provider(Provider::Snapshot(ProviderSnapshot { revision, windows, focus: Some(TERMINAL), ..ProviderSnapshot::default() }))
    }

    fn delta(revision: u64, ops: Vec<ProviderOp>) -> Message {
        Message::Provider(Provider::Delta(ProviderDelta { revision, ops }))
    }

    fn key(key: &str) -> WindowEvent {
        WindowEvent::Key(Key { key: key.to_string(), code: "KeyA".to_string(), text: key.to_string(), mods: 0, action: KeyAction::Press })
    }

    fn pointer(col: u16, row: u16, px: Option<(u32, u32)>) -> WindowEvent {
        WindowEvent::Pointer(Pointer { pos: PointerPos { col, row, px }, button: Button::Left, action: PointerAction::Press, mods: 0 })
    }

    fn input(event: WindowEvent) -> Provider {
        Provider::Input(WindowInput { window: BROWSER, revision: 4, pane: 0, event })
    }

    fn provide(cols: u16, rows: u16, width_px: u32, height_px: u32) -> Provider {
        Provider::Provide(Provide { window: TERMINAL, size: WindowSize { cols, rows, width_px, height_px } })
    }

    fn every_provider() -> Vec<Provider> {
        vec![
            Provider::Snapshot(ProviderSnapshot {
                revision: 3,
                windows: vec![terminal(), browser()],
                focus: Some(TERMINAL),
                notifications: vec![Notification { id: 9, window: Some(TERMINAL), app: "terminal".into(), title: "done".into(), body: String::new() }],
                cards: vec![ProviderCard { window: Some(TERMINAL), model: PanelModel { panel: 40, title: "Allow?".into(), ..PanelModel::default() }, cells: None }],
                images: vec![Image { id: 5, width: 1, height: 1, rgba: vec![1, 2, 3, 4] }],
                ..ProviderSnapshot::default()
            }),
            Provider::Delta(ProviderDelta {
                revision: 4,
                ops: vec![
                    ProviderOp::Window(browser()),
                    ProviderOp::RemoveWindow(TERMINAL),
                    ProviderOp::Title { window: BROWSER, title: "Docs".into() },
                    ProviderOp::Size { window: BROWSER, size: WindowSize { cols: 50, rows: 20, width_px: 450, height_px: 360 } },
                    ProviderOp::Flags { window: BROWSER, flags: window_flags::ATTENTION },
                    ProviderOp::Focus(None),
                    ProviderOp::Theme(Theme::default()),
                    ProviderOp::Pointer(PointerShape::TEXT),
                    ProviderOp::Notify(Notification { id: 10, ..Notification::default() }),
                    ProviderOp::Dismiss(9),
                    ProviderOp::Card(ProviderCard { window: None, model: PanelModel { panel: 41, ..PanelModel::default() }, cells: None }),
                    ProviderOp::RemoveCard { window: Some(TERMINAL), panel: 40 },
                    ProviderOp::Image(Image { id: 6, width: 1, height: 1, rgba: vec![0; 4] }),
                    ProviderOp::Chat(Box::new(chat_model())),
                ],
            }),
            provide(80, 24, 0, 0),
            Provider::Hide { window: BROWSER },
            input(key("a")),
            input(WindowEvent::Text { text: "ls\n".into(), paste: true }),
            input(pointer(3, 4, Some((30, 70)))),
            input(WindowEvent::Scroll(Scroll { pos: PointerPos { col: 1, row: 1, px: None }, dx: 0, dy: -3, mods: 0 })),
            Provider::Focus { window: Some(BROWSER) },
            Provider::Focus { window: None },
            Provider::CardAction { window: Some(TERMINAL), panel: 40, action: 2 },
        ]
    }

    fn read(bytes: &[u8]) -> Frame<'_> {
        let mut input = bytes;
        let mut reader = FrameReader::new();
        let frame = reader.read(&mut input).unwrap().unwrap();
        Frame { family: frame.family, version: frame.version, body: &bytes[bytes.len() - frame.body.len()..] }
    }

    #[test]
    fn every_provider_message_round_trips_in_family_seven() {
        for provider in every_provider() {
            let bytes = Message::Provider(provider.clone()).to_frame().unwrap();
            let frame = read(&bytes);
            assert_eq!((frame.family, frame.version), (FAMILY, VERSION));
            assert_eq!(Message::decode(&frame).unwrap(), Some(Message::Provider(provider.clone())), "{provider:?}");
        }
    }

    #[test]
    fn each_side_refuses_the_others_provider_messages() {
        for provider in every_provider() {
            let bytes = Message::Provider(provider.clone()).to_frame().unwrap();
            let frame = read(&bytes);
            if provider.from_client() {
                assert_eq!(Message::decode_from_client(&frame).unwrap(), Some(Message::Provider(provider.clone())));
                assert_eq!(Message::decode_from_server(&frame), Err(ServerError::NotFromServer), "{provider:?}");
            } else {
                assert_eq!(Message::decode_from_client(&frame), Err(ClientError::Invalid(ValidationError::NotFromClient)), "{provider:?}");
                assert_eq!(Message::decode_from_server(&frame).unwrap(), Some(Message::Provider(provider.clone())));
            }
        }
    }

    /// A provided size has the viewer's bounds and closes the connection
    /// past them; window input has the input family's limits in the
    /// window's own cells, an off-range pointer dropping only that event.
    #[test]
    fn provided_sizes_and_window_input_have_the_input_familys_limits() {
        let check = |provider: Provider| Message::Provider(provider).validate_from_client();
        assert_eq!(check(provide(1024, 512, 32767, 32767)), Ok(()));
        assert_eq!(check(provide(1, 1, 0, 0)), Ok(()));
        for (bad, field) in [
            (provide(0, 24, 0, 0), "provided cols"),
            (provide(1025, 24, 0, 0), "provided cols"),
            (provide(80, 0, 0, 0), "provided rows"),
            (provide(80, 513, 0, 0), "provided rows"),
            (provide(80, 24, 32768, 0), "provided width"),
            (provide(80, 24, 0, 32768), "provided height"),
        ] {
            match check(bad) {
                Err(ValidationError::OutOfRange { field: got, .. }) => assert_eq!(got, field),
                other => panic!("{field}: {other:?}"),
            }
        }
        let error = check(input(pointer(1024, 0, None))).unwrap_err();
        assert!(error.is_droppable(), "{error:?}");
        let error = check(input(pointer(3, 4, Some((40_000, 0))))).unwrap_err();
        assert!(error.is_droppable(), "{error:?}");
        let error = check(input(WindowEvent::Text { text: "\u{1b}[201~".into(), paste: true })).unwrap_err();
        assert_eq!(ClientError::Invalid(error).close_code(), Some(crate::control::close::INVALID_INPUT));
        assert_eq!(check(input(WindowEvent::Text { text: String::new(), paste: false })), Err(ValidationError::Empty { field: "text" }));
        assert_eq!(check(input(key("Bogus"))), Err(ValidationError::UnknownKey));
    }

    fn pane() -> Message {
        Message::Pane(Pane::Snapshot(PaneSnapshot { pane: PANE, revision: 1, ..PaneSnapshot::default() }))
    }

    fn tile_size() -> Message {
        Message::Tile(Tile::Size { window: BROWSER, width: 900, height: 540 })
    }

    /// The mirror holds a provider scene as it holds a scene: snapshot,
    /// then deltas at the held revision plus one; a gap asks
    /// `Resync(Scene)` and a stale delta changes nothing. A window's pane
    /// and pixels go with the window.
    #[test]
    fn the_mirror_holds_the_provider_scene_and_the_windows_content() {
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&delta(2, vec![])).resync, [Resync::Scene], "a delta before any snapshot");
        assert!(mirror.apply(&snapshot(1, vec![terminal(), browser()])).resync.is_empty());
        mirror.apply(&pane());
        mirror.apply(&tile_size());
        assert!(mirror.pane(PANE).is_some() && mirror.tile(BROWSER).is_some());

        let resized = WindowSize { cols: 60, rows: 20, width_px: 540, height_px: 360 };
        let ops = vec![
            ProviderOp::Size { window: TERMINAL, size: resized },
            ProviderOp::Title { window: TERMINAL, title: "vim".into() },
            ProviderOp::Flags { window: BROWSER, flags: window_flags::ATTENTION },
            ProviderOp::Focus(Some(BROWSER)),
            ProviderOp::Card(ProviderCard { window: None, model: PanelModel { panel: 40, ..PanelModel::default() }, cells: None }),
            ProviderOp::Title { window: 99, title: "gone".into() },
        ];
        assert!(mirror.apply(&delta(2, ops)).resync.is_empty());
        let held = mirror.provider().unwrap();
        assert_eq!(held.revision, 2);
        assert_eq!((held.window(TERMINAL).unwrap().size, held.window(TERMINAL).unwrap().title.as_str()), (resized, "vim"));
        assert_eq!(held.window(BROWSER).unwrap().flags, window_flags::ATTENTION);
        assert_eq!(held.focus, Some(BROWSER));
        assert!(held.card(None, 40).is_some());
        assert_eq!(held.windows.len(), 2, "an op for a window not held adds none");

        assert!(mirror.apply(&delta(2, vec![ProviderOp::Focus(None)])).resync.is_empty(), "stale");
        assert_eq!(mirror.provider().unwrap().focus, Some(BROWSER));
        assert_eq!(mirror.apply(&delta(4, vec![])).resync, [Resync::Scene], "a gap");
        assert_eq!(mirror.provider().unwrap().revision, 2);

        mirror.apply(&delta(3, vec![ProviderOp::RemoveWindow(TERMINAL), ProviderOp::Window(ProvidedWindow { content: Content::Empty, ..browser() })]));
        assert!(mirror.pane(PANE).is_none(), "a removed window's pane goes");
        assert!(mirror.tile(BROWSER).is_none(), "a window replaced with other content loses its pixels");
        assert_eq!(mirror.provider().unwrap().windows.len(), 1);
    }

    /// A provider snapshot drops the panes and tiles no window of it shows;
    /// one kind of scene replaces the other.
    #[test]
    fn a_snapshot_keeps_only_the_content_of_its_windows_and_replaces_a_scene() {
        let mut mirror = Mirror::new();
        let scene = Message::Scene(Scene::Snapshot(SceneSnapshot {
            revision: 7,
            windows: vec![Window { handle: TERMINAL, content: Content::Cells { pane: PANE }, ..Window::default() }],
            ..SceneSnapshot::default()
        }));
        mirror.apply(&scene);
        mirror.apply(&pane());
        mirror.apply(&tile_size());
        mirror.apply(&snapshot(1, vec![browser()]));
        assert!(mirror.scene().is_none(), "the scene went with the provider snapshot");
        assert!(mirror.pane(PANE).is_none(), "no provided window shows the pane");
        assert!(mirror.tile(BROWSER).is_some(), "the browser's pixels stay");
        mirror.apply(&scene);
        assert!(mirror.provider().is_none(), "the provider scene went with the scene snapshot");
        assert!(mirror.tile(BROWSER).is_none());
    }

    /// A card belongs to a window or to the whole desktop, and is one per
    /// window and panel: two windows' prompt boxes (the same panel id) are
    /// two cards, and removing one leaves the other and the desktop's own.
    /// A click on one names its window and panel.
    #[test]
    fn cards_are_kept_per_window_and_panel() {
        const PROMPT: u32 = 21;
        let card = |window: Option<u32>, title: &str| ProviderCard { window, model: PanelModel { panel: PROMPT, title: title.to_string(), ..PanelModel::default() }, cells: None };
        let mut mirror = Mirror::new();
        mirror.apply(&snapshot(1, vec![terminal(), browser()]));
        let ops = vec![ProviderOp::Card(card(Some(TERMINAL), "Ask about zsh")), ProviderOp::Card(card(Some(BROWSER), "Ask about Zydra")), ProviderOp::Card(card(None, "Menu"))];
        assert!(mirror.apply(&delta(2, ops)).resync.is_empty());
        let held = mirror.provider().unwrap();
        assert_eq!(held.cards.len(), 3);
        assert_eq!(held.card(Some(TERMINAL), PROMPT).unwrap().model.title, "Ask about zsh");
        assert_eq!(held.card(Some(BROWSER), PROMPT).unwrap().model.title, "Ask about Zydra");

        let ops = vec![ProviderOp::Card(card(Some(BROWSER), "Allow?")), ProviderOp::RemoveCard { window: Some(TERMINAL), panel: PROMPT }];
        assert!(mirror.apply(&delta(3, ops)).resync.is_empty());
        let held = mirror.provider().unwrap();
        let titles: Vec<(Option<u32>, &str)> = held.cards.iter().map(|card| (card.window, card.model.title.as_str())).collect();
        assert_eq!(titles, [(Some(BROWSER), "Allow?"), (None, "Menu")]);

        let click = Message::Provider(Provider::CardAction { window: Some(BROWSER), panel: PROMPT, action: 100 });
        let bytes = click.to_frame().unwrap();
        assert_eq!(Message::decode_from_client(&read(&bytes)).unwrap(), Some(click));
    }

    const SIDE: u32 = dock_handle(dock_kind::SIDE_CHAT);

    fn spans(text: &str, style: u8) -> Vec<ChatSpan> {
        vec![ChatSpan { text: text.to_string(), style }]
    }

    /// A side chat with every kind of entry, block and tool body.
    fn chat_model() -> ChatModel {
        let tool_body = vec![
            ToolBody::Diff(ChatDiff {
                path: "src/lib.rs".into(),
                hunks: vec![vec![
                    DiffLine { change: Change::Same, old: 1, new: 1, text: "fn add() {".into(), lit: vec![] },
                    DiffLine { change: Change::Del, old: 2, new: 0, text: "    a - b".into(), lit: vec![(6, 7)] },
                    DiffLine { change: Change::Add, old: 0, new: 2, text: "    a + b".into(), lit: vec![(6, 7)] },
                ]],
            }),
            ToolBody::Output { lines: vec!["test result: ok".into()], more: 40 },
            ToolBody::Note("big.bin: too big to show here".into()),
        ];
        ChatModel {
            handle: SIDE,
            panel: 22,
            page: ChatPage::Chat,
            tabs: vec![ChatTab { label: "General".into(), shown: false, action: 1, close: None }, ChatTab { label: "zsh".into(), shown: true, action: 2, close: Some(3) }],
            stop: Some(4),
            gear: 5,
            harness: "Claude Code".into(),
            chip: Some(("Claude Code".into(), 6)),
            entries: vec![
                ChatEntry::User { text: "why does it fail".into(), attached: vec!["window text, 16 lines".into()] },
                ChatEntry::Agent(vec![
                    ChatBlock::Heading(2, spans("Cause", 0)),
                    ChatBlock::Para(vec![ChatSpan { text: "add ".into(), style: 0 }, ChatSpan { text: "subtracts".into(), style: span::BOLD | span::ITALIC }]),
                    ChatBlock::Item { depth: 1, mark: "3.".into(), spans: spans("cargo test", span::CODE) },
                    ChatBlock::Code { lang: "rust".into(), lines: vec!["a + b".into()] },
                    ChatBlock::Quote(spans("the docs", span::LINK)),
                    ChatBlock::Rule,
                    ChatBlock::Table { head: vec!["a".into(), "b".into()], rows: vec![vec!["1".into(), "2".into()]] },
                    ChatBlock::Chart(vec![ChatBar { label: "idle".into(), shown: "0.4 ms".into(), permille: 36 }]),
                    ChatBlock::Diff(ChatDiff { path: "x.rs".into(), hunks: vec![vec![DiffLine { change: Change::Add, old: 0, new: 1, text: "b".into(), lit: vec![] }]] }),
                ]),
                ChatEntry::Thought,
                ChatEntry::Tool(ChatTool { state: ToolState::Done, verb: "Edit".into(), target: "src/lib.rs".into(), meta: "+1 \u{2212}1".into(), open: true, action: 7, body: tool_body.clone() }),
                ChatEntry::Plan(vec![("Read".into(), PlanState::Done), ("Fix".into(), PlanState::Running), ("Test".into(), PlanState::Pending)]),
                ChatEntry::Note("Switched to Codex".into()),
                ChatEntry::Error("adapter crashed".into()),
                ChatEntry::Stopped("cancelled".into()),
                ChatEntry::Download { label: "\u{2913} report.pdf  2 KB".into(), action: 8 },
                ChatEntry::Button { label: "Remember".into(), action: 9 },
                ChatEntry::Hint("Ask about this window.".into()),
                ChatEntry::Media { image: 3, width: 64, height: 32, alt: "a chart".into(), hint: "click to pause".into(), action: 13 },
            ],
            asked: Some(ChatAsk {
                question: "Allow Edit src/lib.rs (edit)?".into(),
                risk: Some((3, "may send data off this machine.".into())),
                body: tool_body,
                options: vec![
                    ChatOption { label: "Allow".into(), kind: OptionKind::Allow, action: 10, chosen: true },
                    ChatOption { label: "Always allow".into(), kind: OptionKind::Always, action: 11, chosen: false },
                    ChatOption { label: "Reject".into(), kind: OptionKind::Reject, action: 12, chosen: false },
                ],
            }),
            working: Some(("Waiting for you".into(), "Ctrl+C".into())),
            readout: Some("12% \u{00B7} $0.03".into()),
            composer: ChatComposer { text: "and the tests?".into(), caret: 4, selection: Some((0, 3)), placeholder: "Ask Claude Code about zsh".into() },
            hints: vec![("Enter".into(), "send".into())],
            focused: true,
        }
    }

    /// A chat model, every kind of entry in it, comes through postcard in a
    /// provider delta as it went in, after its dock.
    #[test]
    fn a_chat_model_with_every_entry_round_trips_in_a_delta() {
        let dock = ProvidedDock { handle: SIDE, kind: dock_kind::SIDE_CHAT, title: "Chat".into(), ..ProvidedDock::default() };
        let message = delta(4, vec![ProviderOp::Dock(Box::new(dock)), ProviderOp::Chat(Box::new(chat_model()))]);
        let bytes = message.to_frame().unwrap();
        let frame = read(&bytes);
        assert_eq!((frame.family, frame.version), (FAMILY, VERSION));
        assert_eq!(Message::decode_from_server(&frame).unwrap(), Some(message));
        assert!(chat_model().fits());
    }

    /// Everything in a model counts against its caps, empty strings and
    /// empty lists too: each costs a client memory, and a frame holds
    /// millions of them.
    #[test]
    fn a_chat_model_past_a_cap_in_any_of_its_parts_does_not_fit() {
        use crate::chat::{MAX_ITEMS, MAX_TEXT};
        const OVER: usize = MAX_ITEMS + 1;
        type Grow = fn(&mut ChatModel);
        fn agent(model: &mut ChatModel, block: ChatBlock) {
            model.entries.push(ChatEntry::Agent(vec![block]));
        }
        fn diff(hunks: Vec<Vec<DiffLine>>) -> ChatDiff {
            ChatDiff { path: String::new(), hunks }
        }
        let long = || "x".repeat(MAX_TEXT + 1);
        let many: [(&str, Grow); 19] = [
            ("tabs", |model| model.tabs = vec![ChatTab::default(); OVER]),
            ("hints", |model| model.hints = vec![(String::new(), String::new()); OVER]),
            ("attached", |model| model.entries.push(ChatEntry::User { text: String::new(), attached: vec![String::new(); OVER] })),
            ("blocks", |model| model.entries.push(ChatEntry::Agent(vec![ChatBlock::Rule; OVER]))),
            ("spans", |model| agent(model, ChatBlock::Para(vec![ChatSpan::default(); OVER]))),
            ("code lines", |model| agent(model, ChatBlock::Code { lang: String::new(), lines: vec![String::new(); OVER] })),
            ("head cells", |model| agent(model, ChatBlock::Table { head: vec![String::new(); OVER], rows: vec![] })),
            ("rows", |model| agent(model, ChatBlock::Table { head: vec![], rows: vec![vec![]; OVER] })),
            ("cells", |model| agent(model, ChatBlock::Table { head: vec![], rows: vec![vec![String::new(); OVER]] })),
            ("bars", |model| agent(model, ChatBlock::Chart(vec![ChatBar::default(); OVER]))),
            ("hunks", |model| agent(model, ChatBlock::Diff(diff(vec![vec![]; OVER])))),
            ("diff lines", |model| agent(model, ChatBlock::Diff(diff(vec![vec![DiffLine::default(); OVER]])))),
            ("lit words", |model| agent(model, ChatBlock::Diff(diff(vec![vec![DiffLine { lit: vec![(0, 0); OVER], ..DiffLine::default() }]])))),
            ("a tool's body", |model| model.entries.push(ChatEntry::Tool(ChatTool { body: vec![ToolBody::Note(String::new()); OVER], ..ChatTool::default() }))),
            ("output lines", |model| model.entries.push(ChatEntry::Tool(ChatTool { body: vec![ToolBody::Output { lines: vec![String::new(); OVER], more: 0 }], ..ChatTool::default() }))),
            ("plan", |model| model.entries.push(ChatEntry::Plan(vec![(String::new(), PlanState::Done); OVER]))),
            ("a request's body", |model| model.asked = Some(ChatAsk { body: vec![ToolBody::Note(String::new()); OVER], ..ChatAsk::default() })),
            ("a request's hunks", |model| model.asked = Some(ChatAsk { body: vec![ToolBody::Diff(diff(vec![vec![]; OVER]))], ..ChatAsk::default() })),
            ("options", |model| model.asked = Some(ChatAsk { options: vec![ChatOption::default(); OVER], ..ChatAsk::default() })),
        ];
        for (what, grow) in many {
            let mut model = chat_model();
            grow(&mut model);
            assert!(!model.fits(), "{OVER} {what}");
        }
        let words: [(&str, fn(&mut ChatModel, String)); 22] = [
            ("a tab's label", |model, text| model.tabs[0].label = text),
            ("the harness", |model, text| model.harness = text),
            ("the chip", |model, text| model.chip = Some((text, 1))),
            ("working", |model, text| model.working = Some((text, String::new()))),
            ("working's keys", |model, text| model.working = Some((String::new(), text))),
            ("the readout", |model, text| model.readout = Some(text)),
            ("a hint's keys", |model, text| model.hints[0].0 = text),
            ("a hint's words", |model, text| model.hints[0].1 = text),
            ("the composer", |model, text| model.composer.text = text),
            ("the placeholder", |model, text| model.composer.placeholder = text),
            ("a code block's language", |model, text| agent(model, ChatBlock::Code { lang: text, lines: vec![] })),
            ("an item's mark", |model, text| agent(model, ChatBlock::Item { depth: 0, mark: text, spans: vec![] })),
            ("a table cell", |model, text| agent(model, ChatBlock::Table { head: vec![], rows: vec![vec![text]] })),
            ("a bar's value", |model, text| agent(model, ChatBlock::Chart(vec![ChatBar { shown: text, ..ChatBar::default() }]))),
            ("a diff's path", |model, text| agent(model, ChatBlock::Diff(ChatDiff { path: text, hunks: vec![] }))),
            ("a diff line", |model, text| agent(model, ChatBlock::Diff(diff(vec![vec![DiffLine { text, ..DiffLine::default() }]])))),
            ("a tool's meta", |model, text| model.entries.push(ChatEntry::Tool(ChatTool { meta: text, ..ChatTool::default() }))),
            ("a plan's item", |model, text| model.entries.push(ChatEntry::Plan(vec![(text, PlanState::Done)]))),
            ("a picture's hint", |model, text| model.entries.push(ChatEntry::Media { image: 0, width: 1, height: 1, alt: String::new(), hint: text, action: 0 })),
            ("the question", |model, text| model.asked = Some(ChatAsk { question: text, ..ChatAsk::default() })),
            ("the risk", |model, text| model.asked = Some(ChatAsk { risk: Some((1, text)), ..ChatAsk::default() })),
            ("an option's label", |model, text| model.asked = Some(ChatAsk { options: vec![ChatOption { label: text, ..ChatOption::default() }], ..ChatAsk::default() })),
        ];
        for (what, grow) in words {
            let mut model = chat_model();
            grow(&mut model, long());
            assert!(!model.fits(), "too long: {what}");
        }
    }

    /// The images of a provider scene have the ordinary scene's total: a
    /// desktop cannot make a client hold 256 of the largest ones, in a
    /// snapshot or one op at a time. Replacing one keeps the total.
    #[test]
    fn a_provider_scenes_images_stay_within_the_scenes_bytes() {
        use crate::scene::{MAX_IMAGE_BYTES, MAX_PICTURE_SIDE};
        let bytes = usize::from(MAX_PICTURE_SIDE) * usize::from(MAX_PICTURE_SIDE) * 4;
        let image = |id: u32| Image { id, width: MAX_PICTURE_SIDE, height: MAX_PICTURE_SIDE, rgba: vec![0; bytes] };
        let most = (MAX_IMAGE_BYTES / bytes) as u32;
        let scene = |count: u32| Message::Provider(Provider::Snapshot(ProviderSnapshot { revision: 1, images: (0..count).map(image).collect(), ..ProviderSnapshot::default() }));
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&scene(most + 1)).resync, [Resync::Scene], "a snapshot past the total");
        assert!(mirror.provider().is_none());
        assert!(mirror.apply(&scene(most)).resync.is_empty(), "at the total");
        assert!(mirror.apply(&delta(2, vec![ProviderOp::Image(image(0))])).resync.is_empty(), "a held one replaced");
        assert_eq!(mirror.apply(&delta(3, vec![ProviderOp::Image(image(most))])).resync, [Resync::Scene], "one more");
        assert!(mirror.provider().is_none());
    }

    /// The mirror holds a dock's chat model by handle: a second one
    /// replaces it, the dock's removal or a snapshot drops it, and one past
    /// its caps (or past the docks' count) leaves no scene and asks for one.
    #[test]
    fn the_mirror_holds_chat_models_by_dock_and_refuses_one_past_its_caps() {
        let mut mirror = Mirror::new();
        mirror.apply(&snapshot(1, vec![terminal()]));
        let dock = ProvidedDock { handle: SIDE, kind: dock_kind::SIDE_CHAT, ..ProvidedDock::default() };
        assert!(mirror.apply(&delta(2, vec![ProviderOp::Dock(Box::new(dock.clone())), ProviderOp::Chat(Box::new(chat_model()))])).resync.is_empty());
        assert_eq!(mirror.provider().unwrap().chat(SIDE), Some(&chat_model()));

        let typed = ChatModel { composer: ChatComposer { text: "more".into(), caret: 4, ..ChatComposer::default() }, ..chat_model() };
        assert!(mirror.apply(&delta(3, vec![ProviderOp::Chat(Box::new(typed.clone()))])).resync.is_empty());
        let held = mirror.provider().unwrap();
        assert_eq!((held.chats.len(), held.chat(SIDE)), (1, Some(&typed)), "replaced in place");

        assert!(mirror.apply(&delta(4, vec![ProviderOp::RemoveDock(SIDE)])).resync.is_empty());
        assert!(mirror.provider().unwrap().chat(SIDE).is_none(), "the dock's removal drops its chat");

        mirror.apply(&delta(5, vec![ProviderOp::Dock(Box::new(dock)), ProviderOp::Chat(Box::new(chat_model()))]));
        mirror.apply(&snapshot(1, vec![terminal()]));
        assert!(mirror.provider().unwrap().chats.is_empty(), "a snapshot holds no chats");

        let long = ChatModel { entries: vec![ChatEntry::Thought; crate::chat::MAX_ENTRIES + 1], ..chat_model() };
        assert!(!long.fits());
        assert_eq!(mirror.apply(&delta(2, vec![ProviderOp::Chat(Box::new(long))])).resync, [Resync::Scene]);
        assert!(mirror.provider().is_none());

        mirror.apply(&snapshot(1, vec![terminal()]));
        let many = (0..=MAX_DOCKS as u32).map(|kind| ProviderOp::Chat(Box::new(ChatModel { handle: DOCK_HANDLES + kind, ..ChatModel::default() }))).collect();
        assert_eq!(mirror.apply(&delta(2, many)).resync, [Resync::Scene], "more models than docks");
    }

    /// Past a cap, or with a card or image that breaks its limits, the
    /// mirror holds no provider scene and asks for a snapshot.
    #[test]
    fn a_provider_scene_past_its_caps_is_dropped_with_a_resync() {
        let mut mirror = Mirror::new();
        let many = (0..=MAX_WINDOWS as u32).map(|handle| ProvidedWindow { handle, ..ProvidedWindow::default() }).collect();
        assert_eq!(mirror.apply(&snapshot(1, many)).resync, [Resync::Scene]);
        assert!(mirror.provider().is_none());

        let long = PanelModel { panel: 1, entries: vec![ModelEntry::default(); 257], ..PanelModel::default() };
        let bad_image = Image { id: 1, width: 2, height: 2, rgba: vec![0; 4] };
        // A drawn card: within the caps it is held, its cells as sent.
        let drawn = |rows: usize| {
            let panel = crate::scene::Panel { id: 1, rect: crate::common::Rect { left: 0, top: 0, width: 52, height: 3 }, rows: vec![crate::common::Row::default(); rows], ..Default::default() };
            ProviderCard { window: Some(TERMINAL), model: PanelModel { panel: 1, ..PanelModel::default() }, cells: Some(CardCells { panel, detail: None }) }
        };
        mirror.apply(&snapshot(1, vec![terminal()]));
        assert!(mirror.apply(&delta(2, vec![ProviderOp::Card(drawn(3))])).resync.is_empty());
        assert_eq!(mirror.provider().unwrap().card(Some(TERMINAL), 1).unwrap().cells.as_ref().unwrap().panel.rows.len(), 3);
        let past = ProviderOp::Card(drawn(usize::from(crate::validate::MAX_ROWS) + 1));
        for op in [ProviderOp::Card(ProviderCard { window: None, model: long, cells: None }), past, ProviderOp::Image(bad_image)] {
            mirror.apply(&snapshot(1, vec![terminal()]));
            assert_eq!(mirror.apply(&delta(2, vec![ProviderOp::Focus(None), op.clone()])).resync, [Resync::Scene], "{op:?}");
            assert!(mirror.provider().is_none(), "{op:?}");
        }
        let full = ProviderSnapshot {
            revision: 1,
            notifications: (0..MAX_NOTIFICATIONS as u64).map(|id| Notification { id, ..Notification::default() }).collect(),
            ..ProviderSnapshot::default()
        };
        mirror.apply(&Message::Provider(Provider::Snapshot(full)));
        assert!(mirror.provider().is_some());
        let one_more = ProviderOp::Notify(Notification { id: u64::MAX, ..Notification::default() });
        assert_eq!(mirror.apply(&delta(2, vec![one_more])).resync, [Resync::Scene]);
        assert!(mirror.provider().is_none());
    }
}

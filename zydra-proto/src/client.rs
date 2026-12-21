// SPDX-License-Identifier: AGPL-3.0-only
//! A client's side of one connection: frame reading, bounded inflate, the
//! handshake order, the [`Mirror`], Ping to Pong, credit per channel, the
//! mirror's resyncs, clipboard gating and host confirmations. The web app
//! (`proto-web`, over the WebSocket) and the native client (`zydra-client`,
//! over the SSH subsystem) both drive the protocol through [`Session`].
//!
//! [`Session::feed`] takes the server's bytes and answers what changed as
//! [`Events`]; the caller then reads what it draws from
//! [`Session::mirror`]. [`Session::encode`] checks and frames what the
//! caller sends; [`Session::take_outgoing`] hands over the frames the
//! session made itself (Pong, Credit, Resync and the Close of a protocol
//! error), which the caller sends in order.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::ops::{BitOr, BitOrAssign};

use crate::control::{Close, Credit, HostConfirm, HostEntry, RecipeWorkAnswer, RecipesAnswer, Resync, SwitchPhase, SwitchUpdate, Welcome, close};
use crate::deflate::Decompressor;
use crate::mirror::{Commit, Mirror};
use crate::pane::{Pane, PaneOp};
use crate::scene::{Edge, Motion, Scene, SceneOp};
use crate::tile::{Damage, Tile};
use crate::validate::{MAX_CLOSE_REASON, MAX_CREDIT, MAX_ROWS};
use crate::{
    Capability, ClientHandshake, ClipboardMessage, ClipboardTarget, Control, EncodeError, Frame, FrameReader, Message,
    ValidationError,
};

/// Inflated bytes produced per step, so a small chunk that inflates a
/// thousandfold never needs more than this at once.
const INFLATE_STEP: usize = 256 << 10;
/// Frame bytes one [`Session::feed`] may carry, inflated. The relay closes
/// a WebSocket message once it holds 256 KiB, so a message is at most that
/// plus one frame of up to 4 MiB. Past this the stream is hostile: refusing
/// it keeps what one batch collects (pongs, events) bounded.
pub const MAX_MESSAGE: usize = 8 << 20;
/// Words of the dirty-row bitset: one bit per screen row of the tallest pane.
const DIRTY_WORDS: usize = MAX_ROWS as usize / 64;
/// Host confirmations one batch reports, the newest state per dialog: the
/// relay holds one dialog at a time, so more is a hostile stream.
const MAX_BATCH_CONFIRMS: usize = 16;
/// Recipe answers one batch keeps, the newest: the relay answers one ask
/// at a time, so more is a hostile stream.
const MAX_BATCH_RECIPES: usize = 4;

/// How the server's bytes arrive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Framing {
    /// One continuous byte stream in chunks of any size (the SSH
    /// subsystem). With `DEFLATE` accepted, the bytes right after the
    /// `Welcome` frame start the deflate stream, in the same chunk or not.
    Stream,
    /// One WebSocket message per [`Session::feed`]: the `Welcome` alone in
    /// its message, then one sync-flushed deflate chunk per message.
    Messages,
}

/// One connection's protocol state.
pub struct Session {
    framing: Framing,
    reader: FrameReader,
    /// Present once a `Welcome` accepted `DEFLATE`: every later byte is
    /// part of one raw deflate stream.
    inflater: Option<Decompressor>,
    inflated: Vec<u8>,
    core: Core,
}

/// Everything but the byte stream, so frames borrowed from the reader can
/// be handled while it is borrowed.
#[derive(Default)]
struct Core {
    handshake: ClientHandshake,
    mirror: Mirror,
    /// The capabilities the client's `Hello` offered.
    offered: Vec<Capability>,
    hello_sent: bool,
    /// The `Welcome` just handled accepted `DEFLATE`; the stream switches
    /// after the frame.
    deflate_next: bool,
    /// The server sent `Close`: the rest of the stream is ignored.
    closed: bool,
    /// The `Welcome` granted `HOST_CONFIRM`: host confirmations count.
    confirms: bool,
    /// The `Welcome` granted `HOST_ENTRY` too: entry dialogs count.
    entries: bool,
    /// The `Welcome` granted `RECIPE_MANAGE`: recipe answers count.
    recipes: bool,
    /// The `Welcome` granted `RECIPE_AUTHOR`: recipe work answers count.
    work: bool,
    /// The `Welcome` granted `PREDICT`: input acks count.
    predict: bool,
    /// The `Welcome` granted `TERMINAL_COLORS`: the client may send its
    /// terminal's colours.
    colors: bool,
    /// The `Welcome` granted `SWITCH_PHASES`: the relay's switch phases
    /// count, and the client may cancel a fetch.
    switches: bool,
    /// The `Welcome` granted `LOCAL_PACING`: the client may say which
    /// pixel window commits it showed.
    pacing: bool,
    /// The server broke the protocol; the session takes nothing more.
    failed: bool,
    /// Frame bytes handled per channel (families 1 to 3) and not yet
    /// returned as credit.
    unreturned: [u64; 4],
    /// Frames the session made itself, oldest first, one frame each.
    outgoing: Vec<Vec<u8>>,
    /// Per pixel window: the frames of the commits the current feed
    /// finished, from the last keyframe on. Handed over in the feed's
    /// [`Events`], so a hostile server cannot pile up frames across feeds.
    shown: BTreeMap<u32, CommitReady>,
}

/// What one [`Session::feed`] changed, coalesced: the caller reads the
/// mirror after the batch, so one entry per scene, pane or window is
/// enough. Lists keyed by a handle are in ascending handle order.
#[derive(Clone, Debug, Default)]
pub struct Events {
    pub welcome: Option<Welcome>,
    pub scene: Option<SceneChange>,
    /// Pixel windows whose surface size changed; their older pixels are
    /// gone.
    pub tile_sizes: Vec<TileSize>,
    pub panes: Vec<PaneChange>,
    /// The last history page per held pane.
    pub history: Vec<HistoryLoaded>,
    /// Finished tile commits, per window from its last keyframe on.
    pub tiles: Vec<CommitReady>,
    pub pongs: Vec<u64>,
    /// Clipboard copies, the newest per target, kept only when the Hello
    /// offered `CLIPBOARD`.
    pub clipboard: Vec<ClipboardCopy>,
    /// Host confirmations in arrival order, the newest state per dialog,
    /// kept only when the Welcome granted `HOST_CONFIRM`.
    pub confirms: Vec<ConfirmChange>,
    /// Recipe answers in arrival order, kept only when the Welcome granted
    /// `RECIPE_MANAGE` and only those within the limits
    /// (`RecipesAnswer::is_consistent`).
    pub recipes: Vec<RecipesAnswer>,
    /// Recipe work answers in arrival order, kept only when the Welcome
    /// granted `RECIPE_AUTHOR` and only those within the limits
    /// (`RecipeWorkAnswer::is_consistent`).
    pub work: Vec<RecipeWorkAnswer>,
    /// The newest `InputAck` of the batch, kept only when the Welcome
    /// granted `PREDICT`: how many `Key` and `Text` inputs the desktop has
    /// taken. The panes in this batch and before show their echo.
    pub ack: Option<u64>,
    /// The newest switch phase of the batch, kept only when the Welcome
    /// granted `SWITCH_PHASES` (`Control::Switch`).
    pub switch: Option<SwitchPhase>,
    /// Resyncs the session queued, in order.
    pub resyncs: Vec<Resync>,
    /// The server's `Close`; the rest of the stream is ignored.
    pub close: Option<Close>,
    /// The server broke the protocol: the session queued a `Close` with
    /// this code and takes nothing more.
    pub error: Option<Fatal>,
}

/// A scene snapshot or delta that applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SceneChange {
    pub revision: u64,
    pub snapshot: bool,
    pub parts: SceneParts,
    /// Windows changed or removed.
    pub windows: Vec<u32>,
    /// Panels changed or removed.
    pub panels: Vec<u32>,
    /// How the batch's changes come on screen: `Snap` when a snapshot or a
    /// delta with `Motion(Snap)` applied, else `Animate`.
    pub motion: Motion,
    /// The last `Bounce` of the batch.
    pub bounce: Option<Edge>,
}

/// Which parts of the scene changed, as bits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SceneParts(pub u32);

impl SceneParts {
    pub const SCREEN: Self = Self(1);
    pub const THEME: Self = Self(1 << 1);
    pub const WORKSPACES: Self = Self(1 << 2);
    pub const WINDOWS: Self = Self(1 << 3);
    pub const ORDER: Self = Self(1 << 4);
    pub const FOCUS: Self = Self(1 << 5);
    pub const PANELS: Self = Self(1 << 6);
    pub const POINTER: Self = Self(1 << 7);
    pub const NOTIFICATIONS: Self = Self(1 << 8);
    // The parts below change only for a `RICH_SCENE` client
    // (`Mirror::rich`).
    pub const CAMERA: Self = Self(1 << 9);
    pub const STRIP: Self = Self(1 << 10);
    pub const OVERVIEW: Self = Self(1 << 11);
    pub const REDUCED_MOTION: Self = Self(1 << 12);
    pub const IMAGES: Self = Self(1 << 13);
    pub const MODE: Self = Self(1 << 14);
    pub const PHONE_WINDOWS: Self = Self(1 << 15);
    /// Changes only for a `COSMOJA` client (`Mirror::cosmoja`).
    pub const COSMOJA: Self = Self(1 << 16);
    /// Every part: a snapshot.
    pub const ALL: Self = Self(u32::MAX >> (u32::BITS as usize - Self::NAMES.len()));
    /// The part names by bit, as `proto-web`'s event batch spells them.
    pub const NAMES: [&'static str; 17] = [
        "screen",
        "theme",
        "workspaces",
        "windows",
        "order",
        "focus",
        "panels",
        "pointer",
        "notifications",
        "camera",
        "strip",
        "overview",
        "reduced_motion",
        "images",
        "mode",
        "phone_windows",
        "cosmoja",
    ];

    pub fn contains(self, part: Self) -> bool {
        self.0 & part.0 == part.0
    }
}

impl BitOr for SceneParts {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for SceneParts {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TileSize {
    pub window: u32,
    pub width: u32,
    pub height: u32,
}

/// A pane snapshot or delta that applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaneChange {
    pub pane: u32,
    pub revision: u64,
    /// Every row changed (a snapshot or a resize).
    pub full: bool,
    /// Changed screen rows as `[first, count]` runs.
    pub rows: Vec<[u16; 2]>,
    pub parts: PaneParts,
}

/// Which parts of a pane changed, as bits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PaneParts(pub u16);

impl PaneParts {
    pub const SIZE: Self = Self(1);
    pub const TOP: Self = Self(1 << 1);
    pub const HISTORY: Self = Self(1 << 2);
    pub const CURSOR: Self = Self(1 << 3);
    pub const SELECTION: Self = Self(1 << 4);
    pub const LINKS: Self = Self(1 << 5);
    pub const MARKS: Self = Self(1 << 6);
    pub const MODES: Self = Self(1 << 7);
    pub const CWD: Self = Self(1 << 8);
    /// The PTY's echo and canonical bits (`PaneOp::Line`).
    pub const LINE: Self = Self(1 << 9);
    /// Every part: a snapshot.
    pub const ALL: Self = Self((1 << Self::NAMES.len()) - 1);
    /// The part names by bit, as `proto-web`'s event batch spells them.
    pub const NAMES: [&'static str; 10] = ["size", "top", "history", "cursor", "selection", "links", "marks", "modes", "cwd", "line"];

    pub fn contains(self, part: Self) -> bool {
        self.0 & part.0 == part.0
    }
}

impl BitOr for PaneParts {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for PaneParts {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// A history page the mirror took for a pane it holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryLoaded {
    pub pane: u32,
    pub start: u64,
    pub count: u32,
    pub first_existing: u64,
    /// False when the page was for an older pane revision.
    pub applied: bool,
}

/// A window's finished commits from its last keyframe on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitReady {
    pub window: u32,
    /// The newest commit in `rects`.
    pub commit: u64,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
    /// The frames in arrival order.
    pub rects: Vec<Damage>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardCopy {
    pub target: ClipboardTarget,
    pub text: String,
}

/// A host confirmation dialog's newest state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfirmChange {
    /// Show the dialog, or replace the one with its id.
    Show(HostConfirm),
    /// Show the dialog with a text field, or replace the one with its id.
    Entry(HostEntry),
    /// The dialog with this id closed.
    Closed(u32),
}

impl ConfirmChange {
    pub fn id(&self) -> u32 {
        match self {
            Self::Show(confirm) => confirm.id,
            Self::Entry(entry) => entry.confirm.id,
            Self::Closed(id) => *id,
        }
    }
}

/// A protocol error from the server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fatal {
    /// The `close` code the session sent.
    pub code: u16,
    pub message: String,
}

impl Fatal {
    fn protocol(message: impl Into<String>) -> Self {
        Self { code: close::PROTOCOL_ERROR, message: message.into() }
    }
}

/// [`Session::feed`] after the session failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Failed;

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the connection failed earlier")
    }
}

impl core::error::Error for Failed {}

/// Why [`Session::encode`] refused a message. Nothing was sent, and the
/// connection stays open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SendError {
    /// A second `Hello`.
    HelloSent,
    /// Input, `Ping` or a host confirmation answer before the `Welcome`.
    BeforeWelcome,
    /// A message the caller does not send: only `Hello`, `Ping`, `Close`,
    /// input and (with `HOST_CONFIRM` granted) host confirmation answers go
    /// through `encode`; the session sends the rest.
    NotSent,
    /// The server would refuse it (`Message::validate_from_client`).
    Invalid(ValidationError),
    /// It does not fit in one frame.
    TooLarge(EncodeError),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HelloSent => f.write_str("Hello was sent already"),
            Self::BeforeWelcome => f.write_str("nothing but Hello and Close before the Welcome"),
            Self::NotSent => {
                f.write_str("only Hello, Ping, Close, input and host confirmation answers are sent through encode")
            }
            Self::Invalid(error) => error.fmt(f),
            Self::TooLarge(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for SendError {}

/// What one feed changed, before the end-of-feed reads of the mirror turn
/// it into [`Events`].
#[derive(Default)]
struct Batch {
    welcome: Option<Welcome>,
    scene: Option<SceneDirty>,
    panes: BTreeMap<u32, PaneDirty>,
    history: BTreeMap<u32, HistoryLoaded>,
    sizes: BTreeMap<u32, (u32, u32)>,
    /// Resyncs sent, in order, and the targets already asked as keys.
    resyncs: Vec<Resync>,
    resynced: BTreeSet<(u8, u32)>,
    pongs: Vec<u64>,
    /// The newest copy per target: a newer copy replaces the clipboard's
    /// text anyway, and it bounds what a batch holds.
    copies: Vec<ClipboardCopy>,
    confirms: Vec<ConfirmChange>,
    recipes: Vec<RecipesAnswer>,
    work: Vec<RecipeWorkAnswer>,
    ack: Option<u64>,
    switch: Option<SwitchPhase>,
    close: Option<Close>,
    error: Option<Fatal>,
}

impl Batch {
    /// A dialog's newest state, at its arrival's place.
    fn confirm(&mut self, change: ConfirmChange) {
        let id = change.id();
        self.confirms.retain(|held| held.id() != id);
        if self.confirms.len() == MAX_BATCH_CONFIRMS {
            self.confirms.remove(0);
        }
        self.confirms.push(change);
    }
}

#[derive(Default)]
struct SceneDirty {
    snapshot: bool,
    parts: SceneParts,
    windows: BTreeSet<u32>,
    panels: BTreeSet<u32>,
    motion: Motion,
    bounce: Option<Edge>,
}

#[derive(Default)]
struct PaneDirty {
    full: bool,
    rows: [u64; DIRTY_WORDS],
    parts: PaneParts,
}

impl PaneDirty {
    /// Marks screen rows `first` to `end - 1` changed.
    fn mark(&mut self, first: usize, end: usize) {
        for row in first..end.min(MAX_ROWS as usize) {
            self.rows[row / 64] |= 1 << (row % 64);
        }
    }

    /// The changed rows below `rows` as `[first, count]` runs.
    fn ranges(&self, rows: u16) -> Vec<[u16; 2]> {
        let mut ranges: Vec<[u16; 2]> = Vec::new();
        for row in 0..rows.min(MAX_ROWS) {
            if self.rows[usize::from(row) / 64] & (1 << (row % 64)) == 0 {
                continue;
            }
            match ranges.last_mut() {
                Some([first, count]) if *first + *count == row => *count += 1,
                _ => ranges.push([row, 1]),
            }
        }
        ranges
    }
}

fn control_frame(control: Control) -> Vec<u8> {
    crate::body_frame(&Sent(&control), crate::control::FAMILY, crate::control::VERSION).expect("a control message fits in a frame")
}

/// A control a client sends, encoded to the same bytes as `Control`'s own
/// encoding. Only the client's variants have an arm, so a client links no
/// encoder of the server's controls (`Welcome`, `HostConfirm`, the recipe
/// answers): the web app's wasm has a size budget (`flake.nix`,
/// protoWebFor). The indices are the variants' places in `Control`; a test
/// checks each against `Control`'s encoding.
pub(crate) struct Sent<'a>(pub(crate) &'a Control);

impl serde::Serialize for Sent<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Control::Hello(hello) => serializer.serialize_newtype_variant("Control", 0, "Hello", hello),
            Control::Ping(value) => serializer.serialize_newtype_variant("Control", 2, "Ping", value),
            Control::Pong(value) => serializer.serialize_newtype_variant("Control", 3, "Pong", value),
            Control::Credit(credit) => serializer.serialize_newtype_variant("Control", 4, "Credit", credit),
            Control::Resync(resync) => serializer.serialize_newtype_variant("Control", 5, "Resync", resync),
            Control::Close(close) => serializer.serialize_newtype_variant("Control", 6, "Close", close),
            Control::HostConfirmAnswer(answer) => serializer.serialize_newtype_variant("Control", 8, "HostConfirmAnswer", answer),
            // Every control `Session::encode` lets a client send needs an arm here.
            Control::HostEntryAnswer(answer) => serializer.serialize_newtype_variant("Control", 15, "HostEntryAnswer", answer),
            Control::TerminalColors(colors) => serializer.serialize_newtype_variant("Control", 17, "TerminalColors", colors),
            Control::Switch(update) => serializer.serialize_newtype_variant("Control", 18, "Switch", update),
            Control::TileShown(shown) => serializer.serialize_newtype_variant("Control", 22, "TileShown", shown),
            // `Session::encode` and the session's own frames pass only the
            // variants above.
            _ => Err(serde::ser::Error::custom("not a control a client sends")),
        }
    }
}

fn frame_error(error: crate::FrameError) -> Fatal {
    Fatal { code: error.close_code(), message: error.to_string() }
}

impl Session {
    pub fn new(framing: Framing) -> Self {
        Self { framing, reader: FrameReader::new(), inflater: None, inflated: Vec::new(), core: Core::default() }
    }

    pub fn framing(&self) -> Framing {
        self.framing
    }

    /// Takes the next bytes from the server. With [`Framing::Messages`]
    /// that is one whole WebSocket message of at most [`MAX_MESSAGE`]
    /// inflated; with [`Framing::Stream`] any chunk, with at most
    /// [`MAX_MESSAGE`] inflated per call. Queues Pong, Credit (at most
    /// `MAX_CREDIT` per frame) and Resync frames, and on a protocol error a
    /// `Close` with the error's code. Fails only once the session has
    /// failed before.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Events, Failed> {
        if self.core.failed {
            return Err(Failed);
        }
        let mut batch = Batch::default();
        if !self.core.closed
            && let Err(fatal) = self.consume(bytes, &mut batch)
        {
            let mut reason = String::new();
            for char in fatal.message.chars().filter(|char| !char.is_control()) {
                if reason.len() + char.len_utf8() > MAX_CLOSE_REASON {
                    break;
                }
                reason.push(char);
            }
            self.core.outgoing.push(control_frame(Control::Close(Close { code: fatal.code, reason })));
            self.core.failed = true;
            batch.error = Some(fatal);
        }
        if !self.core.failed && !self.core.closed {
            self.core.return_credit();
        }
        Ok(self.core.finish(batch))
    }

    fn consume(&mut self, bytes: &[u8], batch: &mut Batch) -> Result<(), Fatal> {
        let Self { framing, reader, inflater, inflated, core } = self;
        let mut input = bytes;
        if inflater.is_none() {
            if bytes.len() > MAX_MESSAGE {
                return Err(Fatal::protocol("a message over 8 MiB"));
            }
            while !core.closed
                && let Some(frame) = reader.read(&mut input).map_err(frame_error)?
            {
                core.handle(&frame, batch)?;
                if core.deflate_next {
                    core.deflate_next = false;
                    // The Welcome frame just ended, so the reader holds no
                    // part of a later frame: the rest of the input is the
                    // start of the deflate stream.
                    if *framing == Framing::Messages && (!input.is_empty() || reader.buffered() != 0) {
                        return Err(Fatal::protocol("bytes after the Welcome in its message"));
                    }
                    *inflater = Some(Decompressor::new());
                    break;
                }
            }
        }
        let Some(inflater) = inflater else { return Ok(()) };
        let mut total = 0usize;
        while !core.closed {
            inflated.clear();
            let more = inflater.decompress(&mut input, inflated, INFLATE_STEP).map_err(|error| Fatal::protocol(error.to_string()))?;
            total += inflated.len();
            if total > MAX_MESSAGE {
                return Err(Fatal::protocol("a message inflating past 8 MiB"));
            }
            let mut data = &inflated[..];
            while !core.closed
                && let Some(frame) = reader.read(&mut data).map_err(frame_error)?
            {
                core.handle(&frame, batch)?;
            }
            if !more {
                if !input.is_empty() {
                    return Err(Fatal::protocol("the deflate stream stopped before the message's end"));
                }
                break;
            }
        }
        Ok(())
    }

    /// Encodes one message from the caller as a frame to send now, checked
    /// against the handshake order and the server's validation, so the
    /// server never closes the connection for it. The caller stamps input
    /// with the scene and pane revisions it drew.
    pub fn encode(&mut self, message: Message) -> Result<Vec<u8>, SendError> {
        let welcome = self.core.handshake.has_welcome();
        match &message {
            Message::Control(Control::Hello(_)) if self.core.hello_sent => return Err(SendError::HelloSent),
            Message::Control(Control::Hello(_) | Control::Close(_)) => {}
            Message::Control(Control::Ping(_) | Control::HostConfirmAnswer(_) | Control::HostEntryAnswer(_)) | Message::Input(_) if !welcome => {
                return Err(SendError::BeforeWelcome);
            }
            Message::Control(Control::Ping(_)) | Message::Input(_) => {}
            // An answer to a dialog the server sent (README, "Host
            // confirmations").
            Message::Control(Control::HostConfirmAnswer(_)) if self.core.confirms => {}
            Message::Control(Control::HostEntryAnswer(_)) if self.core.entries => {}
            Message::Control(Control::TerminalColors(_)) if welcome && self.core.colors => {}
            Message::Control(Control::Switch(SwitchUpdate::Cancel)) if welcome && self.core.switches => {}
            Message::Control(Control::TileShown(_)) if welcome && self.core.pacing => {}
            _ => return Err(SendError::NotSent),
        }
        message.validate_from_client().map_err(SendError::Invalid)?;
        // Only the families matched above, so a client links no encoder of
        // the server's messages.
        let bytes = match &message {
            Message::Control(body) => crate::body_frame(&Sent(body), crate::control::FAMILY, crate::control::VERSION),
            Message::Input(body) => crate::body_frame(body, crate::input::FAMILY, crate::input::VERSION),
            _ => return Err(SendError::NotSent),
        }
        .map_err(SendError::TooLarge)?;
        if let Message::Control(Control::Hello(hello)) = message {
            self.core.hello_sent = true;
            self.core.offered = hello.capabilities;
        }
        Ok(bytes)
    }

    /// Queues `Resync(target)` when the caller cannot draw what it holds (a
    /// tile commit that failed to decode). False, with nothing queued,
    /// before the Welcome or once the stream ended (the server closed it or
    /// the session failed).
    pub fn resync(&mut self, target: Resync) -> bool {
        if !self.core.handshake.has_welcome() || self.core.closed || self.core.failed {
            return false;
        }
        self.core.outgoing.push(control_frame(Control::Resync(target)));
        true
    }

    /// The frames the session queued itself, oldest first, one frame per
    /// entry: a stream writes them in order, a WebSocket sends one message
    /// each.
    pub fn take_outgoing(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.core.outgoing)
    }

    /// Frames waiting in [`Session::take_outgoing`].
    pub fn outgoing(&self) -> usize {
        self.core.outgoing.len()
    }

    pub fn mirror(&self) -> &Mirror {
        &self.core.mirror
    }

    pub fn has_welcome(&self) -> bool {
        self.core.handshake.has_welcome()
    }

    /// The server sent `Close`.
    pub fn closed(&self) -> bool {
        self.core.closed
    }

    /// The server broke the protocol.
    pub fn failed(&self) -> bool {
        self.core.failed
    }
}

impl Core {
    fn handle(&mut self, frame: &Frame<'_>, batch: &mut Batch) -> Result<(), Fatal> {
        if let Some(count) = self.unreturned.get_mut(usize::from(frame.family)).filter(|_| frame.family != 0) {
            *count = count.saturating_add(frame.size() as u64);
        }
        let message = match self.handshake.receive(frame) {
            Ok(Some(Message::Clipboard(copy))) => {
                self.clipboard(copy, batch);
                return Ok(());
            }
            Ok(Some(message)) => message,
            Ok(None) => return Ok(()),
            Err(error) => return Err(Fatal { code: error.close_code(), message: error.to_string() }),
        };
        match &message {
            Message::Control(Control::Welcome(welcome)) => {
                if welcome.capabilities.contains(&Capability::DEFLATE) {
                    if !self.offered.contains(&Capability::DEFLATE) {
                        return Err(Fatal::protocol("the server enabled DEFLATE, which the client did not offer"));
                    }
                    self.deflate_next = true;
                }
                batch.welcome = Some(welcome.clone());
                self.confirms = welcome.capabilities.contains(&Capability::HOST_CONFIRM)
                    && self.offered.contains(&Capability::HOST_CONFIRM);
                self.recipes = welcome.capabilities.contains(&Capability::RECIPE_MANAGE)
                    && self.offered.contains(&Capability::RECIPE_MANAGE);
                self.entries = self.confirms
                    && welcome.capabilities.contains(&Capability::HOST_ENTRY)
                    && self.offered.contains(&Capability::HOST_ENTRY);
                self.work = welcome.capabilities.contains(&Capability::RECIPE_AUTHOR)
                    && self.offered.contains(&Capability::RECIPE_AUTHOR);
                self.predict = welcome.capabilities.contains(&Capability::PREDICT)
                    && self.offered.contains(&Capability::PREDICT);
                self.colors = welcome.capabilities.contains(&Capability::TERMINAL_COLORS)
                    && self.offered.contains(&Capability::TERMINAL_COLORS);
                self.switches = welcome.capabilities.contains(&Capability::SWITCH_PHASES)
                    && self.offered.contains(&Capability::SWITCH_PHASES);
                self.pacing = welcome.capabilities.contains(&Capability::LOCAL_PACING)
                    && self.offered.contains(&Capability::LOCAL_PACING);
            }
            Message::Control(Control::Ping(value)) => self.outgoing.push(control_frame(Control::Pong(*value))),
            Message::Control(Control::Pong(value)) => batch.pongs.push(*value),
            Message::Control(Control::Close(close)) => {
                batch.close = Some(close.clone());
                self.closed = true;
            }
            // Kept only when the Welcome granted `HOST_CONFIRM`; a dialog
            // that breaks the limits is dropped (`HostConfirm::is_consistent`).
            Message::Control(Control::HostConfirm(confirm)) if self.confirms && confirm.is_consistent() => {
                batch.confirm(ConfirmChange::Show(confirm.clone()));
            }
            Message::Control(Control::HostEntry(entry)) if self.entries && entry.is_consistent() => {
                batch.confirm(ConfirmChange::Entry(entry.clone()));
            }
            Message::Control(Control::HostConfirmClosed(id)) if self.confirms => batch.confirm(ConfirmChange::Closed(*id)),
            Message::Control(Control::Recipes(answer)) if self.recipes && answer.is_consistent() => {
                if batch.recipes.len() == MAX_BATCH_RECIPES {
                    batch.recipes.remove(0);
                }
                batch.recipes.push(answer.clone());
            }
            Message::Control(Control::RecipeWork(answer)) if self.work && answer.is_consistent() => {
                if batch.work.len() == MAX_BATCH_RECIPES {
                    batch.work.remove(0);
                }
                batch.work.push(answer.clone());
            }
            Message::Control(Control::InputAck(inputs)) if self.predict => batch.ack = Some(*inputs),
            // Only the newest phase counts; one whose words break the limit is
            // dropped.
            Message::Control(Control::Switch(SwitchUpdate::Phase(phase))) if self.switches && switch_consistent(phase) => batch.switch = Some(phase.clone()),
            Message::Scene(scene) => self.scene(scene, &message, batch),
            Message::Pane(pane) => self.pane(pane, &message, batch),
            Message::Tile(tile) => self.tile(tile, &message, batch),
            // Client-only messages never get here: the handshake refuses
            // them; clipboard copies were taken above.
            Message::Control(_) | Message::Input(_) | Message::Clipboard(_) => {}
        }
        Ok(())
    }

    /// A copy for this device's clipboard (README, "Clipboard"): kept only
    /// when the Hello offered `CLIPBOARD` and the text is within
    /// `clipboard::MAX_TEXT`.
    fn clipboard(&self, copy: ClipboardMessage, batch: &mut Batch) {
        if !self.offered.contains(&Capability::CLIPBOARD) || !copy.is_consistent() {
            return;
        }
        let ClipboardMessage::Copy { target, text } = copy;
        batch.copies.retain(|held| held.target != target);
        batch.copies.push(ClipboardCopy { target, text });
    }

    fn apply(&mut self, message: &Message, batch: &mut Batch) {
        let outcome = self.mirror.apply(message);
        for resync in outcome.resync {
            let key = match resync {
                Resync::All => (0, 0),
                Resync::Scene => (1, 0),
                Resync::Pane(pane) => (2, pane),
                Resync::Tile(window) => (3, window),
            };
            if batch.resynced.insert(key) {
                self.outgoing.push(control_frame(Control::Resync(resync)));
                batch.resyncs.push(resync);
            }
        }
        if let Some(commit) = outcome.commit {
            self.show(commit);
        }
    }

    fn scene(&mut self, scene: &Scene, message: &Message, batch: &mut Batch) {
        let before = self.mirror.scene();
        let revision = before.map(|held| held.revision);
        // Windows and panels held before the delta, for the removals among
        // its ops: only those are reported once gone.
        let (mut removed_windows, mut removed_panels) = (BTreeSet::new(), BTreeSet::new());
        if let (Scene::Delta(delta), Some(before)) = (scene, before) {
            for op in &delta.ops {
                match op {
                    SceneOp::RemoveWindow(handle) => {
                        removed_windows.insert(*handle);
                    }
                    SceneOp::RemovePanel(id) => {
                        removed_panels.insert(*id);
                    }
                    _ => {}
                }
            }
            if !removed_windows.is_empty() {
                let held: BTreeSet<u32> = before.windows.iter().map(|window| window.handle).collect();
                removed_windows.retain(|handle| held.contains(handle));
            }
            if !removed_panels.is_empty() {
                let held: BTreeSet<u32> = before.panels.iter().map(|panel| panel.id).collect();
                removed_panels.retain(|id| held.contains(id));
            }
        }
        self.apply(message, batch);
        let Some(after) = self.mirror.scene() else { return };
        let applied = match scene {
            Scene::Snapshot(_) | Scene::RichSnapshot(_) | Scene::CosmojaSnapshot(_) => after.revision == scene.revision(),
            Scene::Delta(delta) => after.revision == delta.revision && revision.and_then(|held| held.checked_add(1)) == Some(after.revision),
        };
        // Not applied: stale, a gap (a resync is out) or over a cap.
        if !applied {
            return;
        }
        let change = batch.scene.get_or_insert_with(SceneDirty::default);
        let Scene::Delta(delta) = scene else {
            change.snapshot = true;
            change.parts = SceneParts::ALL;
            change.motion = Motion::Snap;
            return;
        };
        let (mut windows, mut panels) = (BTreeSet::new(), BTreeSet::new());
        for op in &delta.ops {
            match op {
                SceneOp::Screen(_) => change.parts |= SceneParts::SCREEN,
                SceneOp::Theme(_) => change.parts |= SceneParts::THEME,
                SceneOp::Workspaces { .. } => change.parts |= SceneParts::WORKSPACES,
                SceneOp::Window(window) => {
                    windows.insert(window.handle);
                }
                SceneOp::Title { window, .. } | SceneOp::Place { window, .. } => {
                    windows.insert(*window);
                }
                SceneOp::ZOrder(_) => change.parts |= SceneParts::ORDER | SceneParts::WINDOWS,
                SceneOp::Focus(_) => change.parts |= SceneParts::FOCUS,
                SceneOp::Panel(panel) => {
                    panels.insert(panel.id);
                }
                SceneOp::PanelDetail(detail) => {
                    panels.insert(detail.panel);
                }
                SceneOp::Model(model) => {
                    panels.insert(model.panel);
                }
                SceneOp::Image(_) => change.parts |= SceneParts::IMAGES,
                SceneOp::Camera(_) => change.parts |= SceneParts::CAMERA,
                SceneOp::Strip(_) => change.parts |= SceneParts::STRIP,
                SceneOp::Overview(_) => change.parts |= SceneParts::OVERVIEW,
                SceneOp::ReducedMotion(_) => change.parts |= SceneParts::REDUCED_MOTION,
                SceneOp::Mode(_) => change.parts |= SceneParts::MODE,
                SceneOp::PhoneWindows(_) => change.parts |= SceneParts::PHONE_WINDOWS,
                SceneOp::Cosmoja(_) => change.parts |= SceneParts::COSMOJA,
                SceneOp::Motion(Motion::Snap) => change.motion = Motion::Snap,
                SceneOp::Motion(Motion::Animate) => {}
                SceneOp::Bounce(edge) => change.bounce = Some(*edge),
                SceneOp::PanelRows { panel, .. } | SceneOp::PanelSelect { panel, .. } => {
                    panels.insert(*panel);
                }
                SceneOp::Pointer(_) => change.parts |= SceneParts::POINTER,
                SceneOp::Notify(_) | SceneOp::Dismiss(_) => change.parts |= SceneParts::NOTIFICATIONS,
                SceneOp::RemoveWindow(_) | SceneOp::RemovePanel(_) => {}
            }
        }
        // Ops on handles the scene does not hold change nothing: report only
        // what it holds now, and what it held before and lost.
        if !windows.is_empty() {
            let held: BTreeSet<u32> = after.windows.iter().map(|window| window.handle).collect();
            windows.retain(|handle| held.contains(handle));
        }
        if !panels.is_empty() {
            let held: BTreeSet<u32> = after.panels.iter().map(|panel| panel.id).collect();
            panels.retain(|id| held.contains(id));
        }
        windows.append(&mut removed_windows);
        panels.append(&mut removed_panels);
        if !windows.is_empty() {
            change.parts |= SceneParts::WINDOWS;
            change.windows.append(&mut windows);
        }
        if !panels.is_empty() {
            change.parts |= SceneParts::PANELS;
            change.panels.append(&mut panels);
        }
    }

    fn pane(&mut self, pane: &Pane, message: &Message, batch: &mut Batch) {
        let handle = pane.pane();
        let before = self.mirror.pane(handle).map(|held| held.revision());
        self.apply(message, batch);
        let after = self.mirror.pane(handle).map(|held| held.revision());
        match pane {
            Pane::Snapshot(snapshot) if after == Some(snapshot.revision) => {
                let change = batch.panes.entry(handle).or_default();
                change.full = true;
                change.parts = PaneParts::ALL;
            }
            Pane::Delta(delta) if after == Some(delta.revision) && before.and_then(|held| held.checked_add(1)) == after => {
                let change = batch.panes.entry(handle).or_default();
                for op in &delta.ops {
                    match op {
                        PaneOp::Resize(_) => {
                            change.full = true;
                            change.parts |= PaneParts::SIZE;
                        }
                        PaneOp::Rows { first, rows } => {
                            change.mark(usize::from(*first), usize::from(*first).saturating_add(rows.len()));
                        }
                        PaneOp::Cells { row, .. } => change.mark(usize::from(*row), usize::from(*row) + 1),
                        PaneOp::Scroll { top, bottom, lines, history } => {
                            change.mark(usize::from(*top), usize::from(*bottom));
                            if *history && *top == 0 && *lines > 0 {
                                change.parts |= PaneParts::TOP | PaneParts::HISTORY | PaneParts::MARKS;
                            }
                        }
                        PaneOp::Cursor(_) => change.parts |= PaneParts::CURSOR,
                        PaneOp::Selection(_) => change.parts |= PaneParts::SELECTION,
                        PaneOp::Link(_) | PaneOp::DropLink(_) => change.parts |= PaneParts::LINKS,
                        PaneOp::Mark(_) => change.parts |= PaneParts::MARKS,
                        PaneOp::History(_) => change.parts |= PaneParts::HISTORY | PaneParts::MARKS,
                        PaneOp::Modes(_) => change.parts |= PaneParts::MODES,
                        PaneOp::Cwd(_) => change.parts |= PaneParts::CWD,
                        PaneOp::Line(_) => change.parts |= PaneParts::LINE,
                    }
                }
            }
            // Pages for panes the mirror does not hold report nothing; the
            // last page of a pane in the batch stands for it.
            Pane::History(page) if after.is_some() => {
                batch.history.insert(
                    handle,
                    HistoryLoaded {
                        pane: handle,
                        start: page.start,
                        count: page.rows.len() as u32,
                        first_existing: page.first_existing,
                        applied: before == Some(page.revision),
                    },
                );
            }
            // Not applied: stale, a gap or over a cap (a resync is out).
            _ => {}
        }
    }

    fn tile(&mut self, tile: &Tile, message: &Message, batch: &mut Batch) {
        self.apply(message, batch);
        if let Tile::Size { window, width, height } = *tile
            && self.mirror.tile(window).is_some_and(|held| held.size() == (width, height))
        {
            // The old pixels are gone, with any commit this batch finished.
            self.shown.remove(&window);
            batch.sizes.insert(window, (width, height));
        }
    }

    /// Keeps a finished commit's frames for the caller: after what this
    /// batch already finished for the window, unless the commit is a
    /// keyframe, which replaces them.
    fn show(&mut self, commit: Commit) {
        match self.shown.get_mut(&commit.window) {
            Some(shown) if !commit.keyframe => {
                shown.commit = commit.commit;
                shown.rects.extend(commit.rects);
            }
            _ => {
                self.shown.insert(
                    commit.window,
                    CommitReady {
                        window: commit.window,
                        commit: commit.commit,
                        keyframe: commit.keyframe,
                        width: commit.width,
                        height: commit.height,
                        rects: commit.rects,
                    },
                );
            }
        }
    }

    /// Credit for every frame handled, per channel, at most `MAX_CREDIT`
    /// per frame.
    fn return_credit(&mut self) {
        for channel in 1..=3u8 {
            let mut left = core::mem::take(&mut self.unreturned[usize::from(channel)]);
            while left > 0 {
                let bytes = left.min(u64::from(MAX_CREDIT)) as u32;
                self.outgoing.push(control_frame(Control::Credit(Credit { channel, bytes })));
                left -= u64::from(bytes);
            }
        }
    }

    /// The batch as events, read against the mirror as it stands after the
    /// feed: what it dropped meanwhile (a window gone) is not reported.
    fn finish(&mut self, batch: Batch) -> Events {
        let mirror = &self.mirror;
        let shown = core::mem::take(&mut self.shown);
        let scene = match (batch.scene, mirror.scene()) {
            (Some(change), Some(scene)) => Some(SceneChange {
                revision: scene.revision,
                snapshot: change.snapshot,
                parts: change.parts,
                windows: change.windows.into_iter().collect(),
                panels: change.panels.into_iter().collect(),
                motion: change.motion,
                bounce: change.bounce,
            }),
            _ => None,
        };
        let tile_sizes = batch
            .sizes
            .into_iter()
            .filter(|(window, _)| mirror.tile(*window).is_some())
            .map(|(window, (width, height))| TileSize { window, width, height })
            .collect();
        let panes = batch
            .panes
            .into_iter()
            .filter_map(|(pane, change)| {
                let held = mirror.pane(pane)?;
                let size = held.size();
                let rows = if change.full { vec![[0, size.rows]] } else { change.ranges(size.rows) };
                Some(PaneChange { pane, revision: held.revision(), full: change.full, rows, parts: change.parts })
            })
            .collect();
        Events {
            welcome: batch.welcome,
            scene,
            tile_sizes,
            panes,
            history: batch.history.into_values().collect(),
            tiles: shown.into_values().filter(|ready| mirror.tile(ready.window).is_some()).collect(),
            pongs: batch.pongs,
            clipboard: batch.copies,
            confirms: batch.confirms,
            recipes: batch.recipes,
            work: batch.work,
            ack: batch.ack,
            switch: batch.switch,
            resyncs: batch.resyncs,
            close: batch.close,
            error: batch.error,
        }
    }
}


/// A switch phase within the limits: its reason or notice at most
/// `MAX_SWITCH_REASON` bytes, a percentage at most 100.
fn switch_consistent(phase: &SwitchPhase) -> bool {
    match phase {
        SwitchPhase::Failed { reason } => reason.len() <= crate::control::MAX_SWITCH_REASON,
        SwitchPhase::Restarting { notice: Some(notice) } => notice.len() <= crate::control::MAX_SWITCH_REASON,
        SwitchPhase::Fetching { percent } | SwitchPhase::Upgrading { percent } => *percent <= 100,
        _ => true,
    }
}

#[cfg(test)]
mod tests;

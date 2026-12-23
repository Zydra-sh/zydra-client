// SPDX-License-Identifier: AGPL-3.0-only
//! Family 0: the handshake, keepalive, flow control, resync and close.
//!
//! `Hello` and `Welcome` are frozen: they always travel in control frames
//! of version 1 with the fields they have here, whatever control version
//! the peers move to later. The client's first frame is `Hello`, sent once;
//! the server's first is `Welcome` or `Close`. Anything else first, a second
//! `Hello` or `Welcome`, or either from the wrong side closes the connection
//! with [`close::PROTOCOL_ERROR`]. [`crate::handshake`] checks these rules.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::Screen;

pub const FAMILY: u8 = 0;
pub const VERSION: u8 = 1;

/// The protocol version this crate speaks. A peer that speaks a newer one
/// answers with the lower of the two; one that cannot speak the client's
/// sends `Close` with [`close::UNSUPPORTED_VERSION`].
pub const PROTOCOL_VERSION: u16 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Control {
    /// Client to server, first frame of a connection, sent once. Frozen at
    /// control version 1.
    Hello(Hello),
    /// Server to client, the answer to `Hello`, sent once. Frozen at
    /// control version 1.
    Welcome(Welcome),
    /// Either way. The peer answers with `Pong` carrying the same value.
    Ping(u64),
    Pong(u64),
    /// Client to server: the client consumed `bytes` more of a channel.
    Credit(Credit),
    /// Client to server: send a fresh snapshot of something the client lost
    /// track of. The server coalesces requests it has not served yet.
    Resync(Resync),
    /// Either way, the last frame before the sender ends the connection.
    Close(Close),
    /// Server to client, only to a client that advertised
    /// [`Capability::HOST_CONFIRM`]: a question the host itself asks the
    /// account's owner, such as whether a port goes public. The client
    /// draws it as its own dialog, outside the desktop's scene, and answers
    /// with `HostConfirmAnswer`. A newer `HostConfirm` with the same id
    /// replaces the shown one. The desktop never sends it: the server drops
    /// one that comes from the desktop.
    HostConfirm(HostConfirm),
    /// Client to server: the action the person picked in dialog `id`. The
    /// server consumes it; it never reaches the desktop.
    HostConfirmAnswer(HostConfirmAnswer),
    /// Server to client: dialog `id` is over (answered on another device,
    /// expired or withdrawn). The client removes it and sends no answer.
    HostConfirmClosed(u32),
    /// Desktop to relay only, on a connection whose relay offered
    /// [`Capability::HOST_REQUESTS`] in the `Hello` it forwarded and the
    /// desktop granted: something only the host can do, asked from this
    /// viewer's own menu. The relay consumes it and decides; it never
    /// reaches a client, and a client never sends it.
    HostRequest(HostRequest),
    /// Server to client, only to a client granted
    /// [`Capability::RECIPE_MANAGE`]: the answer to its
    /// `InputEvent::Recipes`. The host's relay sends it; the desktop never
    /// does (the relay drops one from it), and a client never sends it.
    Recipes(RecipesAnswer),
    /// Server to client, only to a client granted
    /// [`Capability::RECIPE_AUTHOR`]: the answer to its
    /// `InputEvent::RecipeWork`. The host's relay sends it; the desktop
    /// never does (the relay drops one from it), and a client never sends
    /// it.
    RecipeWork(RecipeWorkAnswer),
    /// Relay to desktop only, on a connection whose relay offered
    /// [`Capability::HOST_WORKSPACES`] and the desktop granted: the host's
    /// answer to the desktop's `HostRequest::Workspaces`. The relay drops
    /// one a client sends, and never passes one to a client.
    HostAnswer(HostAnswer),
    /// Server to client, only to a client granted [`Capability::HOST_ENTRY`]:
    /// a host confirmation with one text field, such as the key the owner
    /// adds to Credentials. Drawn and replaced like `HostConfirm` (they
    /// share ids, and `HostConfirmClosed` ends either); answered with
    /// `HostEntryAnswer`. Only the host's relay sends it; it drops one
    /// from the desktop.
    HostEntry(HostEntry),
    /// Client to server: the action picked in entry dialog `id`, with what
    /// the field held. The relay consumes it; the text never reaches the
    /// desktop.
    HostEntryAnswer(HostEntryAnswer),
    /// Server to client, only to a client granted [`Capability::PREDICT`]:
    /// how many `Key` and `Text` inputs of this connection the desktop has
    /// taken since the `Hello`, refused ones included. The desktop sends it
    /// once the newest of them is at least 40 ms old, after every pane
    /// frame it queued for this viewer before, and only when the count
    /// grew. So when the client reads it, the panes it already got show
    /// what those inputs echoed. A client never sends it.
    InputAck(u64),
    /// Client to server, only to a server that granted
    /// [`Capability::TERMINAL_COLORS`]: the colours the client's terminal
    /// reported (OSC 10, 11 and 4), after the `Welcome` and again whenever
    /// a probe finds others. The desktop draws in them, as the guest draws
    /// in the colours the owner's SSH terminal reports.
    TerminalColors(TerminalColors),
    /// A branch switch, a restart or an upgrade of the desktop, between a
    /// client granted [`Capability::SWITCH_PHASES`] and the host's relay
    /// only. The relay sends the account's phases as the keeper reports
    /// them, from the moment the keeper takes the request until the switch
    /// ends, while the desktop goes away and the restored one starts; a
    /// client sends `Cancel` (Esc while the point is fetched from storage
    /// offsite). The desktop never sends or gets one: the relay drops one
    /// from it, so a desktop can neither fake a phase nor keep one up.
    Switch(SwitchUpdate),
    /// Places 19 to 21 are CloudPerf's (round 8); these stand in for them
    /// on this branch and are never sent.
    ReservedCloud19,
    ReservedCloud20,
    ReservedCloud21,
    /// Client to the local desktop, only when it granted
    /// [`Capability::LOCAL_PACING`]: pixel window `window`'s commit
    /// `commit` is on the terminal's screen (uploaded and placed). The local
    /// desktop takes a window's next picture only after its last commit was
    /// shown (or 100 ms passed), so pictures never pile up in front of the
    /// presenter and each one is as fresh as the screen can show.
    TileShown(TileShown),
    /// Server to client, only when the Welcome granted
    /// [`Capability::FILE_OFFER`]: a file the desktop offers to save.
    FileOffer(FileOffer),
    /// Client to server: you said yes to offer `id`; its chunks follow.
    FileAccept(u64),
    /// Server to client: the next bytes of an accepted offer, in order.
    FileChunk(FileChunk),
    /// Server to client: offer `id`'s last chunk went.
    FileDone(u64),
}

/// A file name an offer carries, at most, in bytes.
pub const MAX_FILE_NAME: usize = 255;
/// One chunk's bytes, at most.
pub const MAX_FILE_CHUNK: usize = 256 * 1024;
/// A file offered, at most.
pub const MAX_FILE_SIZE: u64 = 2 << 30;
/// Where an offer says it comes from, at most, in bytes.
const MAX_FILE_SOURCE: usize = 128;

/// [`Control::FileOffer`]. `name` is a file name only: the client never
/// takes a folder or path from it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileOffer {
    pub id: u64,
    pub name: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: String,
    /// The machine it comes from, for the card ("this computer", a host).
    pub source: String,
}

impl FileOffer {
    /// Within the limits, a plain file name (no `/`, `\`, NUL, control
    /// characters, no `.` or `..`), a SHA-256 in hex.
    pub fn is_consistent(&self) -> bool {
        let plain = |text: &str| !text.chars().any(char::is_control);
        !self.name.is_empty()
            && self.name.len() <= MAX_FILE_NAME
            && plain(&self.name)
            && !self.name.contains(['/', '\\'])
            && self.name != "."
            && self.name != ".."
            && self.size <= MAX_FILE_SIZE
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && self.source.len() <= MAX_FILE_SOURCE
            && plain(&self.source)
    }
}

/// [`Control::FileChunk`].
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileChunk {
    pub id: u64,
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// [`Control::TileShown`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TileShown {
    pub window: u32,
    pub commit: u64,
}

/// The colours a client's terminal reported: its default text and
/// background and its 16 base colours, each the terminal's own or, where
/// it did not say, the client's stand-in.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TerminalColors {
    pub foreground: crate::common::Rgb,
    pub background: crate::common::Rgb,
    pub palette: [crate::common::Rgb; 16],
}

/// [`Control::Switch`]: a phase, or the client's cancel.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SwitchUpdate {
    /// Relay to client: where the account's switch is now.
    Phase(SwitchPhase),
    /// Client to relay: stop fetching the point (only while `Fetching`).
    Cancel,
}

/// Where a switch, restart or upgrade of the desktop is, as the host's
/// keeper reports it to the front door's progress overlay over SSH. A
/// client shows the same card and keeps it up through the reconnect until
/// the desktop's first frame after `Done` or `Restarted`; on `Failed` it
/// shows why for a few seconds; on `Refused` it takes the card down.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SwitchPhase {
    /// The request waits its turn (a save running); nothing stopped yet.
    Queued,
    /// The point is stored offsite and is fetched first, `percent` of it
    /// so far; nothing stopped yet, and `Cancel` stops it.
    Fetching { percent: u8 },
    /// Saving the branch being left.
    Saving,
    /// Restoring the point taken at `at` (µs since the epoch).
    Restoring { at: u64 },
    /// The restored desktop runs; the connection is made again.
    Reconnecting,
    /// The switch is over; the desktop's next first frame ends the card.
    Done,
    /// Not a branch switch: the host restarts the desktop on its files;
    /// `notice` is the operator's word, when given.
    Restarting { notice: Option<String> },
    /// The restart is over.
    Restarted,
    /// A paid demo restarts at the paid size; `percent` of the way.
    Upgrading { percent: u8 },
    /// The request was refused before anything stopped.
    Refused,
    /// It failed or was rolled back, and why (at most [`MAX_SWITCH_REASON`]
    /// bytes).
    Failed { reason: String },
}

/// The longest `SwitchPhase::Failed` reason or restart notice a relay
/// sends, in bytes.
pub const MAX_SWITCH_REASON: usize = 512;

/// What a desktop asks its host to do for the viewer whose menu asked.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum HostRequest {
    /// The menu's Restart: stop this desktop and cold boot the current
    /// Zydra on the same files, as the owner's terminal asks it.
    Restart,
    /// The Public workspaces panel's ask ([`crate::workspaces`]), on a
    /// connection whose relay offered [`Capability::HOST_WORKSPACES`].
    Workspaces(crate::workspaces::WorkspaceRequest),
    /// The menu's "Share this workspace": the relay shows the account's
    /// share code in a host confirmation the client draws, on a connection
    /// whose relay offered [`Capability::HOST_CODES`]. The code never
    /// passes through the desktop.
    ShareCode,
    /// The menu's demo code, for a developer's own account only; as
    /// `ShareCode` otherwise.
    DemoCode,
    /// The menu's "Credentials": the relay runs the credentials dialog in
    /// host confirmations and entries the client draws, on a connection
    /// whose relay offered [`Capability::HOST_CREDS`]. Keys are typed
    /// into the client's own field and go to the host only.
    Credentials,
    /// A demo's welcome card: what the visitor did with it. Only on a
    /// connection whose relay offered [`Capability::HOST_WELCOME`] and the
    /// desktop granted. The relay writes it to its journal, and for
    /// [`WelcomeStep::Minecraft`], [`WelcomeStep::Publish`] and
    /// [`WelcomeStep::Launch`] draws the approval screen of the recipe, as
    /// for the client's own `LaunchRecipe`.
    Welcome(WelcomeStep),
}

/// What a visitor did with a demo's welcome card, a small Launch screen of
/// the catalog's recipes. The host launches only ids of its own signed
/// catalog, and only through the approval that needs the client's keys.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WelcomeStep {
    /// The card showed, once per account (or again from the Zydra menu).
    Shown,
    /// Closed without an action.
    Closed,
    /// The card's Minecraft server (`minecraft-paper`). Kept apart from
    /// [`Self::Launch`] so a front door from before the grid still opens it.
    Minecraft,
    /// The card's web page (`static-page`), as [`Self::Minecraft`].
    Publish,
    /// "Rewind the machine": the desktop opened its timeline itself.
    Rewind,
    /// Any other recipe of the card's grid, by id (`[a-z0-9-]{2,40}`). The
    /// host refuses an id its catalog does not hold, and rate-limits these.
    Launch(String),
    /// The first screen (`Capability::HOST_HOME`) showed, once per account.
    HomeShown,
    /// The first screen's sign-in line was used for harness `claude` or
    /// `codex` (the host writes any other name as `other`).
    HomeSignIn(String),
    /// An item of the first screen's example feed was opened.
    HomeExample,
}

impl WelcomeStep {
    /// The step for the card's recipe `id`: the two the first card had keep
    /// their own steps.
    pub fn launch(id: &str) -> Self {
        match id {
            "minecraft-paper" => Self::Minecraft,
            "static-page" => Self::Publish,
            id => Self::Launch(id.into()),
        }
    }

    /// The word the host's journal line uses for the step.
    pub fn word(&self) -> &'static str {
        match self {
            Self::Shown => "shown",
            Self::Closed => "closed",
            Self::Minecraft => "minecraft",
            Self::Publish => "publish",
            Self::Rewind => "rewind",
            Self::Launch(_) => "launch",
            Self::HomeShown => "home-shown",
            Self::HomeSignIn(_) => "home-sign-in",
            Self::HomeExample => "home-example",
        }
    }

    /// A step of the first screen (`Capability::HOST_HOME`), not of the
    /// welcome card.
    pub fn home(&self) -> bool {
        matches!(self, Self::HomeShown | Self::HomeSignIn(_) | Self::HomeExample)
    }

    /// Whether it asks for a recipe's approval.
    pub fn launches(&self) -> bool {
        matches!(self, Self::Minecraft | Self::Publish | Self::Launch(_))
    }
}

/// The host's answer to a desktop's `HostRequest`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum HostAnswer {
    Workspaces(crate::workspaces::WorkspaceReply),
}

/// A capability id. Peers list the ids they support and ignore ids they do
/// not know, so new ids never break an older peer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Capability(pub u16);

impl Capability {
    /// The server compresses everything it sends after `Welcome` as one raw
    /// deflate stream, sync-flushed after each frame.
    pub const DEFLATE: Self = Self(1);
    /// The client accepts tile damage as raw RGBA for small rects.
    pub const TILE_RGBA: Self = Self(2);
    /// Video tiles. Reserved: no video messages exist in protocol version 1.
    pub const VIDEO_H264: Self = Self(3);
    pub const VIDEO_HEVC: Self = Self(4);
    pub const VIDEO_AV1: Self = Self(5);
    pub const VIDEO_VP9: Self = Self(6);
    /// The client takes clipboard writes ([`crate::clipboard`]).
    pub const CLIPBOARD: Self = Self(7);
    /// The client draws host confirmations (`HostConfirm`) and answers
    /// them. The server, not the desktop, grants it.
    pub const HOST_CONFIRM: Self = Self(8);
    /// The client draws the desktop's shapes natively and moves it itself:
    /// it gets `Scene::RichSnapshot`, the scene ops after `Dismiss`, the
    /// panel kinds after `OVERVIEW`, and final geometry
    /// ([`crate::scene::Rich`]).
    pub const RICH_SCENE: Self = Self(9);
    /// The server takes `InputEvent::Launcher`, on every hop: the host's
    /// relay decodes each client frame, so a relay from before that input
    /// closes the connection over it whatever the desktop knows. The relay
    /// therefore grants this itself, when the desktop granted `RICH_SCENE`
    /// (the first desktops to know the input), and the desktop never does:
    /// an older relay passes a desktop's grants on as they are.
    pub const LAUNCHER_INPUT: Self = Self(10);
    /// The server takes `InputEvent::PasteData`, on every hop. The host's
    /// relay grants it to a client that offered it, when the desktop
    /// granted the relay `DATA_PASTE_DESKTOP`; the desktop never grants
    /// this id, because an older relay passes a desktop's grants on and
    /// would then close on the frame.
    pub const DATA_PASTE: Self = Self(11);
    /// Between the host's relay and the desktop only: the relay puts it in
    /// the `Hello` it forwards when the client offered `DATA_PASTE`, and a
    /// desktop that takes `InputEvent::PasteData` grants it. A client
    /// never offers it, and the relay never passes it on to a client. A
    /// relay from before the input forwards neither a `Hello` with it nor
    /// the input, so such a desktop grants nothing through one.
    pub const DATA_PASTE_DESKTOP: Self = Self(12);
    /// Between the host's relay and the desktop only: the relay puts it in
    /// the `Hello` it forwards when the connection's principal may ask the
    /// host for what the owner's terminal asks (a paid account's own
    /// browser or key, never a demo), and a desktop that sends
    /// `HostRequest` grants it. A client never offers it (the relay drops
    /// a client's), and the relay never passes it on to a client. A relay
    /// from before it offers nothing, so a desktop sends no request
    /// through one.
    pub const HOST_REQUESTS: Self = Self(13);
    /// The client's page is drawn in a light colour scheme (`VIEWER_LIGHT`)
    /// or a dark one (`VIEWER_DARK`); it offers at most one of them. They
    /// are statements, not features: the server grants neither, and a
    /// relay passes them on as it passes every id it does not know. While
    /// no terminal of the owner's is attached, a desktop whose theme
    /// follows the client draws in Zydra's own colours for that scheme,
    /// the site's palette, as it draws in a terminal's reported colours.
    pub const VIEWER_LIGHT: Self = Self(14);
    pub const VIEWER_DARK: Self = Self(15);
    /// The host's relay takes `InputEvent::LaunchRecipe` and draws the
    /// recipe's approval screen as a host confirmation. Only the relay
    /// grants it, as it grants `LAUNCHER_INPUT`: an older relay passes a
    /// desktop's grants on and would close on the frame. It grants it to a
    /// client that offered it together with `HOST_CONFIRM`, and only on a
    /// connection whose principal is the account itself, never a
    /// share-code guest's. The relay never passes it to the desktop.
    pub const LAUNCH_RECIPE: Self = Self(16);
    /// The client draws the Cosmoja layout's chrome itself (title bars,
    /// top bar, dock, wallpaper, snap preview): with `RICH_SCENE` it gets
    /// `Scene::CosmojaSnapshot` and `SceneOp::Cosmoja` ([`crate::cosmoja`]).
    /// The desktop grants it; a relay passes it on as it passes every id
    /// it does not know, since it only holds scene frames.
    pub const COSMOJA: Self = Self(17);
    /// The server takes `InputEvent::Cosmoja`, on every hop. Like
    /// `LAUNCHER_INPUT`, only the relay grants it, when the desktop granted
    /// `COSMOJA`: an older relay decodes every client frame and would
    /// close on the input.
    pub const COSMOJA_INPUT: Self = Self(18);
    /// The host's relay takes `InputEvent::Recipes` and answers each with
    /// `Control::Recipes`: the desktop's installed recipes, stop, restart,
    /// logs and remove. The relay grants it exactly where it grants
    /// `LAUNCH_RECIPE`, to a client that offered both; the desktop never
    /// does, and the relay never passes it, the input or the answer on.
    pub const RECIPE_MANAGE: Self = Self(19);
    /// The client draws the desktop's menus and dialogs itself from
    /// `SceneOp::Model` ([`crate::scene::PanelModel`]), the panel's rows
    /// being the fallback. The desktop grants it with `RICH_SCENE`; a relay
    /// passes it on as it passes every id it does not know, since it only
    /// holds scene frames. Input is unchanged (`PanelAction`, keys).
    pub const PANEL_MODEL: Self = Self(20);
    /// The client's display refreshes at 90 Hz or more and it draws scene
    /// and tile updates within a frame of that. A statement, not a
    /// feature, like `VIEWER_LIGHT`: the server grants it never, and a
    /// relay passes it on as every id it does not know. While such a viewer
    /// is attached, a desktop that knows the id runs its frame clock
    /// (animations, drags, resizes, the cursor, viewer updates) at up to
    /// 120 a second instead of 60; the credit window still paces a client
    /// that falls behind. Without it, or with an older desktop, 60.
    pub const FRAME_RATE_120: Self = Self(21);
    /// The host's relay takes `InputEvent::RecipeWork` and answers each
    /// with `Control::RecipeWork`: the person's own recipes (new, save,
    /// show, test, install, settings, upgrade, remove, edit) and a
    /// `mine/<id>` reference in `LaunchRecipe`. The relay grants it where
    /// it grants `RECIPE_MANAGE`, to a client that offered both, while the
    /// host's switch for it is on; the desktop never does, and the relay
    /// never passes it, the input or the answer on.
    pub const RECIPE_AUTHOR: Self = Self(22);
    /// The community verbs of `RecipeWork` (publish, unpublish, browse,
    /// show, report). The relay grants it only with `RECIPE_AUTHOR` and
    /// only while the host's publish switch is on; it drops a community
    /// verb from a client it did not grant this.
    pub const RECIPE_COMMUNITY: Self = Self(23);
    /// Between the host's relay and the desktop only, like
    /// `HOST_REQUESTS`: the relay puts it in the `Hello` it forwards when
    /// the host answers the Public workspaces panel for this connection's
    /// principal (the account itself, a demo's too, never a share-code
    /// guest's) and the host's switches are on; a desktop that sends
    /// `HostRequest::Workspaces` grants it, and then shows the panel to
    /// this viewer. A client never offers it (the relay drops a client's)
    /// and the relay never passes it on to a client.
    pub const HOST_WORKSPACES: Self = Self(24);
    /// Between the host's relay and the desktop only, like
    /// `HOST_REQUESTS`: the relay puts it in the `Hello` it forwards when
    /// it shows the account's share code (and a developer's demo code) on
    /// this connection: the account's own principal, never a demo's or a
    /// share-code guest's, with a client that draws host confirmations and
    /// the host's switch on. A desktop that sends `HostRequest::ShareCode`
    /// grants it and then asks the relay instead of telling the viewer to
    /// use SSH. A client never offers it and never sees it.
    pub const HOST_CODES: Self = Self(25);
    /// The client draws `HostEntry` (a host confirmation with a text
    /// field) and answers it with `HostEntryAnswer`. Only the host's
    /// relay grants it, to a client that offered it with `HOST_CONFIRM`,
    /// as it grants `LAUNCH_RECIPE`; it never passes it to the desktop.
    pub const HOST_ENTRY: Self = Self(26);
    /// Between the host's relay and the desktop only, like `HOST_CODES`:
    /// the relay puts it in the `Hello` it forwards when it runs the
    /// credentials dialog on this connection (the account's own paid
    /// principal, a client granted `HOST_ENTRY`, the host's switch on). A
    /// desktop that sends `HostRequest::Credentials` grants it and asks
    /// the relay from a viewer's menu. A client never offers it.
    pub const HOST_CREDS: Self = Self(27);
    /// Between the host's relay and the desktop only, like
    /// `HOST_REQUESTS`: the relay puts it in the `Hello` it forwards when
    /// the connection's principal is the account itself (a demo's page
    /// too), and a desktop that sends `HostRequest::Welcome` grants it. A
    /// client never offers it (the relay drops a client's), and the relay
    /// never passes it on to a client. Without it the welcome card's
    /// launch rows say to use Launch instead.
    pub const HOST_WELCOME: Self = Self(28);
    /// The client predicts terminal echo. A desktop that grants it sends
    /// this viewer `Control::InputAck` and `PaneOp::Line` for its shell
    /// panes. The host's relay passes the client's offer on to the desktop
    /// only for accounts its switch allows, and removes it otherwise. A
    /// guest sends the two only once its host knows guest protocol 53.
    pub const PREDICT: Self = Self(29);
    /// The client opens its own Account, Subscription and Launch sheets on
    /// a click on a target with `Role::OPEN_ACCOUNT`, `OPEN_PLAN` or
    /// `OPEN_LAUNCH`, then sends the `PanelAction`. The desktop grants it
    /// with `RICH_SCENE` and then gives the menu rows that only the owner's
    /// SSH connection answers (GitHub, the signed-in browsers, the plan)
    /// and the welcome card's launch rows those roles, instead of a notice
    /// that says where the sheet is. A relay passes it on as every id it
    /// does not know, since it only holds scene frames. An older client
    /// does not offer it and keeps the notice.
    pub const PAGE_SHEETS: Self = Self(30);
    /// The client opens a web port in a new tab of its own browser on a
    /// click on a target with `Role::OPEN_TAB` (the Ports sheet's "Open in
    /// new tab"). The link is the port's private one (`https://` and the
    /// model entry's note): only the owner's signed-in browsers pass it, so
    /// nothing becomes public. The desktop grants it with `RICH_SCENE` and
    /// then lists the row; an older client does not offer it and sees no
    /// such row. A relay passes it on as every id it does not know.
    pub const PORT_TABS: Self = Self(31);
    /// The client draws Cosmoja's timeline over the dock itself and points
    /// at the desktop's timeline sheet by pixel: a `Pointer` on the sheet's
    /// cells while it is up carries `px` as the pixel in the desktop's own
    /// pixel grid (its columns times the `Screen`'s cell width, its rows
    /// times the cell height), not in a window's surface, so a drag along
    /// the line moves by the pixel instead of a column at a time. The
    /// client sends `px` there only for its timeline, never for a window
    /// under the sheet. The desktop grants it with `RICH_SCENE`; a relay
    /// passes it on as every id it does not know. Without it the client
    /// points at the sheet by cell.
    pub const TIMELINE_PIXELS: Self = Self(32);
    /// The client sends `Control::TerminalColors` once granted. The
    /// client's own local desktop (`zydra` without `cloud`) grants it: it
    /// has no other way to learn the colours of the terminal it draws in.
    /// So does the guest, for the native client (`zydra cloud`): while no
    /// SSH terminal of the owner's is attached, the desktop draws in the
    /// viewer's terminal colours and keeps them as an SSH terminal's, from
    /// guest protocol 57 on; its host must know 57 first, as an older relay
    /// closes on the `Control::TerminalColors` it cannot decode. A relay
    /// passes the offer and the grant on as every id it does not know, and
    /// the client sends nothing where it was not granted.
    pub const TERMINAL_COLORS: Self = Self(33);
    /// The client cannot read the recording itself (the native client has
    /// no signed-in browser for the host's timeline files): while this
    /// viewer watches the past (`Rich.mode` is `Past`), the desktop sends
    /// it the recorded picture of that instant as the compositor draws it
    /// for the owner's terminal, as an unframed pixel window over the
    /// desktop area in front of the live windows, and the scrub preview of
    /// the moment under its pointer as another above the timeline sheet. The desktop grants it with `RICH_SCENE`; a relay passes it
    /// on as every id it does not know. A desktop that does not grant it
    /// sends no picture, and the client shows the live windows with the
    /// past's badge.
    pub const PAST_PICTURE: Self = Self(34);
    /// The client shows the host's switch, restart and upgrade phases
    /// (`Control::Switch`) and may cancel a fetch. Only the host's relay
    /// grants it, on a connection whose principal is the account itself,
    /// and never passes it on to the desktop; without it the client sees
    /// the desktop go away and reconnects as before.
    pub const SWITCH_PHASES: Self = Self(35);
    // 42 is VIEW_LAYOUT; 43 to 45 are kept for the rest of the view family
    // (spec "Local rendering" 2.5); 46 and 47 are the client's
    // LOCAL_PACING and TILE_SHM.
    /// The client runs the desktop's host menus itself from the view
    /// family ([`crate::view`]): it gets the key bindings and every menu
    /// page, opens, moves through and closes them locally and sends
    /// `View::Invoke` for an item that acts. Only the host's relay grants
    /// it, when the desktop granted the relay `VIEW_MENUS_DESKTOP`: an
    /// older relay drops every client frame of a family it does not know,
    /// so a desktop's grant through one never reaches a client.
    pub const VIEW_MENUS: Self = Self(40);
    /// Between the host's relay and the desktop only, like
    /// `DATA_PASTE_DESKTOP`: the relay puts it in the `Hello` it forwards
    /// when the client offered `VIEW_MENUS`, and a desktop that sends the
    /// view family grants it with `RICH_SCENE` and `PANEL_MODEL`. A client
    /// never offers it.
    pub const VIEW_MENUS_DESKTOP: Self = Self(41);
    /// With `VIEW_MENUS`: the client takes this viewer's Tiling plane
    /// ([`crate::view::View::Layout`]) and draws the navigation chords'
    /// result at once (`crate::view`). The desktop grants it to a viewer it
    /// grants `VIEW_MENUS_DESKTOP` (the view family reaches the client only
    /// through a relay that knows it).
    pub const VIEW_LAYOUT: Self = Self(42);
    /// Local desktop only: the client sends `Control::TileShown` for each
    /// pixel window commit it shows, and the desktop paces each window's
    /// pictures by them (round 8 LocalPerf).
    pub const LOCAL_PACING: Self = Self(46);
    /// Local desktop on Linux only: pixel window pictures may come as
    /// [`crate::tile::TileFormat::Shared`], each commit's whole picture in
    /// a sealed memfd the desktop passes over its Unix socket
    /// (`SCM_RIGHTS`) instead of its pixels through the stream. Never
    /// offered or granted anywhere else (round 8 ClientShm).
    pub const TILE_SHM: Self = Self(47);
    /// The desktop may offer files ([`Control::FileOffer`]): an agent's
    /// download button. The client asks you with its own card, answers
    /// [`Control::FileAccept`], and saves the [`Control::FileChunk`]s in
    /// the user's Downloads, checked against the offer's SHA-256 at
    /// [`Control::FileDone`] (ZPKM v2 spec 4.10).
    pub const FILE_OFFER: Self = Self(48);
    /// Between the host's relay and the desktop only, like
    /// [`Self::HOST_WELCOME`]: the relay offers it to a new desktop chosen
    /// for the first screen's staged rollout (ZPKM v2 spec 4.9). A desktop
    /// that grants it opens with the side chat docked on its General tab,
    /// the example feed there on a demo, and reports
    /// [`WelcomeStep::HomeShown`], [`WelcomeStep::HomeSignIn`] and
    /// [`WelcomeStep::HomeExample`]. A client never offers it (the relay
    /// drops a client's), and the relay never passes it on to a client.
    pub const HOST_HOME: Self = Self(51);
    /// The client takes [`crate::tile::TileFormat::Copy`]: a rect of a
    /// pixel window's surface copied from elsewhere in it (a scroll), so
    /// the desktop sends the rows the page brought in instead of the whole
    /// page. The desktop grants it; its host must know the format first
    /// (the relay decodes every tile frame), so hosts are deployed before
    /// such a guest, as for `TERMINAL_COLORS`. 48 is `FILE_OFFER`.
    pub const TILE_COPY: Self = Self(49);
    /// The client keeps a block cache per pixel window
    /// ([`crate::tile::TileFormat::Cached`]): the desktop has it store
    /// blocks it sent and later names them instead of sending their pixels
    /// again (a page or a tab shown again, a menu that closed, a window
    /// back at a size it had). The desktop grants it; its host must know
    /// the format first, as for `TILE_COPY`.
    pub const TILE_CACHE: Self = Self(50);
    /// The client takes [`crate::tile::TileFormat::Zstd`]: filtered rows
    /// in a zstd frame instead of a PNG, about half the bytes for text and
    /// UI. The desktop grants it; its host must know the format first, as
    /// for `TILE_COPY`. 51 is `HOST_HOME`.
    pub const TILE_ZSTD: Self = Self(52);
    /// The client draws an Ask button on each Cosmoja title bar (at
    /// [`crate::cosmoja::ask_col`]) and sends
    /// [`crate::cosmoja::WindowAction::ASK`] for a click on it: the
    /// desktop opens its prompt box on that window (ZPKM v2 spec 4.3). A
    /// desktop grants it only while it has an agent; the host's relay
    /// passes it both ways.
    pub const ASK_BUTTON: Self = Self(53);
    /// The client places the desktop's windows itself, among windows of
    /// other sources (ZPKM v2 spec 8.1, mixed panes): the connection gets
    /// the provider family ([`crate::provider`]) instead of the scene and
    /// sends which windows it shows, at what size, and their input. The
    /// local desktop grants it. Through the host's relay only the relay
    /// grants it, to a client that offered it, when the desktop granted the
    /// relay [`Self::WINDOW_PROVIDER_DESKTOP`]: a relay from before the
    /// family passes a desktop's grant of an id it does not know on but
    /// drops the family's frames, so a desktop never grants this id.
    ///
    /// The id stands for the family's version too
    /// ([`crate::provider::VERSION`], 2): a peer that knows only another
    /// version knows only that version's ids, so neither grants a view the
    /// other could not fill, and the client gets the desktop's scene.
    pub const WINDOW_PROVIDER: Self = Self(59);
    /// Between the host's relay and the desktop only, like
    /// [`Self::VIEW_MENUS_DESKTOP`]: the relay offers it in place of a
    /// client's [`Self::WINDOW_PROVIDER`], and a desktop that serves
    /// provider connections of the family's version 2 grants it. A client
    /// never offers it (the relay drops a client's) and never gets it.
    pub const WINDOW_PROVIDER_DESKTOP: Self = Self(60);
    /// The provider family's version 1, which desktops of v1.21 grant and
    /// nothing after them speaks: the relay takes both ids out of a
    /// client's offer and a desktop's grant.
    pub const WINDOW_PROVIDER_V1: Self = Self(54);
    pub const WINDOW_PROVIDER_V1_DESKTOP: Self = Self(55);
    /// With [`Self::WINDOW_PROVIDER`], Cosmoja v2's docks (ZPKM v2 spec
    /// 8.3): the desktop sends its side chat and Feed as drawn panels
    /// (`ProviderOp::Dock`) the client docks beside its panes, instead of
    /// cards over a window. A client offers it only with its `cosmoja_v2`
    /// setting on, and the local desktop grants it. The host's relay
    /// neither offers nor grants it, so the cloud keeps its cards.
    pub const PROVIDER_DOCKS: Self = Self(56);
    /// With [`Self::PROVIDER_DOCKS`], the side chat as data as well
    /// ([`crate::chat::ChatModel`] in `ProviderOp::Chat`, next to the dock's
    /// drawn panel): a client that draws the chat with widgets of its own
    /// (the native window) offers it. The local desktop grants it; the
    /// host's relay neither offers nor grants it.
    pub const CHAT_MODEL: Self = Self(58);
    /// The client holds scene images up to `scene::MAX_PICTURE_SIDE` pixels a
    /// side (`scene::MAX_IMAGE_BYTES` together): the agent chat's pictures
    /// and video frames as `Graphic::Image`s over the chat's cells. A
    /// server sends a picture past `scene::MAX_IMAGE_SIDE` only to a client
    /// it granted this; the others draw the rows' text in its place.
    pub const PICTURES: Self = Self(57);
}

/// The capabilities both sides support, in the client's order, without
/// duplicates. The server sends the result in `Welcome`.
pub fn negotiate(offered: &[Capability], supported: &[Capability]) -> Vec<Capability> {
    let mut accepted = Vec::new();
    for capability in offered {
        if supported.contains(capability) && !accepted.contains(capability) {
            accepted.push(*capability);
        }
    }
    accepted
}

/// What kind of device the client runs on. Unknown values are kept and
/// treated like `DESKTOP`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct DeviceKind(pub u8);

impl DeviceKind {
    pub const DESKTOP: Self = Self(0);
    pub const PHONE: Self = Self(1);
    pub const TABLET: Self = Self(2);
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    /// The highest protocol version the client speaks.
    pub protocol: u16,
    /// The client program's name and version, for logs.
    pub client: String,
    pub version: String,
    pub device: DeviceKind,
    /// The viewer's size: the desktop is laid out for it.
    pub viewer: Screen,
    pub capabilities: Vec<Capability>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    /// The protocol version both sides now speak.
    pub protocol: u16,
    /// This connection's viewer id on the desktop.
    pub viewer: u32,
    /// The capabilities in effect, see [`negotiate`].
    pub capabilities: Vec<Capability>,
    pub limits: Limits,
}

/// What the server accepts and grants.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// The largest frame `len` the server sends, as [`crate::MAX_FRAME`].
    pub max_frame: u32,
    /// The largest frame `len` the server accepts from the client.
    pub max_client_frame: u32,
    /// The longest text in one `Text` input, in bytes.
    pub max_text: u32,
    /// The credit of each channel, in bytes, see [`crate::flow`].
    pub credit: u32,
    /// The most rows one history request may ask for.
    pub history_page: u16,
}

/// A flow-controlled channel: the family whose frames it counts. Control
/// and input frames are never flow controlled.
pub mod channel {
    pub const SCENE: u8 = crate::scene::FAMILY;
    pub const PANE: u8 = crate::pane::FAMILY;
    pub const TILE: u8 = crate::tile::FAMILY;
}

/// The client returns credit for a channel's frames as it handles them,
/// counting each frame's whole size ([`crate::Frame::size`]). The server
/// keeps a [`crate::CreditWindow`] per channel: it starts a frame only while
/// some of the window remains, and drops whole older tile commits when the
/// window stays closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Credit {
    /// A [`channel`] id.
    pub channel: u8,
    pub bytes: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Resync {
    All,
    Scene,
    /// One pane, by handle.
    Pane(u32),
    /// One pixel window's surface, by window handle.
    Tile(u32),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Close {
    /// A [`close`] code.
    pub code: u16,
    /// A short reason for people and logs. Clients show it, never run it.
    pub reason: String,
}

/// A host confirmation's text limits. A client drops a `HostConfirm` that
/// breaks one ([`HostConfirm::is_consistent`]); the server never sends one.
pub const MAX_CONFIRM_TITLE: usize = 120;
/// The body, all lines with their `\n` separators.
pub const MAX_CONFIRM_BODY: usize = 2048;
pub const MAX_CONFIRM_BODY_LINES: usize = 16;
pub const MAX_CONFIRM_ACTIONS: usize = 4;
pub const MAX_CONFIRM_LABEL: usize = 40;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostConfirm {
    /// The server's handle; the answer and `HostConfirmClosed` name it.
    pub id: u32,
    /// One line, 1 to [`MAX_CONFIRM_TITLE`] characters.
    pub title: String,
    /// Lines separated by `\n`; no other control characters.
    pub body: String,
    /// In the order the dialog shows them, 1 to [`MAX_CONFIRM_ACTIONS`].
    /// More do not decode: the decoder never sizes the list by the count
    /// the bytes claim.
    #[serde(deserialize_with = "bounded_actions")]
    pub actions: Vec<ConfirmAction>,
}

/// Reads at most [`MAX_CONFIRM_ACTIONS`] actions, growing the list as they
/// arrive, so a claimed count cannot make the decoder reserve memory.
fn bounded_actions<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<ConfirmAction>, D::Error> {
    struct Actions;
    impl<'de> serde::de::Visitor<'de> for Actions {
        type Value = Vec<ConfirmAction>;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "at most {MAX_CONFIRM_ACTIONS} actions")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut actions = Vec::new();
            while let Some(action) = seq.next_element()? {
                if actions.len() == MAX_CONFIRM_ACTIONS {
                    return Err(serde::de::Error::invalid_length(actions.len() + 1, &self));
                }
                actions.push(action);
            }
            Ok(actions)
        }
    }
    deserializer.deserialize_seq(Actions)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConfirmAction {
    /// What `HostConfirmAnswer::action` carries back; unique in the dialog.
    pub id: u16,
    /// 1 to [`MAX_CONFIRM_LABEL`] characters, one line.
    pub label: String,
    pub role: ConfirmRole,
}

/// What an action does in the dialog. Unknown values are kept and treated
/// like `NORMAL`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct ConfirmRole(pub u8);

impl ConfirmRole {
    pub const NORMAL: Self = Self(0);
    /// Starts focused; Enter picks it. At most one per dialog.
    pub const DEFAULT: Self = Self(1);
    /// Esc picks it. At most one per dialog.
    pub const CANCEL: Self = Self(2);
    /// Like `DEFAULT` for an answer that publishes, creates or deletes
    /// something: it starts focused, Enter picks it and the client draws it
    /// in the danger colour. Only for a client that offered
    /// `Capability::RICH_SCENE`; every other client gets `DEFAULT` for the
    /// same action. A dialog has at most one `DEFAULT` or `DANGER` action.
    pub const DANGER: Self = Self(3);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostConfirmAnswer {
    /// The `HostConfirm` it answers.
    pub id: u32,
    /// The picked action's `ConfirmAction::id`.
    pub action: u16,
}

impl HostConfirm {
    /// Whether the dialog keeps the limits above: a one-line title, at most
    /// [`MAX_CONFIRM_BODY_LINES`] body lines, unique action ids, at most one
    /// action that is `DEFAULT` or `DANGER` and at most one `CANCEL` action.
    /// Clients drop a dialog that fails.
    pub fn is_consistent(&self) -> bool {
        let one_line = |text: &str, max: usize| {
            let chars = text.chars().count();
            (1..=max).contains(&chars) && !text.chars().any(char::is_control)
        };
        let role_count = |role| self.actions.iter().filter(|action| action.role == role).count();
        one_line(&self.title, MAX_CONFIRM_TITLE)
            && self.body.len() <= MAX_CONFIRM_BODY
            && self.body.split('\n').count() <= MAX_CONFIRM_BODY_LINES
            && !self.body.chars().any(|c| c.is_control() && c != '\n')
            && (1..=MAX_CONFIRM_ACTIONS).contains(&self.actions.len())
            && self.actions.iter().enumerate().all(|(index, action)| {
                one_line(&action.label, MAX_CONFIRM_LABEL)
                    && self.actions[..index].iter().all(|earlier| earlier.id != action.id)
            })
            && role_count(ConfirmRole::DEFAULT) + role_count(ConfirmRole::DANGER) <= 1
            && role_count(ConfirmRole::CANCEL) <= 1
    }
}

/// The longest text a `HostEntry` field takes, in bytes (an API key is at
/// most 4096 visible characters).
pub const MAX_ENTRY_TEXT: usize = 4096;

/// A host confirmation with one text field ([`Control::HostEntry`]).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostEntry {
    /// The dialog: its id, words and actions, within their limits.
    pub confirm: HostConfirm,
    pub field: EntryField,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EntryField {
    /// What the field is for, one line of 1 to [`MAX_CONFIRM_LABEL`]
    /// characters.
    pub label: String,
    /// The client hides what is typed (a password field) and never keeps
    /// it after the answer.
    pub secret: bool,
    /// The most bytes the client lets in, 1 to [`MAX_ENTRY_TEXT`].
    pub max: u16,
    /// What the field starts with: empty for a secret, else at most `max`
    /// bytes on one line.
    pub text: String,
}

/// The answer to a `HostEntry`: the picked action and the field's text.
/// Its `Debug` never prints the text.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostEntryAnswer {
    pub id: u32,
    pub action: u16,
    /// At most [`MAX_ENTRY_TEXT`] bytes.
    pub text: String,
}

impl core::fmt::Debug for HostEntryAnswer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HostEntryAnswer").field("id", &self.id).field("action", &self.action).field("text_len", &self.text.len()).finish()
    }
}

impl HostEntry {
    /// Whether the dialog keeps its limits: a consistent confirmation and
    /// a field as [`EntryField`] says. Clients drop one that fails.
    pub fn is_consistent(&self) -> bool {
        let field = &self.field;
        let label = field.label.chars().count();
        self.confirm.is_consistent()
            && (1..=MAX_CONFIRM_LABEL).contains(&label)
            && !field.label.chars().any(char::is_control)
            && (1..=MAX_ENTRY_TEXT).contains(&usize::from(field.max))
            && field.text.len() <= usize::from(field.max)
            && !field.text.chars().any(char::is_control)
            && !(field.secret && !field.text.is_empty())
    }
}

/// A recipe answer's limits. A client drops a `RecipesAnswer` that breaks
/// one ([`RecipesAnswer::is_consistent`]); the server never sends one.
pub const MAX_RECIPE_MESSAGE: usize = 200;
/// `RecipesAnswer::installed`; more do not decode.
pub const MAX_INSTALLED_RECIPES: usize = 64;
/// A state or health word.
pub const MAX_RECIPE_WORD: usize = 40;
/// `RecipesAnswer::lines`; more do not decode.
pub const MAX_RECIPE_LOG_LINES: usize = 14;
pub const MAX_RECIPE_LOG_LINE: usize = 160;

/// The relay's answer to one `InputEvent::Recipes`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecipesAnswer {
    /// The ask's serial, verb and recipe, as asked.
    pub serial: u32,
    pub verb: crate::input::RecipeVerb,
    pub recipe: String,
    /// The verb ran and exited 0 (`LIST`: the list was read).
    pub ok: bool,
    /// One line for the client's status: what the verb did or why it
    /// failed. Empty for a `LIST` or `LOGS` that worked.
    pub message: String,
    /// What is installed now, read after the verb; None when it could not
    /// be read.
    #[serde(deserialize_with = "bounded_installed")]
    pub installed: Option<Vec<InstalledRecipe>>,
    /// `LOGS` only: the newest log lines, oldest first. Empty otherwise.
    #[serde(deserialize_with = "bounded_lines")]
    pub lines: Vec<String>,
}

/// A recipe installed in the desktop, as `zydra recipe list` says it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InstalledRecipe {
    /// A catalog id ([`crate::validate::valid_recipe_id`]).
    pub id: String,
    /// "running", "stopped", ...: one line, at most [`MAX_RECIPE_WORD`].
    pub state: String,
    /// "healthy", "unhealthy", ... or empty.
    pub health: String,
    /// The desktop's approval record allows a host restart. False: the
    /// client offers a launch (`LaunchRecipe`, with its approval) instead.
    pub approved: bool,
}

/// Reads at most `max` elements, growing the list as they arrive, so a
/// claimed count cannot make the decoder reserve memory.
struct Bounded<T> {
    max: usize,
    what: &'static str,
    item: core::marker::PhantomData<T>,
}

impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Bounded<T> {
    type Value = Vec<T>;

    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "at most {} {}", self.max, self.what)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            if items.len() == self.max {
                return Err(serde::de::Error::invalid_length(items.len() + 1, &self));
            }
            items.push(item);
        }
        Ok(items)
    }
}

fn bounded_lines<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    deserializer.deserialize_seq(Bounded { max: MAX_RECIPE_LOG_LINES, what: "log lines", item: core::marker::PhantomData })
}

fn bounded_installed<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<InstalledRecipe>>, D::Error> {
    struct Installed;
    impl<'de> serde::de::Visitor<'de> for Installed {
        type Value = Option<Vec<InstalledRecipe>>;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "no list or at most {MAX_INSTALLED_RECIPES} installed recipes")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
            deserializer
                .deserialize_seq(Bounded { max: MAX_INSTALLED_RECIPES, what: "installed recipes", item: core::marker::PhantomData })
                .map(Some)
        }
    }
    deserializer.deserialize_option(Installed)
}

impl RecipesAnswer {
    /// Whether the answer keeps the limits above: a message of one line,
    /// valid ids, words and log lines of one line each within their
    /// lengths. Clients drop an answer that fails.
    pub fn is_consistent(&self) -> bool {
        let line = |text: &str, max: usize| text.chars().count() <= max && !text.chars().any(char::is_control);
        line(&self.message, MAX_RECIPE_MESSAGE)
            && (self.recipe.is_empty() || crate::validate::valid_launch_ref(&self.recipe))
            && self.installed.as_ref().is_none_or(|installed| {
                installed.len() <= MAX_INSTALLED_RECIPES
                    && installed.iter().all(|entry| {
                        crate::validate::valid_recipe_id(&entry.id) && line(&entry.state, MAX_RECIPE_WORD) && line(&entry.health, MAX_RECIPE_WORD)
                    })
            })
            && self.lines.len() <= MAX_RECIPE_LOG_LINES
            && self.lines.iter().all(|text| line(text, MAX_RECIPE_LOG_LINE))
    }
}

/// A recipe work answer's limits. Longer lists do not decode; a client
/// drops an answer that breaks another ([`RecipeWorkAnswer::is_consistent`]).
pub const MAX_WORK_TEMPLATES: usize = 16;
pub const MAX_COMMUNITY_ITEMS: usize = 50;
pub const MAX_APPROVAL_SECTIONS: usize = 16;
pub const MAX_APPROVAL_LINES: usize = 32;
pub const MAX_APPROVAL_LINE: usize = 200;
pub const MAX_WORK_CHECKS: usize = 32;
pub const MAX_WORK_INPUTS: usize = 16;
pub const MAX_INPUT_CHOICES: usize = 32;
pub const MAX_RECIPE_PORTS: usize = 16;
/// `RecipeWorkAnswer::text`, bytes: a whole recipe file.
pub const MAX_WORK_ANSWER_TEXT: usize = 64 << 10;
/// A name, a title or a label, characters.
pub const MAX_RECIPE_NAME: usize = 80;
/// A summary, a help line, a check's detail or a setting's value,
/// characters.
pub const MAX_RECIPE_LINE: usize = 200;

/// The relay's answer to one `InputEvent::RecipeWork`. Each verb fills
/// what it reads and leaves the rest empty.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecipeWorkAnswer {
    /// The ask's serial, verb and recipe, as asked (`NEW`, `INSTALL`: the
    /// recipe it made, `mine/<id>`, when it worked).
    pub serial: u32,
    pub verb: crate::input::WorkVerb,
    pub recipe: String,
    /// The verb ran and worked.
    pub ok: bool,
    /// One line for the client's status: what the verb did or why it
    /// failed, at most [`MAX_RECIPE_MESSAGE`] characters.
    pub message: String,
    /// Every recipe the desktop holds, read after the verb; None when it
    /// could not be read or the verb reads none (the community verbs).
    #[serde(deserialize_with = "bounded_option::<_, MyRecipe, MAX_INSTALLED_RECIPES>")]
    pub mine: Option<Vec<MyRecipe>>,
    /// `TEMPLATES`: what `NEW` starts from.
    #[serde(deserialize_with = "bounded::<_, TemplateItem, MAX_WORK_TEMPLATES>")]
    pub templates: Vec<TemplateItem>,
    /// `COMMUNITY_LIST`: the listed recipes that match, newest first.
    #[serde(deserialize_with = "bounded::<_, CommunityItem, MAX_COMMUNITY_ITEMS>")]
    pub community: Vec<CommunityItem>,
    /// `SHOW`, `TEST`, `COMMUNITY_SHOW`: the approval the host would draw
    /// for a launch, from the text it checked itself.
    pub approval: Option<ApprovalView>,
    /// `TEST`: the dry run's checks.
    #[serde(deserialize_with = "bounded::<_, CheckItem, MAX_WORK_CHECKS>")]
    pub checks: Vec<CheckItem>,
    /// `SHOW`, `COMMUNITY_SHOW`: the recipe's file.
    pub text: String,
    /// `SHOW`: the recipe's settings with their current values.
    #[serde(deserialize_with = "bounded::<_, InputField, MAX_WORK_INPUTS>")]
    pub inputs: Vec<InputField>,
}

/// A recipe the desktop holds (`zydra recipe list`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MyRecipe {
    /// Its reference: a catalog id or `mine/<id>`.
    pub recipe: String,
    pub name: String,
    /// Its own version, or empty.
    pub version: String,
    /// "catalog" or "mine".
    pub source: String,
    /// "running", "stopped", "not launched", ...: at most
    /// [`MAX_RECIPE_WORD`] characters.
    pub state: String,
    pub health: String,
    /// The desktop's approval record allows a host restart.
    pub approved: bool,
    /// `community/<slug>` for one installed from the community list whose
    /// file is still the text it was installed as, else empty.
    pub origin: String,
    /// With `origin`: the community author's GitHub handle, without the
    /// `@`, at most [`MAX_RECIPE_WORD`] characters; else empty.
    pub author: String,
    /// `community/<slug>` when the person published this recipe and can
    /// take it off the community list again (Unpublish), else empty.
    pub published: String,
    /// The ports the runner gave it.
    #[serde(deserialize_with = "bounded::<_, PortItem, MAX_RECIPE_PORTS>")]
    pub ports: Vec<PortItem>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PortItem {
    pub name: String,
    pub port: u16,
    /// "tcp" or "udp".
    pub protocol: String,
    /// "none", "web" or "game".
    pub publish: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateItem {
    /// What `NEW` names: "web", "game", "bot", "gpu", "blank".
    pub name: String,
    pub title: String,
}

/// A listed recipe in the community list.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommunityItem {
    /// What `community/<slug>` names.
    pub slug: String,
    /// The author's GitHub handle, without the `@`.
    pub author: String,
    pub name: String,
    pub summary: String,
    pub version: String,
}

/// The approval screen, as `zydra_recipe::Approval` draws it: titled
/// sections of short lines.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ApprovalView {
    #[serde(deserialize_with = "bounded::<_, ApprovalPart, MAX_APPROVAL_SECTIONS>")]
    pub sections: Vec<ApprovalPart>,
}

/// One section of an [`ApprovalView`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ApprovalPart {
    pub title: String,
    #[serde(deserialize_with = "bounded::<_, String, MAX_APPROVAL_LINES>")]
    pub lines: Vec<String>,
}

/// One check of a dry run (`TEST`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CheckItem {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// One setting of a recipe (its `inputs`), with its current value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InputField {
    pub id: String,
    pub label: String,
    /// "text", "number", "choice" or "toggle".
    pub kind: String,
    /// The current value, or the default when none is set.
    pub value: String,
    /// `choice` only.
    #[serde(deserialize_with = "bounded::<_, String, MAX_INPUT_CHOICES>")]
    pub choices: Vec<String>,
    /// `number` only, when the recipe sets them.
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub help: String,
}

fn bounded<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>, const MAX: usize>(deserializer: D) -> Result<Vec<T>, D::Error> {
    deserializer.deserialize_seq(Bounded { max: MAX, what: "items", item: core::marker::PhantomData })
}

fn bounded_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>, const MAX: usize>(deserializer: D) -> Result<Option<Vec<T>>, D::Error> {
    struct Maybe<T, const MAX: usize>(core::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MAX: usize> serde::de::Visitor<'de> for Maybe<T, MAX> {
        type Value = Option<Vec<T>>;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "no list or at most {MAX} items")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
            bounded::<D, T, MAX>(deserializer).map(Some)
        }
    }
    deserializer.deserialize_option(Maybe::<T, MAX>(core::marker::PhantomData))
}

impl RecipeWorkAnswer {
    /// An answer with only the ask's echo, `ok` and `message` set.
    pub fn new(serial: u32, verb: crate::input::WorkVerb, recipe: String, ok: bool, message: String) -> Self {
        Self {
            serial,
            verb,
            recipe,
            ok,
            message,
            mine: None,
            templates: Vec::new(),
            community: Vec::new(),
            approval: None,
            checks: Vec::new(),
            text: String::new(),
            inputs: Vec::new(),
        }
    }

    /// Whether the answer keeps the limits: one-line strings within their
    /// lengths, references and slugs of their forms, and a file without
    /// control characters but tabs and line ends. Clients drop an answer
    /// that fails.
    pub fn is_consistent(&self) -> bool {
        use crate::validate::{RefKind, recipe_ref_kind};
        let line = |text: &str, max: usize| text.chars().count() <= max && !text.chars().any(char::is_control);
        let named = |reference: &str| matches!(recipe_ref_kind(reference), Some(RefKind::Catalog | RefKind::Mine));
        let slug = |slug: &str| recipe_ref_kind(&alloc::format!("community/{slug}")) == Some(RefKind::Community);
        let mine = |entry: &MyRecipe| {
            named(&entry.recipe)
                && line(&entry.name, MAX_RECIPE_NAME)
                && [&entry.version, &entry.source, &entry.state, &entry.health].iter().all(|word| line(word, MAX_RECIPE_WORD))
                && (entry.origin.is_empty() || recipe_ref_kind(&entry.origin) == Some(RefKind::Community))
                && line(&entry.author, MAX_RECIPE_WORD)
                && (entry.published.is_empty() || recipe_ref_kind(&entry.published) == Some(RefKind::Community))
                && entry.ports.len() <= MAX_RECIPE_PORTS
                && entry.ports.iter().all(|port| line(&port.name, MAX_RECIPE_WORD) && line(&port.protocol, MAX_RECIPE_WORD) && line(&port.publish, MAX_RECIPE_WORD))
        };
        let input = |field: &InputField| {
            line(&field.id, MAX_RECIPE_WORD)
                && line(&field.label, MAX_RECIPE_NAME)
                && line(&field.kind, MAX_RECIPE_WORD)
                && line(&field.value, MAX_RECIPE_LINE)
                && line(&field.help, MAX_RECIPE_LINE)
                && field.choices.len() <= MAX_INPUT_CHOICES
                && field.choices.iter().all(|choice| line(choice, MAX_RECIPE_NAME))
        };
        line(&self.message, MAX_RECIPE_MESSAGE)
            && (self.recipe.is_empty() || recipe_ref_kind(&self.recipe).is_some())
            && self.mine.as_ref().is_none_or(|list| list.len() <= MAX_INSTALLED_RECIPES && list.iter().all(mine))
            && self.templates.len() <= MAX_WORK_TEMPLATES
            && self.templates.iter().all(|template| line(&template.name, MAX_RECIPE_WORD) && line(&template.title, MAX_RECIPE_NAME))
            && self.community.len() <= MAX_COMMUNITY_ITEMS
            && self.community.iter().all(|item| {
                slug(&item.slug)
                    && line(&item.author, MAX_RECIPE_WORD)
                    && line(&item.name, MAX_RECIPE_NAME)
                    && line(&item.summary, MAX_RECIPE_LINE)
                    && line(&item.version, MAX_RECIPE_WORD)
            })
            && self.approval.as_ref().is_none_or(|approval| {
                approval.sections.len() <= MAX_APPROVAL_SECTIONS
                    && approval.sections.iter().all(|section| {
                        line(&section.title, MAX_RECIPE_NAME)
                            && section.lines.len() <= MAX_APPROVAL_LINES
                            && section.lines.iter().all(|text| line(text, MAX_APPROVAL_LINE))
                    })
            })
            && self.checks.len() <= MAX_WORK_CHECKS
            && self.checks.iter().all(|check| line(&check.name, MAX_RECIPE_NAME) && line(&check.detail, MAX_RECIPE_LINE))
            && self.text.len() <= MAX_WORK_ANSWER_TEXT
            && !self.text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            && self.inputs.len() <= MAX_WORK_INPUTS
            && self.inputs.iter().all(input)
    }
}

/// Close codes. Unknown codes mean an error.
pub mod close {
    pub const NORMAL: u16 = 0;
    /// A frame or body that does not decode, or a message from the wrong side.
    pub const PROTOCOL_ERROR: u16 = 1;
    pub const UNSUPPORTED_VERSION: u16 = 2;
    /// A message that failed validation.
    pub const INVALID_INPUT: u16 = 3;
    pub const FRAME_TOO_LARGE: u16 = 4;
    pub const UNAUTHORIZED: u16 = 5;
    /// The desktop is not running or cannot be reached.
    pub const UNAVAILABLE: u16 = 6;
    /// Too many connections, or the client stopped reading.
    pub const OVERLOADED: u16 = 7;
    /// The server restarts or the desktop is parked; reconnect later.
    pub const GOING_AWAY: u16 = 8;
    pub const TIMEOUT: u16 = 9;
    /// The person left the desktop from its menu (Exit). The desktop keeps
    /// running. The client does not reconnect by itself.
    pub const LEFT: u16 = 10;
    /// The desktop restarts because this client's menu asked: the host
    /// stopped it and cold boots it on the same files. Reconnect at once;
    /// the connection waits until the desktop is back.
    pub const RESTARTING: u16 = 11;
    /// The person left the desktop with "Update and shut down": its tools
    /// update in the background, then it shuts down. The client does not
    /// reconnect by itself; a new connection keeps the desktop running.
    pub const SHUTTING_DOWN: u16 = 12;
}

#[cfg(test)]
mod entry_tests {
    use super::*;
    use crate::Message;
    use alloc::{format, vec};

    fn entry(secret: bool, text: &str) -> HostEntry {
        HostEntry {
            confirm: HostConfirm {
                id: 3,
                title: "Your OpenAI API key".into(),
                body: "Paste or type the key.".into(),
                actions: vec![
                    ConfirmAction { id: 1, label: "Cancel".into(), role: ConfirmRole::CANCEL },
                    ConfirmAction { id: 2, label: "Save".into(), role: ConfirmRole::DEFAULT },
                ],
            },
            field: EntryField { label: "Key".into(), secret, max: 4096, text: text.into() },
        }
    }

    /// An entry keeps the confirmation's limits and its field's; a secret
    /// field never starts with text.
    #[test]
    fn an_entry_keeps_its_limits_and_a_secret_starts_empty() {
        assert!(entry(true, "").is_consistent());
        assert!(entry(false, "Mistral API key").is_consistent());
        assert!(!entry(true, "sk-0123456789abcdef").is_consistent());
        assert!(!entry(false, "two\nlines").is_consistent());
        let mut long = entry(false, "");
        long.field.max = 4097;
        assert!(!long.is_consistent());
        let mut unlabelled = entry(false, "");
        unlabelled.field.label.clear();
        assert!(!unlabelled.is_consistent());
    }

    /// The answer round-trips, only a client sends it, its text is bounded
    /// and its `Debug` never shows the text. A server's entry is never a
    /// client's message.
    #[test]
    fn an_entry_answer_is_bounded_and_never_prints_its_text() {
        let answer = HostEntryAnswer { id: 3, action: 2, text: "sk-0123456789abcdef".into() };
        let message = Message::Control(Control::HostEntryAnswer(answer.clone()));
        let frame = message.to_frame().unwrap();
        let decoded = Message::decode(&crate::FrameReader::new().read(&mut &frame[..]).unwrap().unwrap()).unwrap();
        assert_eq!(decoded, Some(message.clone()));
        assert!(message.validate_from_client().is_ok());
        assert!(!format!("{message:?}").contains("sk-0123"), "{message:?}");
        let long = Message::Control(Control::HostEntryAnswer(HostEntryAnswer { text: "a".repeat(MAX_ENTRY_TEXT + 1), ..answer.clone() }));
        assert!(long.validate_from_client().is_err());
        let control = Message::Control(Control::HostEntryAnswer(HostEntryAnswer { text: "a\u{7}".into(), ..answer }));
        assert!(control.validate_from_client().is_err());
        assert!(Message::Control(Control::HostEntry(entry(true, ""))).validate_from_client().is_err());
    }

    /// An input ack round-trips as the variant after `HostEntryAnswer`, and
    /// a client that sends one breaks the protocol.
    #[test]
    fn an_input_ack_round_trips_and_never_comes_from_a_client() {
        let message = Message::Control(Control::InputAck(1 << 40));
        let frame = message.to_frame().unwrap();
        let mut reader = crate::FrameReader::new();
        let read = reader.read(&mut &frame[..]).unwrap().unwrap();
        assert_eq!(Message::decode(&read).unwrap(), Some(message.clone()));
        assert_eq!(Message::decode_from_server(&read).unwrap(), Some(message.clone()));
        assert_eq!(postcard::to_allocvec(&Control::InputAck(0)).unwrap()[0], 16, "the variant index");
        assert_eq!(message.validate_from_client(), Err(crate::ValidationError::NotFromClient));
        assert_eq!(Message::decode_from_client(&read).unwrap_err().close_code(), Some(close::PROTOCOL_ERROR));
    }

    /// Terminal colours round-trip as the variant after `InputAck`, only a
    /// client sends them, and a server's decoder refuses them.
    #[test]
    fn terminal_colors_round_trip_and_only_come_from_a_client() {
        let colors = TerminalColors { foreground: [0xdd; 3], background: [0, 0x2b, 0x36], palette: core::array::from_fn(|index| [index as u8; 3]) };
        let message = Message::Control(Control::TerminalColors(colors));
        let frame = message.to_frame().unwrap();
        let mut reader = crate::FrameReader::new();
        let read = reader.read(&mut &frame[..]).unwrap().unwrap();
        assert_eq!(Message::decode_from_client(&read).unwrap(), Some(message.clone()));
        assert_eq!(postcard::to_allocvec(&Control::TerminalColors(colors)).unwrap()[0], 17, "the variant index");
        assert!(message.validate_from_client().is_ok());
        assert!(Message::decode_from_server(&read).is_err());
    }

    /// `Switch` is the variant after `TerminalColors`: a phase comes only
    /// from a server and `Cancel` only from a client.
    #[test]
    fn a_switch_phase_comes_from_the_relay_and_a_cancel_from_the_client() {
        let phase = Message::Control(Control::Switch(SwitchUpdate::Phase(SwitchPhase::Fetching { percent: 40 })));
        let bytes = phase.to_frame().unwrap();
        let mut reader = crate::FrameReader::new();
        let frame = reader.read(&mut &bytes[..]).unwrap().unwrap();
        assert_eq!(Message::decode_from_server(&frame).unwrap(), Some(phase.clone()));
        assert!(Message::decode_from_client(&frame).is_err());
        assert_eq!(phase.validate_from_client(), Err(crate::ValidationError::NotFromClient));
        let cancel = Message::Control(Control::Switch(SwitchUpdate::Cancel));
        let bytes = cancel.to_frame().unwrap();
        let mut reader = crate::FrameReader::new();
        let frame = reader.read(&mut &bytes[..]).unwrap().unwrap();
        assert_eq!(Message::decode_from_client(&frame).unwrap(), Some(cancel.clone()));
        assert!(Message::decode_from_server(&frame).is_err());
        assert_eq!(postcard::to_allocvec(&Control::Switch(SwitchUpdate::Cancel)).unwrap()[0], 18, "the variant index");
    }
}

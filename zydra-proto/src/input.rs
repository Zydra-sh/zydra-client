// SPDX-License-Identifier: AGPL-3.0-only
//! Family 4: input, client to server. Every event names the scene revision
//! and the pane revision the user saw, so the server applies it to what was
//! on screen then (a click on a window that just moved lands where the user
//! aimed) or drops it when that is no longer possible.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::Screen;

pub const FAMILY: u8 = 4;
pub const VERSION: u8 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Input {
    /// The scene revision the client showed.
    pub scene: u64,
    /// The revision of the pane the event aims at (the focused pane for
    /// keys and text, the pane under the pointer for pointer events), or 0.
    pub pane: u64,
    pub event: InputEvent,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    Key(Key),
    /// Typed or composed text, or a paste.
    Text { text: String, paste: bool },
    Pointer(Pointer),
    Scroll(Scroll),
    /// Focus a window, by handle.
    Focus { window: u32 },
    /// The viewer's size changed.
    Resize(Screen),
    /// A click on a panel's hit target.
    PanelAction { panel: u32, action: u32 },
    Workspace(WorkspaceCommand),
    /// Ask for history rows of a pane; a `HistoryPage` answers. The server
    /// keeps one request per pane: a newer request for the same pane
    /// replaces an unanswered older one, so a client waits for each page.
    History(HistoryRequest),
    /// Open the launcher in this viewer's view, whatever key the account
    /// bound to it and whether the status bar has room for its item. An
    /// open launcher stays open, and a dialog the host asked for stays
    /// until it is answered. Added after version 1 shipped: a client
    /// sends it only to a server that granted
    /// `Capability::LAUNCHER_INPUT`; an older desktop or relay closes the
    /// connection for a body it cannot decode.
    Launcher,
    /// One piece of data pasted from the device's clipboard: an image.
    /// Added after version 1 shipped, after `Launcher`: a client sends it
    /// only to a server that granted `Capability::DATA_PASTE`; an older
    /// desktop or relay closes the connection for a body it cannot decode.
    PasteData(PasteData),
    /// Launch a recipe by its reference ([`crate::validate::valid_launch_ref`]):
    /// a catalog id (`[a-z0-9-]{2,40}`), or `mine/<id>` for one of the
    /// person's own recipes, the latter only to a server that granted
    /// `Capability::RECIPE_AUTHOR`. The host's relay reads the recipe
    /// itself (its own catalog, or the text it fetched from the desktop
    /// and checked) and draws the approval screen as a host confirmation;
    /// nothing runs until the person approves there. The relay consumes
    /// it, and it never reaches the desktop. Added after `PasteData`: a
    /// client sends it only to a server that granted
    /// `Capability::LAUNCH_RECIPE`; an older relay closes the connection
    /// for a body it cannot decode, and drops a `mine/` reference.
    LaunchRecipe { recipe: String },
    /// A click or drag on Cosmoja chrome the client draws itself
    /// ([`crate::cosmoja::CosmojaInput`]). Added after `LaunchRecipe`: a
    /// client sends it only to a server that granted
    /// `Capability::COSMOJA_INPUT`; an older desktop or relay closes the
    /// connection for a body it cannot decode.
    Cosmoja(crate::cosmoja::CosmojaInput),
    /// Manage a recipe installed in the desktop: list, stop, restart, read
    /// the logs, remove. The host's relay runs it and answers with
    /// `Control::Recipes`; it never reaches the desktop. Launch is not one
    /// of these: it stays `LaunchRecipe`, with its approval. Added after
    /// `Cosmoja`: a client sends it only to a server that granted
    /// `Capability::RECIPE_MANAGE`; an older relay closes the connection
    /// for a body it cannot decode.
    Recipes(RecipeAsk),
    /// Make, change, test, install, publish and browse recipes
    /// ([`RecipeWork`]). The host's relay runs it and answers with
    /// `Control::RecipeWork`; it never reaches the desktop. Added after
    /// `Recipes`: a client sends it only to a server that granted
    /// `Capability::RECIPE_AUTHOR`, and the community verbs only where it
    /// also granted `Capability::RECIPE_COMMUNITY`; an older relay closes
    /// the connection for a body it cannot decode.
    RecipeWork(RecipeWork),
}

/// One recipe management request (`InputEvent::Recipes`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecipeAsk {
    /// The client's own count, echoed in the answer.
    pub serial: u32,
    pub verb: RecipeVerb,
    /// A catalog id ([`crate::validate::valid_recipe_id`]), or `mine/<id>`
    /// to a server that granted `Capability::RECIPE_AUTHOR`
    /// ([`crate::validate::valid_launch_ref`]), for every verb but `LIST`,
    /// which has none (empty).
    pub recipe: String,
}

/// What a [`RecipeAsk`] does. Values above `REMOVE` are refused.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct RecipeVerb(pub u8);

impl RecipeVerb {
    /// What is installed; the answer's list only.
    pub const LIST: Self = Self(0);
    pub const STOP: Self = Self(1);
    /// Only for a recipe whose approval record allows it
    /// (`InstalledRecipe::approved`); else the client offers a launch.
    pub const RESTART: Self = Self(2);
    /// The newest log lines.
    pub const LOGS: Self = Self(3);
    /// The client asks the person first; the server does not ask again.
    pub const REMOVE: Self = Self(4);
}

/// One recipe authoring request (`InputEvent::RecipeWork`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecipeWork {
    /// The client's own count, echoed in the answer.
    pub serial: u32,
    pub verb: WorkVerb,
    /// A recipe reference, of the form the verb takes
    /// ([`WorkVerb::takes`]); empty for the verbs that name none.
    pub recipe: String,
    /// The verb's data ([`WorkVerb`] says which); empty for the others.
    pub text: String,
}

/// What a [`RecipeWork`] does. Values above `REPORT` are refused.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct WorkVerb(pub u8);

/// The recipe references a [`WorkVerb`] takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Takes {
    /// No recipe: `recipe` is empty.
    Nothing,
    /// `mine/<id>` only.
    Mine,
    /// A catalog id or `mine/<id>`.
    Installed,
    /// A catalog id, `mine/<id>` or `community/<slug>`.
    Any,
    /// `community/<slug>` only.
    Community,
}

impl WorkVerb {
    /// Every recipe the desktop holds: the catalog's installed ones and
    /// the person's own, with their states.
    pub const MINE_LIST: Self = Self(0);
    /// The templates `NEW` starts from.
    pub const TEMPLATES: Self = Self(1);
    /// A new recipe `mine/<id>`: `text` is a recipe form as JSON
    /// (`zydra_recipe::RecipeForm`) or `{"template":"web"}`.
    pub const NEW: Self = Self(2);
    /// Replace `mine/<id>`'s file with `text`, the YAML.
    pub const SAVE: Self = Self(3);
    /// The recipe's file, its settings and the approval it would ask for.
    pub const SHOW: Self = Self(4);
    /// A dry run: the approval it would ask for and the checks. Runs
    /// nothing.
    pub const TEST: Self = Self(5);
    /// Copy a recipe into the person's own: `text` is an https link, a
    /// folder in the desktop or `community/<slug>`. Runs nothing.
    pub const INSTALL: Self = Self(6);
    /// Set the recipe's settings: `text` is a JSON object of input ids to
    /// values.
    pub const CONFIG: Self = Self(7);
    /// Run the recipe's upgrade, after the approval the host draws.
    pub const UPGRADE: Self = Self(8);
    /// `text` is `keep` (its data stays) or `delete`. The client asks the
    /// person first; the server does not ask again.
    pub const REMOVE: Self = Self(9);
    /// Open the recipe's file in a text editor window in the desktop.
    pub const EDIT: Self = Self(10);
    /// Send the recipe to the community list, for review.
    pub const PUBLISH: Self = Self(11);
    pub const UNPUBLISH: Self = Self(12);
    /// Search the community list: `text` is the words, maybe none.
    pub const COMMUNITY_LIST: Self = Self(13);
    /// A community recipe's file and the approval it would ask for.
    pub const COMMUNITY_SHOW: Self = Self(14);
    /// Report a community recipe: `text` is the reason.
    pub const REPORT: Self = Self(15);

    /// The recipe references the verb takes; `None` for an unknown verb.
    pub fn takes(self) -> Option<Takes> {
        Some(match self {
            Self::MINE_LIST | Self::TEMPLATES | Self::INSTALL | Self::COMMUNITY_LIST => Takes::Nothing,
            Self::NEW | Self::SAVE | Self::EDIT | Self::PUBLISH => Takes::Mine,
            Self::CONFIG | Self::UPGRADE | Self::REMOVE => Takes::Installed,
            Self::SHOW | Self::TEST => Takes::Any,
            Self::UNPUBLISH | Self::COMMUNITY_SHOW | Self::REPORT => Takes::Community,
            _ => return None,
        })
    }

    /// The verbs that reach the community list, granted only with
    /// `Capability::RECIPE_COMMUNITY`.
    pub fn is_community(self) -> bool {
        matches!(self, Self::PUBLISH | Self::UNPUBLISH | Self::COMMUNITY_LIST | Self::COMMUNITY_SHOW | Self::REPORT)
    }
}

/// Modifier bits of keys and pointer events.
pub mod mods {
    pub const SHIFT: u8 = 1;
    pub const ALT: u8 = 2;
    pub const CTRL: u8 = 4;
    pub const SUPER: u8 = 8;
    /// Every bit protocol version 1 defines.
    pub const ALL: u8 = SHIFT | ALT | CTRL | SUPER;
}

/// What the desktop does with pasted data once it holds all of it. A number
/// rather than an enum: a server drops a paste whose way it does not know
/// and keeps the connection.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct PasteAs(pub u8);

impl PasteAs {
    /// The data becomes what programs on the desktop read as the clipboard,
    /// and the window focused in the sender's view gets the paste key
    /// (Ctrl+V): a terminal program such as Claude Code then reads the
    /// image from the clipboard, a graphical app gets it as a paste.
    pub const KEY: Self = Self(0);
    /// The data becomes a file on the desktop and its path is pasted as
    /// text into the focused terminal, as dropping a file on a terminal
    /// types its path. A graphical app gets it as a paste.
    pub const PATH: Self = Self(1);
    /// The data is a tar archive of files ([`crate::validate::UPLOAD_TYPE`])
    /// for the desktop's home, committed as `ssh zydra.sh upload` commits
    /// one (the guest's upload helper: its policy, limits and backups). It
    /// needs no window. Added for protocol 49 (UiParity's web upload); an
    /// older desktop would drop the paste and keep the connection, so the
    /// host's relay stops it and tells the client to restart the desktop.
    pub const UPLOAD: Self = Self(2);
}

/// One piece of a data paste. The pieces of one paste carry the same `id`,
/// `mime`, `how` and `size`, and arrive in order without gaps: the first at
/// `offset` 0, each next one where the one before ended, the last ending at
/// `size`. A piece at `offset` 0 starts a new paste and drops an unfinished
/// one; a piece that does not follow the one before drops the paste. Other
/// input may go between the pieces.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PasteData {
    /// Which paste of this connection the piece belongs to.
    pub id: u32,
    /// The data's type, one of `validate::PASTE_TYPES`.
    pub mime: String,
    pub how: PasteAs,
    /// The size of the whole data in bytes, 1 to `validate::MAX_PASTE`.
    pub size: u32,
    /// Where this piece starts in the data.
    pub offset: u32,
    /// The piece, 1 to `validate::MAX_PASTE_PIECE` bytes.
    #[serde(with = "crate::common::bytes")]
    pub data: Vec<u8>,
}

/// A key going down, repeating or coming up. Native clients map their key
/// events to the web's names, so the server sees the same values from
/// every client.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Key {
    /// Exactly the web's `KeyboardEvent.key`, with Shift and AltGr already
    /// applied: `a`, `A`, `!`, `@`, `Enter`, `ArrowUp`, `AltGraph`, `Dead`.
    /// A named key comes from [`crate::validate::NAMED_KEYS`]; anything
    /// else is the printable string the key makes.
    pub key: String,
    /// The physical key as the web's `KeyboardEvent.code` spells it
    /// (`KeyA`, `Digit1`, `AltRight`), or empty when unknown. It does not
    /// change with the layout, so shortcuts such as Ctrl+C work on any
    /// layout.
    pub code: String,
    /// [`mods`] bits.
    pub mods: u8,
    /// The text the key produces with its modifiers, empty for none.
    pub text: String,
    pub action: KeyAction,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum KeyAction {
    #[default]
    Press,
    Repeat,
    Release,
}

/// Where on the desktop: a screen cell, and the pixel inside the pixel
/// window under it when there is one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PointerPos {
    pub col: u16,
    pub row: u16,
    /// In the surface pixels of the pixel window under the pointer, after
    /// undoing the client's scaling.
    pub px: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Pointer {
    pub pos: PointerPos,
    pub button: Button,
    pub action: PointerAction,
    /// [`mods`] bits.
    pub mods: u8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Button {
    /// A move with no button held.
    #[default]
    None,
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum PointerAction {
    #[default]
    Move,
    Press,
    Release,
}

/// A wheel or trackpad scroll, in rows and columns; positive `dy` scrolls
/// toward older content (up), positive `dx` to the right.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Scroll {
    pub pos: PointerPos,
    pub dx: i16,
    pub dy: i16,
    pub mods: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WorkspaceCommand {
    /// Switch to the workspace row with this index.
    Activate(u32),
    Previous,
    Next,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HistoryRequest {
    pub pane: u32,
    /// Stable index of the first row wanted.
    pub start: u64,
    pub count: u16,
}

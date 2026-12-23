// SPDX-License-Identifier: AGPL-3.0-only
//! Limits on everything a client sends. The server reads client frames with
//! a [`MAX_CLIENT_FRAME`] reader and passes each to
//! [`Message::decode_from_client`] (or [`crate::handshake::ServerHandshake`],
//! which adds the handshake order), which decodes and validates it, before
//! acting on it.
//!
//! Most failures close the connection: a message from the wrong side or a
//! body that does not decode with `close::PROTOCOL_ERROR`, a failed check
//! with `close::INVALID_INPUT`. A few failures are droppable (see
//! [`ValidationError::is_droppable`]): an unknown key name, and pointer or
//! scroll values off the desktop. A newer client or another platform sends
//! those in good faith, so the server drops that one event and keeps the
//! connection.

use core::fmt;

use crate::common::Screen;
use crate::control::{Close, Control, Credit, Hello, channel};
use crate::input::{HistoryRequest, Input, InputEvent, Key, PasteAs, PasteData, Pointer, PointerPos, Scroll, WorkspaceCommand, mods};
use crate::Message;

/// The largest frame `len` a server accepts from a client.
pub const MAX_CLIENT_FRAME: usize = 64 << 10;
/// Client name and version in `Hello`, bytes.
pub const MAX_CLIENT_NAME: usize = 64;
pub const MAX_CAPABILITIES: usize = 64;
/// Viewer size bounds, inclusive.
pub const MAX_COLS: u16 = 1024;
pub const MAX_ROWS: u16 = 512;
pub const MAX_CELL_PX: u16 = 256;
/// One `Text` input, bytes. Longer pastes are refused.
pub const MAX_TEXT: usize = 32 << 10;
/// One piece of a data paste (`InputEvent::PasteData`), bytes.
pub const MAX_PASTE_PIECE: usize = 32 << 10;
/// A whole data paste, bytes. Half of what the desktop takes from a
/// terminal's clipboard in one transfer (32 MiB for all its types
/// together): a paste is one image, and the desktop holds it in memory.
pub const MAX_PASTE: usize = 16 << 20;
/// The picture types a data paste carries (`PasteAs::KEY` and `PATH`).
pub const PASTE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
/// The type of a `PasteAs::UPLOAD` paste, and only of one: a tar archive
/// of files for the home.
pub const UPLOAD_TYPE: &str = "application/x-tar";
/// A key's produced text, bytes.
pub const MAX_KEY_TEXT: usize = 32;
/// A key's `key` and `code`, bytes each.
pub const MAX_KEY_NAME: usize = 32;
/// A pointer's pixel position, exclusive.
pub const MAX_PIXEL: u32 = 1 << 15;
/// Rows or columns one scroll event moves, inclusive.
pub const MAX_SCROLL: u16 = 1000;
pub const MAX_WORKSPACES: u32 = 256;
/// Rows one history request asks for, inclusive.
pub const MAX_HISTORY_PAGE: u16 = 1000;
/// Credit returned at once, bytes.
pub const MAX_CREDIT: u32 = 64 << 20;
pub const MAX_CLOSE_REASON: usize = 256;
/// A recipe id (`InputEvent::LaunchRecipe`), bytes, inclusive.
pub const MIN_RECIPE_ID: usize = 2;
pub const MAX_RECIPE_ID: usize = 40;
/// A community recipe's slug (`community/<slug>`), bytes, inclusive.
pub const MAX_RECIPE_SLUG: usize = 80;
/// A `RecipeWork`'s `text`, bytes: room for a recipe file under
/// [`MAX_CLIENT_FRAME`]. `zydra_recipe` takes files up to 64 KiB; a longer
/// one is changed with `EDIT`, in the desktop.
pub const MAX_WORK_TEXT: usize = 60 << 10;
/// A `NEW` form or a `CONFIG` object, bytes.
pub const MAX_WORK_FORM: usize = 8 << 10;
/// An `INSTALL` source (a link or a folder), bytes: one argument of the
/// guest's `zydra recipe install`.
pub const MAX_INSTALL_SOURCE: usize = 240;
/// A `COMMUNITY_LIST` search, bytes.
pub const MAX_WORK_QUERY: usize = 100;
/// A `REPORT` reason, bytes.
pub const MAX_REPORT_REASON: usize = 500;

/// Named key values a `Key` may carry, from the UI Events key list (the
/// web's `KeyboardEvent.key`). A `key` made of two or more ASCII letters
/// and digits must be one of these; anything else printable is the string
/// the key makes. An unknown name is droppable, not fatal.
pub const NAMED_KEYS: &[&str] = &[
    // Special.
    "Unidentified",
    // Modifiers.
    "Alt", "AltGraph", "CapsLock", "Control", "Fn", "FnLock", "Hyper", "Meta", "NumLock", "ScrollLock", "Shift",
    "Super", "Symbol", "SymbolLock",
    // Whitespace and navigation.
    "Enter", "Tab", "ArrowDown", "ArrowLeft", "ArrowRight", "ArrowUp", "End", "Home", "PageDown", "PageUp",
    // Editing.
    "Backspace", "Clear", "Copy", "CrSel", "Cut", "Delete", "EraseEof", "ExSel", "Insert", "Paste", "Redo", "Undo",
    // User interface.
    "Accept", "Again", "Attn", "Cancel", "ContextMenu", "Escape", "Execute", "Find", "Finish", "Help", "Pause",
    "Play", "Props", "Select", "ZoomIn", "ZoomOut",
    // Device.
    "BrightnessDown", "BrightnessUp", "Eject", "LogOff", "Power", "PowerOff", "PrintScreen", "Hibernate", "Standby",
    "WakeUp",
    // Composition and input methods.
    "AllCandidates", "Alphanumeric", "CodeInput", "Compose", "Convert", "Dead", "FinalMode", "GroupFirst",
    "GroupLast", "GroupNext", "GroupPrevious", "ModeChange", "NextCandidate", "NonConvert", "PreviousCandidate",
    "Process", "SingleCandidate", "HangulMode", "HanjaMode", "JunjaMode", "Eisu", "Hankaku", "Hiragana",
    "HiraganaKatakana", "KanaMode", "KanjiMode", "Katakana", "Romaji", "Zenkaku", "ZenkakuHankaku",
    // Function keys.
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15", "F16", "F17",
    "F18", "F19", "F20", "F21", "F22", "F23", "F24", "Soft1", "Soft2", "Soft3", "Soft4",
    // Multimedia.
    "ChannelDown", "ChannelUp", "Close", "MailForward", "MailReply", "MailSend", "MediaClose", "MediaFastForward",
    "MediaPause", "MediaPlay", "MediaPlayPause", "MediaRecord", "MediaRewind", "MediaStop", "MediaTrackNext",
    "MediaTrackPrevious", "New", "Open", "Print", "Save", "SpellCheck",
    // Audio.
    "AudioBalanceLeft", "AudioBalanceRight", "AudioBassBoostDown", "AudioBassBoostToggle", "AudioBassBoostUp",
    "AudioFaderFront", "AudioFaderRear", "AudioSurroundModeNext", "AudioTrebleDown", "AudioTrebleUp",
    "AudioVolumeDown", "AudioVolumeUp", "AudioVolumeMute", "MicrophoneToggle", "MicrophoneVolumeDown",
    "MicrophoneVolumeUp", "MicrophoneVolumeMute",
    // Applications.
    "LaunchCalculator", "LaunchCalendar", "LaunchContacts", "LaunchMail", "LaunchMediaPlayer", "LaunchMusicPlayer",
    "LaunchMyComputer", "LaunchPhone", "LaunchScreenSaver", "LaunchSpreadsheet", "LaunchWebBrowser",
    "LaunchWebCam", "LaunchWordProcessor", "LaunchApplication1", "LaunchApplication2",
    // Browser.
    "BrowserBack", "BrowserFavorites", "BrowserForward", "BrowserHome", "BrowserRefresh", "BrowserSearch",
    "BrowserStop",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ValidationError {
    /// A message only the server sends.
    NotFromClient,
    TooLong { field: &'static str, len: usize, max: usize },
    Empty { field: &'static str },
    /// A control character where text belongs.
    ControlCharacter { field: &'static str },
    TooMany { field: &'static str, count: usize, max: usize },
    OutOfRange { field: &'static str, value: i64, min: i64, max: i64 },
    /// A `Key.code` with characters other than ASCII letters and digits.
    BadKeyCode,
    /// Modifier bits protocol version 1 does not define.
    UnknownModifiers(u8),
    /// A credit for something that is not a flow-controlled channel.
    UnknownChannel(u8),
    /// Droppable: a key name of the named form that is not in
    /// [`NAMED_KEYS`].
    UnknownKey,
    /// Droppable: a pointer or scroll position, or a scroll distance,
    /// outside the desktop's range.
    PointerOutOfRange { field: &'static str, value: i64, min: i64, max: i64 },
    /// Droppable: a piece of a data paste whose type is not in
    /// [`PASTE_TYPES`] (a picture) or [`UPLOAD_TYPE`] (an upload), or
    /// whose way of pasting is not known or not that type's.
    UnknownPaste,
    /// Droppable: a `LaunchRecipe` id that is not of a recipe id's form
    /// ([`valid_recipe_id`]). The page takes ids from links, so a bad
    /// link drops the request and keeps the connection.
    BadRecipeId,
    /// Droppable: a `Recipes` ask with an unknown verb, a `LIST` that names
    /// a recipe, or another verb whose recipe is not of a recipe id's form.
    BadRecipeAsk,
    /// A `HostAnswer` that breaks its limits
    /// ([`crate::workspaces::WorkspaceReply::is_consistent`]). Only the
    /// host's relay sends one, so this closes the connection.
    BadHostAnswer,
    /// Droppable: a `RecipeWork` with an unknown verb, a recipe reference
    /// the verb does not take, or text the verb does not take.
    BadRecipeWork,
}

impl ValidationError {
    /// Whether the server drops only the event that failed and keeps the
    /// connection. Every other failure closes it with `INVALID_INPUT` or
    /// `PROTOCOL_ERROR`.
    pub fn is_droppable(&self) -> bool {
        matches!(self, Self::UnknownKey | Self::PointerOutOfRange { .. } | Self::UnknownPaste | Self::BadRecipeId | Self::BadRecipeAsk | Self::BadRecipeWork)
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFromClient => f.write_str("message is server to client only"),
            Self::TooLong { field, len, max } => write!(f, "{field} is {len} bytes, over {max}"),
            Self::Empty { field } => write!(f, "{field} is empty"),
            Self::ControlCharacter { field } => write!(f, "{field} holds a control character"),
            Self::TooMany { field, count, max } => write!(f, "{field} has {count} items, over {max}"),
            Self::OutOfRange { field, value, min, max } | Self::PointerOutOfRange { field, value, min, max } => {
                write!(f, "{field} is {value}, outside {min}..={max}")
            }
            Self::BadKeyCode => f.write_str("key code is not ASCII letters and digits"),
            Self::UnknownModifiers(bits) => write!(f, "unknown modifier bits {bits:#x}"),
            Self::UnknownChannel(channel) => write!(f, "unknown channel {channel}"),
            Self::UnknownKey => f.write_str("unknown key name"),
            Self::UnknownPaste => f.write_str("unknown paste type or way of pasting"),
            Self::BadRecipeId => f.write_str("recipe is not a catalog id or mine/ and an id"),
            Self::BadRecipeAsk => f.write_str("recipe request with an unknown verb or a recipe that does not fit it"),
            Self::BadHostAnswer => f.write_str("host answer over its limits"),
            Self::BadRecipeWork => f.write_str("recipe work with an unknown verb, or a recipe or text that does not fit it"),
        }
    }
}

impl core::error::Error for ValidationError {}

type Result = core::result::Result<(), ValidationError>;

impl Message {
    /// Checks a message that came from a client. Server-to-client messages
    /// fail with [`ValidationError::NotFromClient`].
    pub fn validate_from_client(&self) -> Result {
        match self {
            Message::Control(control) => control.validate_from_client(),
            Message::Input(input) => input.validate(),
            Message::Scene(_) | Message::Pane(_) | Message::Tile(_) | Message::Clipboard(_) => {
                Err(ValidationError::NotFromClient)
            }
            // The server checks an invoke's ids against the trees it sent.
            #[cfg(feature = "view")]
            Message::View(view) if view.from_client() => Ok(()),
            #[cfg(feature = "view")]
            Message::View(_) => Err(ValidationError::NotFromClient),
            #[cfg(feature = "provider")]
            Message::Provider(provider) => provider.validate_from_client(),
        }
    }
}

impl Control {
    pub fn validate_from_client(&self) -> Result {
        match self {
            Control::Hello(hello) => hello.validate(),
            Control::Welcome(_)
            | Control::HostConfirm(_)
            | Control::HostConfirmClosed(_)
            | Control::HostRequest(_)
            | Control::Recipes(_)
            | Control::HostEntry(_)
            | Control::RecipeWork(_)
            | Control::InputAck(_)
            | Control::Switch(crate::control::SwitchUpdate::Phase(_))
            | Control::ReservedCloud19
            | Control::ReservedCloud20
            | Control::ReservedCloud21 => Err(ValidationError::NotFromClient),
            Control::TileShown(_) | Control::FileAccept(_) => Ok(()),
            Control::FileOffer(_) | Control::FileChunk(_) | Control::FileDone(_) => Err(ValidationError::NotFromClient),
            // The server checks the id and action against the dialog it sent.
            Control::Ping(_) | Control::Pong(_) | Control::Resync(_) | Control::HostConfirmAnswer(_) | Control::TerminalColors(_) | Control::Switch(crate::control::SwitchUpdate::Cancel) => Ok(()),
            // The relay checks the text against the field it asked for.
            Control::HostEntryAnswer(answer) => {
                let len = answer.text.len();
                if len > crate::control::MAX_ENTRY_TEXT {
                    Err(ValidationError::TooLong { field: "entry text", len, max: crate::control::MAX_ENTRY_TEXT })
                } else if answer.text.chars().any(char::is_control) {
                    Err(ValidationError::ControlCharacter { field: "entry text" })
                } else {
                    Ok(())
                }
            }
            // The relay's own, to the desktop; the relay drops a client's.
            Control::HostAnswer(crate::control::HostAnswer::Workspaces(reply)) => {
                if reply.is_consistent() { Ok(()) } else { Err(ValidationError::BadHostAnswer) }
            }
            Control::Credit(credit) => credit.validate(),
            Control::Close(close) => close.validate(),
        }
    }
}

impl Hello {
    pub fn validate(&self) -> Result {
        name("client", &self.client, MAX_CLIENT_NAME)?;
        name("version", &self.version, MAX_CLIENT_NAME)?;
        count("capabilities", self.capabilities.len(), MAX_CAPABILITIES)?;
        screen(&self.viewer)
    }
}

impl Credit {
    pub fn validate(&self) -> Result {
        if ![channel::SCENE, channel::PANE, channel::TILE].contains(&self.channel) {
            return Err(ValidationError::UnknownChannel(self.channel));
        }
        range("credit", self.bytes.into(), 0, MAX_CREDIT.into())
    }
}

impl Close {
    pub fn validate(&self) -> Result {
        length("reason", &self.reason, MAX_CLOSE_REASON)?;
        no_controls("reason", &self.reason, false)
    }
}

impl Input {
    pub fn validate(&self) -> Result {
        match &self.event {
            InputEvent::Key(key) => key.validate(),
            InputEvent::Text { text, .. } => text_input(text),
            InputEvent::Pointer(pointer) => pointer_input(pointer),
            InputEvent::Scroll(scroll) => scroll_input(scroll),
            InputEvent::Focus { .. } | InputEvent::PanelAction { .. } | InputEvent::Launcher => Ok(()),
            InputEvent::Resize(viewer) => screen(viewer),
            InputEvent::Workspace(command) => match command {
                WorkspaceCommand::Activate(index) => {
                    range("workspace", (*index).into(), 0, i64::from(MAX_WORKSPACES) - 1)
                }
                WorkspaceCommand::Previous | WorkspaceCommand::Next => Ok(()),
            },
            InputEvent::History(request) => request.validate(),
            InputEvent::PasteData(piece) => piece.validate(),
            InputEvent::LaunchRecipe { recipe } => {
                if valid_launch_ref(recipe) { Ok(()) } else { Err(ValidationError::BadRecipeId) }
            }
            InputEvent::Cosmoja(input) => input.validate(),
            InputEvent::Recipes(ask) => {
                use crate::input::RecipeVerb;
                let fits = match ask.verb {
                    RecipeVerb::LIST => ask.recipe.is_empty(),
                    verb if verb.0 <= RecipeVerb::REMOVE.0 => valid_launch_ref(&ask.recipe),
                    _ => false,
                };
                if fits { Ok(()) } else { Err(ValidationError::BadRecipeAsk) }
            }
            InputEvent::RecipeWork(work) => {
                if work.fits() { Ok(()) } else { Err(ValidationError::BadRecipeWork) }
            }
        }
    }
}

#[cfg(feature = "provider")]
impl crate::provider::Provider {
    /// The server's messages fail with [`ValidationError::NotFromClient`].
    /// A provided size is within the viewer bounds (fatal); window input
    /// has the input family's limits, its positions taken in the window's
    /// own cells and pixels. The desktop ignores handles it does not hold.
    pub fn validate_from_client(&self) -> Result {
        use crate::provider::{Provider, WindowEvent};
        match self {
            Provider::Snapshot(_) | Provider::Delta(_) => Err(ValidationError::NotFromClient),
            Provider::Provide(provide) => {
                let size = &provide.size;
                let pixels = i64::from(MAX_PIXEL) - 1;
                range("provided cols", size.cols.into(), 1, MAX_COLS.into())?;
                range("provided rows", size.rows.into(), 1, MAX_ROWS.into())?;
                range("provided width", size.width_px.into(), 0, pixels)?;
                range("provided height", size.height_px.into(), 0, pixels)
            }
            Provider::Hide { .. } | Provider::Focus { .. } | Provider::CardAction { .. } => Ok(()),
            Provider::Input(input) => match &input.event {
                WindowEvent::Key(key) => key.validate(),
                WindowEvent::Text { text, .. } => text_input(text),
                WindowEvent::Pointer(pointer) => pointer_input(pointer),
                WindowEvent::Scroll(scroll) => scroll_input(scroll),
            },
        }
    }
}

fn text_input(text: &str) -> Result {
    if text.is_empty() {
        return Err(ValidationError::Empty { field: "text" });
    }
    length("text", text, MAX_TEXT)?;
    no_controls("text", text, true)
}

fn pointer_input(pointer: &Pointer) -> Result {
    modifiers(pointer.mods)?;
    position(&pointer.pos)
}

fn scroll_input(scroll: &Scroll) -> Result {
    modifiers(scroll.mods)?;
    position(&scroll.pos)?;
    let max = i64::from(MAX_SCROLL);
    pointer_range("dx", scroll.dx.into(), -max, max)?;
    pointer_range("dy", scroll.dy.into(), -max, max)
}

impl crate::input::RecipeWork {
    /// Whether the recipe is a reference the verb takes and the text is
    /// what the verb carries: none for the verbs without data, one line
    /// for a source, a search, `keep` or `delete` and a reason, and at most
    /// [`MAX_WORK_FORM`] or [`MAX_WORK_TEXT`] bytes of JSON or YAML.
    pub fn fits(&self) -> bool {
        use crate::input::{Takes, WorkVerb};
        let Some(takes) = self.verb.takes() else { return false };
        let kind = recipe_ref_kind(&self.recipe);
        let recipe = match takes {
            Takes::Nothing => self.recipe.is_empty(),
            Takes::Mine => kind == Some(RefKind::Mine),
            Takes::Installed => matches!(kind, Some(RefKind::Catalog | RefKind::Mine)),
            Takes::Any => kind.is_some(),
            Takes::Community => kind == Some(RefKind::Community),
        };
        let line = |max: usize| !self.text.is_empty() && self.text.len() <= max && !self.text.chars().any(char::is_control);
        let text = match self.verb {
            WorkVerb::NEW | WorkVerb::CONFIG => !self.text.is_empty() && self.text.len() <= MAX_WORK_FORM,
            WorkVerb::SAVE => !self.text.is_empty() && self.text.len() <= MAX_WORK_TEXT,
            WorkVerb::INSTALL => line(MAX_INSTALL_SOURCE),
            WorkVerb::REMOVE => self.text == "keep" || self.text == "delete",
            WorkVerb::COMMUNITY_LIST => self.text.is_empty() || line(MAX_WORK_QUERY),
            WorkVerb::REPORT => line(MAX_REPORT_REASON),
            _ => self.text.is_empty(),
        };
        recipe && text
    }
}

impl crate::cosmoja::CosmojaInput {
    /// A drag's geometry and pointer stay within a work area's width on
    /// each side of it; a wallpaper id and a picture path are short and
    /// without control characters. Unknown actions, phases, layouts and
    /// ids pass and the server drops them; the server checks the picture's
    /// file itself.
    pub fn validate(&self) -> Result {
        use crate::cosmoja::{CosmojaInput, MAX_PICTURE_PATH, SCALE, edges};
        let drag = match self {
            CosmojaInput::Drag(drag) => drag,
            CosmojaInput::Wallpaper { id } => return name("wallpaper id", id, MAX_CLIENT_NAME),
            CosmojaInput::WallpaperPicture { path } => return name("picture path", path, MAX_PICTURE_PATH),
            _ => return Ok(()),
        };
        let scale = i64::from(SCALE);
        range("drag edges", drag.edges.into(), 0, edges::ALL.into())?;
        range("drag x", drag.geometry.x.into(), -scale, 2 * scale)?;
        range("drag y", drag.geometry.y.into(), -scale, 2 * scale)?;
        range("drag width", drag.geometry.w.into(), 1, scale)?;
        range("drag height", drag.geometry.h.into(), 1, scale)?;
        pointer_range("drag pointer x", drag.pointer.x.into(), -scale, 2 * scale)?;
        pointer_range("drag pointer y", drag.pointer.y.into(), -scale, 2 * scale)
    }
}

impl PasteData {
    /// Fatal checks come first, so a droppable result means the sizes are
    /// within the limits.
    pub fn validate(&self) -> Result {
        range("paste size", self.size.into(), 1, MAX_PASTE as i64)?;
        if self.data.is_empty() {
            return Err(ValidationError::Empty { field: "paste data" });
        }
        if self.data.len() > MAX_PASTE_PIECE {
            return Err(ValidationError::TooLong { field: "paste data", len: self.data.len(), max: MAX_PASTE_PIECE });
        }
        // Neither overflows: a piece is at most 32 KiB, the size 16 MiB.
        range("paste offset", self.offset.into(), 0, i64::from(self.size) - self.data.len() as i64)?;
        let picture = PASTE_TYPES.contains(&self.mime.as_str()) && [PasteAs::KEY, PasteAs::PATH].contains(&self.how);
        let upload = self.mime == UPLOAD_TYPE && self.how == PasteAs::UPLOAD;
        if !picture && !upload {
            return Err(ValidationError::UnknownPaste);
        }
        Ok(())
    }
}

impl Key {
    /// Fatal checks come first, so a droppable result means the rest of
    /// the key is well formed.
    pub fn validate(&self) -> Result {
        modifiers(self.mods)?;
        if self.key.is_empty() {
            return Err(ValidationError::Empty { field: "key" });
        }
        name("key", &self.key, MAX_KEY_NAME)?;
        length("key code", &self.code, MAX_KEY_NAME)?;
        if !self.code.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(ValidationError::BadKeyCode);
        }
        name("key text", &self.text, MAX_KEY_TEXT)?;
        if is_key_name(&self.key) && !NAMED_KEYS.contains(&self.key.as_str()) {
            return Err(ValidationError::UnknownKey);
        }
        Ok(())
    }
}

/// Two or more ASCII letters and digits: the form of a named key, as
/// opposed to the printable string a key makes (`a`, `!`, `é`).
fn is_key_name(key: &str) -> bool {
    key.len() >= 2 && key.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

impl HistoryRequest {
    pub fn validate(&self) -> Result {
        range("history count", self.count.into(), 1, MAX_HISTORY_PAGE.into())
    }
}

/// A recipe id's form: 2 to 40 of `a-z`, `0-9` and `-`
/// (`zydra-recipe`'s schema).
pub fn valid_recipe_id(id: &str) -> bool {
    (MIN_RECIPE_ID..=MAX_RECIPE_ID).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// What a recipe reference names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefKind {
    /// `<id>`: the desktop's catalog.
    Catalog,
    /// `mine/<id>`: the person's own recipes in the desktop.
    Mine,
    /// `community/<slug>`: the community list; installed before it runs.
    Community,
}

/// What `reference` names, or `None` when it is not a reference: a recipe
/// id ([`valid_recipe_id`]), `mine/` and an id, or `community/` and a slug
/// of 2 to [`MAX_RECIPE_SLUG`] of `a-z`, `0-9` and `-`.
pub fn recipe_ref_kind(reference: &str) -> Option<RefKind> {
    if let Some(id) = reference.strip_prefix("mine/") {
        valid_recipe_id(id).then_some(RefKind::Mine)
    } else if let Some(slug) = reference.strip_prefix("community/") {
        let fits = (MIN_RECIPE_ID..=MAX_RECIPE_SLUG).contains(&slug.len())
            && slug.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        fits.then_some(RefKind::Community)
    } else {
        valid_recipe_id(reference).then_some(RefKind::Catalog)
    }
}

/// A reference `LaunchRecipe` takes: a catalog id or `mine/` and an id. A
/// community recipe is installed first, and then launched as `mine/`.
pub fn valid_launch_ref(reference: &str) -> bool {
    matches!(recipe_ref_kind(reference), Some(RefKind::Catalog | RefKind::Mine))
}

fn screen(viewer: &Screen) -> Result {
    range("cols", viewer.cols.into(), 1, MAX_COLS.into())?;
    range("rows", viewer.rows.into(), 1, MAX_ROWS.into())?;
    range("cell width", viewer.cell_width.into(), 0, MAX_CELL_PX.into())?;
    range("cell height", viewer.cell_height.into(), 0, MAX_CELL_PX.into())
}

fn position(pos: &PointerPos) -> Result {
    pointer_range("col", pos.col.into(), 0, i64::from(MAX_COLS) - 1)?;
    pointer_range("row", pos.row.into(), 0, i64::from(MAX_ROWS) - 1)?;
    if let Some((x, y)) = pos.px {
        let max = i64::from(MAX_PIXEL) - 1;
        pointer_range("px x", x.into(), 0, max)?;
        pointer_range("px y", y.into(), 0, max)?;
    }
    Ok(())
}

fn pointer_range(field: &'static str, value: i64, min: i64, max: i64) -> Result {
    range(field, value, min, max).map_err(|_| ValidationError::PointerOutOfRange { field, value, min, max })
}

fn modifiers(bits: u8) -> Result {
    if bits & !mods::ALL != 0 { Err(ValidationError::UnknownModifiers(bits)) } else { Ok(()) }
}

fn name(field: &'static str, text: &str, max: usize) -> Result {
    length(field, text, max)?;
    no_controls(field, text, false)
}

fn length(field: &'static str, text: &str, max: usize) -> Result {
    if text.len() > max { Err(ValidationError::TooLong { field, len: text.len(), max }) } else { Ok(()) }
}

fn count(field: &'static str, count: usize, max: usize) -> Result {
    if count > max { Err(ValidationError::TooMany { field, count, max }) } else { Ok(()) }
}

fn range(field: &'static str, value: i64, min: i64, max: i64) -> Result {
    if (min..=max).contains(&value) { Ok(()) } else { Err(ValidationError::OutOfRange { field, value, min, max }) }
}

/// Refuses control characters (C0, DEL and C1, so pasted text cannot end a
/// bracketed paste early with an escape); with `lines`, tab, line feed and
/// carriage return stay allowed.
fn no_controls(field: &'static str, text: &str, lines: bool) -> Result {
    let allowed = |c: char| lines && matches!(c, '\t' | '\n' | '\r');
    if text.chars().any(|c| c.is_control() && !allowed(c)) {
        Err(ValidationError::ControlCharacter { field })
    } else {
        Ok(())
    }
}

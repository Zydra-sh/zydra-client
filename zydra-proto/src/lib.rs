// SPDX-License-Identifier: AGPL-3.0-only
//! The Zydra client protocol: what a client and the Zydra desktop say to
//! each other over the `zydra` SSH subsystem or the `/api/ws` WebSocket.
//!
//! Each message is a frame, `varint len | u8 family | u8 version | body`
//! ([`frame`]), whose body is the postcard encoding of the family's type:
//! [`control`], [`scene`], [`pane`], [`tile`], [`input`], [`clipboard`],
//! [`view`] or [`provider`]. README.md describes the wire format for client
//! authors.

#![no_std]

extern crate alloc;

#[cfg(feature = "client")]
pub mod client;
pub mod clipboard;
pub mod common;
#[cfg(feature = "provider")]
pub mod chat;
pub mod control;
pub mod cosmoja;
#[cfg(feature = "deflate")]
pub mod deflate;
pub mod delta;
pub mod flow;
pub mod frame;
pub mod handshake;
pub mod input;
#[cfg(feature = "view")]
pub mod menus;
pub mod mirror;
pub mod pane;
#[cfg(feature = "provider")]
pub mod provider;
pub mod scene;
pub mod tile;
pub mod usage;
pub mod validate;
#[cfg(feature = "view")]
pub mod view;
pub mod workspaces;

use alloc::vec::Vec;
use core::fmt;

pub use clipboard::{ClipboardMessage, ClipboardTarget};
#[cfg(feature = "client")]
pub use client::{Events, Framing, Session};
pub use common::*;
pub use control::{Capability, Control, PROTOCOL_VERSION};
pub use flow::CreditWindow;
pub use frame::{Frame, FrameError, FrameReader, MAX_FRAME, encode_frame};
pub use handshake::{ClientHandshake, OrderError, ServerHandshake};
pub use input::{Input, InputEvent};
pub use pane::Pane;
#[cfg(feature = "provider")]
pub use provider::Provider;
pub use scene::Scene;
pub use tile::Tile;
pub use validate::ValidationError;
#[cfg(feature = "view")]
pub use view::View;

/// Family 5: clipboard writes from the server ([`clipboard`]).
pub const CLIPBOARD_FAMILY: u8 = clipboard::FAMILY;

/// One message of any family.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Message {
    Control(Control),
    Scene(Scene),
    Pane(Pane),
    Tile(Tile),
    Input(Input),
    Clipboard(ClipboardMessage),
    #[cfg(feature = "view")]
    View(View),
    #[cfg(feature = "provider")]
    Provider(Provider),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EncodeError {
    /// The message does not fit in one frame; the sender splits it.
    TooLarge(FrameError),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for EncodeError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// The body is not a valid message of its family and version.
    Body(postcard::Error),
    /// The body has bytes after the message.
    TrailingBytes(usize),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Body(error) => write!(f, "undecodable message body: {error}"),
            Self::TrailingBytes(count) => write!(f, "{count} bytes after the message body"),
        }
    }
}

impl core::error::Error for DecodeError {}

/// Why a frame from a client was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientError {
    Decode(DecodeError),
    Invalid(ValidationError),
    /// Out of the handshake order, see [`handshake`].
    Order(OrderError),
}

impl ClientError {
    /// The `Close` code the server sends before ending the connection, or
    /// `None` when the server drops this one event and keeps the connection
    /// (see [`ValidationError::is_droppable`]).
    pub fn close_code(&self) -> Option<u16> {
        match self {
            Self::Invalid(error) if error.is_droppable() => None,
            Self::Decode(_) | Self::Order(_) | Self::Invalid(ValidationError::NotFromClient) => {
                Some(control::close::PROTOCOL_ERROR)
            }
            Self::Invalid(_) => Some(control::close::INVALID_INPUT),
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => error.fmt(f),
            Self::Invalid(error) => error.fmt(f),
            Self::Order(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for ClientError {}

/// Why a frame from the server was refused. Each closes the connection with
/// `close::PROTOCOL_ERROR`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServerError {
    Decode(DecodeError),
    /// A message only a client sends: `Hello`, `Credit`, `Resync`,
    /// `HostConfirmAnswer`, `TerminalColors`, a switch `Cancel` or input.
    NotFromServer,
    /// Out of the handshake order, see [`handshake`].
    Order(OrderError),
}

impl ServerError {
    pub fn close_code(&self) -> u16 {
        control::close::PROTOCOL_ERROR
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => error.fmt(f),
            Self::NotFromServer => f.write_str("message is client to server only"),
            Self::Order(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for ServerError {}

impl Message {
    pub fn family(&self) -> u8 {
        match self {
            Self::Control(_) => control::FAMILY,
            Self::Scene(_) => scene::FAMILY,
            Self::Pane(_) => pane::FAMILY,
            Self::Tile(_) => tile::FAMILY,
            Self::Input(_) => input::FAMILY,
            Self::Clipboard(_) => clipboard::FAMILY,
            #[cfg(feature = "view")]
            Self::View(_) => view::FAMILY,
            #[cfg(feature = "provider")]
            Self::Provider(_) => provider::FAMILY,
        }
    }

    /// The version of the family's body this crate writes.
    pub fn version(&self) -> u8 {
        match self {
            Self::Control(_) => control::VERSION,
            Self::Scene(_) => scene::VERSION,
            Self::Pane(_) => pane::VERSION,
            Self::Tile(_) => tile::VERSION,
            Self::Input(_) => input::VERSION,
            Self::Clipboard(_) => clipboard::VERSION,
            #[cfg(feature = "view")]
            Self::View(_) => view::VERSION,
            #[cfg(feature = "provider")]
            Self::Provider(_) => provider::VERSION,
        }
    }

    /// Appends the message as one frame. Nothing is written on error.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        match self {
            Self::Control(body) => put(body, control::FAMILY, control::VERSION, out),
            Self::Scene(body) => put(body, scene::FAMILY, scene::VERSION, out),
            Self::Pane(body) => put(body, pane::FAMILY, pane::VERSION, out),
            Self::Tile(body) => put(body, tile::FAMILY, tile::VERSION, out),
            Self::Input(body) => put(body, input::FAMILY, input::VERSION, out),
            Self::Clipboard(body) => put(body, clipboard::FAMILY, clipboard::VERSION, out),
            #[cfg(feature = "view")]
            Self::View(body) => put(body, view::FAMILY, view::VERSION, out),
            #[cfg(feature = "provider")]
            Self::Provider(body) => put(body, provider::FAMILY, provider::VERSION, out),
        }
    }

    /// The message as one frame.
    pub fn to_frame(&self) -> Result<Vec<u8>, EncodeError> {
        let mut out = Vec::new();
        self.encode(&mut out)?;
        Ok(out)
    }

    /// Decodes a frame. A family or version this crate does not know gives
    /// `Ok(None)`: the reader skips the frame.
    pub fn decode(frame: &Frame<'_>) -> Result<Option<Self>, DecodeError> {
        let body = frame.body;
        Ok(Some(match (frame.family, frame.version) {
            (control::FAMILY, control::VERSION) => Self::Control(take(body)?),
            (scene::FAMILY, scene::VERSION) => Self::Scene(take(body)?),
            (pane::FAMILY, pane::VERSION) => Self::Pane(take(body)?),
            (tile::FAMILY, tile::VERSION) => Self::Tile(take(body)?),
            (input::FAMILY, input::VERSION) => Self::Input(take(body)?),
            (clipboard::FAMILY, clipboard::VERSION) => Self::Clipboard(take(body)?),
            #[cfg(feature = "view")]
            (view::FAMILY, view::VERSION) => Self::View(take(body)?),
            #[cfg(feature = "provider")]
            (provider::FAMILY, provider::VERSION) => Self::Provider(take(body)?),
            _ => return Ok(None),
        }))
    }

    /// Decodes and validates a frame from an untrusted client. Frames of
    /// the families only the server sends are refused before their body is
    /// decoded; unknown families and versions give `Ok(None)` as in
    /// [`Message::decode`].
    pub fn decode_from_client(frame: &Frame<'_>) -> Result<Option<Self>, ClientError> {
        if matches!(frame.family, scene::FAMILY | pane::FAMILY | tile::FAMILY | clipboard::FAMILY) {
            return Err(ClientError::Invalid(ValidationError::NotFromClient));
        }
        let Some(message) = Self::decode(frame).map_err(ClientError::Decode)? else {
            return Ok(None);
        };
        message.validate_from_client().map_err(ClientError::Invalid)?;
        Ok(Some(message))
    }

    /// Decodes a frame from the server. Input frames are refused before
    /// their body is decoded, and so are the control messages only a client
    /// sends. Unknown families and versions give `Ok(None)` as in
    /// [`Message::decode`].
    pub fn decode_from_server(frame: &Frame<'_>) -> Result<Option<Self>, ServerError> {
        if frame.family == input::FAMILY {
            return Err(ServerError::NotFromServer);
        }
        let message = Self::decode(frame).map_err(ServerError::Decode)?;
        if let Some(Self::Control(
            Control::Hello(_)
            | Control::Credit(_)
            | Control::Resync(_)
            | Control::HostConfirmAnswer(_)
            | Control::TerminalColors(_)
            | Control::Switch(crate::control::SwitchUpdate::Cancel),
        )) = message
        {
            return Err(ServerError::NotFromServer);
        }
        #[cfg(feature = "view")]
        if let Some(Self::View(view)) = &message
            && view.from_client()
        {
            return Err(ServerError::NotFromServer);
        }
        #[cfg(feature = "provider")]
        if let Some(Self::Provider(provider)) = &message
            && provider.from_client()
        {
            return Err(ServerError::NotFromServer);
        }
        Ok(message)
    }
}

impl From<Control> for Message {
    fn from(message: Control) -> Self {
        Self::Control(message)
    }
}

impl From<Scene> for Message {
    fn from(message: Scene) -> Self {
        Self::Scene(message)
    }
}

impl From<Pane> for Message {
    fn from(message: Pane) -> Self {
        Self::Pane(message)
    }
}

impl From<Tile> for Message {
    fn from(message: Tile) -> Self {
        Self::Tile(message)
    }
}

impl From<Input> for Message {
    fn from(message: Input) -> Self {
        Self::Input(message)
    }
}

impl From<ClipboardMessage> for Message {
    fn from(message: ClipboardMessage) -> Self {
        Self::Clipboard(message)
    }
}

#[cfg(feature = "view")]
impl From<View> for Message {
    fn from(message: View) -> Self {
        Self::View(message)
    }
}

#[cfg(feature = "provider")]
impl From<Provider> for Message {
    fn from(message: Provider) -> Self {
        Self::Provider(message)
    }
}

fn put<T: serde::Serialize>(body: &T, family: u8, version: u8, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    // Measure first, so the length goes in front without moving the body.
    let size = postcard::experimental::serialized_size(body).expect("measuring a message does not fail");
    let len = frame::frame_len(size).map_err(EncodeError::TooLarge)?;
    out.reserve(4 + len);
    frame::put_varint(out, len as u32);
    out.extend_from_slice(&[family, version]);
    *out = postcard::to_extend(body, core::mem::take(out)).expect("encoding into a Vec does not fail");
    Ok(())
}

/// The frame `Message::to_frame` writes for a message of this family whose
/// body is `body`. A client encodes what it sends through this, so its
/// build links only the encoders of its own messages, not the server's
/// scene and pane ones (the web app's wasm has a size budget).
pub(crate) fn body_frame<T: serde::Serialize>(body: &T, family: u8, version: u8) -> Result<Vec<u8>, EncodeError> {
    let mut out = Vec::new();
    put(body, family, version, &mut out)?;
    Ok(out)
}

fn take<'a, T: serde::Deserialize<'a>>(body: &'a [u8]) -> Result<T, DecodeError> {
    let (message, rest) = postcard::take_from_bytes(body).map_err(DecodeError::Body)?;
    if rest.is_empty() { Ok(message) } else { Err(DecodeError::TrailingBytes(rest.len())) }
}

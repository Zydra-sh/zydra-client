// SPDX-License-Identifier: AGPL-3.0-only
//! The handshake order, checked on each side's incoming frames.
//!
//! - `Hello` and `Welcome` always travel in control frames of version
//!   [`HANDSHAKE_VERSION`] (1), whatever control version the peers move to
//!   later, so a peer of any version can read them.
//! - The client's first frame is `Hello`. Anything else first closes the
//!   connection with `PROTOCOL_ERROR`, a frame of an unknown family or
//!   version included.
//! - A client sends `Hello` once. A second `Hello` closes with
//!   `PROTOCOL_ERROR`, as does a `Welcome` from a client.
//! - The client sends nothing but `Hello` until `Welcome` arrives. The
//!   server cannot tell whether it waited, so it does not check this.
//! - The server's first frame is `Welcome`, or `Close` when it cannot serve
//!   the client. Anything else first, or a second `Welcome`, closes with
//!   `PROTOCOL_ERROR`, as does a `Hello` from the server.
//! - `Close` is allowed at any point, before the handshake too.

use crate::control::{self, Control};
use crate::{ClientError, Frame, Message, ServerError};

/// The control family version `Hello` and `Welcome` use forever.
pub const HANDSHAKE_VERSION: u8 = 1;

/// A frame out of the handshake order. Each closes the connection with
/// `close::PROTOCOL_ERROR`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderError {
    /// The first frame was not a control v1 `Hello` (from a client) or
    /// `Welcome` (from a server), nor a `Close`.
    NotHandshake,
    /// A second `Hello` or `Welcome`.
    Repeated,
}

impl core::fmt::Display for OrderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotHandshake => f.write_str("the first frame is not the handshake"),
            Self::Repeated => f.write_str("a second handshake message"),
        }
    }
}

impl core::error::Error for OrderError {}

fn is_handshake_frame(frame: &Frame<'_>) -> bool {
    frame.family == control::FAMILY && frame.version == HANDSHAKE_VERSION
}

/// The server's side: checks every frame a client sends.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ServerHandshake {
    hello: bool,
}

impl ServerHandshake {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the client's `Hello` arrived.
    pub fn has_hello(&self) -> bool {
        self.hello
    }

    /// Decodes and validates a client frame ([`Message::decode_from_client`])
    /// and checks its place in the handshake. `Ok(None)` skips a frame of an
    /// unknown family or version, which is only allowed after `Hello`.
    pub fn receive(&mut self, frame: &Frame<'_>) -> Result<Option<Message>, ClientError> {
        if !self.hello && !is_handshake_frame(frame) {
            return Err(ClientError::Order(OrderError::NotHandshake));
        }
        let message = Message::decode_from_client(frame)?;
        match &message {
            Some(Message::Control(Control::Hello(_))) if self.hello => {
                return Err(ClientError::Order(OrderError::Repeated));
            }
            Some(Message::Control(Control::Hello(_))) => self.hello = true,
            Some(Message::Control(Control::Close(_))) => {}
            _ if !self.hello => return Err(ClientError::Order(OrderError::NotHandshake)),
            _ => {}
        }
        Ok(message)
    }
}

/// The client's side: checks every frame the server sends.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClientHandshake {
    welcome: bool,
}

impl ClientHandshake {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the server's `Welcome` arrived.
    pub fn has_welcome(&self) -> bool {
        self.welcome
    }

    /// Decodes a server frame ([`Message::decode_from_server`]) and checks
    /// its place in the handshake. `Ok(None)` skips a frame of an unknown
    /// family or version, which is only allowed after `Welcome`.
    pub fn receive(&mut self, frame: &Frame<'_>) -> Result<Option<Message>, ServerError> {
        if !self.welcome && !is_handshake_frame(frame) {
            return Err(ServerError::Order(OrderError::NotHandshake));
        }
        let message = Message::decode_from_server(frame)?;
        match &message {
            Some(Message::Control(Control::Welcome(_))) if self.welcome => {
                return Err(ServerError::Order(OrderError::Repeated));
            }
            Some(Message::Control(Control::Welcome(_))) => self.welcome = true,
            Some(Message::Control(Control::Close(_))) => {}
            _ if !self.welcome => return Err(ServerError::Order(OrderError::NotHandshake)),
            _ => {}
        }
        Ok(message)
    }
}

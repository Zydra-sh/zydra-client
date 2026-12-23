// SPDX-License-Identifier: AGPL-3.0-only
//! The compositor's pixel drawing, shared by the desktop and the web
//! timeline player (wasm32): the canvas and the vendored font, a tile's
//! chrome and title tag, cell rows and the pictures of their graphics, and
//! the colours they take from the theme. Nothing here talks to a terminal,
//! Wayland or an async runtime; the desktop sends what these draw to Kitty,
//! the web player draws it into its canvas.
pub mod brand;
pub mod canvas;
pub mod cells;
pub mod chrome;
#[rustfmt::skip]
mod fallback_faces;
pub mod compose;
pub mod cosmoja;
pub mod frame;
pub mod guide;
pub mod inline;
pub mod layout;
pub mod palette;
pub mod placeholder;
pub mod status;
pub mod symbols;

/// Whether the running desktop's own parts are built in (the
/// `live-desktop` feature, on by default). The code they guard is compiled
/// either way, so a build without them cannot fall behind; the guards are
/// constant, so that build links none of it.
pub(crate) const LIVE_DESKTOP: bool = cfg!(feature = "live-desktop");

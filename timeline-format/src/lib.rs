// SPDX-License-Identifier: AGPL-3.0-only
//! Zydra timeline recording format ("structured video").
//!
//! A recording is a tree of branches. Each branch is a sequence of
//! append-only segment files made of CRC-framed chunks: layout events,
//! terminal cell keys and diffs, per-window video frames and markers. Sealed
//! segments end in a footer index, so a player seeks with HTTP range requests.
//!
//! Without the default `std` feature the crate is `no_std` + `alloc` and
//! builds for `wasm32-unknown-unknown` (the web player).

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod cells;
pub mod chunk;
#[cfg(feature = "std")]
pub mod export;
pub mod index;
pub mod model;
pub mod replay;
pub mod relay;
pub mod rewrite;
pub mod search;
pub mod segment;
#[cfg(feature = "std")]
pub mod store;
pub mod tree;
mod wire;

pub use index::{SeekPlan, SegmentIndex, SegmentMeta, open_segment};
pub use model::{
    Cell, Color, GapReason, GitAction, Grid, Layout, LayoutOp, Marker, MarkerKind, Overlay, PaneId, PixelRect, Rect,
    Scene, SceneCosmoja, Screen, StreamInfo, StreamKind, VideoConfig, Window, WindowChrome, WindowFloat,
};
pub use replay::{ByteSource, DesktopState, FetchedRanges, FrameRef, StreamContent, seek, state_at};
pub use segment::{SealInfo, SegmentBuilder, SegmentWriter, Sink, WriterConfig};
pub use tree::{Branch, BranchId, Fork, Span, Tree, TreeLog, TreeRecord};

use core::fmt;

#[derive(Debug)]
pub enum Error {
    /// The bytes end before the structure does.
    Truncated,
    Malformed(&'static str),
    /// Valid data this version cannot interpret.
    Unsupported(&'static str),
    UnsupportedVersion { major: u16, minor: u16 },
    /// API misuse, e.g. a delta frame before a stream's first key.
    State(&'static str),
    #[cfg(feature = "std")]
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => f.write_str("timeline data is truncated"),
            Error::Malformed(what) => write!(f, "malformed timeline data: {what}"),
            Error::Unsupported(what) => write!(f, "unsupported timeline data: {what}"),
            Error::UnsupportedVersion { major, minor } => write!(f, "timeline format {major}.{minor} is not supported"),
            Error::State(what) => write!(f, "timeline writer misuse: {what}"),
            #[cfg(feature = "std")]
            Error::Io(error) => write!(f, "timeline I/O: {error}"),
        }
    }
}

impl core::error::Error for Error {}

#[cfg(feature = "std")]
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::Io(error)
    }
}

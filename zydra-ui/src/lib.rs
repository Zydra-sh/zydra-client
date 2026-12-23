// SPDX-License-Identifier: AGPL-3.0-only
//! Zydra's cell-grid UI framework. Each frame a
//! screen builds a tree of widgets from its state; the framework measures
//! it (natural width, then height for a width), lays it out in whole
//! cells, paints it into a [`Surface`] with every child clipped to its
//! rect, collects click targets with roles, the focus order, menu rows,
//! anchors and the caret, then [lowers](Surface::lower) it to the cell
//! rows and targets every desktop already draws.
//!
//! State that outlives a frame (focus, scroll, open entries, an open menu)
//! lives in a [`UiState`] the screen keeps. Action ids come from a
//! screen's own kinds ([`act`]), so the same control has the same id in
//! every frame and on every viewer.

pub mod diff;
pub mod layout;
pub mod markdown;
pub mod parts;
pub mod rich;
pub mod state;
pub mod surface;
pub mod syntax;
pub mod theme;

pub use layout::{El, W};
pub use state::{Nav, UiState};
pub use surface::{Painted, Rect, Rgb, St, Surface};
pub use theme::Theme;

/// An action id: a screen's kind (its own `#[repr(u8)]` enum, from 1)
/// and an index below 2^20.
pub const fn act(kind: u8, index: usize) -> u32 {
    ((kind as u32) << 20) | (index as u32 & 0xF_FFFF)
}

/// The kind and index of an action id.
pub const fn split(id: u32) -> (u8, usize) {
    ((id >> 20) as u8, (id & 0xF_FFFF) as usize)
}

/// A stable key for state kept by name: a scroll region, an open entry.
pub fn key(parts: &[&str]) -> u64 {
    // FNV-1a, with a separator so ["ab", "c"] and ["a", "bc"] differ.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain([0xff]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

#[cfg(test)]
mod tests;

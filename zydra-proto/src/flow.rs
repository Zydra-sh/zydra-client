// SPDX-License-Identifier: AGPL-3.0-only
//! Flow control on the scene, pane and tile channels, on the sending side.
//!
//! A channel's window is the credit granted (`Welcome.limits.credit`) minus
//! the bytes in flight: the bytes sent minus the bytes the client returned
//! with `Credit`. Bytes are whole frames as [`crate::Frame::size`] counts
//! them, before compression.
//!
//! - The server may start a frame while any of the window remains, even a
//!   frame bigger than what is left. A channel overshoots by at most one
//!   frame, and a frame larger than the window never deadlocks.
//! - Credit returned beyond the bytes sent is ignored, so a client cannot
//!   grow its window past the grant.
//! - All counts saturate in `u64`.

/// One channel's send-side accounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CreditWindow {
    granted: u64,
    in_flight: u64,
}

impl CreditWindow {
    /// A window with `granted` bytes of credit and nothing in flight.
    pub fn new(granted: u32) -> Self {
        Self { granted: granted.into(), in_flight: 0 }
    }

    /// Whether a frame may start now.
    pub fn may_send(&self) -> bool {
        self.in_flight < self.granted
    }

    /// Bytes left in the window, 0 once it is used up or overshot.
    pub fn available(&self) -> u64 {
        self.granted.saturating_sub(self.in_flight)
    }

    /// Bytes sent and not yet returned.
    pub fn in_flight(&self) -> u64 {
        self.in_flight
    }

    /// Counts a frame of `bytes` the server sent.
    pub fn sent(&mut self, bytes: usize) {
        self.in_flight = self.in_flight.saturating_add(bytes as u64);
    }

    /// Counts a `Credit` the client returned. Credit beyond what is in
    /// flight is ignored.
    pub fn returned(&mut self, bytes: u32) {
        self.in_flight = self.in_flight.saturating_sub(bytes.into());
    }
}

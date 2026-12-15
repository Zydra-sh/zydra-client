// SPDX-License-Identifier: AGPL-3.0-only
//! Marker search for the web player: text, kind and failure filters over the
//! marker tables of segment footers plus the tree's fork marks.

use alloc::string::String;
use alloc::vec::Vec;

use crate::model::{Marker, MarkerKind};
use crate::tree::BranchId;

pub mod kinds {
    pub const COMMAND: u32 = 1;
    pub const NOTIFICATION: u32 = 2;
    pub const GIT: u32 = 4;
    pub const PIN: u32 = 8;
    pub const SNAPSHOT: u32 = 16;
    pub const FORK: u32 = 32;
    pub const GAP: u32 = 64;
    pub const OTHER: u32 = 128;
    pub const ALL: u32 = u32::MAX;
}

fn kind_bit(kind: &MarkerKind) -> u32 {
    match kind {
        MarkerKind::CommandStart { .. } | MarkerKind::CommandEnd { .. } => kinds::COMMAND,
        MarkerKind::Notification { .. } => kinds::NOTIFICATION,
        MarkerKind::Git { .. } => kinds::GIT,
        MarkerKind::Pin { .. } => kinds::PIN,
        MarkerKind::SnapshotTick { .. } => kinds::SNAPSHOT,
        MarkerKind::Fork { .. } => kinds::FORK,
        MarkerKind::Gap { .. } => kinds::GAP,
        MarkerKind::Unknown { .. } => kinds::OTHER,
    }
}

/// Text a query matches against.
fn haystack(kind: &MarkerKind) -> Vec<&str> {
    match kind {
        MarkerKind::CommandStart { command } | MarkerKind::CommandEnd { command, .. } => alloc::vec![command],
        MarkerKind::Notification { app, summary, body } => alloc::vec![app, summary, body],
        MarkerKind::Git { repo, action, reference, commit, summary } => {
            let mut fields = alloc::vec![repo.as_str(), reference, commit, summary];
            fields.extend(action.name());
            fields
        }
        MarkerKind::Pin { label } => alloc::vec![label],
        MarkerKind::SnapshotTick { snapshot } => alloc::vec![snapshot],
        MarkerKind::Fork { .. } | MarkerKind::Gap { .. } | MarkerKind::Unknown { .. } => Vec::new(),
    }
}

#[derive(Clone, Debug)]
pub struct MarkerQuery {
    /// Case-insensitive substring; empty matches everything.
    pub text: String,
    /// Bitmask of [`kinds`].
    pub kinds: u32,
    /// Only commands that exited non-zero (shown red).
    pub failed_only: bool,
    /// Only markers timed in `[start, end)`.
    pub range: Option<(u64, u64)>,
}

impl Default for MarkerQuery {
    fn default() -> Self {
        Self { text: String::new(), kinds: kinds::ALL, failed_only: false, range: None }
    }
}

impl MarkerQuery {
    pub fn matches(&self, marker: &Marker) -> bool {
        if kind_bit(&marker.kind) & self.kinds == 0 {
            return false;
        }
        if self.failed_only && !matches!(marker.kind, MarkerKind::CommandEnd { exit_code, .. } if exit_code != 0) {
            return false;
        }
        if let Some((start, end)) = self.range {
            if !(start..end).contains(&marker.time) {
                return false;
            }
        }
        if self.text.is_empty() {
            return true;
        }
        let needle = self.text.to_lowercase();
        haystack(&marker.kind).iter().any(|text| text.to_lowercase().contains(&needle))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hit<'a> {
    pub branch: BranchId,
    pub marker: &'a Marker,
}

/// Matching markers, ordered by time then branch.
pub fn search<'a>(markers: impl IntoIterator<Item = (BranchId, &'a Marker)>, query: &MarkerQuery) -> Vec<Hit<'a>> {
    let mut hits: Vec<Hit<'a>> = markers
        .into_iter()
        .filter(|(_, marker)| query.matches(marker))
        .map(|(branch, marker)| Hit { branch, marker })
        .collect();
    hits.sort_by_key(|hit| (hit.marker.time, hit.branch));
    hits
}

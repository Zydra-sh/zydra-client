// SPDX-License-Identifier: AGPL-3.0-only
//! What outlives a frame: the focused control, scroll positions, which
//! entries are open, the open menu; and what the last frame painted that
//! keys need (the focus order, the menu's rows, how far each region
//! scrolls). Keys go through [`UiState::nav`] first: Tab and Shift+Tab
//! walk the focus order, the arrows move inside a group or a menu, Enter
//! and Space activate, and Esc closes an open menu before the screen
//! sees it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use zydra_proto::input::{Key, KeyAction, mods};

use crate::diff::Diffs;
use crate::layout::Heights;
use crate::surface::{Extent, Focus, Surface};

/// A dropdown's menu while it is open: the dropdown's id and the row lit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Menu {
    pub owner: u32,
    pub lit: usize,
}

/// What the last frame painted that the keys need.
#[derive(Debug, Default)]
struct Painted {
    focus: Vec<Focus>,
    menu: Vec<u32>,
    scrolls: BTreeMap<u64, Extent>,
}

/// Shared by clones: a desktop that draws a copy of the screen (the
/// guest's phone layout) still feeds the original's keys.
#[derive(Clone, Default)]
struct Last(Arc<Mutex<Painted>>);

impl PartialEq for Last {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Last {}

impl std::fmt::Debug for Last {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Last")
    }
}

/// What a key did in the framework.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    /// Not a key the framework takes here: the screen's own.
    Ignored,
    /// It moved the focus or the menu, or closed the menu: redraw.
    Moved,
    /// Enter or Space on the focused control, or on a menu's lit row: the
    /// same as a click on it.
    Activate(u32),
    /// Esc with no menu open: the screen pops one level.
    Escape,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiState {
    /// The control with the focus; `None` leaves the keys to the screen
    /// (its composer).
    pub focus: Option<u32>,
    pub menu: Option<Menu>,
    /// Rows scrolled, by region key (from the top or from the bottom, as
    /// the region pins).
    scroll: BTreeMap<u64, u32>,
    open: BTreeSet<u64>,
    last: Last,
    heights: Heights,
    diffs: Diffs,
}

impl UiState {
    pub fn focused(&self, id: u32) -> bool {
        self.focus == Some(id)
    }

    pub fn is_open(&self, key: u64) -> bool {
        self.open.contains(&key)
    }

    /// Opens a closed entry and closes an open one.
    pub fn toggle(&mut self, key: u64) {
        if !self.open.remove(&key) {
            self.open.insert(key);
        }
    }

    pub fn scroll(&self, key: u64) -> u32 {
        self.scroll.get(&key).copied().unwrap_or(0)
    }

    /// Scrolls region `key` by `rows` (positive: further from where it
    /// pins), kept to what the last frame could show.
    pub fn scroll_by(&mut self, key: u64, rows: i32) {
        let most = self.extent(key).map(|extent| extent.most);
        let now = i64::from(self.scroll(key));
        let mut next = (now + i64::from(rows)).max(0);
        if let Some(most) = most {
            next = next.min(i64::from(most));
        }
        self.scroll.insert(key, next as u32);
    }

    /// Scroll region `key` as the last frame painted it.
    pub fn extent(&self, key: u64) -> Option<Extent> {
        self.last.0.lock().ok()?.scrolls.get(&key).copied()
    }

    /// Scrolls region `key` to `rows` from where it pins, kept to what the
    /// last frame could show.
    pub fn scroll_to(&mut self, key: u64, rows: u32) {
        let most = self.extent(key).map_or(0, |extent| extent.most);
        self.scroll.insert(key, rows.min(most));
    }

    /// The scroll region the last frame painted whose key is `which`.
    pub fn region(&self, which: impl Fn(u64) -> bool) -> Option<u64> {
        self.last.0.lock().ok()?.scrolls.keys().copied().find(|key| which(*key))
    }

    pub fn reset_scroll(&mut self, key: u64) {
        self.scroll.remove(&key);
    }

    /// The height cache a screen's lists share across frames.
    pub fn heights(&self) -> Heights {
        self.heights.clone()
    }

    /// The diffs a screen's cards share across frames.
    pub fn diffs(&self) -> &Diffs {
        &self.diffs
    }

    /// Opens `owner`'s menu with row `lit` lit; a second call closes it.
    pub fn open_menu(&mut self, owner: u32, lit: usize) {
        self.menu = match self.menu {
            Some(menu) if menu.owner == owner => None,
            _ => Some(Menu { owner, lit }),
        };
    }

    pub fn menu_open(&self, owner: u32) -> bool {
        self.menu.is_some_and(|menu| menu.owner == owner)
    }

    /// Keeps what the frame just painted for the keys that follow.
    pub fn painted(&self, s: &Surface) {
        if let Ok(mut last) = self.last.0.lock() {
            last.focus.clone_from(&s.focus);
            last.menu.clone_from(&s.menu);
            last.scrolls = s.scrolls.iter().copied().collect();
        }
    }

    /// The focus order the last frame painted.
    pub fn order(&self) -> Vec<Focus> {
        self.last.0.lock().map(|last| last.focus.clone()).unwrap_or_default()
    }

    /// A key, before the screen sees it.
    pub fn nav(&mut self, key: &Key) -> Nav {
        if key.action == KeyAction::Release {
            return Nav::Ignored;
        }
        // A held key presses nothing again.
        if key.action == KeyAction::Repeat && matches!(key.key.as_str(), "Enter" | " ") {
            return if self.menu.is_some() || self.focus.is_some() { Nav::Moved } else { Nav::Ignored };
        }
        let shift = key.mods == mods::SHIFT;
        let plain = key.mods == 0;
        if let Some(menu) = self.menu {
            let rows = self.last.0.lock().map(|last| last.menu.clone()).unwrap_or_default();
            let n = rows.len();
            match key.key.as_str() {
                "ArrowDown" | "Tab" if n > 0 && (plain || key.key == "ArrowDown") => self.menu = Some(Menu { lit: (menu.lit + 1) % n, ..menu }),
                "ArrowUp" if n > 0 => self.menu = Some(Menu { lit: (menu.lit + n - 1) % n, ..menu }),
                "Tab" if n > 0 && shift => self.menu = Some(Menu { lit: (menu.lit + n - 1) % n, ..menu }),
                "Enter" | " " if plain => {
                    self.menu = None;
                    return rows.get(menu.lit).map_or(Nav::Moved, |id| Nav::Activate(*id));
                }
                "Escape" => self.menu = None,
                _ => return Nav::Moved,
            }
            return Nav::Moved;
        }
        let order = self.order();
        let at = self.focus.and_then(|id| order.iter().position(|focus| focus.id == id));
        match key.key.as_str() {
            "Tab" if (plain || shift) && !order.is_empty() => {
                let n = order.len();
                let next = match (at, shift) {
                    (None, false) => 0,
                    (None, true) => n - 1,
                    (Some(at), false) => (at + 1) % n,
                    (Some(at), true) => (at + n - 1) % n,
                };
                self.focus = Some(order[next].id);
                Nav::Moved
            }
            "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" if plain => {
                let Some(at) = at else { return Nav::Ignored };
                let group = order[at].group;
                let forward = matches!(key.key.as_str(), "ArrowRight" | "ArrowDown");
                let found = if forward { order[at + 1..].iter().find(|focus| focus.group == group) } else { order[..at].iter().rev().find(|focus| focus.group == group) };
                match found {
                    Some(focus) => {
                        self.focus = Some(focus.id);
                        Nav::Moved
                    }
                    None => Nav::Ignored,
                }
            }
            "Enter" | " " if plain => match at {
                Some(at) => Nav::Activate(order[at].id),
                None => Nav::Ignored,
            },
            "Escape" if plain => Nav::Escape,
            _ => Nav::Ignored,
        }
    }
}

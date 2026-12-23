// SPDX-License-Identifier: AGPL-3.0-only
//! The window's chrome as GUI: the menu bar row (◆ Zydra, the Pane, Dock and
//! View menus, the workspace segment in crema with its arrow, the focused
//! title, the key hints, the agent and the clock), the drop-down menus
//! (square, one step up, a hairline round them, each entry with its keys),
//! and the panes' tab strips in the UI face.

use zydra_layout::panes::{Axis, Direction};
use zydra_proto::input::{Key, KeyAction, mods};
use zydra_proto::provider::dock_kind;

use super::super::fb::{PxRect, mix};
use super::super::paint::Status;
use super::super::view::{Boxed, fit};
use super::text::Style;
use super::{Action, Cx, List, Op};
use crate::render::mixed::Chord;

/// What a menu entry does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Chord(Chord),
    /// Opens or closes the dock of this kind.
    Dock(u16),
    /// A key as if typed (the desktop's own: Alt+P, Alt+/).
    Key(Key),
}

pub struct Entry {
    pub label: &'static str,
    pub keys: &'static str,
    pub act: Act,
    /// A hairline before it.
    pub group: bool,
}

pub struct Menu {
    pub title: &'static str,
    pub entries: Vec<Entry>,
}

fn key(name: &str, code: &str, held: u8) -> Key {
    Key { key: name.into(), code: code.into(), mods: held, text: String::new(), action: KeyAction::Press }
}

/// The menu bar's menus, each entry with the keys that do the same.
pub fn menus() -> Vec<Menu> {
    let entry = |label, keys, act| Entry { label, keys, act, group: false };
    let group = |label, keys, act| Entry { label, keys, act, group: true };
    vec![
        Menu {
            title: "Pane",
            entries: vec![
                entry("Split right", "Alt+V", Act::Chord(Chord::Split(Direction::Right))),
                entry("Split down", "Alt+B", Act::Chord(Chord::Split(Direction::Down))),
                group("Next tab", "Alt+]", Act::Chord(Chord::Tab(1))),
                entry("Previous tab", "Alt+[", Act::Chord(Chord::Tab(-1))),
                entry("Last window", "Alt+Tab", Act::Chord(Chord::Recent)),
                group("Focus left", "Alt+H", Act::Chord(Chord::Focus(Direction::Left))),
                entry("Focus right", "Alt+L", Act::Chord(Chord::Focus(Direction::Right))),
                group("Wider", "Alt+=", Act::Chord(Chord::Grow(Axis::Horizontal, 50))),
                entry("Narrower", "Alt+-", Act::Chord(Chord::Grow(Axis::Horizontal, -50))),
            ],
        },
        Menu {
            title: "Dock",
            entries: vec![entry("Side chat", "Alt+Shift+S", Act::Dock(dock_kind::SIDE_CHAT)), entry("Feed", "Alt+Shift+F", Act::Dock(dock_kind::FEED))],
        },
        Menu {
            title: "View",
            entries: vec![
                entry("Apps", "Alt+P", Act::Key(key("p", "KeyP", mods::ALT))),
                entry("Keys", "Alt+/", Act::Key(key("/", "Slash", mods::ALT))),
                group("Taller", "Alt+Shift+=", Act::Chord(Chord::Grow(Axis::Vertical, 50))),
                entry("Shorter", "Alt+Shift+-", Act::Chord(Chord::Grow(Axis::Vertical, -50))),
            ],
        },
    ]
}

/// The menu bar and its open menu as built.
#[derive(Default)]
pub struct Chrome {
    /// The open menu's index.
    pub open: Option<usize>,
    pub hover: Option<Action>,
    pub bar: List,
    pub menu: List,
    /// The open menu's rect.
    pub menu_rect: Option<PxRect>,
}

impl Chrome {
    pub fn hit(&self, x: i32, y: i32) -> Option<Action> {
        if self.menu_rect.is_some_and(|rect| rect.contains(x, y)) {
            return self.menu.hit_at(x, y).map(|(_, action)| action);
        }
        self.bar.hit_at(x, y).map(|(_, action)| action)
    }

    /// Builds the bar (and the open menu under its title).
    pub fn build(&mut self, cx: &mut Cx, bar: PxRect, focused: Option<&str>, status: &Status, window: PxRect) {
        cx.hover = self.hover;
        cx.pressed = None;
        let (list, titles) = top_bar(cx, bar, focused, status, self.open);
        self.bar = list;
        self.menu = List::default();
        self.menu_rect = None;
        if let Some(open) = self.open
            && let (Some(menu), Some(title)) = (menus().get(open), titles.get(open))
        {
            let rect = menu_list(cx, &mut self.menu, menu, title.x, bar.bottom(), window);
            self.menu_rect = Some(rect);
        }
    }
}

/// The bar: returns its list and the menu titles' rects.
pub fn top_bar(cx: &mut Cx, bar: PxRect, focused: Option<&str>, status: &Status, open: Option<usize>) -> (List, Vec<PxRect>) {
    let p = *cx.p;
    let z = cx.z;
    let mut list = List::default();
    list.fill(bar, p.ground);
    list.fill(PxRect::new(bar.x, bar.bottom() - z.hair() as i32, bar.w, z.hair()), p.hair);
    let mut x = bar.x + z.px(10.0);
    let middle = bar.y as f32 + bar.h as f32 / 2.0;
    list.push(Op::Diamond { cx: x as f32 + 5.0 * z.s, cy: middle, r: 5.0 * z.s, color: p.tip }, bar);
    x += z.px(14.0);
    x = cx.label(&mut list, bar, x, "Zydra", Style::sans(z.label, p.ink).bold()) + z.px(8.0);
    let mut titles = Vec::new();
    for (index, menu) in menus().iter().enumerate() {
        let style = Style::sans(z.label, if open == Some(index) { p.ink } else { mix(p.ground, p.ink, 190) });
        let width = cx.text.width(menu.title, style).ceil() as i32 + z.px(16.0);
        let rect = PxRect::new(x, bar.y, width as u32, bar.h - z.hair());
        let action = Action::Menu(index);
        let ground = (open == Some(index)).then_some(p.lift);
        if let Some(fill) = cx.state_fill(action, ground) {
            list.fill(rect, fill);
        }
        cx.label(&mut list, rect, rect.x + z.px(8.0), menu.title, style);
        list.hit(rect, action);
        titles.push(rect);
        x = rect.right();
    }
    // The workspace segment in crema with the status bar's arrow.
    let name = if status.workspace.is_empty() { "local" } else { status.workspace.as_str() };
    let seg_style = Style::sans(z.label, p.ground).bold();
    let seg_w = cx.text.width(name, seg_style).ceil() as i32 + z.px(20.0);
    let segment = PxRect::new(x + z.px(16.0), bar.y, seg_w as u32, bar.h - z.hair());
    list.fill(segment, p.crema);
    cx.label(&mut list, segment, segment.x + z.px(10.0), name, seg_style);
    let arrow = PxRect::new(segment.right(), segment.y, (segment.h / 2).max(1), segment.h);
    list.push(Op::Triangle { rect: arrow, down: false, color: p.crema }, arrow);
    x = arrow.right() + z.px(10.0);
    // Right to left: the clock, the agent, the key hints.
    let mut right = bar.right() - z.px(12.0);
    let clock_style = Style::sans(z.label, p.ink).bold();
    let clock_w = cx.text.width(&status.clock, clock_style).ceil() as i32;
    right -= clock_w;
    cx.label(&mut list, bar, right, &status.clock, clock_style);
    if !status.connected {
        let style = Style::sans(z.label, p.orange);
        right -= cx.text.width("connecting\u{2026}", style).ceil() as i32 + z.px(16.0);
        cx.label(&mut list, bar, right, "connecting\u{2026}", style);
    }
    if status.agent {
        let style = Style::sans(z.label, p.muted);
        right -= cx.text.width("agent", style).ceil() as i32 + z.px(30.0);
        list.push(Op::Disc { cx: right as f32 + 4.0 * z.s, cy: middle, r: 3.5 * z.s, ring: 0.0, color: p.purple }, bar);
        cx.label(&mut list, bar, right + z.px(12.0), "agent", style);
    }
    if !status.notice.is_empty() {
        let style = Style::sans(z.label, p.crema);
        let words = cx.fit(&status.notice, style, (right - x) as f32 * 0.6);
        right -= cx.text.width(&words, style).ceil() as i32 + z.px(16.0);
        cx.label(&mut list, bar, right, &words, style);
    }
    let hints = [("Alt+P".to_owned(), "apps".to_owned()), ("Alt+/".to_owned(), "keys".to_owned())];
    let hints_w = z.px(150.0);
    let hint_box = PxRect::new(right - z.px(20.0) - hints_w, bar.y, hints_w as u32, bar.h - z.hair());
    // The focused title between the segment and the hints.
    if let Some(title) = focused {
        let room = PxRect::from_edges(x, bar.y, hint_box.x - z.px(16.0), bar.bottom() - z.hair() as i32);
        if room.w > 0 {
            let chevron = cx.label(&mut list, room, room.x, "\u{203A}", Style::sans(z.label, p.muted));
            cx.label(&mut list, room, chevron + z.px(6.0), &fit(title, 80), Style::sans(z.label, p.ink));
        }
    }
    if hint_box.x > x {
        cx.hints(&mut list, hint_box, &hints);
    }
    (list, titles)
}

/// The open menu under its title: entries with their keys, hairlines
/// between groups; returns its rect, kept inside the window.
pub fn menu_list(cx: &mut Cx, list: &mut List, menu: &Menu, x: i32, top: i32, window: PxRect) -> PxRect {
    let p = *cx.p;
    let z = cx.z;
    let row_h = z.px(28.0);
    let label = Style::sans(z.label, p.ink);
    let widest_label = menu.entries.iter().map(|entry| cx.text.width(entry.label, label).ceil() as i32).max().unwrap_or(0);
    let widest_keys = menu.entries.iter().map(|entry| keys_width(cx, entry.keys)).max().unwrap_or(0);
    let groups = menu.entries.iter().filter(|entry| entry.group).count() as i32;
    let w = z.px(24.0) + widest_label + z.px(32.0) + widest_keys + z.px(12.0);
    let h = menu.entries.len() as i32 * row_h + groups * z.px(9.0) + z.px(8.0);
    let left = x.min(window.right() - w).max(window.x);
    let rect = PxRect::new(left, top, w as u32, h as u32);
    list.fill(rect, p.dock);
    list.outline(rect, z.hair(), p.lift);
    let mut y = rect.y + z.px(4.0);
    for (index, entry) in menu.entries.iter().enumerate() {
        if entry.group {
            list.fill(PxRect::new(rect.x + z.px(8.0), y + z.px(4.0), rect.w.saturating_sub(2 * z.px(8.0) as u32), z.hair()), p.hair);
            y += z.px(9.0);
        }
        let row = PxRect::new(rect.x + z.hair() as i32, y, rect.w - 2 * z.hair(), row_h as u32);
        let action = Action::Entry(index);
        if let Some(fill) = cx.state_fill(action, None) {
            list.fill(row, fill);
            list.fill(PxRect::new(row.x, row.y, z.px(2.0) as u32, row.h), p.purple);
        }
        cx.label(list, row, row.x + z.px(14.0), entry.label, label);
        let keys_w = keys_width(cx, entry.keys);
        let keys_box = PxRect::new(row.right() - z.px(10.0) - keys_w, row.y, keys_w as u32, row.h);
        let mut kx = keys_box.x;
        for cap in entry.keys.split('+') {
            kx = cx.keycap(list, kx, row.y + row.h as i32 / 2, cap, row).right() + z.px(3.0);
        }
        list.hit(row, action);
        y += row_h;
    }
    rect
}

/// How wide an entry's keycaps are, gaps included.
fn keys_width(cx: &mut Cx, keys: &str) -> i32 {
    let z = cx.z;
    let style = Style::sans(z.caption * 0.92, cx.p.ink).bold();
    let caps: Vec<&str> = keys.split('+').collect();
    caps.iter().map(|cap| (cx.text.width(cap, style).ceil() as i32 + 2 * z.px(5.0)).max(z.px(16.0))).sum::<i32>() + z.px(3.0) * (caps.len() as i32 - 1).max(0)
}

/// A pane's tab strip: the shown tab one step up with the purple line on
/// top when focused, the others muted, hairlines between them, the shown
/// tab's × as strokes.
pub fn strip(cx: &mut Cx, list: &mut List, boxed: &Boxed, hover: Option<(u32, bool)>) {
    let p = *cx.p;
    let z = cx.z;
    let ground = if boxed.dock.is_some() { p.dock } else { p.strip };
    list.fill(boxed.strip, ground);
    list.fill(PxRect::new(boxed.strip.x, boxed.strip.bottom() - z.hair() as i32, boxed.strip.w, z.hair()), p.hair);
    for tab in &boxed.tabs {
        let hovered = hover.is_some_and(|(window, _)| window == tab.window);
        if tab.shown {
            let under = if boxed.dock.is_some() { p.dock } else { p.raised };
            list.fill(tab.rect, under);
            if boxed.focused {
                list.fill(PxRect::new(tab.rect.x, tab.rect.y, tab.rect.w, z.px(2.0) as u32), p.purple);
            }
        } else if hovered {
            list.fill(PxRect::from_edges(tab.rect.x, tab.rect.y, tab.rect.right(), tab.rect.bottom() - z.hair() as i32), mix(p.strip, p.lift, 150));
        }
        list.fill(PxRect::new(tab.rect.right() - z.hair() as i32, tab.rect.y + if tab.shown { 0 } else { z.px(5.0) }, z.hair(), tab.rect.h.saturating_sub(if tab.shown { 0 } else { 2 * z.px(5.0) as u32 })), p.hair);
        let style = if tab.shown && boxed.focused { Style::sans(z.label, p.ink).bold() } else if tab.shown { Style::sans(z.label, p.ink) } else { Style::sans(z.label, p.muted) };
        let text_right = tab.close.map_or(tab.rect.right() - z.px(6.0), |close| close.x);
        let text_box = PxRect::from_edges(tab.rect.x, tab.rect.y, text_right, tab.rect.bottom());
        cx.label(list, text_box, tab.rect.x + z.px(10.0), &tab.title, style);
        if let Some(close) = tab.close {
            let side = z.px(16.0);
            let at = PxRect::new(close.x + (close.w as i32 - side) / 2, close.y + (close.h as i32 - side) / 2, side as u32, side as u32);
            let lit = hover.is_some_and(|(window, on_close)| window == tab.window && on_close);
            cx.hover = lit.then_some(Action::CloseDock);
            cx.close(list, at, Action::CloseDock);
            cx.hover = None;
        }
    }
    // The strip's own close targets belong to the view.
    list.hits.clear();
}

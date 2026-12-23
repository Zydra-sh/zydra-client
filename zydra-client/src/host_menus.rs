// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's host menus run by the client (`Capability::VIEW_MENUS`,
//! spec "Local rendering", section 6): the Zydra menu (its chord, the top
//! bar's Zydra item, the app name, the update item) with its pages, and a
//! window's menu (a right click on a Cosmoja title bar), opened, moved
//! through, filtered and closed here by `zydra_proto::menus::Menus`. Nothing
//! goes to the desktop until an item acts: then one `View::Invoke`
//! (`Session::menu_frames`).
//!
//! [`HostMenus::route`] takes each desktop input event before the renderer's
//! own state (`render::Ui`) does. While no menu is open only a chord of the
//! key map and a click on an opener whose page the tree holds are taken;
//! anything else goes on as before. While one is open every key is the
//! menu's, the pointer over an item selects it (its moves light the menu
//! here and do not reach the windows under it), a click on an item acts and
//! a click anywhere else closes it; the release of a press taken here stays
//! here too. A session without the grant (`ssh zydra.sh`'s relay, an older
//! desktop) takes nothing: the guest's own menus come as overlay panels, as
//! before. The open menu is drawn by `render::host_menu`.
//!
//! With `--log`, each local open and selection move logs `menu open <ms>
//! local` or `menu move <ms> local`: the milliseconds from the input's
//! bytes read to the frame that shows it written. The old path is measured
//! the same way: from the key or click that went to the desktop to the
//! first frame showing the guest's menu panel (`menu open <ms> guest`), or
//! its selection moved (`menu move <ms> guest`); a menu the desktop opened
//! in the client (`View::Open`) after such an input logs `... view`.

use std::time::{Duration, Instant};

use zydra_proto::client::Session;
use zydra_proto::cosmoja::{FrameHit, TOP_BAR_MENU};
use zydra_proto::input::{Button, Key, KeyAction, PointerAction, mods};
use zydra_proto::menus::{Menus, Step};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Decoration, PanelKind};
use zydra_proto::view::page;
use zydra_proto::Rect;

use crate::frame::{Frame, Hit};
use crate::render::host_menu::PANEL;
use crate::term::input::{Event, Mouse};

/// The guest's top bar actions (`backend/src/ui/cosmoja.rs`,
/// `top_bar_action`) whose pages the client opens itself, besides the
/// Zydra item (`TOP_BAR_MENU`): the update item, and the focused app's
/// name, which the renderer makes a target with this action.
pub const TOP_BAR_UPDATES: u32 = 5;
pub const TOP_BAR_APP: u32 = 7;

/// A forwarded input older than this opens no guest menu for the log.
const GUEST_WAIT: Duration = Duration::from_secs(2);

/// Where one input event goes after [`HostMenus::route`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Route {
    /// On as before: the renderer's state, then the desktop.
    #[default]
    Desktop,
    /// The menus' alone.
    Menu,
    /// The pointer moved over the local menu: the renderer's state sees it
    /// (hover, the pointer's cell), the desktop does not, as the guest's
    /// own menu over SSH keeps it from the windows under it.
    Local,
}

/// What [`HostMenus`] did with one input event.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Routed {
    route: Route,
    step: Step,
}

impl Routed {
    fn taken(step: Step) -> Self {
        Self { route: Route::Menu, step }
    }

    fn taken_if(taken: bool) -> Self {
        Self { route: if taken { Route::Menu } else { Route::Desktop }, step: Step::default() }
    }
}

/// The routing between frames, and the latency log.
#[derive(Debug, Default)]
pub struct HostMenus {
    /// Keys whose press the menus took, by code (by key without one), and
    /// whether that press opened or closed the menu: their release, and
    /// the repeats of a press that opened or closed it, stay here.
    keys: Vec<(String, bool)>,
    /// A pointer press the menus took: its moves and release stay here.
    pointer: bool,
    latency: Latency,
}

impl HostMenus {
    /// The input's bytes were read now: what the latency counts from.
    pub fn read(&mut self, at: Instant) {
        self.latency.read = Some(at);
    }

    /// One desktop input event, on the frame `drawn` (the last presented):
    /// where it goes, and the frames to send for it (an `Invoke`, a
    /// `Resync`). Without the grant everything goes to the desktop.
    pub fn route(&mut self, session: &mut Session, event: &Event, drawn: &Frame) -> (Route, Vec<Vec<u8>>) {
        if !session.local_menus() {
            self.latency.forwarded(event);
            return (Route::Desktop, Vec::new());
        }
        let menus = session.menus_mut();
        let before = menus.open_page();
        let routed = self.input(menus, event, drawn);
        let after = menus.open_page();
        if before != after {
            self.latency.local(before, after);
        } else if routed.route == Route::Desktop {
            self.latency.forwarded(event);
        }
        (routed.route, session.menu_frames(routed.step))
    }

    /// A new connection: no press or key of the last one is held here.
    pub fn new_session(&mut self) {
        self.keys.clear();
        self.pointer = false;
    }

    /// The frame showing `shown` was written now: logs what it completed.
    pub fn presented(&mut self, shown: Shown, at: Instant) {
        for line in self.latency.presented(shown, at) {
            crate::session::log(line);
        }
    }

    fn input(&mut self, menus: &mut Menus, event: &Event, drawn: &Frame) -> Routed {
        match event {
            Event::Key(key) => self.key(menus, key),
            Event::Text { text, paste } => text_input(menus, text, *paste),
            Event::Mouse(mouse) => self.mouse(menus, mouse, drawn),
            Event::Wheel(wheel) => {
                let stale = menu_hit(drawn, wheel.pos.col, wheel.pos.row).is_some();
                Routed::taken_if(menus.is_open() || stale)
            }
            Event::Focus(_) => Routed::default(),
        }
    }

    fn key(&mut self, menus: &mut Menus, key: &Key) -> Routed {
        let id = if key.code.is_empty() { key.key.as_str() } else { key.code.as_str() };
        let held = self.keys.iter().position(|(held, _)| held == id);
        match key.action {
            KeyAction::Release => {
                if let Some(at) = held {
                    self.keys.remove(at);
                    return Routed::taken(Step::default());
                }
                return Routed::taken_if(menus.is_open());
            }
            // Holding the chord does not open and close the menu over and
            // over.
            KeyAction::Repeat if held.is_some_and(|at| self.keys[at].1) => return Routed::taken(Step::default()),
            KeyAction::Press | KeyAction::Repeat => {}
        }
        let (name, code, modifiers) = menu_key(key);
        let was_open = menus.is_open();
        let step = menus.key(name, code, modifiers);
        if !step.handled {
            return Routed::default();
        }
        let toggled = was_open != menus.is_open();
        match held {
            Some(at) => self.keys[at].1 = toggled,
            None => self.keys.push((id.to_owned(), toggled)),
        }
        Routed::taken(step)
    }

    fn mouse(&mut self, menus: &mut Menus, mouse: &Mouse, drawn: &Frame) -> Routed {
        let (col, row) = (mouse.pos.col, mouse.pos.row);
        let on_menu = menu_hit(drawn, col, row);
        match mouse.action {
            PointerAction::Move => {
                if self.pointer {
                    return Routed::taken(Step::default());
                }
                // Over an item the pointer selects it.
                let redraw = matches!(on_menu, Some(Some(item)) if menus.hover(item));
                let route = if on_menu.is_some() { Route::Local } else { Route::Desktop };
                Routed { route, step: Step { redraw, ..Step::default() } }
            }
            PointerAction::Release => Routed::taken_if(std::mem::take(&mut self.pointer)),
            PointerAction::Press if menus.is_open() => {
                self.pointer = true;
                let step = match on_menu {
                    Some(Some(item)) if mouse.button == Button::Left => menus.click(item),
                    Some(_) => Step::default(),
                    None => Step { redraw: menus.close(), ..Step::default() },
                };
                Routed::taken(step)
            }
            PointerAction::Press => {
                // The menu's cells on the last frame, closed since: the
                // click is not the desktop's.
                if on_menu.is_some() {
                    self.pointer = true;
                    return Routed::taken(Step::default());
                }
                let hit = drawn.hits.at(col, row).map(|at| at.hit);
                match opener(hit, mouse.button) {
                    Some(page) if menus.open(page, 0) => {
                        self.pointer = true;
                        Routed::taken(Step { handled: true, redraw: true, ..Step::default() })
                    }
                    _ => Routed::default(),
                }
            }
        }
    }
}

/// A key as `Menus::key` takes it: the web's `key` and `code`, which the
/// input parser already spells (`term::keymap`), and the protocol's
/// modifier bits.
fn menu_key(key: &Key) -> (&str, &str, u8) {
    (key.key.as_str(), key.code.as_str(), key.mods & mods::ALL)
}

/// Text typed through an input method while a menu is open: each
/// character as its key (it filters). A paste goes nowhere.
fn text_input(menus: &mut Menus, text: &str, paste: bool) -> Routed {
    if !menus.is_open() {
        return Routed::default();
    }
    let mut step = Step { handled: true, ..Step::default() };
    if paste {
        return Routed::taken(step);
    }
    let mut buffer = [0; 4];
    for typed in text.chars() {
        let one = menus.key(typed.encode_utf8(&mut buffer), "", 0);
        step.redraw |= one.redraw;
        step.resync |= one.resync;
        step.invoke = one.invoke.or(step.invoke);
        if !menus.is_open() {
            break;
        }
    }
    Routed::taken(step)
}

/// The local menu's area under a cell on `drawn`: `Some(Some(item))` on an
/// item, `Some(None)` on the rest of it.
fn menu_hit(drawn: &Frame, col: u16, row: u16) -> Option<Option<u32>> {
    match drawn.hits.at(col, row)?.hit {
        Hit::Panel { panel, action } if panel == PANEL => Some(action),
        _ => None,
    }
}

/// The page a press opens: the top bar's Zydra item, update item and app
/// name, a right click on a Cosmoja title bar (the window's menu).
fn opener(hit: Option<Hit>, button: Button) -> Option<u32> {
    match (button, hit?) {
        (Button::Left, Hit::TopBar { action: TOP_BAR_MENU }) => Some(page::MAIN),
        (Button::Left, Hit::TopBar { action: TOP_BAR_UPDATES }) => Some(page::UPDATES),
        (Button::Left, Hit::TopBar { action: TOP_BAR_APP }) => Some(page::WORKSPACES),
        (Button::Right, Hit::Chrome { window, part: FrameHit::Title, .. }) => Some(page::window(window)),
        _ => None,
    }
}

/// The guest's own menu panel on screen (the old path): its id, its
/// selected target and its detail's selection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GuestMenu {
    panel: u32,
    selected: Option<u32>,
    selection: Option<Rect>,
}

/// What a frame shows of the menus, for the latency log.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Shown {
    /// The local menu's page and selected item.
    local: Option<(u32, u32)>,
    guest: Option<GuestMenu>,
}

impl Shown {
    pub fn of(session: &Session) -> Self {
        Self { local: session.menus().open_page(), guest: guest_menu(session.mirror()) }
    }
}

/// The topmost menu, Settings page or dialog panel of the scene.
fn guest_menu(mirror: &Mirror) -> Option<GuestMenu> {
    let scene = mirror.scene()?;
    let panel = scene.panels.iter().rev().find(|panel| matches!(panel.kind, PanelKind::MENU | PanelKind::SETTINGS | PanelKind::DIALOG))?;
    let selection = mirror.rich().and_then(|rich| rich.details.iter().find(|detail| detail.panel == panel.id)).and_then(|detail| {
        detail.decorations.iter().find_map(|decoration| match decoration {
            Decoration::Selection { rect, .. } => Some(*rect),
            _ => None,
        })
    });
    Some(GuestMenu { panel: panel.id, selected: panel.selected, selection })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Open,
    Move,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Move => "move",
        }
    }
}

/// Input to the frame that shows what it did.
#[derive(Debug, Default)]
struct Latency {
    /// When the last input's bytes were read.
    read: Option<Instant>,
    /// A local open or move waiting for its frame, since when.
    local: Option<(Kind, Instant)>,
    /// A key or click that went to the desktop, since when.
    guest: Option<Instant>,
    /// What the last frame written showed.
    shown: Shown,
}

impl Latency {
    fn since(&self) -> Instant {
        self.read.unwrap_or_else(Instant::now)
    }

    /// The local menu went from `before` to `after` (page, selected).
    fn local(&mut self, before: Option<(u32, u32)>, after: Option<(u32, u32)>) {
        let kind = match (before, after) {
            (_, None) => return,
            (Some((was, _)), Some((now, _))) if was == now => Kind::Move,
            _ => Kind::Open,
        };
        self.local = Some((kind, self.since()));
        // The key or click that went to the desktop before is not what
        // this frame shows.
        self.guest = None;
    }

    /// `event` went to the desktop: a key press or a pointer press may
    /// open or move the guest's menu.
    fn forwarded(&mut self, event: &Event) {
        let counts = match event {
            Event::Key(key) => key.action != KeyAction::Release,
            Event::Mouse(mouse) => mouse.action == PointerAction::Press,
            _ => false,
        };
        if counts {
            self.guest = Some(self.since());
        }
    }

    /// A frame showing `shown` was written at `at`: the log's lines.
    fn presented(&mut self, shown: Shown, at: Instant) -> Vec<String> {
        let mut lines = Vec::new();
        let ms = |since: Instant| at.saturating_duration_since(since).as_secs_f64() * 1000.0;
        let before = std::mem::replace(&mut self.shown, shown);
        if let Some((kind, since)) = self.local.take()
            && shown.local.is_some()
        {
            lines.push(format!("menu {} {:.2} local", kind.name(), ms(since)));
        }
        let Some(since) = self.guest.filter(|since| at.saturating_duration_since(*since) <= GUEST_WAIT) else {
            self.guest = None;
            return lines;
        };
        let guest = match (before.guest, shown.guest) {
            (_, None) => None,
            (None, Some(_)) => Some(Kind::Open),
            (Some(was), Some(now)) if was.panel != now.panel => Some(Kind::Open),
            (Some(was), Some(now)) if was != now => Some(Kind::Move),
            _ => None,
        };
        let view = match (before.local, shown.local) {
            (_, None) => None,
            (None, Some(_)) => Some(Kind::Open),
            (Some((was, _)), Some((now, _))) if was != now => Some(Kind::Open),
            (Some(was), Some(now)) if was != now => Some(Kind::Move),
            _ => None,
        };
        if let Some(kind) = guest {
            lines.push(format!("menu {} {:.2} guest", kind.name(), ms(since)));
        }
        if let Some(kind) = view.filter(|_| lines.is_empty()) {
            lines.push(format!("menu {} {:.2} view", kind.name(), ms(since)));
        }
        if guest.is_some() || view.is_some() {
            self.guest = None;
        }
        lines
    }
}

#[cfg(test)]
mod tests;

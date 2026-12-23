// SPDX-License-Identifier: AGPL-3.0-only
//! Where the GUI takes the pointer before the pane view does: the menu bar
//! and its open menu, the chat dock drawn from its model (its tabs, tool
//! rows, buttons, the composer), and the hover on the panes' tabs. A click
//! on one of the chat's targets goes to the desktop as that target's
//! `CardAction`; its hover and pressed states and its scroll stay here.

use zydra_proto::ClipboardTarget;
use zydra_proto::input::{Button, Key, KeyAction, PointerAction, mods};
use zydra_proto::mirror::Mirror;
use zydra_proto::provider::{DOCK_TOGGLE, Provider, ProviderSnapshot};

use super::super::clip::Ask;
use super::super::view::{Boxed, Cursor, View};
use super::chrome::{Act, menus};
use super::{Action, Gui};

pub enum Took {
    /// The view takes it.
    Not,
    /// The GUI took it; these go to the desktop.
    Sends(Vec<Provider>),
}

/// The dock box the chat's model draws, under `x`, `y`.
fn chat_box<'a>(view: &'a View, provider: Option<&ProviderSnapshot>, x: i32, y: i32) -> Option<&'a Boxed> {
    let provider = provider?;
    view.layout.boxes.iter().find(|boxed| {
        boxed.dock.is_some()
            && PxRectExt::area(boxed).contains(x, y)
            && provider.chat(boxed.window).is_some_and(|model| model.page == zydra_proto::chat::ChatPage::Chat)
    })
}

struct PxRectExt;

impl PxRectExt {
    /// A chat dock's strip and content together.
    fn area(boxed: &Boxed) -> super::super::fb::PxRect {
        super::super::fb::PxRect::from_edges(boxed.strip.x, boxed.strip.y, boxed.content.right(), boxed.content.bottom())
    }
}

/// A pointer event at window pixel `x`, `y`. A press belongs to whoever
/// took it until its release: a drag of an edge or in a pane passes over
/// the chat and the bar, and one begun there goes to no program.
#[allow(clippy::too_many_arguments)]
pub fn pointer(gui: &mut Gui, view: &mut View, x: i32, y: i32, action: PointerAction, button: Button, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Took {
    if view.captured() {
        return Took::Not;
    }
    if gui.chat.marking {
        gui.chat.mark_to(x, y);
        if action == PointerAction::Release {
            gui.held = false;
            if let Some(text) = gui.chat.mark_end() {
                view.clip.push(Ask::Copy(ClipboardTarget::Primary, text));
            }
        }
        return Took::Sends(Vec::new());
    }
    if action == PointerAction::Press {
        gui.chat.marked = None;
        view.marked = None;
    }
    let took = target(gui, view, x, y, action, button, provider, mirror);
    match action {
        PointerAction::Press => gui.held = matches!(took, Took::Sends(_)),
        PointerAction::Release if std::mem::take(&mut gui.held) && matches!(took, Took::Not) => return Took::Sends(Vec::new()),
        _ => {}
    }
    took
}

/// Whether `key` is `letter` as the layout has it, or on a layout without
/// Latin letters the key where a US one has it.
fn is_letter(key: &Key, letter: char) -> bool {
    let mut characters = key.key.chars();
    match (characters.next(), characters.next()) {
        (Some(character), None) if character.is_ascii() => character.eq_ignore_ascii_case(&letter),
        (Some(_), None) => key.code.strip_prefix("Key").is_some_and(|code| code.eq_ignore_ascii_case(letter.encode_utf8(&mut [0; 4]))),
        _ => false,
    }
}

/// The clipboard's keys, as terminals have them: Ctrl+Shift+C copies what
/// is marked, Ctrl+Shift+V pastes, Shift+Insert pastes the primary
/// selection. Ctrl+V and, with chat text marked, Ctrl+C do too where the
/// keys go to a field of the window's own (the chat, the launcher) and not
/// to a program. Whether the key was one of them.
pub fn clipboard_key(gui: &Gui, view: &mut View, key: &Key, provider: Option<&ProviderSnapshot>) -> bool {
    let field = view.docked() || provider.is_some_and(|provider| provider.cards.iter().any(|card| card.window.is_none()));
    let marked = || gui.chat.marked.as_ref().map(|marked| &marked.text).or(view.marked.as_ref().map(|marked| &marked.text)).filter(|text| !text.is_empty()).cloned();
    let shifted = key.mods == mods::CTRL | mods::SHIFT;
    let plain = key.mods == mods::CTRL && field;
    let ask = if is_letter(key, 'c') && (shifted || plain && gui.chat.marked.is_some()) {
        marked().map(|text| Ask::Copy(ClipboardTarget::Clipboard, text))
    } else if is_letter(key, 'v') && (shifted || plain) {
        Some(Ask::Paste(ClipboardTarget::Clipboard))
    } else if key.key == "Insert" && key.mods == mods::SHIFT {
        Some(Ask::Paste(ClipboardTarget::Primary))
    } else {
        return false;
    };
    if key.action == KeyAction::Press {
        view.clip.extend(ask);
    }
    true
}

/// Enter in the chat while a request is open and no message is written:
/// Some with what goes to the desktop, nothing while the gate lets no
/// answer out ([`super::chat::ChatView::enter`]) and for a held key.
/// The answer goes by its name, so it is for the request on screen.
pub fn answer_key(gui: &mut Gui, view: &View, key: &Key, provider: Option<&ProviderSnapshot>) -> Option<Vec<Provider>> {
    if key.key != "Enter" || key.mods != 0 {
        return None;
    }
    let provider = provider?;
    let model = provider.chat(view.keyboard().filter(|_| view.docked())?).filter(|model| model.page == zydra_proto::chat::ChatPage::Chat)?;
    let asked = model.asked.as_ref().filter(|_| model.composer.text.trim().is_empty())?;
    // A card of the whole desktop (the launcher) has the keys.
    if provider.cards.iter().any(|card| card.window.is_none()) {
        return None;
    }
    let action = (key.action == KeyAction::Press).then(|| gui.chat.enter(asked)).flatten();
    Some(action.map(|action| Provider::CardAction { window: Some(model.handle), panel: model.panel, action }).into_iter().collect())
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn target(gui: &mut Gui, view: &mut View, x: i32, y: i32, action: PointerAction, button: Button, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Took {
    // The menu bar and the open menu.
    let on_bar = view.layout.top_bar.contains(x, y);
    let on_menu = gui.chrome.menu_rect.is_some_and(|rect| rect.contains(x, y));
    if on_bar || on_menu || gui.chrome.open.is_some() {
        let hit = gui.chrome.hit(x, y);
        match action {
            PointerAction::Move => {
                gui.chrome.hover = hit;
                // Across the titles with a menu open, the menu follows.
                if let (Some(_), Some(Action::Menu(index))) = (gui.chrome.open, hit) {
                    gui.chrome.open = Some(index);
                }
                view.cursor = if hit.is_some() { Cursor::Pointer } else { Cursor::Default };
                if on_bar || on_menu {
                    return Took::Sends(Vec::new());
                }
            }
            PointerAction::Press => {
                let open = gui.chrome.open;
                gui.chrome.open = None;
                match (hit, open) {
                    (Some(Action::Menu(index)), _) => {
                        if open != Some(index) {
                            gui.chrome.open = Some(index);
                        }
                    }
                    (Some(Action::Entry(index)), Some(menu)) => {
                        let act = menus().get(menu).and_then(|menu| menu.entries.get(index)).map(|entry| entry.act.clone());
                        gui.chrome.hover = None;
                        return Took::Sends(match act {
                            Some(Act::Chord(chord)) => {
                                view.act(chord, provider);
                                Vec::new()
                            }
                            Some(Act::Dock(kind)) => vec![Provider::CardAction { window: None, panel: DOCK_TOGGLE, action: u32::from(kind) }],
                            Some(Act::Key(key)) => view.key(&key, provider, mirror),
                            None => Vec::new(),
                        });
                    }
                    _ => {}
                }
                return Took::Sends(Vec::new());
            }
            _ => {
                if on_bar || on_menu {
                    return Took::Sends(Vec::new());
                }
            }
        }
    } else if gui.chrome.hover.take().is_some() {
        view.cursor = Cursor::Default;
    }
    // The chat dock.
    let grip = view.on_grip(x, y);
    match chat_box(view, provider, x, y).filter(|_| !grip).map(|boxed| (boxed.window, boxed.dock)) {
        Some((handle, dock)) => {
            let hit = gui.chat.hit(x, y);
            let model = provider.and_then(|provider| provider.chat(handle));
            match action {
                PointerAction::Move => {
                    gui.chat.set_hover(hit, gui.chat.pressed);
                    view.cursor = match hit {
                        Some(Action::Composer) => Cursor::Text,
                        Some(_) => Cursor::Pointer,
                        None => Cursor::Default,
                    };
                    Took::Sends(Vec::new())
                }
                PointerAction::Press => {
                    view.focus_dock(handle);
                    gui.chat.set_hover(hit, hit);
                    if hit.is_none() && button == Button::Left {
                        gui.chat.mark(x, y);
                    }
                    if button == Button::Middle {
                        view.clip.push(Ask::Paste(ClipboardTarget::Primary));
                    }
                    Took::Sends(Vec::new())
                }
                // A target acts on its release over it, as buttons do.
                PointerAction::Release => {
                    let pressed = gui.chat.pressed;
                    gui.chat.set_hover(hit, None);
                    let panel = model.map_or(0, |model| model.panel);
                    Took::Sends(match hit.filter(|_| hit == pressed) {
                        Some(Action::Card(id)) => {
                            let asked = model.and_then(|model| model.asked.as_ref());
                            gui.chat.click(asked, id).map(|action| Provider::CardAction { window: Some(handle), panel, action }).into_iter().collect()
                        }
                        Some(Action::CloseDock) => dock.map(|(_, kind)| Provider::CardAction { window: None, panel: DOCK_TOGGLE, action: u32::from(kind) }).into_iter().collect(),
                        _ => Vec::new(),
                    })
                }
                _ => {
                    gui.chat.set_hover(hit, None);
                    Took::Sends(Vec::new())
                }
            }
        }
        None => {
            gui.chat.set_hover(None, None);
            if action == PointerAction::Move {
                // The panes' tabs light under the pointer.
                gui.tab_hover = view.layout.boxes.iter().find(|boxed| boxed.strip.contains(x, y)).and_then(|boxed| boxed.tabs.iter().find(|tab| tab.rect.contains(x, y)).map(|tab| (tab.window, tab.close.is_some_and(|close| close.contains(x, y)))));
                if gui.tab_hover.is_some() && !grip {
                    view.cursor = Cursor::Pointer;
                    return Took::Sends(Vec::new());
                }
            }
            Took::Not
        }
    }
}

/// The wheel over the chat dock scrolls its transcript here; whether it
/// did (else the view sends it on).
pub fn wheel(gui: &mut Gui, view: &View, x: i32, y: i32, dy: i16, provider: Option<&ProviderSnapshot>) -> bool {
    if chat_box(view, provider, x, y).is_none() {
        return false;
    }
    let step = (16.0 * view.layout.scale).round() as i32;
    gui.chat.wheel(i32::from(dy) * 3, step);
    true
}

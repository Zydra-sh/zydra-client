// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's keys: zydra-term-input's `Keymap` (the guest's commands,
//! default chords and `run_binding` rule) with the user's overrides from
//! `Settings.keys` (config.toml's `[keys]`). A bound chord fires on press, and on repeat for the
//! commands that repeat, never on release; none of its events reaches the
//! program. Every other key goes to the focused window.

use std::collections::BTreeMap;

use zydra_proto::input::Key;
use zydra_term_input::keymap::{Command, Fired, Keymap};

/// What a key does on the local desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    /// Run this command now.
    Run(Command),
    /// A bound chord's release, or a repeat of a command that does not
    /// repeat: nothing happens and the program gets nothing.
    Swallow,
    /// Not the desktop's: the focused window's program gets it.
    Program,
}

/// The chords bound to the desktop's commands.
pub struct Keys {
    keymap: Keymap,
}

impl Keys {
    /// The guest's defaults with the user's overrides (command name to
    /// chord texts, as the guest saves them).
    pub fn new(overrides: &BTreeMap<String, Vec<String>>) -> Self {
        Self { keymap: Keymap::from_overrides(overrides) }
    }

    pub fn dispatch(&self, key: &Key) -> Dispatch {
        match self.keymap.fire_key(key) {
            Some(Fired::Run(command)) => Dispatch::Run(command),
            Some(Fired::Held(_) | Fired::Released(_)) => Dispatch::Swallow,
            None => Dispatch::Program,
        }
    }

    /// A key a provider client sent to a window (`Provider::Input`): the
    /// client ran its own pane chords, so only the source's own commands
    /// (Ask, the side chat, the launcher) are the desktop's; every other
    /// key, a chord of the desktop's included, is the program's.
    pub fn dispatch_provided(&self, key: &Key) -> Dispatch {
        let agent = |command: Command| matches!(command, Command::Ask | Command::SideChat | Command::Launcher);
        match self.keymap.fire_key(key) {
            Some(Fired::Run(command)) if agent(command) => Dispatch::Run(command),
            Some(Fired::Held(command) | Fired::Released(command)) if agent(command) => Dispatch::Swallow,
            _ => Dispatch::Program,
        }
    }
}

/// What the key list calls a command on the local desktop: Alt+J/K walk
/// the focused stack before they change workspace here
/// (`Desktop::tiling`), where the cloud desktop's change workspace only.
pub fn label(command: Command) -> &'static str {
    match command {
        Command::WorkspaceUp => "Up a stack, else the workspace above",
        Command::WorkspaceDown => "Down a stack, else the workspace below",
        command => command.label(),
    }
}

#[cfg(test)]
mod tests {
    use zydra_proto::input::{KeyAction, mods};

    use super::*;

    fn key(key: &str, code: &str, mods: u8, action: KeyAction) -> Key {
        Key { key: key.into(), code: code.into(), mods, text: String::new(), action }
    }

    #[test]
    fn a_chord_fires_on_press_and_repeat_only_and_its_release_is_swallowed() {
        let keys = Keys::new(&BTreeMap::new());
        let alt_h = |action| key("h", "KeyH", mods::ALT, action);
        assert_eq!(keys.dispatch(&alt_h(KeyAction::Press)), Dispatch::Run(Command::FocusLeft));
        assert_eq!(keys.dispatch(&alt_h(KeyAction::Repeat)), Dispatch::Run(Command::FocusLeft));
        assert_eq!(keys.dispatch(&alt_h(KeyAction::Release)), Dispatch::Swallow);
        // Alt+W closes a window: holding it closes one, not every window.
        assert_eq!(keys.dispatch(&key("w", "KeyW", mods::ALT, KeyAction::Repeat)), Dispatch::Swallow);
        assert_eq!(keys.dispatch(&key("h", "KeyH", 0, KeyAction::Press)), Dispatch::Program);
        assert_eq!(keys.dispatch(&key("x", "KeyX", mods::ALT, KeyAction::Press)), Dispatch::Program);
    }

    #[test]
    fn chords_read_letters_by_the_physical_key() {
        let keys = Keys::new(&BTreeMap::new());
        // Alt+Shift+H on any layout.
        assert_eq!(keys.dispatch(&key("Ó", "KeyH", mods::ALT | mods::SHIFT, KeyAction::Press)), Dispatch::Run(Command::MoveLeft));
        assert_eq!(keys.dispatch(&key("ArrowLeft", "ArrowLeft", mods::ALT, KeyAction::Press)), Dispatch::Run(Command::FocusLeft));
        assert_eq!(keys.dispatch(&key("/", "Slash", mods::ALT, KeyAction::Press)), Dispatch::Run(Command::Keys));
    }

    #[test]
    fn overrides_move_a_command_to_another_chord() {
        let overrides = BTreeMap::from([(Command::FocusLeft.name().to_owned(), vec!["alt+y".to_owned()])]);
        let keys = Keys::new(&overrides);
        assert_eq!(keys.dispatch(&key("y", "KeyY", mods::ALT, KeyAction::Press)), Dispatch::Run(Command::FocusLeft));
        assert_eq!(keys.dispatch(&key("h", "KeyH", mods::ALT, KeyAction::Press)), Dispatch::Program);
    }
}

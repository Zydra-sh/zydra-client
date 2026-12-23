// SPDX-License-Identifier: AGPL-3.0-only
//! The guest's keymap tests (`ui/keymap.rs`), moved with the keymap, and
//! the press and repeat rule of a desktop chord.

use std::collections::{BTreeMap, BTreeSet};

use zydra_proto::input::{Key, KeyAction, mods};
use zydra_term_input::chord::{self, ALT_MODIFIER, CTRL_MODIFIER, ChordKey, HOST_CHORD, KeyChord, KeyEvent, SHIFT_MODIFIER, SUPER_MODIFIER};
use zydra_term_input::keymap::{Area, Command, Fired, Keymap, bindable, keycaps};

fn alt(key: ChordKey) -> KeyChord {
    KeyChord::new(key, ALT_MODIFIER)
}

fn alt_shift(key: ChordKey) -> KeyChord {
    KeyChord::new(key, ALT_MODIFIER | SHIFT_MODIFIER)
}

fn alt_char(character: char) -> KeyChord {
    alt(ChordKey::Char(character))
}

fn saved(entries: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    entries.iter().map(|&(name, texts)| (name.to_owned(), texts.iter().map(|&text| text.to_owned()).collect())).collect()
}

#[test]
fn defaults_bind_each_chord_once_and_only_bindable_chords() {
    let mut seen = BTreeSet::new();
    for command in Command::ALL {
        // Credentials and Mailbox start unbound (Settings opens the
        // host's dialog; the mailbox has its status item and dock icon).
        assert_eq!(command.defaults().is_empty(), matches!(command, Command::Credentials | Command::Mailbox), "{command:?}");
        for chord in command.defaults() {
            assert!(bindable(chord), "{command:?} {chord:?}");
            assert!(seen.insert(chord), "{chord:?} is bound twice");
        }
    }
    let keymap = Keymap::default();
    assert_eq!(keymap.command(alt_char('/')), Some(Command::Keys));
    assert_eq!(keymap.command(alt_char('?')), None);
    assert_eq!(keymap.command(alt_shift(ChordKey::Char('q'))), Some(Command::Menu));
    assert_eq!(keymap.command(alt_char('q')), Some(Command::KillWindow));
    assert!(keymap.overrides().is_empty());
}

#[test]
fn every_command_is_listed_once_grouped_by_area_with_a_unique_name() {
    let areas: Vec<Area> = Command::ALL.iter().map(|command| command.area()).collect();
    assert!(areas.is_sorted(), "{areas:?}");
    let names: BTreeSet<&str> = Command::ALL.iter().map(|command| command.name()).collect();
    assert_eq!(names.len(), Command::ALL.len());
    for command in Command::ALL {
        assert_eq!(Command::from_name(command.name()), Some(command));
    }
    assert_eq!(Command::from_name("Focus-Left"), None);
    assert_eq!(Command::from_name("focus_left"), None);
    assert_eq!(Area::Workspaces.label(), "Workspaces");
    assert_eq!(Command::FocusLeft.label(), "Focus the window to the left");
}

#[test]
fn overrides_round_trip_and_save_only_changed_commands() {
    let mut keymap = Keymap::default();
    keymap.add(Command::Fullscreen, KeyChord::new(ChordKey::Enter, ALT_MODIFIER));
    assert!(keymap.clear(Command::EvenPair));
    keymap.replace(Command::FocusLeft, alt_char('y'));
    let overrides = keymap.overrides();
    assert_eq!(overrides, saved(&[("even-pair", &[]), ("focus-left", &["alt+y"]), ("fullscreen", &["alt+f", "alt+enter"])]));
    assert_eq!(Keymap::from_overrides(&overrides), keymap);
}

#[test]
fn replace_and_add_take_a_chord_from_its_holder() {
    let mut keymap = Keymap::default();
    assert_eq!(keymap.conflict(Command::Fullscreen, alt_char('h')), Some(Command::FocusLeft));
    assert_eq!(keymap.conflict(Command::FocusLeft, alt_char('h')), None);
    assert_eq!(keymap.replace(Command::Fullscreen, alt_char('h')), Some(Command::FocusLeft));
    assert_eq!(keymap.chords(Command::Fullscreen), &[alt_char('h')]);
    assert_eq!(keymap.chords(Command::FocusLeft), &[alt(ChordKey::Left)]);
    assert_eq!(keymap.command(alt_char('f')), None);

    assert_eq!(keymap.add(Command::Fullscreen, alt_char('l')), Some(Command::FocusRight));
    assert_eq!(keymap.add(Command::Fullscreen, alt_char('l')), None);
    assert_eq!(keymap.chords(Command::Fullscreen), &[alt_char('h'), alt_char('l')]);
    assert_eq!(keymap.command(alt_char('l')), Some(Command::Fullscreen));

    let round_trip = Keymap::from_overrides(&keymap.overrides());
    assert_eq!(round_trip, keymap);
}

#[test]
fn required_commands_keep_a_key() {
    let mut keymap = Keymap::default();
    assert!(!keymap.clear(Command::Menu));
    assert!(!keymap.clear(Command::Keys));
    assert_eq!(keymap, Keymap::default());

    // A required command keeps its other default while one is taken, stays
    // empty while another command holds all its defaults, and gets them
    // back once they are free.
    let defaults = Keymap::default().chords(Command::Menu).to_vec();
    let (alt_m, menu) = (alt_char('m'), alt_shift(ChordKey::Char('q')));
    assert_eq!(defaults, [alt_m, menu]);
    keymap.replace(Command::Keys, alt_char('k'));
    assert_eq!(keymap.add(Command::Fullscreen, menu), Some(Command::Menu));
    assert_eq!(keymap.chords(Command::Menu), &[alt_m]);
    assert_eq!(keymap.add(Command::Fullscreen, alt_m), Some(Command::Menu));
    assert_eq!(keymap.chords(Command::Menu), &[] as &[KeyChord]);
    assert_eq!(keymap.replace(Command::Fullscreen, alt_char('x')), None);
    assert_eq!(keymap.chords(Command::Menu), &defaults[..]);
    assert_eq!(keymap.chords(Command::Keys), &[alt_char('k')]);

    let loaded = Keymap::from_overrides(&saved(&[("menu", &[]), ("keys", &["alt+u"])]));
    assert_eq!(loaded.chords(Command::Menu), &defaults[..]);
    assert_eq!(loaded.chords(Command::Keys), &[alt_char('u')]);

    // A required command whose defaults another command saved stays without them.
    let loaded = Keymap::from_overrides(&saved(&[("keys", &[]), ("menu", &["alt+/"])]));
    assert_eq!(loaded.chords(Command::Menu), &[alt_char('/')]);
    assert_eq!(loaded.chords(Command::Keys), &[] as &[KeyChord]);
}

#[test]
fn taking_the_last_key_of_a_required_command_restores_its_defaults() {
    let mut keymap = Keymap::default();
    keymap.replace(Command::Keys, alt_char('u'));
    assert_eq!(keymap.replace(Command::Fullscreen, alt_char('u')), Some(Command::Keys));
    assert_eq!(keymap.chords(Command::Keys), &[alt_char('/')]);
    assert_eq!(keymap.command(alt_char('u')), Some(Command::Fullscreen));
}

#[test]
fn loading_skips_junk_and_gives_a_shared_chord_to_the_first_command() {
    let loaded = Keymap::from_overrides(&saved(&[
        ("no-such-command", &["alt+z"]),
        ("fullscreen", &["alt+", "hyper+g", "", "g", "shift+g", "alt+F", "alt+F"]),
        // Saved for both: Overview comes first in `Command::ALL`.
        ("rename-workspace", &["alt+z"]),
        ("overview", &["alt+z", "alt+space"]),
    ]));
    assert_eq!(loaded.chords(Command::Fullscreen), &[alt_shift(ChordKey::Char('f'))]);
    assert_eq!(loaded.chords(Command::Overview), &[alt_char('z'), alt_char(' ')]);
    assert_eq!(loaded.chords(Command::RenameWorkspace), &[] as &[KeyChord]);
    assert_eq!(loaded.command(alt_char('z')), Some(Command::Overview));
    // A default chord another command saved is dropped from the default holder.
    let loaded = Keymap::from_overrides(&saved(&[("menu", &["alt+h"])]));
    assert_eq!(loaded.command(alt_char('h')), Some(Command::Menu));
    assert_eq!(loaded.chords(Command::FocusLeft), &[alt(ChordKey::Left)]);
}

/// A saved binding wins over a default, wherever its command is in the
/// list: a release that gives a new command a default key must not take a
/// key a user bound before it. Saving another binding afterwards keeps the
/// user's, and a reload of what was saved too.
#[test]
fn a_saved_binding_wins_over_a_default_of_any_command() {
    let alt_shift_f = alt_shift(ChordKey::Char('f'));
    // Pin-side-chat's default since v1.22; Fullscreen comes after it.
    let mut keymap = Keymap::from_overrides(&saved(&[("fullscreen", &["alt+F"])]));
    assert_eq!(keymap.command(alt_shift_f), Some(Command::Fullscreen));
    assert_eq!(keymap.chords(Command::PinSideChat), &[] as &[KeyChord]);
    keymap.replace(Command::EvenPair, alt_char('y'));
    let overrides = keymap.overrides();
    assert_eq!(overrides["fullscreen"], ["alt+shift+f"]);
    assert_eq!(Keymap::from_overrides(&overrides).command(alt_shift_f), Some(Command::Fullscreen));

    // Any default, for a command before or after the user's in the list.
    for command in Command::ALL {
        for (holder, chord) in Command::ALL.into_iter().filter(|holder| *holder != command).flat_map(|holder| holder.defaults().into_iter().map(move |chord| (holder, chord))) {
            let loaded = Keymap::from_overrides(&saved(&[(command.name(), &[&chord.text()])]));
            assert_eq!(loaded.command(chord), Some(command), "{command:?} took {chord:?} from {holder:?}");
        }
    }
}

#[test]
fn reset_restores_defaults_and_takes_them_back() {
    let mut keymap = Keymap::default();
    keymap.replace(Command::Fullscreen, alt_char('h'));
    assert!(keymap.reset(Command::FocusLeft));
    assert!(keymap.is_default(Command::FocusLeft));
    assert_eq!(keymap.chords(Command::Fullscreen), &[] as &[KeyChord]);
    keymap.reset_all();
    assert_eq!(keymap, Keymap::default());
}

#[test]
fn reset_never_leaves_a_required_command_without_a_key() {
    // Keys moves to alt+u, Menu takes alt+/, and Menu's own default goes
    // to Fullscreen. Resetting Keys would take Menu's only key.
    let mut keymap = Keymap::default();
    keymap.replace(Command::Keys, alt_char('u'));
    keymap.replace(Command::Menu, alt_char('/'));
    keymap.add(Command::Fullscreen, Command::Menu.defaults()[0]);
    assert!(!keymap.reset(Command::Keys));
    assert_eq!(keymap.chords(Command::Menu), &[alt_char('/')]);
    assert_eq!(keymap.chords(Command::Keys), &[alt_char('u')], "Keys keeps the key it had");
    let reloaded = Keymap::from_overrides(&keymap.overrides());
    assert_eq!(reloaded, keymap);
    // A command that is not required gives up nothing it cannot.
    keymap.replace(Command::Menu, alt_char('h'));
    assert!(!keymap.reset(Command::FocusLeft));
    assert_eq!(keymap.chords(Command::FocusLeft), &[alt(ChordKey::Left)]);
    assert_eq!(keymap.chords(Command::Menu), &[alt_char('h')]);
}

#[test]
fn chord_text_round_trips_every_default() {
    for command in Command::ALL {
        for chord in command.defaults() {
            let text = chord.text();
            assert_eq!(chord::parse(&text), Some(chord), "{text}");
        }
    }
    for chord in [
        KeyChord::new(ChordKey::Char('x'), CTRL_MODIFIER | ALT_MODIFIER),
        KeyChord::new(ChordKey::Char('+'), ALT_MODIFIER),
        KeyChord::new(ChordKey::Backspace, SUPER_MODIFIER | SHIFT_MODIFIER),
        KeyChord::new(ChordKey::Char('é'), ALT_MODIFIER | SHIFT_MODIFIER),
    ] {
        assert_eq!(chord::parse(&chord.text()), Some(chord), "{chord:?}");
    }
    assert_eq!(alt_shift(ChordKey::Char('h')).text(), "alt+shift+h");
    assert_eq!(alt(ChordKey::Left).text(), "alt+left");
    assert_eq!(alt_char(' ').text(), "alt+space");
    assert_eq!(KeyChord::new(ChordKey::Char('x'), ALT_MODIFIER | CTRL_MODIFIER).text(), "ctrl+alt+x");
}

#[test]
fn parse_chord_normalises_case_order_and_shift() {
    for (text, expected) in [
        ("alt+H", Some(alt_shift(ChordKey::Char('h')))),
        ("Shift+ALT+h", Some(alt_shift(ChordKey::Char('h')))),
        ("alt+shift+/", Some(alt_char('?'))),
        ("alt+?", Some(alt_char('?'))),
        ("alt+shift+=", Some(alt_char('+'))),
        ("Alt+Esc", Some(alt(ChordKey::Escape))),
        (" alt + Space ", Some(alt_char(' '))),
        ("ctrl+RETURN", Some(KeyChord::new(ChordKey::Enter, CTRL_MODIFIER))),
        ("Control+Backspace", Some(KeyChord::new(ChordKey::Backspace, CTRL_MODIFIER))),
        ("alt+x+y", None),
        ("alt++h", None),
        ("meta+h", None),
        ("alt+pageup", None),
        ("", None),
    ] {
        assert_eq!(chord::parse(text), expected, "{text:?}");
    }
}

#[test]
fn keycaps_put_modifiers_first() {
    for (chord, expected) in [
        (alt_shift(ChordKey::Char('q')), &["alt", "\u{21E7}", "q"][..]),
        (alt_char(' '), &["alt", "space"]),
        (KeyChord::new(ChordKey::Left, SHIFT_MODIFIER | SUPER_MODIFIER | CTRL_MODIFIER), &["ctrl", "super", "\u{21E7}", "\u{2190}"]),
        (alt(ChordKey::Escape), &["alt", "esc"]),
        (alt(ChordKey::Enter), &["alt", "\u{21B5}"]),
    ] {
        assert_eq!(keycaps(chord), expected, "{chord:?}");
    }
}

#[test]
fn bindable_needs_alt_ctrl_or_super() {
    assert!(bindable(alt_char('h')));
    assert!(bindable(KeyChord::new(ChordKey::Char('h'), CTRL_MODIFIER)));
    assert!(bindable(KeyChord::new(ChordKey::Up, SUPER_MODIFIER)));
    assert!(!bindable(KeyChord::new(ChordKey::Char('h'), 0)));
    assert!(!bindable(KeyChord::new(ChordKey::Char('h'), SHIFT_MODIFIER)));
    assert!(!bindable(KeyChord::new(ChordKey::Escape, 0)));
}

/// Alt+Shift+Z is the client's own key: a saved binding of it is dropped,
/// and no default uses it.
#[test]
fn the_host_chord_never_binds() {
    let loaded = Keymap::from_overrides(&saved(&[("overview", &["alt+shift+z", "alt+Z", "alt+z"])]));
    assert_eq!(loaded.chords(Command::Overview), &[alt_char('z')]);
    assert_eq!(Keymap::default().command(HOST_CHORD), None);
}

fn key(key: &str, code: &str, mods: u8, action: KeyAction) -> Key {
    Key { key: key.into(), code: code.into(), mods, text: String::new(), action }
}

/// A desktop chord fires on press and repeat only, never on release; a
/// toggle's repeat does nothing, and every event of a bound chord is the
/// desktop's (Kitty sends releases once a client asks for event types).
#[test]
fn a_desktop_chord_runs_on_press_and_repeat_never_on_release() {
    let keymap = Keymap::default();
    let focus_left = alt_char('h');
    assert_eq!(keymap.fire(focus_left, KeyEvent::Press), Some(Fired::Run(Command::FocusLeft)));
    assert_eq!(keymap.fire(focus_left, KeyEvent::Repeat), Some(Fired::Run(Command::FocusLeft)));
    assert_eq!(keymap.fire(focus_left, KeyEvent::Release), Some(Fired::Released(Command::FocusLeft)));
    let menu = alt_char('m');
    assert_eq!(keymap.fire(menu, KeyEvent::Press), Some(Fired::Run(Command::Menu)));
    assert_eq!(keymap.fire(menu, KeyEvent::Repeat), Some(Fired::Held(Command::Menu)));
    assert_eq!(keymap.fire(menu, KeyEvent::Release), Some(Fired::Released(Command::Menu)));
    assert_eq!(keymap.fire(alt_char('y'), KeyEvent::Press), None);

    // The same through protocol keys: Alt+Left as Kitty reports it, Alt+Shift+H.
    for (action, expected) in [
        (KeyAction::Press, Some(Fired::Run(Command::FocusLeft))),
        (KeyAction::Repeat, Some(Fired::Run(Command::FocusLeft))),
        (KeyAction::Release, Some(Fired::Released(Command::FocusLeft))),
    ] {
        assert_eq!(keymap.fire_key(&key("ArrowLeft", "ArrowLeft", mods::ALT, action)), expected, "{action:?}");
    }
    assert_eq!(keymap.fire_key(&key("H", "KeyH", mods::ALT | mods::SHIFT, KeyAction::Press)), Some(Fired::Run(Command::MoveLeft)));
    assert_eq!(keymap.fire_key(&key("h", "KeyH", 0, KeyAction::Press)), None);
    assert_eq!(keymap.fire_key(&key("Alt", "AltLeft", mods::ALT, KeyAction::Press)), None);
}

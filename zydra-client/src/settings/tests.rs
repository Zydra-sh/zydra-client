// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

/// A fresh directory of this test's own; never the user's config.
fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zydra-config-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn parsed(text: &str) -> Loaded {
    parse(text).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

/// The lines of `after` that differ from `before`'s, by position.
fn changed_lines(before: &str, after: &str) -> Vec<String> {
    assert_eq!(before.lines().count(), after.lines().count(), "lines were added or removed:\n{after}");
    before.lines().zip(after.lines()).filter(|(old, new)| old != new).map(|(_, new)| new.to_owned()).collect()
}

#[test]
fn the_template_reads_as_the_defaults_and_lists_every_setting_and_command() {
    let text = template();
    assert_eq!(parsed(&text), Loaded::default());
    // Each setting and each command is there, commented out, so removing
    // the # is all it takes.
    for field in Field::ALL {
        let name = field.name();
        let shown = text.lines().any(|line| line.trim_start_matches("# ").starts_with(&format!("{name} = ")) || line == format!("[{name}]"));
        assert!(shown, "no {name} in\n{text}");
    }
    for command in Command::ALL {
        assert!(text.lines().any(|line| line.starts_with(&format!("# {} = ", command.name())) && line.ends_with(command.label())), "no {} in\n{text}", command.name());
    }
    // Uncommenting a line gives what it says.
    let uncommented = text.replace("# layout = \"tiling\"", "layout = \"cosmoja\"").replace("# scrollback = 10000", "scrollback = 2000");
    let loaded = parsed(&uncommented);
    assert_eq!((loaded.settings.layout, loaded.settings.scrollback, loaded.warnings.len()), (LayoutMode::Cosmoja, 2000, 0));
}

#[test]
fn every_setting_reads_from_the_file() {
    let text = r##"
layout = "cosmoja"
boxy = true
wallpaper = "dunes"
transparency = 55
frosted = false
reduced_motion = true
restore = false
resume_commands = false
keep_text = true
gui_apps = true
browser = "carbonyl {url}"
pinned = ["htop", "lazygit"]
scrollback = 2500
update_check = false

[theme]
background = "#1A1B26"
palette = ["", "#ff0000"]

[keys]
focus-left = ["alt+y", "Alt+Left"]
overview = []
"##;
    let loaded = parsed(text);
    assert_eq!(loaded.warnings, Vec::<String>::new());
    let mut palette = [None; 16];
    palette[1] = Some([255, 0, 0]);
    let expected = Settings {
        layout: LayoutMode::Cosmoja,
        boxy: true,
        wallpaper: "dunes".into(),
        glass: false,
        transparency: 55,
        reduced_motion: true,
        keys: BTreeMap::from([("focus-left".into(), vec!["alt+y".into(), "alt+left".into()]), ("overview".into(), Vec::new())]),
        restore: false,
        resume_commands: false,
        keep_text: true,
        pinned: vec!["htop".into(), "lazygit".into()],
        browser: "carbonyl {url}".into(),
        gui_apps: true,
        scrollback: 2500,
        update_check: false,
        theme: Theme { foreground: None, background: Some([0x1a, 0x1b, 0x26]), palette },
    };
    assert_eq!(loaded.settings, expected);
    // Inline tables are tables too.
    let inline = parsed("theme = { foreground = \"#ffffff\" }\nkeys = { launcher = [\"alt+x\"] }\n");
    assert_eq!(inline.settings.theme.foreground, Some([255; 3]));
    assert_eq!(inline.settings.keys.get("launcher"), Some(&vec!["alt+x".to_owned()]));
}

#[test]
fn a_bad_value_or_an_unknown_key_warns_with_its_line_and_the_rest_still_apply() {
    let text = r##"layout = "spiral"
transparency = 150
scrollback = -1
frosted = "yes"
wallpaper = "moon"
pinned = [1, 2]
reduced_motion = true
colour = "red"

[theme]
background = "blue"
foreground = "#00ff00"
palette = ["#000000", "nope"]
accent = "#ffffff"

[keys]
nope = ["alt+x"]
launcher = ["p", "alt+x"]
focus-right = ["alt+m"]
"##;
    let loaded = parsed(text);
    let warnings = loaded.warnings.join("\n");
    let expect = [
        ("line 1: layout: \"spiral\" is not \"tiling\" or \"cosmoja\"; the default instead"),
        ("line 2: transparency: 150 is not a whole number from 0 to 100; the default instead"),
        ("line 3: scrollback: -1 is not a whole number from 0 to 100000; the default instead"),
        ("line 4: frosted: \"yes\" is not true or false; the default instead"),
        ("line 5: wallpaper: \"moon\" is not one of"),
        ("line 6: pinned: [1, 2] is not a list of strings; the default instead"),
        ("line 8: colour is not a setting; ignored"),
        ("line 11: theme.background: \"blue\" is not a colour"),
        ("line 13: theme.palette: entry 2 is not a colour"),
        ("line 14: theme.accent is not a setting; ignored"),
        ("line 17: keys: nope is not a command; ignored"),
        ("line 18: keys.launcher: \"p\" is not a key with Alt, Ctrl or Super"),
        ("line 19: keys.focus-right: alt+m already runs menu; skipped"),
    ];
    for line in expect {
        assert!(warnings.contains(line), "missing {line:?} in\n{warnings}");
    }
    assert_eq!(loaded.warnings.len(), expect.len(), "{warnings}");
    assert!(!loaded.broken);
    // What was valid applies; every bad value is at its default.
    let settings = &loaded.settings;
    assert!(settings.reduced_motion);
    assert_eq!(settings.theme.foreground, Some([0, 255, 0]));
    assert_eq!(settings.theme.palette[0], Some([0, 0, 0]));
    assert_eq!(settings.theme.background, None);
    assert_eq!(settings.keys.get("launcher"), Some(&vec!["alt+x".to_owned()]));
    let defaults = Settings::default();
    assert_eq!(
        (settings.layout, settings.transparency, settings.scrollback, settings.glass, settings.wallpaper.as_str(), settings.pinned.len()),
        (defaults.layout, defaults.transparency, defaults.scrollback, defaults.glass, "", 0)
    );
}

#[test]
fn a_file_that_is_not_toml_reads_as_the_defaults_and_is_never_written_over() {
    let dir = dir("broken");
    let path = dir.join(FILE);
    let text = "wallpaper = \"dusk\"\nlayout = \n";
    fs::write(&path, text).unwrap();
    let loaded = load(&path);
    assert!(loaded.broken);
    assert_eq!(loaded.settings, Settings::default());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].starts_with("line 2: not valid TOML"), "{:?}", loaded.warnings);
    let changed = Settings { wallpaper: "grid".into(), ..Settings::default() };
    let error = save(&path, &changed, &[Field::Wallpaper]).unwrap_err();
    assert!(error.to_string().contains("not saved"), "{error}");
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn the_first_load_writes_the_template_privately_and_reads_as_the_defaults() {
    let dir = dir("first");
    let path = dir.join("zydra").join(FILE);
    assert_eq!(load(&path), Loaded::default());
    assert_eq!(fs::read_to_string(&path).unwrap(), template());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    }
    // Another process's file, there first, is the one that counts.
    let other = dir.join("other.toml");
    fs::write(&other, "scrollback = 5\n").unwrap();
    assert!(!private_dir(&other).create_private(&other, template().as_bytes()).unwrap());
    assert_eq!(load(&other).settings.scrollback, 5);
}

#[test]
fn a_session_change_rewrites_only_its_own_lines_and_keeps_the_users_comments() {
    let before = format!("{}\n# my own note\n", template().replace("# wallpaper = \"\"", "wallpaper = \"dunes\"   # my pick"));
    let mut settings = parsed(&before).settings;
    let start = settings.clone();
    // What the menu does: the next wallpaper, Cosmoja, a new chord.
    settings.next_wallpaper();
    settings.layout = LayoutMode::Cosmoja;
    let mut keymap = Keymap::from_overrides(&settings.keys);
    keymap.replace(Command::FocusLeft, chord::parse("alt+y").unwrap());
    settings.keys = keymap.overrides();
    let fields = start.changed(&settings);
    assert_eq!(fields, [Field::Layout, Field::Wallpaper, Field::Keys]);
    let after = write_fields(&before, &settings, &fields).unwrap();
    // The commented lines are set where they stand, the label after the
    // chords kept; nothing else moved.
    let lines = changed_lines(&before, &after);
    assert_eq!(lines.len(), 3, "{lines:#?}");
    assert_eq!(lines[0], "layout = \"cosmoja\"");
    assert_eq!(lines[1], "wallpaper = \"grid\"   # my pick");
    assert!(lines[2].starts_with("focus-left = [\"alt+y\"") && lines[2].ends_with("# Focus the window to the left"), "{}", lines[2]);
    assert_eq!(parsed(&after), Loaded { settings: settings.clone(), ..Loaded::default() });
    // Back to the default keys: the line stays and says the defaults.
    let reset = Settings { keys: BTreeMap::new(), ..settings.clone() };
    let again = write_fields(&after, &reset, &[Field::Keys]).unwrap();
    assert_eq!(parsed(&again).settings, reset);
    assert_eq!(changed_lines(&after, &again).len(), 1);
    // Writing what the file already says changes nothing.
    assert_eq!(write_fields(&after, &settings, &fields).unwrap(), after);
}

#[test]
fn a_key_the_file_lacks_goes_into_its_table_and_a_missing_table_is_made() {
    let settings = Settings {
        scrollback: 300,
        keys: BTreeMap::from([("launcher".to_owned(), vec!["alt+x".to_owned()])]),
        theme: Theme { background: Some([1, 2, 3]), ..Theme::default() },
        ..Settings::default()
    };
    let before = "# mine\nlayout = \"tiling\"\n";
    let after = write_fields(before, &settings, &[Field::Scrollback, Field::Keys, Field::Theme]).unwrap();
    assert!(after.starts_with(before), "{after}");
    assert_eq!(parsed(&after).settings, settings);
}

#[test]
fn a_save_writes_only_what_the_session_changed_over_the_file_as_it_is_now() {
    let dir = dir("save");
    let path = dir.join(FILE);
    let loaded = load(&path);
    let mut session = loaded.settings.clone();
    // Meanwhile the user sets the scrollback in the file.
    let edited = fs::read_to_string(&path).unwrap().replace("# scrollback = 10000", "scrollback = 500");
    fs::write(&path, &edited).unwrap();
    session.wallpaper = "dusk".into();
    save(&path, &session, &loaded.settings.changed(&session)).unwrap();
    let now = load(&path);
    assert_eq!((now.settings.wallpaper.as_str(), now.settings.scrollback), ("dusk", 500));
    assert_eq!(changed_lines(&edited, &fs::read_to_string(&path).unwrap()), ["wallpaper = \"dusk\""]);
}

#[cfg(unix)]
#[test]
fn a_save_through_a_symbolic_link_writes_the_linked_file() {
    let dir = dir("link");
    fs::create_dir_all(dir.join("dotfiles")).unwrap();
    let real = dir.join("dotfiles").join(FILE);
    fs::write(&real, template()).unwrap();
    let link = dir.join(FILE);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let settings = Settings { reduced_motion: true, ..Settings::default() };
    save(&link, &settings, &[Field::ReducedMotion]).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(load(&real).settings.reduced_motion);
}

#[test]
fn local_settings_json_moves_into_config_toml_once() {
    let dir = dir("legacy");
    fs::write(
        dir.join("local-settings.json"),
        r#"{"layout":"cosmoja","wallpaper":"dusk","glass":false,"transparency":40,"keys":{"focus-left":["alt+y"]},"resume_commands":false,"pinned":["htop"],"browser":"w3m","boxy":true,"app_use":{"Firefox":{"count":3,"last":1765000000}}}"#,
    )
    .unwrap();
    let path = dir.join(FILE);
    let loaded = load(&path);
    let expected = Settings {
        layout: LayoutMode::Cosmoja,
        wallpaper: "dusk".into(),
        glass: false,
        transparency: 40,
        keys: BTreeMap::from([("focus-left".to_owned(), vec!["alt+y".to_owned()])]),
        pinned: vec!["htop".into()],
        browser: "w3m".into(),
        boxy: true,
        // 0.1 wrote the whole file: its off stays off, though new files
        // now reopen commands.
        resume_commands: false,
        ..Settings::default()
    };
    assert_eq!(loaded, Loaded { settings: expected.clone(), ..Loaded::default() });
    assert_eq!(load(&path).settings, expected, "config.toml holds them");
    assert!(!dir.join("local-settings.json").exists());
    assert_eq!(load_app_use(&dir).get("Firefox"), Some(&AppUse { count: 3, last: 1_765_000_000 }));
    // The template's comments are all still there.
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), template().lines().count());
}

#[test]
fn a_theme_replaces_only_the_terminals_colours_it_names() {
    let terminal = TerminalColors { foreground: [1, 1, 1], background: [2, 2, 2], palette: [[3, 3, 3]; 16] };
    assert_eq!(Theme::default().apply(terminal), terminal);
    let mut palette = [None; 16];
    palette[4] = Some([9, 9, 9]);
    let theme = Theme { foreground: None, background: Some([7, 7, 7]), palette };
    let mut expected = terminal;
    expected.background = [7, 7, 7];
    expected.palette[4] = [9, 9, 9];
    assert_eq!(theme.apply(terminal), expected);
}

#[test]
fn print_config_lists_every_setting_in_effect_and_reads_back_the_same() {
    let mut settings = Settings { wallpaper: "none".into(), scrollback: 42, ..Settings::default() };
    settings.keys.insert("menu".into(), vec!["alt+x".into()]);
    let text = effective(&settings);
    let loaded = parsed(&text);
    assert_eq!(loaded.warnings, Vec::<String>::new());
    assert_eq!(loaded.settings, settings);
    for field in Field::ALL {
        assert!(text.contains(&format!("{} = ", field.name())) || text.contains(&format!("[{}]", field.name())), "no {} in\n{text}", field.name());
    }
    for command in Command::ALL {
        assert!(text.contains(&format!("\n{} = ", command.name())), "no {} in\n{text}", command.name());
    }
    assert!(text.contains("wallpaper = \"none\"") && text.contains("menu = [\"alt+x\"]"), "{text}");
    // The default wallpaper is named, not left empty.
    assert!(effective(&Settings::default()).contains("wallpaper = \"jacaranda\""));
}

#[test]
fn glass_and_wallpaper_read_as_the_guest_names_them() {
    let mut settings = Settings::default();
    assert_eq!((settings.glass_mode(), settings.wallpaper_id(), settings.wallpaper_title()), (Glass::Frosted, "jacaranda", "Jacaranda"));
    settings.glass = false;
    assert_eq!(settings.glass_mode(), Glass::Clear);
    settings.transparency = 0;
    assert_eq!(settings.glass_mode(), Glass::Solid);
    // The Wallpaper row walks the built-in set, then none, then round.
    let mut seen = Vec::new();
    for _ in 0..WALLPAPERS.len() + 1 {
        settings.next_wallpaper();
        seen.push(settings.wallpaper_id().to_owned());
    }
    assert_eq!(seen, ["lavender", "dunes", "grid", "dusk", "contours", "", "jacaranda"]);
    settings.wallpaper = "gone".into();
    assert_eq!(settings.wallpaper_id(), "jacaranda", "an unknown id reads as the default");
    assert_eq!(Settings::wallpapers().len(), WALLPAPERS.len());
}

#[test]
fn launcher_counts_round_trip_privately() {
    let dir = dir("app-use");
    assert!(load_app_use(&dir).is_empty());
    let uses = BTreeMap::from([("htop".to_owned(), AppUse { count: 2, last: 7 })]);
    save_app_use(&dir, &uses).unwrap();
    assert_eq!(load_app_use(&dir), uses);
}

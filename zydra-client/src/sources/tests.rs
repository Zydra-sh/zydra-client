// SPDX-License-Identifier: AGPL-3.0-only
use std::time::{Duration, Instant};

use zydra_proto::Screen;
use zydra_proto::input::{Key, KeyAction, mods};
use zydra_proto::scene::Notification;

use super::*;
use crate::frame::Frame;
use crate::render;

fn spec(name: &str, kind: Kind, host: &str) -> Spec {
    Spec { name: name.into(), kind, host: host.into(), user: None, port: None }
}

fn press(key: &str, code: &str, mods: u8) -> Event {
    Event::Key(Key { key: key.into(), code: code.into(), mods, text: String::new(), action: KeyAction::Press })
}

fn note(id: u64, title: &str, body: &str) -> Notification {
    Notification { id, window: None, app: "app".into(), title: title.into(), body: body.into() }
}

/// A frame's row as text, a blank cell a space.
fn row(frame: &Frame, row: u16) -> String {
    frame.row(row).unwrap().iter().map(|cell| if cell.text.is_empty() { " ".to_owned() } else { cell.text.as_str().to_owned() }).collect()
}

fn support(osc: u16) -> NotifySupport {
    NotifySupport { osc, icon: false, unfocused: false }
}

#[test]
fn config_names_each_source_and_skips_what_it_cannot_use() {
    let config = parse(
        r#"
layout = "tiling"

[[source]]
name = "box"
kind = "own"
host = "me@box.lan"
port = 2222

[[source]]
kind = "cloud"

[[source]]
name = "lab"
kind = "cloud"
host = "lab.example"

[[source]]
kind = "own"

[[source]]
kind = "vm"
host = "x"

[[source]]
name = "again"
kind = "own"
host = "me@box.lan"
port = 2222

[[source]]
kind = "cloud"
host = "-oProxyCommand=x"

[[source]]
kind = "cloud"
host = "h"
colour = "red"
"#,
    );
    assert_eq!(
        config.sources,
        [
            Spec { name: "box".into(), kind: Kind::Own, host: "box.lan".into(), user: Some("me".into()), port: Some(2222) },
            spec("cloud", Kind::Cloud, "zydra.sh"),
            spec("lab", Kind::Cloud, "lab.example"),
        ]
    );
    assert_eq!(
        config.warnings,
        [
            "source 4: an own server needs its host; skipped",
            "source 5: kind \"vm\" is not \"local\", \"own\" or \"cloud\"; skipped",
            "source 6: the same desktop as an earlier one; skipped",
            "source 7: host \"-oProxyCommand=x\" is not [USER@]HOST; skipped",
            "source 8: colour is not a source's key (name, kind, host, port); skipped",
        ]
    );
    // No sources, or none in the file at all.
    assert_eq!(parse("layout = \"tiling\"\n"), Config::default());
    assert_eq!(parse("not toml ["), Config::default());
    assert_eq!(parse("source = \"lab\"\n").warnings, ["source: write each source as its own [[source]] table"]);
}

#[test]
fn a_local_source_takes_no_host_and_names_itself() {
    let config = parse("[[source]]\nkind = \"local\"\n[[source]]\nkind = \"local\"\nhost = \"x\"\n");
    if LOCAL_BUILT {
        assert_eq!(config.sources, [spec("local", Kind::Local, "")]);
        assert_eq!(config.warnings, ["source 2: the local desktop takes no host; skipped"]);
    } else {
        assert!(config.sources.is_empty());
    }
}

#[test]
fn a_source_opens_with_the_started_command_lines_keys_and_its_own_place() {
    let base = Args { identity: Some("/k".into()), port: Some(7), fallback_port: 7, plain: true, ..Args::default() };
    let own = Spec { name: "box".into(), kind: Kind::Own, host: "box.lan".into(), user: Some("me".into()), port: Some(2222) }.args(&base);
    assert_eq!((own.host.as_str(), own.user.as_deref(), own.port, own.fallback_port), ("box.lan", Some("me"), Some(2222), 2222));
    assert_eq!(own.target, Target::Ssh(Remote { session: "local".into(), zydra: None, options: Vec::new() }));
    assert_eq!((own.identity.as_deref(), own.plain), (Some(std::path::Path::new("/k")), true));
    let cloud = spec("cloud", Kind::Cloud, "zydra.sh").args(&base);
    assert_eq!((cloud.target.clone(), cloud.port, cloud.fallback_port), (Target::Cloud, None, 7));
    assert_eq!(spec("local", Kind::Local, "").args(&base).target, Target::Local("local".into()));
}

#[test]
fn the_started_desktop_comes_first_and_keeps_a_configured_name() {
    let started = Spec::started(&Args { target: Target::Cloud, host: "zydra.sh".into(), ..Args::default() });
    assert_eq!(started, spec("cloud", Kind::Cloud, "zydra.sh"));
    let sources: Sources<()> = Sources::new(started, vec![spec("box", Kind::Own, "box.lan"), spec("my cloud", Kind::Cloud, "zydra.sh")], support(0));
    assert_eq!(sources.len(), 2);
    assert_eq!(sources.spec(0).name, "my cloud");
    assert_eq!(sources.spec(1).name, "box");
}

#[test]
fn switching_keeps_each_hidden_sources_state() {
    let mut sources: Sources<&str> = Sources::new(spec("cloud", Kind::Cloud, "zydra.sh"), vec![spec("box", Kind::Own, "box.lan"), spec("lab", Kind::Cloud, "lab")], support(0));
    sources.set_held(1, "box's session");
    assert_eq!(sources.next(), 1);
    // The box's state comes out, the cloud's goes in, and the same again
    // the other way.
    assert_eq!(sources.take(1), Some("box's session"));
    sources.showed(1, "cloud's session", vec![]);
    assert_eq!((sources.shown(), sources.next()), (1, 2));
    assert_eq!(sources.take(1), None, "the shown source's state is the app's");
    assert_eq!(sources.take(0), Some("cloud's session"));
    sources.showed(0, "box's session", vec![]);
    assert_eq!(sources.held_mut(1), Some(&mut "box's session"));
    // A source without its connection yet is wanted until it has one.
    assert_eq!(sources.take(2), None);
    sources.want(2);
    assert!(sources.take_wanted(2));
    assert!(!sources.take_wanted(2));
}

#[test]
fn a_hidden_sources_new_notifications_show_under_its_name() {
    let mut sources: Sources<()> = Sources::new(spec("cloud", Kind::Cloud, "zydra.sh"), vec![spec("lab", Kind::Cloud, "lab")], support(777));
    let now = Instant::now();
    // The first scene's notifications are history.
    assert!(!sources.notifications(1, &[note(1, "old", "")], now));
    assert!(sources.notifications(1, &[note(1, "old", ""), note(2, "Build done", "All green\u{1b}]52;c;x\u{7}")], now));
    assert!(!sources.notifications(1, &[note(1, "old", ""), note(2, "Build done", "All green")], now));
    // The shown source's are the desktop's to draw.
    assert!(!sources.notifications(0, &[note(9, "mine", "")], now));

    let mut out = Vec::new();
    sources.after_present(&mut out);
    assert_eq!(String::from_utf8(out).unwrap(), "\x1b]777;notify;lab: Build done;All green ]52;c;x \x1b\\");

    let screen = Screen { cols: 80, rows: 24, cell_width: 0, cell_height: 0 };
    let mut frame = render::blank(screen);
    let look = Look::new(None, false);
    sources.draw(&mut frame, &mut Side::default(), &look, &mut ImageStore::default(), now);
    assert!(row(&frame, 2).contains("lab  Build done"), "{:?}", row(&frame, 2));
    assert!(row(&frame, 3).contains("All green ]52;c;x"), "{:?}", row(&frame, 3));
    assert_eq!(frame.row(2).unwrap().iter().find(|cell| cell.text.as_str() == "l").map(|cell| cell.attrs), Some(zydra_proto::attrs::BOLD));
    assert_eq!(sources.deadline(), Some(now + TOAST));

    // Shown, it has nothing unread and its toasts go; later ones toast
    // again once it is hidden.
    sources.set_held(1, ());
    assert_eq!(sources.take(1), Some(()));
    sources.showed(1, (), vec![9]);
    assert_eq!(sources.deadline(), None);
    let mut frame = render::blank(screen);
    sources.draw(&mut frame, &mut Side::default(), &look, &mut ImageStore::default(), now + Duration::from_secs(1));
    assert!(!(0..24).any(|at| row(&frame, at).contains("Build done")));
    assert!(sources.notifications(0, &[note(9, "mine", ""), note(10, "later", "")], now));
}

#[test]
fn only_the_first_scenes_own_notifications_are_history() {
    let mut sources: Sources<()> = Sources::new(spec("cloud", Kind::Cloud, "zydra.sh"), vec![spec("lab", Kind::Cloud, "lab")], support(0));
    sources.set_link(1, Link::Live);
    let now = Instant::now();
    // The first scene came with notification 1; by the time its mirror is
    // read, notification 2 came behind it.
    sources.first_scene(1, vec![1]);
    assert!(sources.notifications(1, &[note(1, "old", ""), note(2, "Build done", "")], now));
    assert_eq!(sources.items(0)[1].note, "cloud, 1 new");
    // A new connection's first scene is history again.
    sources.new_session(1);
    sources.first_scene(1, vec![1, 2, 3]);
    assert!(!sources.notifications(1, &[note(1, "old", ""), note(2, "Build done", ""), note(3, "while away", "")], now));
}

#[test]
fn the_picker_lists_kind_state_and_unread_and_picks_by_digit() {
    let mut sources: Sources<()> = Sources::new(spec("cloud", Kind::Cloud, "zydra.sh"), vec![spec("box", Kind::Own, "box.lan"), spec("lab", Kind::Cloud, "lab")], support(0));
    sources.set_link(0, Link::Live);
    sources.set_link(1, Link::Dropped("Connection lost".into()));
    sources.set_link(2, Link::Live);
    let now = Instant::now();
    sources.notifications(2, &[], now);
    sources.notifications(2, &[note(1, "a", ""), note(2, "b", "")], now);
    let items = sources.items(0);
    let rows: Vec<(char, &str, &str, bool)> = items.iter().map(|item| (item.key, item.label.as_str(), item.note.as_str(), item.selected)).collect();
    assert_eq!(rows, [('1', "cloud", "shown", true), ('2', "box", "own server, dropped", false), ('3', "\u{25CF} lab", "cloud, 2 new", false), ('a', "All", "every source in one view", false)]);

    sources.open_picker();
    assert!(sources.picker_open());
    assert_eq!(sources.picker_input(&press("ArrowDown", "ArrowDown", 0)), None);
    assert_eq!(sources.picker_input(&press("Enter", "Enter", 0)), Some(Pick::Source(1)));
    assert!(!sources.picker_open());
    sources.open_picker();
    assert_eq!(sources.picker_input(&press("3", "Digit3", 0)), Some(Pick::Source(2)));
    sources.open_picker();
    assert_eq!(sources.picker_input(&press("9", "Digit9", 0)), None);
    assert_eq!(sources.picker_input(&press("Escape", "Escape", 0)), None);
    assert!(!sources.picker_open());
}

#[test]
fn the_chord_is_alt_shift_d_alone() {
    let chord = |mods, action| Key { key: "D".into(), code: "KeyD".into(), mods, text: String::new(), action };
    assert!(is_chord(&chord(mods::ALT | mods::SHIFT, KeyAction::Press)));
    assert!(is_chord(&chord(mods::ALT | mods::SHIFT, KeyAction::Release)));
    assert!(!is_chord(&chord(mods::ALT, KeyAction::Press)));
    assert!(!is_chord(&chord(mods::ALT | mods::SHIFT | mods::CTRL, KeyAction::Press)));
    assert!(!is_chord(&Key { key: "Z".into(), code: "KeyZ".into(), mods: mods::ALT | mods::SHIFT, text: String::new(), action: KeyAction::Press }));
}

#[test]
fn all_picks_the_mixed_view_where_every_sources_notifications_toast_under_its_name() {
    let mut sources: Sources<()> = Sources::new(spec("local", Kind::Local, ""), vec![spec("cloud", Kind::Cloud, "zydra.sh")], support(0));
    sources.open_picker();
    assert_eq!(sources.picker_input(&press("a", "KeyA", 0)), Some(Pick::All));
    sources.open_picker();
    for _ in 0..2 {
        sources.picker_input(&press("ArrowDown", "ArrowDown", 0));
    }
    assert_eq!(sources.picker_input(&press("Enter", "Enter", 0)), Some(Pick::All));
    sources.set_mixed(true);
    let now = Instant::now();
    // The shown source's first scene is history, as a hidden one's is; its
    // new notifications toast under its name too.
    assert!(!sources.notifications(0, &[note(1, "old", "")], now));
    assert!(sources.notifications(0, &[note(1, "old", ""), note(2, "Tests passed", "")], now));
    let screen = Screen { cols: 80, rows: 24, cell_width: 0, cell_height: 0 };
    let mut frame = render::blank(screen);
    sources.draw(&mut frame, &mut Side::default(), &Look::new(None, false), &mut ImageStore::default(), now);
    assert!(row(&frame, 2).contains("local  Tests passed"), "{:?}", row(&frame, 2));
    // A source with a single desktop has no All.
    let mut alone: Sources<()> = Sources::new(spec("local", Kind::Local, ""), Vec::new(), support(0));
    alone.open_picker();
    assert_eq!(alone.picker_input(&press("a", "KeyA", 0)), None);
}

#[test]
fn each_kind_has_its_own_fixed_colour() {
    let colors = [Kind::Local.color(), Kind::Own.color(), Kind::Cloud.color()];
    assert!(colors[0] != colors[1] && colors[1] != colors[2] && colors[0] != colors[2]);
}

/// The usage report's first-run toast reads whole beside the longest name a
/// desktop can have.
#[test]
fn the_usage_reports_toast_fits_beside_the_longest_name() {
    let name = "n".repeat(MAX_NAME);
    let mut sources: Sources<()> = Sources::new(spec(&name, Kind::Cloud, "zydra.sh"), Vec::new(), support(0));
    let now = Instant::now();
    let (title, body) = crate::telemetry::TOAST;
    sources.toast(0, title.into(), body.into(), now);
    let mut frame = render::blank(Screen { cols: 80, rows: 24, cell_width: 0, cell_height: 0 });
    sources.draw(&mut frame, &mut Side::default(), &Look::new(None, false), &mut ImageStore::default(), now);
    assert!(row(&frame, 2).contains(&format!("{name}  {title}")), "{:?}", row(&frame, 2));
    assert!(row(&frame, 3).contains(body), "{:?}", row(&frame, 3));
}

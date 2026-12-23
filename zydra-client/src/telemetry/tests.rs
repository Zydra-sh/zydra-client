// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const NONE: &[(&str, &str)] = &[];

fn env_of(pairs: &[(&str, &str)]) -> Env {
    let pairs: Vec<(String, OsString)> = pairs.iter().map(|(name, value)| ((*name).to_owned(), OsString::from(value))).collect();
    Box::new(move |name| pairs.iter().find(|(known, _)| known == name).map(|(_, value)| value.clone()))
}

/// A fresh config directory of the test's own, as an installed zydra sees
/// it. Nothing here posts: `take_report` hands the report back.
fn fresh(name: &str, env: &[(&str, &str)]) -> Telemetry {
    let config = std::env::temp_dir().join(format!("zydra-telemetry-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&config);
    Telemetry { dirs: Dirs { config }, env: env_of(env), dev: false }
}

/// The same after its first run.
fn noticed(name: &str) -> Telemetry {
    let here = fresh(name, NONE);
    here.notice_shown(day("2026-12-20")).unwrap();
    here
}

fn day(text: &str) -> i64 {
    usage::parse_day(text).unwrap()
}

fn logged(here: &Telemetry) -> Vec<serde_json::Value> {
    fs::read_to_string(here.file(LOG_FILE)).unwrap_or_default().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[test]
fn a_days_lines_fold_into_the_exact_report() {
    let here = noticed("exact");
    let lines = "session 30\nsession 300\nsession 1200\nsession 5000\nmode local\ntier kitty\nterminal ghostty\nprogram claude\nprogram nvim\n\
                 program claude\nprogram lazygit\ncrash src/mux/server.rs:412\ntier kitty\nprogram bash\nterminal xterm\ncrash /home/me/x.rs:1\nbogus\nsession x\n";
    fs::create_dir_all(here.file(USAGE_DIR)).unwrap();
    fs::write(here.file(USAGE_DIR).join("2026-12-21.log"), lines).unwrap();
    let body = here.take_report(day("2026-12-22")).unwrap();
    let expected = serde_json::json!({
        "v": 1,
        "version": env!("CARGO_PKG_VERSION"),
        "os": os_word(),
        "arch": arch_word(),
        "channel": crate::update::channel(),
        "install_age": "week",
        "new_week": true,
        "new_month": true,
        "report": {
            "day": "2026-12-21",
            "local": true,
            "cloud": false,
            "sessions": { "lt1m": 1, "1to10m": 1, "10to60m": 1, "1to4h": 1, "gt4h": 0 },
            "tiers": ["kitty"],
            "terminals": ["ghostty"],
            "programs": ["claude", "nvim", "lazygit"],
            "crashes": ["src/mux/server.rs:412"]
        }
    });
    assert_eq!(serde_json::to_value(&body).unwrap(), expected);
    assert!(serde_json::to_string(&body).unwrap().len() <= usage::MAX_BODY);
    // The log has the same body, on disk before anything is sent.
    assert_eq!(logged(&here), [serde_json::json!({ "day": "2026-12-22", "body": expected })]);
}

/// The longest report the lists allow still fits what the front door reads.
#[test]
fn the_fullest_report_fits_and_checks() {
    let here = noticed("fullest");
    let today = day("2026-12-22");
    let facts = [Fact::Local, Fact::Cloud]
        .into_iter()
        .chain(usage::TIERS.iter().map(|word| Fact::Tier(word)))
        .chain(usage::TERMINALS.iter().map(|word| Fact::Terminal(word)))
        .chain(usage::PROGRAMS.iter().map(|(_, word)| Fact::Program(word)))
        .chain((0..9).map(|at| Fact::Crash(format!("src/{}.rs:{at}", "a".repeat(usage::MAX_CRASH - 9)))))
        .chain((0..40).map(|_| Fact::Session(7)));
    for fact in facts {
        here.append(today - 1, &fact).unwrap();
    }
    let body = here.take_report(today).unwrap();
    let report = body.report.as_ref().unwrap();
    assert_eq!((report.crashes.len(), report.sessions.lt1m), (usage::MAX_CRASHES, usage::MAX_SESSIONS));
    assert!(serde_json::to_string(&body).unwrap().len() <= usage::MAX_BODY);
}

#[test]
fn each_switch_turns_it_off_and_off_keeps_and_sends_nothing() {
    let mut cases: Vec<(&str, &str, Option<Off>)> = vec![
        ("DO_NOT_TRACK", "1", Some(Off::DoNotTrack)),
        ("DO_NOT_TRACK", "true", Some(Off::DoNotTrack)),
        ("DO_NOT_TRACK", "0", None),
        ("DO_NOT_TRACK", "", None),
        ("ZYDRA_NO_TELEMETRY", "1", Some(Off::NoTelemetry)),
        ("ZYDRA_NO_TELEMETRY", "0", None),
        ("ZYDRA_TELEMETRY_URL", "https://example.com/x", Some(Off::Receiver)),
    ];
    for name in CI_VARIABLES {
        cases.extend([(*name, "true", Some(Off::Ci(name))), (*name, "", None), (*name, "0", None)]);
    }
    for (name, value, expected) in cases {
        let here = Telemetry { env: env_of(&[(name, value)]), ..noticed("switch") };
        here.append(day("2026-12-21"), &Fact::Local).unwrap();
        assert_eq!(here.off(), expected, "{name}={value}");
        here.record(day("2026-12-22"), &Fact::Cloud);
        assert_eq!(here.pending().len(), if expected.is_some() { 1 } else { 2 }, "{name}={value}: recorded");
        assert_eq!(here.take_report(day("2026-12-22")).is_none(), expected.is_some(), "{name}={value}");
        assert_eq!(logged(&here).is_empty(), expected.is_some(), "{name}={value}");
    }
    // config.toml's, and a config.toml that may have said so.
    for text in ["telemetry = false\n", "telemetry = \"off\"\n", "telemetry = false\nlayout =\n"] {
        let here = noticed("setting");
        fs::write(here.file(settings::FILE), text).unwrap();
        assert_eq!(here.off(), Some(Off::Setting), "{text}");
        here.record(day("2026-12-21"), &Fact::Local);
        assert!(here.pending().is_empty(), "{text}");
        assert_eq!(here.take_report(day("2026-12-22")), None, "{text}");
    }
}

/// This test binary, as every other a developer builds, sends nothing but
/// to a receiver on this machine.
#[test]
fn a_development_build_sends_only_to_a_test_receiver() {
    assert!(dev_build(), "the tests run from cargo's target directory");
    assert_eq!(off_outside(&*env_of(NONE), true), Some(Off::DevBuild));
    assert_eq!(off_outside(&*env_of(&[(URL_VARIABLE, "http://127.0.0.1:9/x")]), true), None);
    assert_eq!(off_outside(&*env_of(NONE), false), None);
    // It shares the config directory with an installed zydra, whose files
    // it leaves alone; a switch of the user's deletes them.
    let here = noticed("dev");
    here.append(day("2026-12-21"), &Fact::Local).unwrap();
    here.turned_off(Off::DevBuild);
    assert_eq!(here.pending().len(), 1);
    here.turned_off(Off::DoNotTrack);
    assert!(here.pending().is_empty());
    let target = |path: &Path| path == Path::new("/w/target/.rustc_info.json");
    for exe in ["/w/target/release/zydra", "/w/target/x86_64-unknown-linux-musl/release/zydra", "/w/target/release/deps/zydra-1f"] {
        assert!(in_target_dir(Path::new(exe), target), "{exe}");
    }
    assert!(!in_target_dir(Path::new("/home/me/.cargo/bin/zydra"), target));
    assert!(!in_target_dir(Path::new("/usr/bin/zydra"), target));
}

#[test]
fn only_this_machine_can_stand_in_for_the_front_door() {
    for url in ["http://127.0.0.1:8080/x", "http://localhost/x", "http://[::1]:9/x"] {
        assert!(loopback(url), "{url}");
    }
    for url in ["https://127.0.0.1/", "http://example.com/x", "http://127.0.0.1.example.com/x", "http://127.0.0.1:80@example.com/x", "http://localhost@example.com", "ftp://127.0.0.1/"] {
        assert!(!loopback(url), "{url}");
    }
    assert_eq!(fresh("url", NONE).url(), URL);
}

#[test]
fn nothing_is_recorded_or_sent_before_the_notice_and_once_a_day_after() {
    let here = fresh("notice", NONE);
    let today = day("2026-12-22");
    assert!(!here.recording());
    here.record(today, &Fact::Local);
    assert!(here.pending().is_empty());
    assert_eq!(here.take_report(today), None);
    here.notice_shown(today).unwrap();
    here.record(today, &Fact::Session(90));
    // The first report has no day yet.
    let first = here.take_report(today).unwrap();
    assert_eq!((first.report, first.install_age.as_str(), first.new_week, first.new_month), (None, "day", true, true));
    assert_eq!(here.take_report(today), None, "twice in a day");
    // The next day's tells of the 22nd, once; the week and month were counted.
    let second = here.take_report(today + 1).unwrap();
    assert_eq!(second.report.unwrap().sessions.m1to10, 1);
    assert!(!second.new_week && !second.new_month);
    assert!(here.pending().is_empty());
    assert_eq!(here.take_report(today + 1), None);
    // A clock set back is no new day.
    assert_eq!(here.take_report(today), None);
    assert_eq!(here.take_report(today + 2).unwrap().report, None);
    // 2027-01-01 is a Friday of the same week as 2026-12-31.
    here.take_report(day("2026-12-31")).unwrap();
    let new_year = here.take_report(day("2027-01-01")).unwrap();
    assert!(!new_year.new_week && new_year.new_month);
    assert_eq!(logged(&here).len(), 5);
}

/// Launches at the same moment: one of them has the day's report.
#[test]
fn launches_at_once_send_one_report() {
    let here = noticed("at-once");
    for today in day("2026-12-22")..day("2026-12-30") {
        let taken: usize = std::thread::scope(|scope| {
            let launches: Vec<_> = (0..8).map(|_| scope.spawn(|| usize::from(here.take_report(today).is_some()))).collect();
            launches.into_iter().map(|launch| launch.join().unwrap()).sum()
        });
        assert_eq!(taken, 1);
    }
    assert_eq!(logged(&here).len(), 8);
}

/// A day that cannot be marked sent, or a report that cannot be logged, is
/// not sent: the once a day and the log hold.
#[cfg(unix)]
#[test]
fn a_report_that_cannot_be_marked_or_logged_is_not_sent() {
    let here = noticed("no-log");
    fs::create_dir(here.file(LOG_FILE)).unwrap();
    assert_eq!(here.take_report(day("2026-12-22")), None);
    let here = noticed("no-mark");
    // `write_private` goes through telemetry.tmp.
    fs::create_dir(here.file("telemetry.tmp")).unwrap();
    assert_eq!(here.take_report(day("2026-12-22")), None);
    assert!(logged(&here).is_empty());
}

/// `telemetry.json` that cannot be read: the notice comes again, and the
/// day it may have marked sent stays sent.
#[test]
fn an_unreadable_state_asks_again_and_does_not_send_today() {
    let here = noticed("unreadable");
    fs::write(here.file(STATE_FILE), "").unwrap();
    assert!(!here.recording());
    here.notice_shown(today()).unwrap();
    assert!(here.recording());
    assert_eq!(here.take_report(today()), None);
    assert!(here.take_report(today() + 1).is_some());
}

/// Someone who had an earlier version, which kept no first day: the age
/// comes from the files it left, never from a time before the first release.
#[test]
fn an_upgrade_counts_from_the_files_the_earlier_version_left() {
    let here = fresh("upgrade", NONE);
    fs::create_dir_all(&here.dirs.config).unwrap();
    let at = |text: &str| UNIX_EPOCH + Duration::from_secs(day(text) as u64 * 86_400 + 60);
    for (name, time) in [("known_hosts", "2026-12-18"), ("remembered", "2026-12-21"), ("config.toml", "1970-01-02")] {
        fs::write(here.file(name), "").unwrap();
        File::options().write(true).open(here.file(name)).unwrap().set_modified(at(time)).unwrap();
    }
    assert_eq!(here.take_report(day("2027-01-12")), None, "the notice comes first for them too");
    here.notice_shown(day("2027-01-12")).unwrap();
    assert_eq!(here.state().first_day.as_deref(), Some("2026-12-18"));
    assert_eq!(here.take_report(day("2027-01-12")).unwrap().install_age, "month");
}

#[test]
fn days_older_than_a_week_are_dropped_unsent() {
    let here = noticed("old");
    here.append(day("2026-12-01"), &Fact::Cloud).unwrap();
    here.append(day("2026-12-03"), &Fact::Local).unwrap();
    assert_eq!(here.take_report(day("2026-12-13")).unwrap().report, None);
    assert!(here.pending().is_empty());
    here.append(day("2026-12-10"), &Fact::Cloud).unwrap();
    here.append(day("2026-12-11"), &Fact::Local).unwrap();
    let report = here.take_report(day("2026-12-14")).unwrap().report.unwrap();
    assert_eq!((report.day.as_str(), report.local, report.cloud), ("2026-12-11", true, false));
}

/// `zydra ssh`'s desktop is neither of the two the report tells of.
#[test]
fn a_desktop_on_ones_own_machine_is_not_named() {
    assert_eq!(Fact::opened(Desk::Local), Some(Fact::Local));
    assert_eq!(Fact::opened(Desk::Cloud), Some(Fact::Cloud));
    assert_eq!(Fact::opened(Desk::Own), None);
}

#[test]
fn terminals_and_tiers_map_to_the_lists() {
    let word = |env: &[(&str, &str)], probed| terminal_word(&*env_of(env), probed);
    assert_eq!(word(&[("TERM_PROGRAM", "tmux")], Terminal::Kitty), "kitty");
    assert_eq!(word(&[("TERM_PROGRAM", "tmux")], Terminal::Multiplexer), "tmux");
    assert_eq!(word(&[("TERM_PROGRAM", "Apple_Terminal")], Terminal::Unknown), "apple-terminal");
    assert_eq!(word(&[("TERM_PROGRAM", "vscode")], Terminal::Xterm), "vscode");
    assert_eq!(word(&[("TERM", "alacritty")], Terminal::Unknown), "alacritty");
    assert_eq!(word(&[("GNOME_TERMINAL_SCREEN", "/x")], Terminal::Vte), "gnome-terminal");
    assert_eq!(word(&[("TERM_PROGRAM", "my-term")], Terminal::Vte), "other");
    use crate::term::profile::GraphicsTier;
    for tier in [GraphicsTier::Kitty, GraphicsTier::Iterm, GraphicsTier::Sixel, GraphicsTier::Text] {
        assert!(usage::TIERS.contains(&tier.name()));
    }
}

#[test]
fn a_crash_is_a_line_of_zydras_own_source_or_nothing() {
    let place = |file: &str| crash_place(file, 7);
    for (file, expected) in [
        ("src/mux/server.rs", "src/mux/server.rs:7"),
        ("zydra-client/src/app.rs", "src/app.rs:7"),
        ("/home/me/src/zydra/zydra-proto/src/usage.rs", "src/usage.rs:7"),
        ("C:\\build\\zydra-client\\src\\app.rs", "src/app.rs:7"),
    ] {
        assert_eq!(place(file).as_deref(), Some(expected), "{file}");
    }
    for file in [
        "/home/me/.cargo/registry/src/index.crates.io-1949/tokio-1.0/src/lib.rs",
        "/build/cargo-vendor-dir/tokio-1.0/src/lib.rs",
        "/rustc/abc/library/core/src/option.rs",
        "/home/me/my-zydra-client/src/x.rs",
        "/home/me/Thing.rs",
        "src/Main.rs",
    ] {
        assert_eq!(place(file), None, "{file}");
    }
}

#[test]
fn the_log_drops_its_older_half_past_a_megabyte() {
    let here = noticed("log");
    let body = here.body(&State::default(), day("2026-12-22"));
    here.append_log(day("2026-12-01"), &body).unwrap();
    let length = fs::metadata(here.file(LOG_FILE)).unwrap().len();
    for _ in 0..LOG_LIMIT / length + 10 {
        here.append_log(day("2026-12-22"), &body).unwrap();
    }
    let size = fs::metadata(here.file(LOG_FILE)).unwrap().len();
    assert!(size <= LOG_LIMIT && size > LOG_LIMIT / 2 - 2 * length, "{size}");
    // `logged` parses every line, so none was cut.
    assert!(logged(&here).iter().all(|entry| entry["day"] == "2026-12-22"), "the oldest went first");
}

#[test]
fn the_command_writes_config_toml_and_status_shows_the_next_report() {
    let here = fresh("command", NONE);
    let today = day("2026-12-22");
    here.append(today - 1, &Fact::Local).unwrap();
    assert!(here.command(Switch::Off, today).unwrap().contains("off"));
    let config = fs::read_to_string(here.file(settings::FILE)).unwrap();
    assert!(config.lines().any(|line| line == "telemetry = false"), "{config}");
    assert!(here.pending().is_empty(), "off keeps nothing");
    let status = here.command(Switch::Status, today).unwrap();
    assert!(status.starts_with("The daily usage report: off (config.toml says so, or zydra cannot read it)\n"), "{status}");
    assert_eq!(here.take_report(today), None);

    assert_eq!(here.command(Switch::On, today).unwrap(), "The daily usage report is on.\n");
    here.record(today - 1, &Fact::Cloud);
    here.record(today - 1, &Fact::Program("tig"));
    let status = here.command(Switch::Status, today).unwrap();
    assert!(status.starts_with("The daily usage report: on\n") && status.contains("telemetry.jsonl"), "{status}");
    // Exactly what then goes.
    let shown: Usage = serde_json::from_str(&status[status.find('{').unwrap()..]).unwrap();
    assert_eq!(shown.report.as_ref().unwrap().programs, ["tig"]);
    assert_eq!(here.take_report(today), Some(shown));
    assert!(here.command(Switch::Status, today).unwrap().contains("on 2026-12-23 at the earliest"));

    let here = Telemetry { env: env_of(&[("DO_NOT_TRACK", "1")]), ..here };
    assert!(here.command(Switch::On, today).unwrap().contains("Nothing is sent all the same: DO_NOT_TRACK is set"));
    // A config.toml zydra cannot change says so, and nothing is sent.
    let here = fresh("command-broken", NONE);
    fs::create_dir_all(&here.dirs.config).unwrap();
    fs::write(here.file(settings::FILE), "layout =\n").unwrap();
    assert!(here.command(Switch::Off, today).unwrap_err().to_string().contains("not saved"));
    assert_eq!(here.off(), Some(Off::Setting));
}

/// Friday used, then a weekend in which the detached desktop's server noted
/// what kept running: the report is Friday's.
#[test]
fn a_day_nobody_opened_a_desktop_is_not_the_last_day_used() {
    let here = noticed("detached");
    let friday = day("2026-12-18");
    for fact in [Fact::Local, Fact::Program("claude"), Fact::Session(700)] {
        here.append(friday, &fact).unwrap();
    }
    here.append(friday + 1, &Fact::Program("claude")).unwrap();
    here.append(friday + 2, &Fact::Crash("src/app.rs:1".into())).unwrap();
    let report = here.take_report(friday + 3).unwrap().report.unwrap();
    assert_eq!((report.day.as_str(), report.local, report.sessions.m10to60), ("2026-12-18", true, 1));
    assert!(here.pending().is_empty());
}

/// JSON that parses with a day that does not: as unreadable.
#[test]
fn a_damaged_day_is_not_a_day_nothing_was_sent() {
    let here = noticed("damaged-day");
    fs::write(here.file(STATE_FILE), "{\"notice_shown\":true,\"last_sent_day\":\"2026-13-99\"}").unwrap();
    assert!(!here.recording());
    here.notice_shown(today()).unwrap();
    assert_eq!(here.take_report(today()), None);
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The native client's daily usage report: the body of
//! `POST https://zydra.sh/api/client/usage`. Not part of the SSH protocol;
//! it lives here so the client that builds a report and the front door
//! that counts it share one set of words.
//!
//! Every value is a word from a list below, a version, a UTC day, a small
//! count or a place in zydra's own source. [`Usage::check`] refuses
//! anything else, so a report can carry no name, path or ID. The client's
//! README ("Usage statistics") lists the same words for people to read.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// The report's format.
pub const VERSION: u32 = 1;
/// The longest body the front door reads.
pub const MAX_BODY: usize = 2048;
/// The longest `version`.
pub const MAX_VERSION: usize = 32;
/// The longest crash place (`src/<path>.rs:<line>`).
pub const MAX_CRASH: usize = 80;
/// Crash places one day's report carries at most.
pub const MAX_CRASHES: usize = 3;
/// The highest count of one session-length bucket.
pub const MAX_SESSIONS: u32 = 20;
/// How many days before its arrival a report's day may be.
pub const REPORT_DAYS_BACK: i64 = 7;

pub const OS: &[&str] = &["linux", "macos", "windows", "freebsd", "other"];
pub const ARCH: &[&str] = &["x86_64", "aarch64", "other"];
/// How the binary was installed, as the client guesses it from its own path
/// and the package databases on the machine.
pub const CHANNELS: &[&str] =
    &["script", "homebrew", "apt", "rpm", "aur", "void", "nix", "winget", "chocolatey", "msi", "appimage", "cargo", "other"];
/// Days since the client first ran on the machine: today, under 7, under
/// 30, under 90, older.
pub const INSTALL_AGES: &[&str] = &["day", "week", "month", "quarter", "older"];
pub const TIERS: &[&str] = &["kitty", "iterm", "sixel", "text"];
pub const TERMINALS: &[&str] = &[
    "kitty",
    "ghostty",
    "wezterm",
    "iterm2",
    "apple-terminal",
    "alacritty",
    "foot",
    "konsole",
    "gnome-terminal",
    "windows-terminal",
    "vscode",
    "tmux",
    "zellij",
    "rio",
    "warp",
    "other",
];
/// Recognised programs: the process name, and the word a report carries
/// for it. A process whose name is not here is not counted at all.
pub const PROGRAMS: &[(&str, &str)] = &[
    ("claude", "claude"),
    ("codex", "codex"),
    ("opencode", "opencode"),
    ("aider", "aider"),
    ("gemini", "gemini"),
    ("amp", "amp"),
    ("goose", "goose"),
    ("crush", "crush"),
    ("cursor-agent", "cursor-agent"),
    ("hermes", "hermes"),
    ("nvim", "nvim"),
    ("vim", "vim"),
    ("hx", "helix"),
    ("helix", "helix"),
    ("emacs", "emacs"),
    ("nano", "nano"),
    ("micro", "micro"),
    ("tmux", "tmux"),
    ("zellij", "zellij"),
    ("screen", "screen"),
    ("htop", "htop"),
    ("btop", "btop"),
    ("top", "top"),
    ("terminal-browser", "terminal-browser"),
    ("tode", "tode"),
    ("lazygit", "lazygit"),
    ("lazydocker", "lazydocker"),
    ("gitui", "gitui"),
    ("tig", "tig"),
    ("docker", "docker"),
    ("podman", "podman"),
    ("k9s", "k9s"),
    ("kubectl", "kubectl"),
    ("ssh", "ssh"),
    ("mosh", "mosh"),
];
/// Interpreters whose script's name is looked up in [`PROGRAMS`] instead
/// of their own (aider runs as `python3 .../aider`).
pub const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3", "ruby", "perl"];

/// The word a report carries for a process called `name`, if it is a
/// recognised program.
pub fn program_word(name: &str) -> Option<&'static str> {
    PROGRAMS.iter().find(|(process, _)| *process == name).map(|(_, word)| *word)
}

/// Whether `name` is an interpreter (`python3.12` counts as `python3`).
pub fn is_interpreter(name: &str) -> bool {
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    INTERPRETERS.iter().any(|interpreter| *interpreter == name || *interpreter == base)
}

/// The body of one daily report.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    /// [`VERSION`].
    pub v: u32,
    /// The client's version (`CARGO_PKG_VERSION`).
    pub version: String,
    pub os: String,
    pub arch: String,
    pub channel: String,
    pub install_age: String,
    /// The first report of this ISO week (UTC) from this install.
    pub new_week: bool,
    /// The first report of this calendar month (UTC) from this install.
    pub new_month: bool,
    /// The last earlier day zydra ran on and did not report yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<DayReport>,
}

/// What happened on one earlier day.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DayReport {
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    /// A local desktop was opened.
    pub local: bool,
    /// The cloud desktop was opened.
    pub cloud: bool,
    pub sessions: Sessions,
    #[serde(default)]
    pub tiers: Vec<String>,
    #[serde(default)]
    pub terminals: Vec<String>,
    /// Words of [`PROGRAMS`].
    #[serde(default)]
    pub programs: Vec<String>,
    /// `src/<path>.rs:<line>`.
    #[serde(default)]
    pub crashes: Vec<String>,
}

/// How many times the client was open, by how long, each at most
/// [`MAX_SESSIONS`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sessions {
    /// Under a minute.
    #[serde(default)]
    pub lt1m: u32,
    #[serde(default, rename = "1to10m")]
    pub m1to10: u32,
    #[serde(default, rename = "10to60m")]
    pub m10to60: u32,
    #[serde(default, rename = "1to4h")]
    pub h1to4: u32,
    #[serde(default)]
    pub gt4h: u32,
}

/// The session-length buckets as a report names them, shortest first.
pub const SESSION_BUCKETS: [&str; 5] = ["lt1m", "1to10m", "10to60m", "1to4h", "gt4h"];

impl Sessions {
    /// Adds one session of `seconds`, up to [`MAX_SESSIONS`] per bucket.
    pub fn add(&mut self, seconds: u64) {
        let bucket = match seconds {
            0..60 => &mut self.lt1m,
            60..600 => &mut self.m1to10,
            600..3600 => &mut self.m10to60,
            3600..14_400 => &mut self.h1to4,
            _ => &mut self.gt4h,
        };
        *bucket = (*bucket + 1).min(MAX_SESSIONS);
    }

    /// The counts in [`SESSION_BUCKETS`] order.
    pub fn counts(&self) -> [u32; 5] {
        [self.lt1m, self.m1to10, self.m10to60, self.h1to4, self.gt4h]
    }
}

/// The install-age word for `days` since the first run.
pub fn install_age(days: i64) -> &'static str {
    match days {
        i64::MIN..1 => "day",
        1..7 => "week",
        7..30 => "month",
        30..90 => "quarter",
        _ => "older",
    }
}

impl Usage {
    /// Whether every value is one a client may send: known words, a
    /// version, a day, small counts, places in zydra's source. The day's
    /// distance from today is the receiver's check ([`REPORT_DAYS_BACK`]).
    pub fn check(&self) -> Result<(), &'static str> {
        if self.v != VERSION {
            return Err("v");
        }
        if !version(&self.version) {
            return Err("version");
        }
        word(OS, &self.os, "os")?;
        word(ARCH, &self.arch, "arch")?;
        word(CHANNELS, &self.channel, "channel")?;
        word(INSTALL_AGES, &self.install_age, "install_age")?;
        let Some(report) = &self.report else { return Ok(()) };
        if parse_day(&report.day).is_none() {
            return Err("day");
        }
        if report.sessions.counts().iter().any(|count| *count > MAX_SESSIONS) {
            return Err("sessions");
        }
        words(TIERS, &report.tiers, "tiers")?;
        words(TERMINALS, &report.terminals, "terminals")?;
        if !distinct(&report.programs) || report.programs.iter().any(|name| !PROGRAMS.iter().any(|(_, word)| word == name)) {
            return Err("programs");
        }
        if report.crashes.len() > MAX_CRASHES || !distinct(&report.crashes) || !report.crashes.iter().all(|place| crash_place(place)) {
            return Err("crashes");
        }
        Ok(())
    }
}

fn word(list: &[&str], value: &str, what: &'static str) -> Result<(), &'static str> {
    if list.contains(&value) { Ok(()) } else { Err(what) }
}

fn words(list: &[&str], values: &[String], what: &'static str) -> Result<(), &'static str> {
    if distinct(values) && values.iter().all(|value| list.contains(&value.as_str())) { Ok(()) } else { Err(what) }
}

fn distinct(values: &[String]) -> bool {
    values.iter().enumerate().all(|(index, value)| !values[..index].contains(value))
}

/// `MAJOR.MINOR.PATCH`, with an optional `-pre` of letters, digits and dots.
pub fn version(text: &str) -> bool {
    if text.is_empty() || text.len() > MAX_VERSION {
        return false;
    }
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let numbers = core.split('.').filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())).count();
    numbers == 3
        && core.split('.').count() == 3
        && pre.is_none_or(|pre| !pre.is_empty() && pre.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'.'))
}

/// `src/<path>.rs:<line>`: lower-case letters, digits, `_`, `-` and `/`
/// in the path, no `..`.
pub fn crash_place(text: &str) -> bool {
    let Some((path, line)) = text.rsplit_once(':') else { return false };
    text.len() <= MAX_CRASH
        && path.starts_with("src/")
        && path.ends_with(".rs")
        && !path.contains("..")
        && path[..path.len() - 3].bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'/'))
        && !line.is_empty()
        && line.len() <= 6
        && line.bytes().all(|byte| byte.is_ascii_digit())
}

/// The days since 1970-01-01 of a `YYYY-MM-DD` date.
pub fn parse_day(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: core::ops::Range<usize>| -> Option<i64> {
        let part = &text[range];
        part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse().ok()).flatten()
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// `YYYY-MM-DD` of the day `days` after 1970-01-01.
pub fn format_day(days: i64) -> String {
    let (year, month, day) = civil_from_days(days);
    alloc::format!("{year:04}-{month:02}-{day:02}")
}

/// The year, month and day of `days` since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The ISO week of `days` since 1970-01-01, as a number that changes each
/// Monday (UTC): `new_week` compares two of them.
pub fn week_of(days: i64) -> i64 {
    // 1970-01-01 was a Thursday; Monday 1969-12-29 is day -3.
    (days + 3).div_euclid(7)
}

/// The calendar month of `days`, as a number that changes on each 1st.
pub fn month_of(days: i64) -> i64 {
    let (year, month, _) = civil_from_days(days);
    year * 12 + month - 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn usage() -> Usage {
        Usage {
            v: VERSION,
            version: "0.1.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            channel: "homebrew".into(),
            install_age: "month".into(),
            new_week: true,
            new_month: false,
            report: Some(DayReport {
                day: "2026-12-12".into(),
                local: true,
                cloud: false,
                sessions: Sessions { m1to10: 2, ..Sessions::default() },
                tiers: vec!["kitty".into()],
                terminals: vec!["ghostty".into()],
                programs: vec!["claude".into(), "helix".into()],
                crashes: vec!["src/mux/server.rs:412".into()],
            }),
        }
    }

    #[test]
    fn a_report_of_known_words_passes() {
        assert_eq!(usage().check(), Ok(()));
        assert_eq!(Usage { report: None, ..usage() }.check(), Ok(()));
    }

    #[test]
    fn anything_off_the_lists_is_refused() {
        let with = |change: fn(&mut Usage)| {
            let mut usage = usage();
            change(&mut usage);
            usage.check()
        };
        assert_eq!(with(|u| u.v = 2), Err("v"));
        assert_eq!(with(|u| u.os = "plan9".into()), Err("os"));
        assert_eq!(with(|u| u.channel = "/usr/local/bin".into()), Err("channel"));
        assert_eq!(with(|u| u.version = "laptop.local".into()), Err("version"));
        assert_eq!(with(|u| u.report.as_mut().unwrap().day = "2026-02-30".into()), Err("day"));
        assert_eq!(with(|u| u.report.as_mut().unwrap().programs.push("my-secret-tool".into())), Err("programs"));
        assert_eq!(with(|u| u.report.as_mut().unwrap().programs.push("hx".into())), Err("programs"), "process names are not words");
        assert_eq!(with(|u| u.report.as_mut().unwrap().programs.push("claude".into())), Err("programs"), "twice");
        assert_eq!(with(|u| u.report.as_mut().unwrap().terminals.push("my-host".into())), Err("terminals"));
        assert_eq!(with(|u| u.report.as_mut().unwrap().crashes[0] = "/home/me/src/x.rs:1".into()), Err("crashes"));
        assert_eq!(with(|u| u.report.as_mut().unwrap().crashes[0] = "src/../../etc/passwd.rs:1".into()), Err("crashes"));
        assert_eq!(with(|u| u.report.as_mut().unwrap().sessions.gt4h = 21), Err("sessions"));
    }

    #[test]
    fn versions_and_crash_places() {
        for good in ["0.1.0", "1.16.3", "0.2.0-rc.1"] {
            assert!(version(good), "{good}");
        }
        for bad in ["", "1.2", "1.2.3.4", "1.2.x", "1.2.3-", "1.2.3-a b", "v1.2.3"] {
            assert!(!version(bad), "{bad}");
        }
        assert!(crash_place("src/main.rs:12"));
        assert!(!crash_place("src/Main.rs:12"));
        assert!(!crash_place("src/main.rs"));
        assert!(!crash_place("lib/main.rs:1"));
    }

    #[test]
    fn days_round_trip() {
        assert_eq!(parse_day("1970-01-01"), Some(0));
        assert_eq!(parse_day("2026-12-13"), Some(20_800));
        assert_eq!(format_day(20_800), "2026-12-13");
        for days in [-1000, 0, 59, 11_016, 20_800, 40_000] {
            assert_eq!(parse_day(&format_day(days)), Some(days));
        }
        assert_eq!(parse_day("2024-02-29"), Some(19_782));
        assert_eq!(parse_day("2023-02-29"), None);
        assert_eq!(parse_day("2026-1-01"), None);
    }

    #[test]
    fn weeks_start_on_monday_and_months_on_the_first() {
        // 2026-12-13 is a Sunday, 2026-12-14 a Monday.
        let sunday = parse_day("2026-12-13").unwrap();
        assert_eq!(week_of(sunday), week_of(sunday - 6));
        assert_ne!(week_of(sunday), week_of(sunday + 1));
        assert_eq!(month_of(parse_day("2026-12-31").unwrap()), month_of(parse_day("2026-12-01").unwrap()));
        assert_ne!(month_of(parse_day("2027-01-01").unwrap()), month_of(parse_day("2026-12-31").unwrap()));
    }

    #[test]
    fn sessions_buckets_and_caps() {
        let mut sessions = Sessions::default();
        for seconds in [0, 59, 60, 599, 600, 3599, 3600, 14_399, 14_400] {
            sessions.add(seconds);
        }
        assert_eq!(sessions.counts(), [2, 2, 2, 2, 1]);
        for _ in 0..50 {
            sessions.add(5);
        }
        assert_eq!(sessions.lt1m, MAX_SESSIONS);
    }

    #[test]
    fn programs_and_interpreters() {
        assert_eq!(program_word("hx"), Some("helix"));
        assert_eq!(program_word("bash"), None);
        assert!(is_interpreter("python3.12"));
        assert!(is_interpreter("node"));
        assert!(!is_interpreter("nvim"));
        assert_eq!(install_age(0), "day");
        assert_eq!(install_age(6), "week");
        assert_eq!(install_age(400), "older");
    }
}

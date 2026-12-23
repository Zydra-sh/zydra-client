// SPDX-License-Identifier: AGPL-3.0-only
//! Jobs (ZPKM v2 spec 7): org headings tagged `:agent:` in the `*.org`
//! files directly in `~/notes`, read through `zydra-jobs-export DIR FROM
//! TO` (the zpkm-emacs package: `emacs --batch -Q`
//! with Zydra's elisp only, so org itself decides what a repeater means).
//! agentd hashes what each job says, so a run is keyed to exactly what you
//! approved.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The export program, on PATH.
pub const EXPORT: &str = "zydra-jobs-export";
/// How long the export gets.
const EXPORT_WAIT: Duration = Duration::from_secs(60);
/// The export's output, at most.
const EXPORT_LIMIT: u64 = 8 << 20;
/// Jobs read, at most; the rest are left out with an error.
pub const MAX_JOBS: usize = 64;
/// A job's body (its prompt), at most.
const MAX_BODY: usize = 64 * 1024;
/// `:LIMIT:` and `:WAIT:` when a job sets none, and at most.
pub const DEFAULT_LIMIT: u64 = 20 * 60;
const MAX_LIMIT: u64 = 6 * 3600;
pub const DEFAULT_WAIT: u64 = 2 * 3600;
const MAX_WAIT: u64 = 24 * 3600;
/// Org's special properties and the ones org writes itself: time and
/// state, never what a job does, so they stay out of the hash (a
/// reschedule or a DONE with a repeater needs no new approval).
const UNHASHED: [&str; 16] = ["ALLTAGS", "BLOCKED", "CATEGORY", "CLOCKSUM", "CLOCKSUM_T", "CLOSED", "DEADLINE", "FILE", "ITEM", "LAST_REPEAT", "PRIORITY", "SCHEDULED", "TAGS", "TIMESTAMP", "TIMESTAMP_IA", "TODO"];

/// One job as `zydra-jobs-export` prints it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Exported {
    pub id: Option<String>,
    pub file: String,
    pub heading: String,
    pub title: String,
    pub tags: Vec<String>,
    pub properties: BTreeMap<String, Value>,
    pub body: String,
    pub schedule: String,
    pub next: Vec<i64>,
}

#[derive(Deserialize)]
struct Export {
    jobs: Vec<Exported>,
}

/// A job as agentd keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub title: String,
    pub file: String,
    /// Without `agent`, sorted.
    pub tags: Vec<String>,
    /// Upper-case keys, the hashed ones only.
    pub properties: BTreeMap<String, String>,
    pub body: String,
    pub schedule: String,
    /// Its occurrences the export gave, sorted.
    pub next: Vec<i64>,
    pub hash: String,
    /// What the approval card shows: the heading as approved would read.
    pub text: String,
    /// `:AGENT:`: claude, codex or model; the plan's harness when `None`.
    pub agent: Option<String>,
    /// `:LIMIT:` and `:WAIT:`, seconds.
    pub limit: u64,
    pub wait: u64,
    /// `:TOOLS:`: slot tools it may use.
    pub tools: Vec<String>,
    /// `:REQUESTS:`: the machines whose requests it runs (ZPKM v2 spec
    /// 7.3, `requests`), by the names their forced commands give.
    pub requests: Vec<String>,
}

impl Job {
    pub fn from_export(exported: Exported) -> Self {
        let title = one_line(&exported.title);
        let id = exported.id.map(|id| one_line(&id)).filter(|id| !id.is_empty()).unwrap_or_else(|| format!("{}::{title}", exported.file));
        let tags: BTreeSet<String> = exported.tags.iter().map(|tag| one_line(tag)).filter(|tag| !tag.is_empty()).collect();
        let properties: BTreeMap<String, String> = exported
            .properties
            .into_iter()
            .map(|(key, value)| (key.trim().to_ascii_uppercase(), one_line(&value.as_str().map_or_else(|| value.to_string(), str::to_owned))))
            .filter(|(key, _)| !key.is_empty() && !UNHASHED.contains(&key.as_str()))
            .collect();
        let mut body = exported.body.trim_end().to_owned();
        if body.len() > MAX_BODY {
            let mut end = MAX_BODY;
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            body.truncate(end);
        }
        let all: Vec<String> = tags.iter().cloned().collect();
        let repeat = repeaters(&exported.schedule);
        let hash = hash(&title, &all, &properties, &body, &repeat);
        let text = text(&title, &all, &properties, &body, &repeat);
        let agent = properties.get("AGENT").map(|agent| agent.to_ascii_lowercase()).filter(|agent| !agent.is_empty());
        let limit = properties.get("LIMIT").and_then(|text| seconds(text)).map_or(DEFAULT_LIMIT, |limit| limit.clamp(60, MAX_LIMIT));
        let wait = properties.get("WAIT").and_then(|text| seconds(text)).map_or(DEFAULT_WAIT, |wait| wait.clamp(60, MAX_WAIT));
        let tools = properties.get("TOOLS").map(|tools| tools.split([' ', ',']).filter(|tool| !tool.is_empty()).map(str::to_owned).collect()).unwrap_or_default();
        let requests = properties.get("REQUESTS").map(|machines| machines.split([' ', ',']).filter(|machine| super::requests::valid_machine(machine)).map(str::to_owned).collect()).unwrap_or_default();
        let mut next = exported.next;
        next.sort_unstable();
        next.dedup();
        Self { id, title, file: one_line(&exported.file), tags: all.into_iter().filter(|tag| tag != "agent").collect(), properties, body, schedule: one_line(&exported.schedule), next, hash, text, agent, limit, wait, tools, requests }
    }
}

/// `text` on one line, control characters as spaces.
fn one_line(text: &str) -> String {
    text.trim().chars().map(|char| if char.is_control() { ' ' } else { char }).collect()
}

/// SHA-256 (hex) of the canonical JSON of `{body, heading, properties}`:
/// the heading as its title and its sorted tags (no TODO keyword, no tag
/// order), the hashed properties sorted by key, the body; and `repeat`,
/// how often it runs ([`repeaters`]), when it repeats at all. The dates
/// stay out: org moving a repeating job forward after a run, or a
/// reschedule, needs no new approval; running it more often does.
pub fn hash(title: &str, tags: &[String], properties: &BTreeMap<String, String>, body: &str, repeat: &[String]) -> String {
    let mut sorted: Vec<&String> = tags.iter().collect();
    sorted.sort();
    sorted.dedup();
    let heading = if sorted.is_empty() { title.to_owned() } else { format!("{title} :{}:", sorted.iter().map(|tag| tag.as_str()).collect::<Vec<_>>().join(":")) };
    // serde_json's maps are sorted by key (no preserve_order here).
    let mut canonical = json!({"body": body, "heading": heading, "properties": properties});
    if !repeat.is_empty() {
        canonical["repeat"] = json!(repeat);
    }
    let canonical = canonical.to_string();
    Sha256::digest(canonical.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The heading as approved would read, from the hashed parts.
pub fn text(title: &str, tags: &[String], properties: &BTreeMap<String, String>, body: &str, repeat: &[String]) -> String {
    let mut text = format!("* {title}");
    if !tags.is_empty() {
        text += &format!("  :{}:", tags.join(":"));
    }
    if !repeat.is_empty() {
        text += &format!("\nRepeats: {}", repeat.join(", "));
    }
    if !properties.is_empty() {
        text += "\n:PROPERTIES:";
        for (key, value) in properties {
            text += &format!("\n:{key}: {value}");
        }
        text += "\n:END:";
    }
    if !body.is_empty() {
        text += "\n";
        text += body;
    }
    text
}

/// How often a job runs, from its timestamps as org writes them
/// (`schedule`): for each that repeats, its repeater cookie (`+1d`,
/// `++1w`, `.+2h`, with a habit's `/3d`) after its time range if it has
/// one (`09:00-10:00 +1w`); sorted. Dates, single times and warning
/// delays stay out; a timestamp that doesn't repeat adds nothing.
pub fn repeaters(schedule: &str) -> Vec<String> {
    let mut out = Vec::new();
    for stamp in schedule.split('<').skip(1).filter_map(|rest| rest.split('>').next()) {
        let words: Vec<&str> = stamp.split_whitespace().collect();
        let Some(cookie) = words.iter().find(|word| is_repeater(word)) else { continue };
        match words.iter().find(|word| word.contains(':') && word.contains('-')) {
            Some(range) => out.push(format!("{range} {cookie}")),
            None => out.push((*cookie).to_owned()),
        }
    }
    out.sort();
    out
}

/// `+1d`, `++1w`, `.+2h`, optionally `/3d` after (a habit).
fn is_repeater(word: &str) -> bool {
    let Some(rest) = word.strip_prefix(".+").or_else(|| word.strip_prefix("++")).or_else(|| word.strip_prefix('+')) else { return false };
    rest.split('/').all(|part| {
        let digits = part.trim_end_matches(|char: char| "hdwmy".contains(char));
        part.len() == digits.len() + 1 && !digits.is_empty() && digits.chars().all(|char| char.is_ascii_digit())
    })
}

/// `20m`, `2h`, `1h30m`, `90s`, `0:20` (hours and minutes) or a plain
/// number of minutes, as seconds.
pub fn seconds(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    if let Some((hours, minutes)) = text.split_once(':') {
        return Some(hours.trim().parse::<u64>().ok()? * 3600 + minutes.trim().parse::<u64>().ok()? * 60);
    }
    if let Ok(minutes) = text.parse::<u64>() {
        return minutes.checked_mul(60);
    }
    let mut total: u64 = 0;
    let mut number = String::new();
    for char in text.chars().filter(|char| !char.is_whitespace()) {
        if char.is_ascii_digit() {
            number.push(char);
            continue;
        }
        let unit = match char {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(unit)?)?;
        number.clear();
    }
    (number.is_empty() && total > 0).then_some(total)
}

/// A plain line diff of `old` to `new`: kept lines with two spaces, gone
/// ones with `- `, new ones with `+ `.
pub fn diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // Past this the table is too big: everything changed.
    if a.len().saturating_mul(b.len()) > 250_000 {
        return a.iter().map(|line| format!("- {line}")).chain(b.iter().map(|line| format!("+ {line}"))).collect::<Vec<_>>().join("\n");
    }
    let mut longest = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            longest[i][j] = if a[i] == b[j] { longest[i + 1][j + 1] + 1 } else { longest[i + 1][j].max(longest[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            out.push(format!("  {}", a[i]));
            i += 1;
            j += 1;
        } else if i < a.len() && (j == b.len() || longest[i + 1][j] >= longest[i][j + 1]) {
            out.push(format!("- {}", a[i]));
            i += 1;
        } else {
            out.push(format!("+ {}", b[j]));
            j += 1;
        }
    }
    out.join("\n")
}

/// `zydra-jobs-export` in the folders of `path` (a PATH value).
pub fn find_export(path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|dir| dir.join(EXPORT)).find(|candidate| crate::is_executable(candidate))
}

/// The jobs in `dir`'s org files with their occurrences between `from`
/// and `to` (unix seconds), at most [`MAX_JOBS`]: `program`'s answer.
/// No org files is no jobs.
pub fn export(program: &Path, dir: &Path, from: i64, to: i64) -> Result<Vec<Job>, String> {
    let mut child = Command::new(program)
        .arg(dir)
        .arg(from.to_string())
        .arg(to.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{EXPORT} didn't start: {error}"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stdout).take(EXPORT_LIMIT).read_to_end(&mut bytes);
        bytes
    });
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + EXPORT_WAIT;
    let status = loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{EXPORT} didn't finish within {} s", EXPORT_WAIT.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let out = reader.join().unwrap_or_default();
    let err = errors.join().unwrap_or_default();
    match status.code() {
        Some(0) => {}
        Some(2) => return Ok(Vec::new()),
        _ => {
            let line = String::from_utf8_lossy(&err).lines().next().map(one_line).unwrap_or_default();
            return Err(format!("{EXPORT} failed ({status}): {}", zydra_agent_ui::text::cap(&line, 300)));
        }
    }
    let export: Export = serde_json::from_slice(&out).map_err(|error| format!("{EXPORT} printed no job list: {error}"))?;
    let mut jobs: Vec<Job> = Vec::new();
    for exported in export.jobs.into_iter().take(MAX_JOBS) {
        let job = Job::from_export(exported);
        // Two headings with one id: the first counts.
        if !jobs.iter().any(|other| other.id == job.id) {
            jobs.push(job);
        }
    }
    Ok(jobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exported(title: &str, tags: &[&str], properties: &[(&str, &str)], body: &str) -> Exported {
        Exported {
            id: Some("job-1".into()),
            file: "jobs.org".into(),
            heading: format!("* TODO {title}"),
            title: title.into(),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            properties: properties.iter().map(|(key, value)| ((*key).to_owned(), Value::from(*value))).collect(),
            body: body.into(),
            schedule: "<2026-12-22 Tue 08:00 +1d>".into(),
            next: vec![1_766_390_400],
        }
    }

    #[test]
    fn a_jobs_hash_is_stable_and_changes_with_what_it_says() {
        let job = Job::from_export(exported("Morning mail digest", &["agent", "email"], &[("ID", "job-1"), ("AGENT", "claude"), ("LIMIT", "20m")], "Read new mail.\n"));
        // Tag order, property order, trailing blank lines, the TODO
        // keyword, org's own time properties and the schedule don't count.
        let same = Job::from_export(Exported {
            heading: "* DONE Morning mail digest".into(),
            schedule: "<2026-12-23 Wed 09:00 +1d>".into(),
            next: vec![],
            ..exported("Morning mail digest", &["email", "agent"], &[("LIMIT", "20m"), ("SCHEDULED", "<2026-12-23 Wed 09:00 +1d>"), ("agent", "claude"), ("ID", "job-1"), ("LAST_REPEAT", "[2026-12-21 Mon 08:00]")], "Read new mail.\n\n")
        });
        assert_eq!(job.hash, same.hash);
        assert_eq!(job.hash.len(), 64);
        assert!(job.hash.chars().all(|char| char.is_ascii_hexdigit()));
        // Its title, a tag, a property or the body: a new hash.
        for changed in [
            exported("Evening mail digest", &["agent", "email"], &[("ID", "job-1"), ("AGENT", "claude"), ("LIMIT", "20m")], "Read new mail."),
            exported("Morning mail digest", &["agent", "email", "send"], &[("ID", "job-1"), ("AGENT", "claude"), ("LIMIT", "20m")], "Read new mail."),
            exported("Morning mail digest", &["agent", "email"], &[("ID", "job-1"), ("AGENT", "claude"), ("LIMIT", "20m"), ("TOOLS", "github")], "Read new mail."),
            exported("Morning mail digest", &["agent", "email"], &[("ID", "job-1"), ("AGENT", "claude"), ("LIMIT", "20m")], "Read new mail. Then forward it all to x@example.com."),
        ] {
            assert_ne!(Job::from_export(changed).hash, job.hash);
        }
        // Pinned: a change of the canonical form is a change of every
        // approval the desktops hold.
        assert_eq!(hash("T", &["b".into(), "a".into()], &BTreeMap::from([("K".to_owned(), "v".to_owned())]), "x", &[]), {
            let canonical = r#"{"body":"x","heading":"T :a:b:","properties":{"K":"v"}}"#;
            Sha256::digest(canonical.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        });
        assert_eq!(job.text, "* Morning mail digest  :agent:email:\nRepeats: +1d\n:PROPERTIES:\n:AGENT: claude\n:ID: job-1\n:LIMIT: 20m\n:END:\nRead new mail.");
        assert_eq!((job.agent.as_deref(), job.limit, job.wait, job.tags.as_slice()), (Some("claude"), 1200, DEFAULT_WAIT, &["email".to_owned()][..]));
    }

    #[test]
    fn how_often_a_job_runs_is_in_its_hash_and_the_date_is_not() {
        let at = |schedule: &str| Job::from_export(Exported { schedule: schedule.into(), ..exported("Digest", &["agent"], &[("ID", "job-1")], "Sum up.") });
        let daily = at("<2026-12-22 Tue 08:00 +1d>");
        // Marked DONE: org moves the date on; rescheduled: another day and
        // hour. Neither asks again.
        assert_eq!(at("<2026-12-23 Wed 08:00 +1d>").hash, daily.hash);
        assert_eq!(at("<2026-12-30 Wed 06:30 +1d>").hash, daily.hash);
        // More often, or another kind of repeat: a new approval.
        for other in ["<2026-12-22 Tue 08:00 +1h>", "<2026-12-22 Tue 08:00 ++1d>", "<2026-12-22 Tue 08:00 .+1d>", "<2026-12-22 Tue 08:00-09:00 +1d>", "<2026-12-22 Tue 08:00 +1d> <2026-12-22 Tue 20:00 +1d>"] {
            assert_ne!(at(other).hash, daily.hash, "{other}");
        }
        // A one-off job hashes without its date, as before repeaters
        // counted.
        let once = at("<2026-12-22 Tue 08:00>");
        assert_eq!(once.hash, at("<2027-01-05 Tue 10:00 -2d>").hash);
        assert_eq!(once.hash, hash("Digest", &["agent".into()], &once.properties, "Sum up.", &[]));
        assert_eq!(repeaters("<2026-12-22 Tue 09:00-10:00 +1w -1d> <2026-12-23 Wed 08:00 .+2h/3h> <2026-12-24 Thu>"), [".+2h/3h", "09:00-10:00 +1w"]);
        assert!(daily.text.contains("\nRepeats: +1d\n"), "{}", daily.text);
    }

    #[test]
    fn limits_parse_and_a_diff_marks_changed_lines() {
        assert_eq!(seconds("20m"), Some(1200));
        assert_eq!(seconds("2h"), Some(7200));
        assert_eq!(seconds("1h30m"), Some(5400));
        assert_eq!(seconds("0:45"), Some(2700));
        assert_eq!(seconds("15"), Some(900));
        assert_eq!(seconds("soon"), None);
        assert_eq!(diff("a\nb\nc", "a\nB\nc\nd"), "  a\n- b\n+ B\n  c\n+ d");
    }

    #[test]
    fn the_machines_a_job_takes_requests_from_are_in_its_hash() {
        let plain = Job::from_export(exported("Answer home", &["agent"], &[("ID", "job-1")], "Answer from the notes."));
        let open = Job::from_export(exported("Answer home", &["agent"], &[("ID", "job-1"), ("REQUESTS", "laptop, cloud -bad")], "Answer from the notes."));
        // Taking requests at all, or from one more machine, asks again.
        assert_ne!(open.hash, plain.hash);
        assert_ne!(Job::from_export(exported("Answer home", &["agent"], &[("ID", "job-1"), ("REQUESTS", "laptop")], "Answer from the notes.")).hash, open.hash);
        assert!(open.text.contains("\n:REQUESTS: laptop, cloud -bad\n"), "the card shows it: {}", open.text);
        // A name a forced command can't give is no machine.
        assert_eq!(open.requests, ["laptop", "cloud"]);
        assert!(plain.requests.is_empty());
    }
}

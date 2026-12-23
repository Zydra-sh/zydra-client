// SPDX-License-Identifier: AGPL-3.0-only
//! The feed (ZPKM v2 spec 7, v1 6.3): each run of a job writes one Denote
//! note in `~/notes`, `YYYYMMDDTHHMMSS--<job-slug>__feed_<tags>.org`:
//! Denote's front matter, a property drawer (job, agent, status, session,
//! started, ended), the run's final answer, then a folded `* Run log` with
//! the tool calls, one line each. It goes through the desktop's Emacs when
//! it answers, else straight to a new file (`notes::Notes::create`), which
//! never replaces one.
//!
//! The answer is the agent's text: it sits in a Markdown source block with
//! org's comma escapes, so no line of it becomes a heading, a keyword or a
//! drawer of the note.

use super::notes::{self, Notes};

/// What a run's note says.
pub struct Ended<'a> {
    pub job: &'a str,
    pub title: &'a str,
    /// The job's tags, `agent` left out.
    pub tags: &'a [String],
    pub agent: &'a str,
    pub state: &'a str,
    pub session: &'a str,
    /// Unix seconds.
    pub started: i64,
    pub ended: i64,
    pub answer: &'a str,
    /// One line per tool call.
    pub log: &'a [String],
}

/// The note's tags: `feed`, then the job's.
pub fn tags(job: &[String]) -> Vec<String> {
    let mut tags = vec!["feed".to_owned()];
    for tag in job.iter().map(|tag| notes::tag(tag)) {
        if !tag.is_empty() && tag != "agent" && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// One line for a drawer value or a log entry.
fn line(text: &str) -> String {
    zydra_agent_ui::text::cap(&text.chars().map(|char| if char.is_control() { ' ' } else { char }).collect::<String>(), 500).trim().to_owned()
}

/// `text` safe inside an org block: lines that would start a heading or a
/// `#+` keyword get org's comma.
pub(crate) fn escaped(text: &str) -> String {
    text.lines()
        .map(|line| {
            let start = line.trim_start().trim_start_matches(',');
            if start.starts_with('*') || start.starts_with("#+") { format!(",{line}") } else { line.to_owned() }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The note's text after the front matter.
pub fn body(ended: &Ended) -> String {
    let (_, started) = notes::identifier(ended.started);
    let (_, finished) = notes::identifier(ended.ended);
    let mut text = String::from(":PROPERTIES:\n");
    for (key, value) in [("JOB", ended.job), ("AGENT", ended.agent), ("STATUS", ended.state), ("SESSION", ended.session), ("STARTED", &started), ("ENDED", &finished)] {
        text += &format!(":{key}: {}\n", line(value));
    }
    text += ":END:\n\n";
    if ended.answer.trim().is_empty() {
        text += "No answer.\n";
    } else {
        text += &format!("#+begin_src markdown\n{}\n#+end_src\n", escaped(ended.answer.trim_end()));
    }
    text += "\n* Run log\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n";
    if ended.log.is_empty() {
        text += "No tool calls.\n";
    }
    for entry in ended.log {
        // A list item: nothing after its dash starts a heading.
        text += &format!("- {}\n", line(entry));
    }
    text
}

/// Writes run `ended`'s note: its file name.
pub fn write(notes: &Notes, ended: &Ended) -> Result<String, String> {
    let made = notes.create(ended.title, &tags(ended.tags), &body(ended))?;
    made["file"].as_str().map(str::to_owned).ok_or_else(|| "the note was made without a file name".to_owned())
}

/// The Feed tab's line for a run: the answer's first line, else why it
/// ended.
pub fn summary(answer: &str, state: &str) -> String {
    let first = answer.lines().map(str::trim).find(|line| !line.is_empty()).map(line);
    match (first, state) {
        (Some(first), _) => zydra_agent_ui::text::cap(&first, 200).to_owned(),
        (None, "limit") => "Stopped: it ran past its time limit.".into(),
        (None, "rejected") => "Stopped: a permission request was refused or waited out.".into(),
        (None, "failed") => "It ended without an answer.".into(),
        (None, _) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runs_note_has_a_denote_name_a_drawer_and_a_folded_log() {
        let dir = std::env::temp_dir().join(format!("zydra-feed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tags = vec!["email".to_owned(), "Agent".to_owned(), "e-mail".to_owned()];
        let log = vec!["\u{2713} Read inbox (read)".to_owned(), "* Fake heading\n:PROPERTIES:".to_owned()];
        let answer = "Two mails need you.\n* TODO injected heading :agent:\n#+begin_src sh\nrm -rf ~\n#+end_src";
        let ended = Ended { job: "job-1", title: "Morning mail digest", tags: &tags, agent: "Claude Code", state: "done", session: "s1", started: 1_766_390_400, ended: 1_766_390_460, answer, log: &log };
        let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let file = write(&Notes::plain(dir.clone()), &ended).unwrap();
        let name = notes::Name::parse(&file).expect("a Denote name");
        assert_eq!((name.title.as_deref(), name.tags.as_slice(), name.extension.as_str()), (Some("morning-mail-digest"), &["feed".to_owned(), "email".to_owned()][..], "org"));
        assert!(name.id >= notes::identifier(before).0, "named when written: {file}");
        assert!(file.ends_with("--morning-mail-digest__feed_email.org"), "{file}");
        let text = std::fs::read_to_string(dir.join(&file)).unwrap();
        let (_, started) = notes::identifier(1_766_390_400);
        let (_, finished) = notes::identifier(1_766_390_460);
        let drawer = format!(":PROPERTIES:\n:JOB: job-1\n:AGENT: Claude Code\n:STATUS: done\n:SESSION: s1\n:STARTED: {started}\n:ENDED: {finished}\n:END:\n");
        assert!(text.starts_with("#+title:      Morning mail digest\n"), "{text}");
        assert!(text.contains(&drawer), "{text}");
        // The answer is data: nothing in it is a heading or a block of
        // the note, and the log is one line per call.
        assert!(text.contains("#+begin_src markdown\nTwo mails need you.\n,* TODO injected heading :agent:\n,#+begin_src sh\nrm -rf ~\n,#+end_src\n#+end_src\n"), "{text}");
        assert!(text.contains("\n* Run log\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n- \u{2713} Read inbox (read)\n- * Fake heading :PROPERTIES:\n"), "{text}");
        assert_eq!(text.lines().filter(|line| line.starts_with('*')).count(), 1, "{text}");
        // A second run in the same second gets its own file.
        let again = write(&Notes::plain(dir.clone()), &ended).unwrap();
        assert_ne!(again, file);
        assert_eq!(summary(answer, "done"), "Two mails need you.");
        assert_eq!(summary("", "limit"), "Stopped: it ran past its time limit.");
        let _ = std::fs::remove_dir_all(dir);
    }
}

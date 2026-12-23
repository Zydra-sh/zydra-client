// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;
use crate::jobs::Exported;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zydra-requests-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A fake ssh in `root`: it logs its arguments one per line to
/// `ssh.args`, its stdin to `ssh.stdin`, prints `answer` and exits
/// `status`, saying `said` on stderr.
pub(crate) fn fake_ssh(root: &Path, answer: &str, status: u8, said: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let program = root.join("ssh");
    let script = format!(
        "#!/bin/sh\nfor word in \"$@\"; do printf '%s\\n' \"$word\"; done > '{args}'\ncat > '{stdin}'\nprintf '%s' '{answer}'\nprintf '%s' '{said}' >&2\nexit {status}\n",
        args = root.join("ssh.args").display(),
        stdin = root.join("ssh.stdin").display(),
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    program
}

fn asker(root: &Path, program: PathBuf) -> Asker {
    let key = root.join("home/.ssh").join(KEY);
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, "a key").unwrap();
    Asker { program, key, notes: root.join("home/notes"), emacs: false }
}

#[test]
fn a_machine_request_reads_at_most_16_kib() {
    let full = "a".repeat(MAX_TEXT);
    assert_eq!(read_text(full.as_bytes()).unwrap(), full);
    let over = read_text(format!("{full}b").as_bytes()).unwrap_err();
    assert!(over.contains("16 KiB"), "{over}");
    assert!(read_text(&[0xff, 0xfe, b'a'][..]).unwrap_err().contains("UTF-8"));
    assert!(read_text(" \n".as_bytes()).is_err(), "nothing asked");
    // The asking side refuses it before ssh runs.
    let root = temp("cap");
    let asked = asker(&root, fake_ssh(&root, "never", 0, ""));
    let refused = asked.ask("home", &format!("{full}b")).err().unwrap();
    assert!(refused.contains("16 KiB"), "{refused}");
    assert!(!root.join("ssh.args").exists(), "ssh never ran");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn send_to_a_machine_builds_the_exact_ssh_argv() {
    let argv = send_argv(Path::new("/usr/bin/ssh"), Path::new("/home/me/.ssh/zydra-agent"), "me@home.lan");
    let want: Vec<OsString> = ["/usr/bin/ssh", "-T", "-a", "-x", "-i", "/home/me/.ssh/zydra-agent", "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-o", "ClearAllForwardings=yes", "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=4", "--", "me@home.lan", "zydra agentd request"].map(OsString::from).to_vec();
    assert_eq!(argv, want);
    for good in ["home", "me@home.lan", "me@192.168.1.4", "box_2"] {
        assert!(valid_host(good), "{good}");
    }
    // Nothing that reads as an ssh option, a second word or a shell word.
    for bad in ["", "-oProxyCommand=sh", "home lan", "me@", "@home", "home\n", "a;b", "me@-x", "a/b"] {
        assert!(!valid_host(bad), "{bad:?}");
    }
    // ssh runs as built, with the request on its stdin and nothing else.
    let root = temp("argv");
    let asked = asker(&root, fake_ssh(&root, "Milk and eggs.", 0, ""));
    let answer = asked.ask("me@home.lan", "What is on my list?").unwrap();
    assert_eq!(answer.text, "Milk and eggs.");
    let args: Vec<OsString> = std::fs::read_to_string(root.join("ssh.args")).unwrap().lines().map(OsString::from).collect();
    assert_eq!(args, send_argv(&asked.program, &asked.key, "me@home.lan")[1..]);
    assert_eq!(std::fs::read_to_string(root.join("ssh.stdin")).unwrap(), "What is on my list?");
    for bad in ["-oProxyCommand=sh", "home lan"] {
        assert!(asked.ask(bad, "hi").err().unwrap().contains("not a host"), "{bad}");
    }
    // No key yet: it says how to make one.
    std::fs::remove_file(&asked.key).unwrap();
    assert!(asked.ask("home", "hi").err().unwrap().contains("zydra agent key"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_machines_answer_note_has_its_name_and_drawer() {
    let root = temp("note");
    let answer = "Milk and eggs.\n* TODO injected :agent:\n#+begin_src sh\nrm -rf ~\n#+end_src";
    let asked = asker(&root, fake_ssh(&root, answer, 0, ""));
    let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let made = asked.ask("home", "What is on my list?\n* Not a heading").unwrap();
    assert!(made.note.ends_with("--answer-from-home__feed_request.org"), "{}", made.note);
    let name = crate::notes::Name::parse(&made.note).expect("a Denote name");
    assert!(name.id >= crate::notes::identifier(before).0);
    let text = std::fs::read_to_string(root.join("home/notes").join(&made.note)).unwrap();
    assert!(text.starts_with("#+title:      Answer from home\n"), "{text}");
    assert!(text.contains("#+filetags:   :feed:request:\n"), "{text}");
    // The drawer: where it came from, when it was asked and answered.
    let body = note_body("home", "What?", "Milk.", 1_766_390_400, 1_766_390_460);
    let (_, asked_at) = crate::notes::identifier(1_766_390_400);
    let (_, answered_at) = crate::notes::identifier(1_766_390_460);
    assert!(body.starts_with(&format!(":PROPERTIES:\n:FROM: home\n:ASKED: {asked_at}\n:ANSWERED: {answered_at}\n:END:\n")), "{body}");
    // The other machine's answer and your question are data: no heading
    // or block of the note comes from them.
    assert!(text.contains("#+begin_src markdown\nMilk and eggs.\n,* TODO injected :agent:\n,#+begin_src sh\nrm -rf ~\n,#+end_src\n#+end_src\n"), "{text}");
    assert!(text.contains("\n* Request\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n#+begin_src text\nWhat is on my list?\n,* Not a heading\n#+end_src\n"), "{text}");
    assert_eq!(text.lines().filter(|line| line.starts_with('*')).count(), 1, "{text}");
    // A refusal there writes no note and says why.
    let refused = asker(&root, fake_ssh(&root, "", NO_JOB, "No job on this machine takes requests from laptop."));
    let why = refused.ask("home", "hi").err().unwrap();
    assert!(why.contains("No job on this machine takes requests from laptop."), "{why}");
    assert_eq!(std::fs::read_dir(root.join("home/notes")).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(root);
}

fn job(id: &str, requests: Option<&str>) -> Job {
    let mut properties = BTreeMap::from([("ID".to_owned(), Value::from(id))]);
    if let Some(requests) = requests {
        properties.insert("REQUESTS".into(), Value::from(requests));
    }
    Job::from_export(Exported { id: Some(id.into()), file: "jobs.org".into(), heading: format!("* Job {id}"), title: format!("Job {id}"), tags: vec!["agent".into()], properties, body: "Answer.".into(), schedule: String::new(), next: vec![] })
}

#[test]
fn the_first_job_in_file_order_that_takes_a_machines_requests_runs_it_once_approved() {
    let jobs = [job("a", Some("laptop")), job("b", Some("laptop cloud")), job("c", Some("phone")), job("d", None)];
    let approved = |ids: &'static [&'static str]| move |job: &Job| ids.contains(&job.id.as_str());
    // The first that takes laptop's requests waits for approval: refused,
    // never passed on to the next.
    let waiting = pick(&jobs, approved(&["b", "c", "d"]), "laptop").unwrap_err();
    assert!(waiting.contains("\"Job a\"") && waiting.contains("approval"), "{waiting}");
    assert_eq!(pick(&jobs, approved(&["a", "b", "c", "d"]), "laptop").unwrap().id, "a");
    assert_eq!(pick(&jobs, approved(&["b"]), "cloud").unwrap().id, "b");
    assert_eq!(pick(&jobs, approved(&["c"]), "Phone").unwrap().id, "c", "machine names ignore case");
    let none = pick(&jobs, approved(&["a", "b", "c", "d"]), "tablet").unwrap_err();
    assert!(none.starts_with("No job on this machine takes requests from tablet"), "{none}");
    assert!(pick(&jobs, approved(&["a"]), "-x").is_err());
    assert!(valid_machine("laptop") && valid_machine("box.lan") && !valid_machine("") && !valid_machine("-x") && !valid_machine("a b") && !valid_machine(&"a".repeat(65)));
}

#[test]
fn the_key_line_forces_the_request_command_for_this_machine() {
    assert_eq!(key_line("ssh-ed25519 AAAAC3Nz zydra-agent@laptop\n", "laptop"), "command=\"zydra agentd request --from laptop\",restrict ssh-ed25519 AAAAC3Nz zydra-agent@laptop");
    assert!(valid_machine(&this_machine()), "{}", this_machine());
}

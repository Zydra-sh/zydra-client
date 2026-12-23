// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra agent key` and `zydra agent send HOST TEXT` (ZPKM v2 spec 7.3):
//! asking another machine's agent. Nothing is set up by default.
//!
//! `key` makes `~/.ssh/zydra-agent` once and prints the line to put in
//! HOST's `~/.ssh/authorized_keys`: the forced command `zydra agentd
//! request --from THIS-MACHINE` and `restrict`. `send` runs ssh (`ssh`, or
//! `--ssh-program` as `zydra ssh` takes it) with that key alone, and HOST
//! runs the text only under a job there you approved to take requests
//! from this machine. The answer is kept as a Denote note in `~/notes`,
//! whose path is printed. The work is [`crate::requests`], which the
//! desktop's `ask_machine` tool uses too. Both `zydra`s run it: the
//! client's and the cloud guest's (`zydra-os-mcp`'s CLI).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::requests::{self, Asker};

const USAGE: &str = "zydra agent key, or zydra agent send [--ssh-program PATH] HOST TEXT (TEXT - reads stdin)";

#[derive(Debug, PartialEq, Eq)]
pub enum Agent {
    Key,
    Send { host: String, text: String, ssh_program: Option<PathBuf> },
}

/// The words after `zydra agent`.
pub fn parse(args: Vec<OsString>) -> Result<Agent, String> {
    let mut words = args.into_iter().map(|word| word.into_string().map_err(|word| format!("zydra agent: {word:?} is not UTF-8")));
    match words.next().transpose()?.as_deref() {
        Some("key") => match words.next() {
            None => Ok(Agent::Key),
            Some(_) => Err("zydra agent key takes nothing else".into()),
        },
        Some("send") => {
            let mut ssh_program = None;
            let mut rest: Vec<String> = Vec::new();
            while let Some(word) = words.next().transpose()? {
                // Options come before HOST; after it every word is text.
                if rest.is_empty() && word == "--ssh-program" {
                    ssh_program = Some(words.next().transpose()?.ok_or("--ssh-program takes the path of an OpenSSH client")?.into());
                } else if let Some(path) = word.strip_prefix("--ssh-program=").filter(|_| rest.is_empty()) {
                    ssh_program = Some(path.into());
                } else {
                    rest.push(word);
                }
            }
            let Some((host, text)) = rest.split_first() else { return Err(format!("zydra agent send needs HOST and TEXT: {USAGE}")) };
            if !requests::valid_host(host) {
                return Err(format!("zydra agent send: {host:?} is not a host; give HOST or USER@HOST as ssh takes it"));
            }
            if text.is_empty() {
                return Err(format!("zydra agent send needs TEXT after {host}: {USAGE}"));
            }
            Ok(Agent::Send { host: host.clone(), text: text.join(" "), ssh_program })
        }
        _ => Err(USAGE.into()),
    }
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    let agent = match parse(args) {
        Ok(agent) => agent,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from) else {
        eprintln!("zydra agent: no home directory (HOME is not set)");
        return ExitCode::from(1);
    };
    let result = match agent {
        Agent::Key => key(&home),
        Agent::Send { host, text, ssh_program } => send(&home, &host, &text, ssh_program.unwrap_or_else(|| "ssh".into())),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zydra agent: {error}");
            ExitCode::from(1)
        }
    }
}

fn key(home: &Path) -> Result<(), String> {
    let asker = Asker::new(home, "ssh".into());
    let (public, made) = asker.make_key()?;
    let machine = requests::this_machine();
    let state = if made { "made now" } else { "made before" };
    println!("The key is {} ({state}).", asker.key.display());
    println!("Put this line in ~/.ssh/authorized_keys on the machine you want to ask:\n");
    println!("{}\n", requests::key_line(&public, &machine));
    println!("It lets this key do one thing there: hand that machine's agent a request from {machine}.");
    println!("A job there runs it only once its heading has \":REQUESTS: {machine}\" and you approved it.");
    println!("If zydra is not on that machine's PATH for ssh commands, write its full path in place of zydra.");
    Ok(())
}

fn send(home: &Path, host: &str, text: &str, ssh_program: PathBuf) -> Result<(), String> {
    let text = if text == "-" { requests::read_text(std::io::stdin().lock())? } else { text.to_owned() };
    let asker = Asker::new(home, ssh_program);
    let answer = asker.ask(host, &text)?;
    println!("{}", asker.notes.join(&answer.note).display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(words: &[&str]) -> Result<Agent, String> {
        parse(words.iter().map(OsString::from).collect())
    }

    #[test]
    fn zydra_agent_send_takes_a_host_and_the_text_and_key_takes_nothing() {
        assert_eq!(words(&["key"]), Ok(Agent::Key));
        assert_eq!(words(&["send", "home", "What", "is", "on", "my", "list?"]), Ok(Agent::Send { host: "home".into(), text: "What is on my list?".into(), ssh_program: None }));
        assert_eq!(words(&["send", "--ssh-program", "/opt/ssh", "me@home.lan", "hi"]), Ok(Agent::Send { host: "me@home.lan".into(), text: "hi".into(), ssh_program: Some("/opt/ssh".into()) }));
        assert_eq!(words(&["send", "--ssh-program=/opt/ssh", "home", "--not-an-option"]), Ok(Agent::Send { host: "home".into(), text: "--not-an-option".into(), ssh_program: Some("/opt/ssh".into()) }));
        for (bad, why) in [(&["key", "x"][..], "takes nothing"), (&["send", "home"], "TEXT"), (&["send", "-oProxyCommand=sh", "hi"], "not a host"), (&["send", "home lan", "hi"], "not a host"), (&[], "zydra agent key"), (&["sned"], "zydra agent key"), (&["send", "--ssh-program"], "--ssh-program")] {
            let error = words(bad).unwrap_err();
            assert!(error.contains(why), "{bad:?}: {error}");
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! `--ssh-program PATH`: the system OpenSSH runs `ssh -s HOST zydra` and
//! the protocol goes over its stdin and stdout. It covers FIDO keys,
//! certificates, ProxyJump and `Match` blocks. Host keys and key choice
//! are then OpenSSH's. `zydra ssh` (`super::own`) runs a command there
//! instead of the subsystem ([`SystemSshTransport::set_command`]).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use super::passthrough::{self, Passthrough, PtyRequest};
use super::{Opened, Transport};
use crate::cli::Args;
use crate::frame::CellText;

const HINT_BYTES: usize = 4096;
/// How long a closing protocol connection may take to send what is queued
/// (the session's last `Close`) and for ssh to end by itself.
const WRITER_DRAIN: Duration = Duration::from_secs(1);

pub struct SystemSshTransport {
    program: PathBuf,
    /// The command line's choices, which [`arguments`] turns into ssh's
    /// options and destination.
    args: Args,
    /// The remote command the protocol runs over, instead of the `zydra`
    /// subsystem.
    command: Option<String>,
    child: Option<Spawned>,
    /// The thread writing the protocol to ssh's stdin: it ends once the
    /// session dropped its sender and everything queued went out.
    writer: Option<std::thread::JoinHandle<()>>,
}

/// `ssh` arguments for the command line's choices: the port, the key, the
/// extra known hosts file, `zydra ssh`'s own options (`Remote::options`)
/// and the destination. The rest is OpenSSH's own config.
pub fn arguments(args: &Args) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::new();
    if let Some(port) = args.port {
        out.extend(["-p".into(), port.to_string().into()]);
    }
    if let Some(identity) = &args.identity {
        out.extend(["-i".into(), identity.clone().into_os_string(), "-o".into(), "IdentitiesOnly=yes".into()]);
    }
    if let Some(known_hosts) = &args.known_hosts {
        let mut option = OsString::from("UserKnownHostsFile=");
        option.push(known_hosts);
        out.extend(["-o".into(), option]);
    }
    if let crate::cli::Target::Ssh(remote) = &args.target {
        out.extend(remote.options.iter().flat_map(|option| ["-o".into(), option.into()]));
    }
    let destination = args.destination();
    // `--` ends ssh's options, so a host name cannot become one.
    out.extend(["--".into(), destination.into()]);
    out
}

impl SystemSshTransport {
    pub fn new(program: PathBuf, args: &Args) -> Self {
        Self { program, args: args.clone(), command: None, child: None, writer: None }
    }

    /// The protocol runs over `command` on the host from the next
    /// [`Transport::open`] on (one word: ssh hands it to the user's shell
    /// there as it is).
    pub fn set_command(&mut self, command: String) {
        self.command = Some(command);
    }

    fn spawn(&self, args: &Args, mode: &[&str], after: &[&str]) -> Result<Child> {
        let arguments = arguments(args);
        let (options, destination) = arguments.split_at(arguments.len() - 2);
        let mut command = Command::new(&self.program);
        command.args(mode).args(options).args(destination).args(after);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().with_context(|| format!("run {}", self.program.display()))
    }

    /// Ends the protocol's ssh once what the session queued went out and
    /// ssh had its moment to end by itself; kills it after that.
    async fn end(&mut self) {
        let deadline = tokio::time::Instant::now() + WRITER_DRAIN;
        if let Some(writer) = self.writer.take() {
            while !writer.is_finished() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        if let Some(child) = &mut self.child {
            while matches!(child.0.try_wait(), Ok(None)) && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        self.child = None;
    }
}

/// An ssh process, killed and reaped when dropped, from its spawn on:
/// quitting while `open` still waits for the first byte (ssh asking for a
/// passphrase or a host key on the terminal, a slow connect) drops the
/// future and ssh with it.
struct Spawned(Child);

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Transport for SystemSshTransport {
    async fn open(&mut self, hello: &[u8]) -> Result<Opened> {
        self.end().await;
        let spawned = match &self.command {
            Some(command) => self.spawn(&self.args, &["-T"], &[command.as_str()]),
            None => self.spawn(&self.args, &["-T", "-s"], &["zydra"]),
        };
        let mut child = Spawned(spawned?);
        let mut stdin = child.0.stdin.take().expect("piped stdin");
        let mut stdout = child.0.stdout.take().expect("piped stdout");
        let mut stderr = child.0.stderr.take().expect("piped stderr");

        let (rx_tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
        let (tx, mut tx_rx) = mpsc::channel::<Vec<u8>>(64);
        let hello = hello.to_vec();
        let writer = std::thread::spawn(move || {
            if stdin.write_all(&hello).and_then(|()| stdin.flush()).is_err() {
                return;
            }
            while let Some(bytes) = tx_rx.blocking_recv() {
                if stdin.write_all(&bytes).and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        if rx_tx.blocking_send(buffer[..read].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        // OpenSSH's own messages and the server's hint both arrive here.
        let hint = Arc::new(Mutex::new(Vec::new()));
        let stderr_hint = hint.clone();
        let stderr_thread = std::thread::spawn(move || {
            let mut buffer = vec![0; 4096];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        let mut hint = stderr_hint.lock().expect("hint lock");
                        let room = HINT_BYTES.saturating_sub(hint.len());
                        hint.extend_from_slice(&buffer[..read.min(room)]);
                        let text = String::from_utf8_lossy(&buffer[..read]);
                        crate::session::log(format_args!("ssh stderr: {}", CellText::new(text.trim()).as_str()));
                    }
                }
            }
        });

        match rx.recv().await {
            Some(first) => {
                // The first chunk goes back in front of the rest.
                let (front_tx, front_rx) = mpsc::channel::<Vec<u8>>(64);
                tokio::spawn(async move {
                    if front_tx.send(first).await.is_err() {
                        return;
                    }
                    while let Some(bytes) = rx.recv().await {
                        if front_tx.send(bytes).await.is_err() {
                            return;
                        }
                    }
                });
                self.child = Some(child);
                self.writer = Some(writer);
                Ok(Opened::Protocol { rx: front_rx, tx, key: None, port: None })
            }
            None => {
                let status = tokio::task::spawn_blocking(move || {
                    let status = child.0.wait().ok().and_then(|status| status.code()).and_then(|code| u32::try_from(code).ok());
                    let _ = stderr_thread.join();
                    status
                })
                .await
                .context("wait for ssh")?;
                let text = String::from_utf8_lossy(&hint.lock().expect("hint lock")).into_owned();
                Ok(Opened::Refused { hint: CellText::new(text.trim()), status })
            }
        }
    }

    async fn passthrough(&mut self, pty: &PtyRequest) -> Result<Passthrough> {
        self.end().await;
        // The demo and `zydra login`: that key alone (`-i` with
        // IdentitiesOnly), as that user.
        let args = match &pty.sign {
            Some(sign) => Args { identity: Some(sign.key.clone()), user: sign.user.clone().or_else(|| self.args.user.clone()), ..self.args.clone() },
            None => self.args.clone(),
        };
        // A pipe is not a terminal, so -tt forces the remote PTY. ssh sends
        // the TERM it inherited from the client, and the size it can read,
        // which through pipes is none.
        let child = self.spawn(&args, &["-tt"], &[])?;
        Ok(passthrough::over_process(child))
    }

    async fn close(&mut self) {
        self.end().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_choices_become_ssh_options_before_the_destination() {
        let args = Args {
            host: "zydra.sh".into(),
            user: Some("zydra".into()),
            port: Some(443),
            identity: Some("/k/id".into()),
            known_hosts: Some("/k/hosts".into()),
            ..Args::default()
        };
        let words: Vec<String> = arguments(&args).into_iter().map(|word| word.into_string().unwrap()).collect();
        assert_eq!(words, ["-p", "443", "-i", "/k/id", "-o", "IdentitiesOnly=yes", "-o", "UserKnownHostsFile=/k/hosts", "--", "zydra@zydra.sh"]);
        let plain: Vec<String> = arguments(&Args::default()).into_iter().map(|word| word.into_string().unwrap()).collect();
        assert_eq!(plain, ["--", "zydra.sh"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_refusal_returns_stderr_and_the_exit_status_and_a_reply_returns_the_stream() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            // A stand-in for ssh: `sh -c SCRIPT ...` ignores the ssh words.
            let dir = std::env::temp_dir().join(format!("zydra-system-ssh-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let refuse = dir.join("refuse");
            std::fs::write(&refuse, "#!/bin/sh\nprintf 'Paid workspaces only.\\033]52;c;eA==\\007\\r\\n' >&2\nexit 1\n").unwrap();
            let echo = dir.join("echo");
            std::fs::write(&echo, "#!/bin/sh\nhead -c 5\nprintf 'WELCOME'\n").unwrap();
            for script in [&refuse, &echo] {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let mut refused = SystemSshTransport::new(refuse, &Args::default());
            match refused.open(b"hello").await.unwrap() {
                Opened::Refused { hint, status } => {
                    assert_eq!(hint.as_str(), "Paid workspaces only.]52;c;eA==");
                    assert_eq!(status, Some(1));
                }
                other => panic!("{other:?}"),
            }
            let mut answering = SystemSshTransport::new(echo, &Args::default());
            match answering.open(b"hello").await.unwrap() {
                Opened::Protocol { mut rx, .. } => {
                    let mut all = Vec::new();
                    while let Some(bytes) = rx.recv().await {
                        all.extend(bytes);
                    }
                    assert_eq!(all, b"helloWELCOME");
                }
                other => panic!("{other:?}"),
            }
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    /// The demo and `zydra login` sign the terminal session with the own
    /// key alone, as the key code's user when there is one; the usual
    /// session keeps the command line's key and user.
    #[cfg(unix)]
    #[test]
    fn a_terminal_session_signs_as_asked() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let dir = std::env::temp_dir().join(format!("zydra-system-ssh-sign-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("words");
            std::fs::write(&script, "#!/bin/sh\necho \"$@\"\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let args = Args { identity: Some("/k/id".into()), ..Args::default() };
            let mut transport = SystemSshTransport::new(script, &args);
            let words = async |transport: &mut SystemSshTransport, sign: Option<super::super::SignAs>| {
                let pty = PtyRequest { term: "xterm".into(), size: Default::default(), sign };
                let mut session = transport.passthrough(&pty).await.unwrap();
                let mut out = Vec::new();
                while let Some(super::super::PtyOutput::Data(bytes)) = session.output.recv().await {
                    out.extend(bytes);
                }
                String::from_utf8(out).unwrap().trim().to_owned()
            };
            assert_eq!(words(&mut transport, None).await, "-tt -i /k/id -o IdentitiesOnly=yes -- zydra.sh");
            let code = super::super::SignAs { key: "/c/own".into(), user: Some("key-abc".into()) };
            assert_eq!(words(&mut transport, Some(code)).await, "-tt -i /c/own -o IdentitiesOnly=yes -- key-abc@zydra.sh");
            let demo = super::super::SignAs { key: "/c/own".into(), user: None };
            assert_eq!(words(&mut transport, Some(demo)).await, "-tt -i /c/own -o IdentitiesOnly=yes -- zydra.sh");
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    /// Quitting while ssh still waits (a passphrase or host key prompt, a
    /// slow connect) drops `open`; the ssh process goes with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_open_before_the_first_byte_kills_ssh() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let dir = std::env::temp_dir().join(format!("zydra-system-ssh-drop-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let (script, pid_file) = (dir.join("waits"), dir.join("pid"));
            std::fs::write(&script, format!("#!/bin/sh\necho $$ > {}\nexec sleep 30\n", pid_file.display())).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut transport = SystemSshTransport::new(script, &Args::default());
            let opened = tokio::time::timeout(std::time::Duration::from_millis(500), transport.open(b"hello")).await;
            assert!(opened.is_err(), "the stand-in never answers");
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            let proc_dir = std::path::Path::new("/proc").join(pid.trim());
            assert!(!proc_dir.exists(), "ssh (pid {}) outlived the dropped open", pid.trim());
            drop(transport);
            std::fs::remove_dir_all(dir).unwrap();
        });
    }
}

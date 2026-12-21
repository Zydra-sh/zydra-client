// SPDX-License-Identifier: AGPL-3.0-only
//! Which key signs, against the fake front door.
//!
//! The fake server, like the front door, lets the first signed key of a
//! connection decide it and refuses the subsystem of any key but the
//! enrolled one with the demo hint. The keys sit in an OpenSSH agent
//! (`ssh-agent`, which every Unix CI runner has), in the order they were
//! added. `zydra --dump` runs as a user whose home holds nothing else.
#![cfg(unix)]

mod common;

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::fake_server::{FakeServer, Setup, Stream, fingerprint, key, write_key};

/// A private home and an agent holding `keys` in order.
struct User {
    home: PathBuf,
    agent: Child,
    socket: PathBuf,
}

impl User {
    fn new(name: &str, keys: &[u8]) -> Self {
        let home = std::env::temp_dir().join(format!("zydra-keys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("keys")).unwrap();
        let socket = home.join("agent.sock");
        let agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::null()).spawn().expect("run ssh-agent");
        let started = Instant::now();
        while !socket.exists() {
            assert!(started.elapsed() < Duration::from_secs(10), "ssh-agent made no socket");
            std::thread::sleep(Duration::from_millis(20));
        }
        let user = Self { home, agent, socket };
        for seed in keys {
            let path = write_key(&user.home.join("keys"), &format!("key{seed}"), &key(*seed));
            let added = Command::new("ssh-add").arg("-q").arg(&path).env("SSH_AUTH_SOCK", &user.socket).status().unwrap();
            assert!(added.success(), "ssh-add key {seed}");
        }
        user
    }

    /// `zydra --dump` against `server`, trusting its host key through
    /// `--known-hosts`.
    async fn dump(&self, server: &FakeServer) -> Output {
        let known_hosts = self.home.join("fake-known-hosts");
        std::fs::write(&known_hosts, server.known_hosts()).unwrap();
        let port = server.port().to_string();
        let mut command = Command::new(env!("CARGO_BIN_EXE_zydra"));
        command
            .args(["--dump", "--host", "127.0.0.1", "--port", &port, "--fallback-port", &port, "--known-hosts"])
            .arg(&known_hosts)
            .arg("--log")
            .arg(self.home.join("zydra.log"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("SSH_AUTH_SOCK", &self.socket)
            .stdin(Stdio::null());
        tokio::task::spawn_blocking(move || command.output().expect("run zydra")).await.unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home.join("zydra.log")).unwrap_or_default()
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = self.agent.kill();
        let _ = self.agent.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn text(output: &Output) -> String {
    format!("status {:?}\nstdout:\n{}\nstderr:\n{}", output.status.code(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn public(seed: u8) -> String {
    fingerprint(key(seed).public_key())
}

const ENROLLED: u8 = 1;

async fn server() -> FakeServer {
    FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![Stream::load("desktop")] }).await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_enrolled_key_second_in_the_agent_opens_the_desktop_and_is_signed_first_next_time() {
    let server = server().await;
    let user = User::new("second", &[7, ENROLLED]);

    let first = user.dump(&server).await;
    assert!(first.status.success(), "{}\n{}", text(&first), user.log());
    let stdout = String::from_utf8_lossy(&first.stdout);
    assert!(stdout.contains("Welcome after") && stdout.contains("first scene after"), "{}", text(&first));
    let seen = server.seen();
    // The stray key signed alone on the first connection and was refused;
    // the enrolled key signed alone on a second one. No terminal session.
    assert_eq!(seen.signed, [public(7), public(ENROLLED)], "{seen:#?}");
    assert_eq!((seen.tcp_connections, seen.refusals, seen.subsystems, seen.pty_channels), (2, 1, 1, 0), "{seen:#?}");

    let second = user.dump(&server).await;
    assert!(second.status.success(), "{}\n{}", text(&second), user.log());
    let seen = server.seen();
    // The next launch signs with the remembered key on its first and only
    // connection.
    assert_eq!(seen.signed[2..], [public(ENROLLED)], "{seen:#?}");
    assert_eq!((seen.tcp_connections, seen.refusals, seen.subsystems, seen.pty_channels), (3, 1, 2, 0), "{seen:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_enrolled_key_six_keys_are_tried_and_the_hint_comes_back_with_no_terminal_session() {
    let server = server().await;
    let user = User::new("none", &[11, 12, 13, 14, 15, 16, 17]);

    let output = user.dump(&server).await;
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    // The server's hint, as the client shows it.
    assert!(stdout.contains("refused (exit status Some(1)): The Zydra app connects to paid workspaces."), "{}", text(&output));
    let seen = server.seen();
    let expected: Vec<String> = [11, 12, 13, 14, 15, 16].map(public).into();
    assert_eq!(seen.signed, expected, "{seen:#?}");
    assert_eq!((seen.tcp_connections, seen.refusals, seen.subsystems, seen.pty_channels), (6, 6, 0, 0), "{seen:#?}");
    assert!(user.log().contains("stopped after 6 keys"), "{}", user.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_port_race_is_run_once_per_launch_not_once_per_key() {
    let server = server().await;
    let user = User::new("race", &[7, ENROLLED]);
    // A port that completes TCP (the kernel's backlog) and never sends a
    // banner, like a network that swallows port 22.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent_port = silent.local_addr().unwrap().port().to_string();
    let known_hosts = user.home.join("fake-known-hosts");
    std::fs::write(&known_hosts, server.known_hosts()).unwrap();
    let port = server.port().to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zydra"));
    command
        .args(["--dump", "--host", "127.0.0.1", "--port", &silent_port, "--fallback-port", &port, "--known-hosts"])
        .arg(&known_hosts)
        .arg("--log")
        .arg(user.home.join("zydra.log"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &user.home)
        .env("SSH_AUTH_SOCK", &user.socket)
        .stdin(Stdio::null());
    let started = Instant::now();
    let output = tokio::task::spawn_blocking(move || command.output().expect("run zydra")).await.unwrap();
    let took = started.elapsed();
    assert!(output.status.success(), "{}\n{}", text(&output), user.log());
    // One 2 s wait for the silent port; the second key's connection starts
    // on the port that won.
    assert!(took >= Duration::from_secs(2) && took < Duration::from_millis(3500), "{took:?}\n{}", user.log());
    let seen = server.seen();
    assert_eq!(seen.signed, [public(7), public(ENROLLED)], "{seen:#?}");
    assert_eq!(seen.tcp_connections, 2, "{seen:#?}");
    drop(silent);
}

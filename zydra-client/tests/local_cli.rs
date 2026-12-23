// SPDX-License-Identifier: AGPL-3.0-only
//! The command line: `zydra` opens the local desktop,
//! `zydra cloud` and `--host` the cloud one, `-s NAME`, `zydra ls`. Each
//! test runs the binary with its own runtime, state and config directories
//! and a stand-in shell that ends by itself, so every server it starts
//! goes away once its window closes.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// A private set of directories and the stand-in shell.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let home = std::env::temp_dir().join(format!("zydra-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for dir in ["run", "state", "config"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::set_permissions(home.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let shell = home.join("shell");
        std::fs::write(&shell, "#!/bin/sh\necho ready\nsleep 20\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(home)
    }

    fn zydra(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zydra"))
            .args(args)
            .env("XDG_RUNTIME_DIR", self.0.join("run"))
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("HOME", &self.0)
            .env("ZYDRA_LOCAL_SHELL", self.0.join("shell"))
            .env("ZYDRA_START", "shell")
            .output()
            .unwrap()
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.0.join("run").join("zydra").join(format!("{name}.sock"))
    }

    /// The servers this home started: their pids, from `NAME.info`.
    fn stop_servers(&self) {
        let Ok(entries) = std::fs::read_dir(self.0.join("run").join("zydra")) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "info")
                && let Some(pid) = std::fs::read_to_string(&path).ok().and_then(|text| text.split_whitespace().next()?.parse::<i32>().ok())
            {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.stop_servers();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn shown(output: &Output) -> String {
    format!("status {:?}\nstdout:\n{}\nstderr:\n{}", output.status, stdout(output), String::from_utf8_lossy(&output.stderr))
}

/// A local port nothing listens on.
fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "no {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_version_says_preview() {
    let home = Home::new("version");
    let output = home.zydra(&["--version"]);
    assert!(output.status.success(), "{}", shown(&output));
    assert_eq!(stdout(&output), format!("zydra {} (local desktop preview)\n", env!("CARGO_PKG_VERSION")));
}

#[test]
fn zydra_opens_the_local_desktop_without_an_account() {
    let home = Home::new("local");
    // No key, no config, no network: the local server answers.
    let output = home.zydra(&["--dump"]);
    assert!(output.status.success(), "{}", shown(&output));
    assert!(stdout(&output).contains("Welcome after"), "{}", shown(&output));
    assert!(home.socket("local").exists(), "the default desktop's socket");
    let log = home.0.join("state").join("zydra").join("local-server.log");
    assert!(log.exists(), "the server's stderr goes to its log");
    // A second run attaches to the same server.
    let again = home.zydra(&["--dump"]);
    assert!(again.status.success(), "{}", shown(&again));
}

#[test]
fn a_session_name_is_a_desktop_of_its_own_and_ls_lists_them() {
    let home = Home::new("named");
    assert_eq!(stdout(&home.zydra(&["ls"])), "No local desktop is running. zydra starts one.\n");
    let output = home.zydra(&["-s", "work", "--dump"]);
    assert!(output.status.success(), "{}", shown(&output));
    assert!(home.socket("work").exists());
    assert!(!home.socket("local").exists(), "-s leaves the default desktop alone");
    let output = home.zydra(&["--dump"]);
    assert!(output.status.success(), "{}", shown(&output));
    wait_for("both servers' info", || home.socket("work").with_extension("info").exists() && home.socket("local").with_extension("info").exists());
    let listed = stdout(&home.zydra(&["ls"]));
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 2, "{listed}");
    assert!(lines[0].starts_with("local  1 window  zydra          (pid "), "{listed}");
    assert!(lines[1].starts_with("work   1 window  zydra -s work  (pid "), "{listed}");
    let bad = home.zydra(&["-s", "../x"]);
    assert_eq!(bad.status.code(), Some(2), "{}", shown(&bad));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("not a desktop name"));
}

#[test]
fn cloud_and_host_options_open_the_cloud_desktop() {
    let home = Home::new("cloud");
    let port = closed_port().to_string();
    for args in [
        &["cloud", "--dump", "--host", "127.0.0.1", "--port", &port, "--fallback-port", &port][..],
        &["--dump", "--host", "127.0.0.1", "--port", &port, "--fallback-port", &port],
    ] {
        let output = home.zydra(args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", shown(&output));
        // The cloud path: it fails to connect, or has no key to offer.
        let said = stdout(&output);
        assert!(said.contains("failed:") || said.contains("no SSH key"), "{args:?}: {}", shown(&output));
    }
    assert!(!home.socket("local").exists(), "no local desktop started");
    let output = home.zydra(&["cloud", "-s", "work"]);
    assert_eq!(output.status.code(), Some(2), "{}", shown(&output));
}

#[test]
fn a_server_that_cannot_start_says_so_with_its_log() {
    let home = Home::new("broken");
    // A socket path the server cannot use: its directory is a file.
    std::fs::write(home.0.join("run").join("zydra"), "").unwrap();
    let started = Instant::now();
    let output = home.zydra(&["--dump"]);
    assert_eq!(output.status.code(), Some(1), "{}", shown(&output));
    assert!(stdout(&output).contains("The local desktop did not start"), "{}", shown(&output));
    assert!(started.elapsed() < Duration::from_secs(8), "within the 3 s retry: {:?}", started.elapsed());
}

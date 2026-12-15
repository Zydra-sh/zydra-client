// SPDX-License-Identifier: AGPL-3.0-only
//! A recorded cloud desktop for screenshots in real terminals on every OS
//! (ci/platforms.yml, packaging/platforms/): the fake front door
//! (`common::fake_server`) replaying `tests/streams/<ZYDRA_REPLAY_STREAM>.bin`
//! (`desktop` by default) until `ZYDRA_REPLAY_SECONDS` (600) pass. It writes
//! into `ZYDRA_REPLAY_DIR`:
//! - `key`: the key the server accepts, owner-only on Unix;
//! - `known_hosts`: the server's host key for `[127.0.0.1]:PORT`;
//! - `port`: PORT, written last, so a script that sees it can connect with
//!   `zydra cloud --host 127.0.0.1 --port PORT --identity DIR/key
//!   --known-hosts DIR/known_hosts`.
//!
//! Ignored, so `cargo test` never waits on it:
//! `cargo test --test platforms_replay -- --ignored --nocapture`.
mod common;

use std::{path::PathBuf, time::Duration};

use common::fake_server::{FakeServer, Setup, Stream, key, write_key};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves a recorded desktop for terminal screenshots; run by hand or by ci/platforms.yml"]
async fn serve_a_recorded_desktop() {
    let dir = PathBuf::from(std::env::var_os("ZYDRA_REPLAY_DIR").expect("ZYDRA_REPLAY_DIR names a directory"));
    std::fs::create_dir_all(&dir).expect("create ZYDRA_REPLAY_DIR");
    let stream = std::env::var("ZYDRA_REPLAY_STREAM").unwrap_or_else(|_| "desktop".into());
    let seconds = std::env::var("ZYDRA_REPLAY_SECONDS").ok().and_then(|text| text.parse().ok()).unwrap_or(600);
    let accepted = key(1);
    let _ = std::fs::remove_file(dir.join("key"));
    write_key(&dir, "key", &accepted);
    let server = FakeServer::start(Setup { accepted: accepted.public_key().clone(), streams: vec![Stream::load(&stream)] }).await;
    std::fs::write(dir.join("known_hosts"), server.known_hosts()).expect("write known_hosts");
    std::fs::write(dir.join("port"), server.port().to_string()).expect("write port");
    println!("replaying {stream} on 127.0.0.1:{} for {seconds} s", server.port());
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let seen = server.seen();
    println!("connections {}, subsystems {}, refusals {}", seen.tcp_connections, seen.subsystems, seen.refusals);
}

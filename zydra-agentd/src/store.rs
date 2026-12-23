// SPDX-License-Identifier: AGPL-3.0-only
//! What agentd keeps per desktop: `sessions.json`, the session index (id,
//! harness, window, title, folder, the agent's own session id, created and
//! last used), and one transcript per session (`<id>.jsonl`, the items the
//! desktop was sent, at most 2 MB, the oldest trimmed), so the chat draws
//! again after a restart even with an agent that can't load a session.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use zydra_agent_ui::wire::{Item, Run};

/// A transcript is trimmed to [`KEEP`] once it passes this.
const TRANSCRIPT_LIMIT: u64 = 2 << 20;
const KEEP: usize = 3 << 19;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub harness: String,
    pub window: Option<String>,
    pub title: String,
    pub cwd: String,
    /// The agent's session id, to load or resume.
    pub acp: Option<String>,
    /// Unix seconds.
    pub created: u64,
    pub used: u64,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The desktop's folder (`~/.local/state/zydra/agentd/NAME`).
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("sessions.json")
    }

    fn transcript_path(&self, id: &str) -> PathBuf {
        // Ids are agentd's own hex; anything else never names a file.
        let safe: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
        self.dir.join(format!("{safe}.jsonl"))
    }

    pub fn load_index(&self) -> Vec<Entry> {
        fs::read(self.index_path()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Writes the index through a temporary file, so a crash leaves the old
    /// one or the new one.
    pub fn save_index(&self, entries: &[Entry]) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        write_json(&self.index_path(), entries);
    }

    pub fn append(&self, id: &str, item: &Item) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.transcript_path(id);
        let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
        let _ = file.write_all(zydra_agent_ui::wire::line(item).as_bytes());
        if file.metadata().is_ok_and(|metadata| metadata.len() > TRANSCRIPT_LIMIT) {
            drop(file);
            trim(&path);
        }
    }

    pub fn transcript(&self, id: &str) -> Vec<Item> {
        let Ok(text) = fs::read_to_string(self.transcript_path(id)) else { return Vec::new() };
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }

    pub fn remove(&self, id: &str) {
        let _ = fs::remove_file(self.transcript_path(id));
    }

    fn asked_path(&self, request: u64) -> PathBuf {
        self.dir.join("asked").join(format!("{request}.json"))
    }

    /// Keeps the whole input of permission request `request`, one too long
    /// for its card, where only you can read it, until it is answered.
    pub fn keep_asked(&self, request: u64, input: &serde_json::Value) -> Option<PathBuf> {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let path = self.asked_path(request);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent()?).ok()?;
        let _ = fs::remove_file(&path);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).ok()?;
        file.write_all(serde_json::to_string_pretty(input).ok()?.as_bytes()).ok()?;
        Some(path)
    }

    pub fn drop_asked(&self, request: u64) {
        let _ = fs::remove_file(self.asked_path(request));
    }

    /// The requests of an agentd that ended are gone.
    pub fn clear_asked(&self) {
        let _ = fs::remove_dir_all(self.dir.join("asked"));
    }

    /// The runs of jobs the Feed tab lists (`runs.json`), oldest first.
    pub fn load_runs(&self) -> Vec<Run> {
        fs::read(self.dir.join("runs.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Keeps the newest [`MAX_RUNS`] runs.
    pub fn save_runs(&self, runs: &[Run]) {
        let _ = fs::create_dir_all(&self.dir);
        write_json(&self.dir.join("runs.json"), &runs[runs.len().saturating_sub(MAX_RUNS)..]);
    }
}

/// Runs kept for the Feed tab.
pub const MAX_RUNS: usize = 200;

/// `value` as JSON at `path`, through a temporary file, so a crash leaves
/// the old file or the new one.
pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) {
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let partial = path.with_extension("json.part");
    if fs::write(&partial, serde_json::to_vec_pretty(value).unwrap_or_default()).is_ok() {
        let _ = fs::rename(&partial, path);
    }
}

/// Keeps the newest whole lines of about [`KEEP`] bytes.
fn trim(path: &Path) {
    let Ok(text) = fs::read_to_string(path) else { return };
    let mut start = text.len().saturating_sub(KEEP);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let start = text[start..].find('\n').map_or(text.len(), |newline| start + newline + 1);
    let _ = fs::write(path, &text[start..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_past_its_limit_keeps_its_newest_whole_lines() {
        let dir = std::env::temp_dir().join(format!("zydra-agentd-store-{}", std::process::id()));
        let store = Store::new(dir.clone());
        let chunk = "x".repeat(1000);
        for index in 0..3000 {
            store.append("abc", &Item::Text { text: format!("{index} {chunk}") });
        }
        let size = fs::metadata(dir.join("abc.jsonl")).unwrap().len();
        assert!(size <= TRANSCRIPT_LIMIT, "{size}");
        let items = store.transcript("abc");
        assert!(items.len() > 1000 && items.len() < 3000, "{}", items.len());
        assert!(matches!(items.last(), Some(Item::Text { text }) if text.starts_with("2999 ")));
        let _ = fs::remove_dir_all(dir);
    }
}

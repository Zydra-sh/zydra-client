//! The jobs you approved (ZPKM v2 spec 7): their hashes, kept by the
//! desktop in its own private state, never by agentd. In the cloud agentd
//! and its agents run in a terminal's sandbox that can write the home, so
//! the set lives where no sandbox reaches (`/persist/zydra`); the local
//! desktop keeps it in its state folder. agentd gets the whole set when it
//! starts, after every `Warm`, and after each Approve, and runs a job only
//! while its hash is in the newest set.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::wire::ToAgentd;

/// Hashes kept at most; the oldest go first (a job edited many times).
const MAX: usize = 1024;

#[derive(Debug)]
pub struct Approved {
    path: PathBuf,
    /// In approval order, so the oldest go first past [`MAX`].
    hashes: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct File {
    hashes: Vec<String>,
}

/// A job hash as agentd makes it: SHA-256, lower-case hex.
fn valid(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl Approved {
    /// The set kept at `path`; empty when there is none or it doesn't
    /// parse (nothing runs until you approve again).
    pub fn load(path: PathBuf) -> Self {
        let hashes = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .map(|file| {
                let mut seen = BTreeSet::new();
                file.hashes.into_iter().filter(|hash| valid(hash) && seen.insert(hash.clone())).collect()
            })
            .unwrap_or_default();
        Self { path, hashes }
    }

    pub fn contains(&self, hash: &str) -> bool {
        self.hashes.iter().any(|kept| kept == hash)
    }

    /// Adds `hash` and writes the set (a temporary file renamed over it,
    /// 0600). A hash that is not one is refused.
    pub fn approve(&mut self, hash: &str) -> std::io::Result<()> {
        if !valid(hash) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a job hash"));
        }
        if !self.contains(hash) {
            self.hashes.push(hash.to_owned());
            let over = self.hashes.len().saturating_sub(MAX);
            self.hashes.drain(..over);
        }
        self.save()
    }

    fn save(&self) -> std::io::Result<()> {
        use std::io::Write as _;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let next = self.path.with_extension(format!("tmp{}", std::process::id()));
        let _ = std::fs::remove_file(&next);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Only the user reads it (Windows has no local desktop to keep it).
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&next)?;
        file.write_all(&serde_json::to_vec(&File { hashes: self.hashes.clone() }).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(&next, &self.path)
    }

    /// The whole set for agentd.
    pub fn message(&self) -> ToAgentd {
        ToAgentd::Approvals { hashes: self.hashes.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder of this test's own.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zydra-approvals-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hash(n: u8) -> String {
        format!("{n:02x}").repeat(32)
    }

    #[test]
    fn an_approval_is_kept_across_loads_and_only_hashes_count() {
        let dir = folder("kept");
        let path = dir.join("state").join("agent-approvals.json");
        let mut approved = Approved::load(path.clone());
        assert_eq!(approved.message(), ToAgentd::Approvals { hashes: vec![] }, "none yet: agentd still gets the empty set");
        approved.approve(&hash(1)).unwrap();
        approved.approve(&hash(1)).unwrap();
        assert!(approved.approve("../etc").is_err());
        assert!(approved.approve(&"A".repeat(64)).is_err(), "lower-case hex only");
        let again = Approved::load(path.clone());
        assert_eq!(again.message(), ToAgentd::Approvals { hashes: vec![hash(1)] });
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // A file someone wrote with junk in it keeps only the hashes.
        std::fs::write(&path, format!("{{\"hashes\":[\"{}\",\"rm -rf\",\"{}\"]}}", hash(2), hash(2))).unwrap();
        assert_eq!(Approved::load(path.clone()).message(), ToAgentd::Approvals { hashes: vec![hash(2)] });
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Approved::load(path).message(), ToAgentd::Approvals { hashes: vec![] });
    }

    #[test]
    fn the_oldest_approvals_go_past_the_limit() {
        let dir = folder("limit");
        let mut approved = Approved::load(dir.join("a.json"));
        for n in 0..=MAX {
            approved.approve(&format!("{n:064x}")).unwrap();
        }
        assert!(!approved.contains(&format!("{:064x}", 0)));
        assert!(approved.contains(&format!("{MAX:064x}")));
        assert_eq!(approved.hashes.len(), MAX);
    }
}

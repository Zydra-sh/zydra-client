// SPDX-License-Identifier: AGPL-3.0-only
//! The scheduler (ZPKM v2 spec 7, v1 6.1): which jobs there are, which are
//! approved, and which are due. Every minute, and when an org file in
//! `~/notes` changes, agentd reads the jobs again (`jobs::export`, off the
//! event loop); [`Scheduler::due`] then names each job with an occurrence
//! since the last one it handled.
//!
//! Approvals are the desktop's: it sends the approved hashes after every
//! `Warm` and on each change, and this keeps them only in memory. Until the
//! first set arrives nothing is asked and nothing runs. What agentd keeps
//! (`scheduler.json` in its folder) is when it last read the jobs, when it
//! first saw each, the occurrence it last handled, and the text you last
//! approved, for the next card's diff.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zydra_agent_ui::wire::{self, FromAgentd};

use super::jobs::{self, Job};

/// The jobs are read again at least this often.
pub const EVERY: Duration = Duration::from_secs(60);
/// Occurrences missed while agentd wasn't running are caught up from at
/// most this far back (one run per job).
const CATCH_UP: i64 = 24 * 3600;
/// How far ahead the export looks for the next occurrence.
const HORIZON: i64 = 7 * 24 * 3600;
/// A job starts at most once in this many seconds on its schedule.
pub const MIN_GAP: i64 = 5 * 60;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    /// When agentd first saw the job: occurrences before don't run.
    seen: i64,
    /// The last occurrence handled (run or skipped).
    fired: i64,
    /// When its last scheduled run started.
    #[serde(default)]
    started: i64,
    /// The hash and text last approved.
    #[serde(default)]
    approved: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    scan_at: Option<i64>,
    jobs: BTreeMap<String, Seen>,
}

pub struct Scheduler {
    /// The notes folder: the jobs' and the runs' folder.
    pub notes: PathBuf,
    /// Where `zydra-jobs-export` is looked for (a PATH value).
    path: OsString,
    file: PathBuf,
    jobs: Vec<Job>,
    approved: Option<HashSet<String>>,
    /// Hashes an approval was asked for in this run of agentd.
    asked: HashSet<String>,
    saved: Saved,
    /// The org files' names, sizes and change times at the last read.
    signature: Vec<(OsString, u64, i64)>,
    last_scan: Option<Instant>,
    /// An export is on its way.
    pub scanning: bool,
    /// The last error told, so a lasting one is told once.
    told: Option<String>,
}

/// What a finished export changed.
pub struct Applied {
    /// The job list as the desktop sees it changed.
    pub changed: bool,
    /// An error to tell the desktop.
    pub error: Option<String>,
}

impl Scheduler {
    /// `notes`: the jobs' folder; `path`: the PATH the export is found on;
    /// `dir`: agentd's folder for this desktop.
    pub fn new(notes: PathBuf, path: OsString, dir: &Path) -> Self {
        let file = dir.join("scheduler.json");
        let saved = std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Self { notes, path, file, jobs: Vec::new(), approved: None, asked: HashSet::new(), saved, signature: Vec::new(), last_scan: None, scanning: false, told: None }
    }

    fn save(&self) {
        super::store::write_json(&self.file, &self.saved);
    }

    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|job| job.id == id)
    }

    /// The org files directly in the notes folder, as they are now.
    fn current_signature(&self) -> Vec<(OsString, u64, i64)> {
        use std::os::unix::fs::MetadataExt;
        let Ok(entries) = std::fs::read_dir(&self.notes) else { return Vec::new() };
        let mut files: Vec<(OsString, u64, i64)> = entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "org"))
            .filter_map(|entry| entry.metadata().ok().map(|metadata| (entry.file_name(), metadata.size(), metadata.mtime() * 1_000_000_000 + metadata.mtime_nsec())))
            .collect();
        files.sort();
        files
    }

    /// Whether to read the jobs now: a minute passed, or an org file in
    /// the folder changed.
    pub fn should_scan(&mut self, now: Instant) -> bool {
        if self.scanning {
            return false;
        }
        let signature = self.current_signature();
        let changed = signature != self.signature;
        self.signature = signature;
        changed || self.last_scan.is_none_or(|last| now.duration_since(last) >= EVERY)
    }

    /// The export to run at unix time `now`: the program, the folder and
    /// the window. `None` when it isn't installed.
    pub fn request(&mut self, now: i64) -> Option<(PathBuf, PathBuf, i64, i64)> {
        self.last_scan = Some(Instant::now());
        let program = jobs::find_export(&self.path)?;
        let from = self.saved.scan_at.map_or(now - 60, |scan| scan.max(now - CATCH_UP)) - 1;
        Some((program, self.notes.clone(), from, now + HORIZON))
    }

    /// The export's answer at unix time `now` (`None`: not installed).
    pub fn apply(&mut self, now: i64, result: Option<Result<Vec<Job>, String>>) -> Applied {
        self.scanning = false;
        let before = self.wire(now);
        let error = match result {
            None => {
                self.jobs.clear();
                Some(format!("{} isn't installed on this machine, so no jobs run. It comes with Zydra's Emacs package.", jobs::EXPORT))
            }
            Some(Err(why)) => Some(format!("The jobs in ~/notes were not read: {why}")),
            Some(Ok(jobs)) => {
                for job in &jobs {
                    self.saved.jobs.entry(job.id.clone()).or_insert(Seen { seen: now, fired: now, started: 0, approved: None });
                }
                self.saved.jobs.retain(|id, _| jobs.iter().any(|job| &job.id == id));
                self.saved.scan_at = Some(now);
                self.jobs = jobs;
                self.save();
                None
            }
        };
        // A lasting error is told once.
        let error = match error {
            Some(error) if self.told.as_ref() == Some(&error) => None,
            Some(error) => {
                self.told = Some(error.clone());
                Some(error)
            }
            None => {
                self.told = None;
                None
            }
        };
        Applied { changed: self.wire(now) != before, error }
    }

    /// The jobs due at unix time `now`: each job's latest occurrence since
    /// the last one it handled (and since agentd first saw it), now
    /// handled. Whether it runs is the caller's.
    pub fn due(&mut self, now: i64) -> Vec<(String, i64)> {
        let mut due = Vec::new();
        for job in &self.jobs {
            let Some(seen) = self.saved.jobs.get_mut(&job.id) else { continue };
            let after = seen.seen.max(seen.fired);
            if let Some(at) = job.next.iter().rev().find(|at| **at > after && **at <= now) {
                seen.fired = *at;
                due.push((job.id.clone(), *at));
            }
        }
        if !due.is_empty() {
            self.save();
        }
        due
    }

    /// Whether job `id` may start on its schedule at `now` (not within
    /// [`MIN_GAP`] of its last scheduled start); a start is noted.
    pub fn may_start(&mut self, id: &str, now: i64) -> bool {
        let Some(seen) = self.saved.jobs.get_mut(id) else { return false };
        if seen.started > 0 && now - seen.started < MIN_GAP {
            return false;
        }
        seen.started = now;
        self.save();
        true
    }

    /// The desktop's approved hashes, the whole set.
    pub fn set_approved(&mut self, hashes: Vec<String>) {
        self.approved = Some(hashes.into_iter().collect());
        let mut changed = false;
        for job in &self.jobs {
            if self.approved.as_ref().is_some_and(|approved| approved.contains(&job.hash))
                && let Some(seen) = self.saved.jobs.get_mut(&job.id)
                && seen.approved.as_ref().is_none_or(|(hash, _)| *hash != job.hash)
            {
                seen.approved = Some((job.hash.clone(), job.text.clone()));
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    pub fn is_approved(&self, hash: &str) -> bool {
        self.approved.as_ref().is_some_and(|approved| approved.contains(hash))
    }

    /// Approval requests for jobs whose hash isn't approved, once per hash
    /// in this run of agentd; none before the desktop's first set.
    pub fn to_ask(&mut self) -> Vec<FromAgentd> {
        let Some(approved) = self.approved.as_ref() else { return Vec::new() };
        let mut asks = Vec::new();
        for job in &self.jobs {
            if approved.contains(&job.hash) || !self.asked.insert(job.hash.clone()) {
                continue;
            }
            let change = self.saved.jobs.get(&job.id).and_then(|seen| seen.approved.as_ref()).filter(|(hash, _)| *hash != job.hash).map(|(_, text)| jobs::diff(text, &job.text));
            asks.push(FromAgentd::Approval { job: job.id.clone(), hash: job.hash.clone(), title: job.title.clone(), text: job.text.clone(), tools: job.tools.clone(), change });
        }
        asks
    }

    /// Asks for job `id`'s approval again (Run now on a job not approved).
    pub fn ask_again(&mut self, id: &str) -> Vec<FromAgentd> {
        if let Some(job) = self.job(id) {
            let hash = job.hash.clone();
            self.asked.remove(&hash);
        }
        self.to_ask()
    }

    /// The job list as the desktop gets it.
    pub fn wire(&self, now: i64) -> Vec<wire::Job> {
        self.jobs
            .iter()
            .map(|job| wire::Job {
                id: job.id.clone(),
                title: job.title.clone(),
                file: job.file.clone(),
                schedule: job.schedule.clone(),
                next: job.next.iter().copied().find(|at| *at > now),
                approved: self.is_approved(&job.hash),
                hash: job.hash.clone(),
                tools: job.tools.clone(),
            })
            .collect()
    }

    /// When the earliest approved job runs next after unix time `now`:
    /// what the cloud desktop asks the keeper to wake the VM for (ZPKM v2
    /// spec 7.2). A job that isn't approved never wakes anything.
    pub fn next_due(&self, now: i64) -> Option<i64> {
        self.jobs.iter().filter(|job| self.is_approved(&job.hash)).filter_map(|job| job.next.iter().copied().find(|at| *at > now)).min()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fake `zydra-jobs-export` in its own folder (the PATH it is found
    /// on): it logs its arguments and prints `json`.
    pub(crate) fn fake_export(root: &Path, json: &str) -> OsString {
        use std::os::unix::fs::PermissionsExt;
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(root.join("export.json"), json).unwrap();
        let script = format!("#!/bin/sh\necho \"$@\" >> '{log}'\ncat '{json}'\n", log = root.join("export.log").display(), json = root.join("export.json").display());
        let program = bin.join(jobs::EXPORT);
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin.into_os_string()
    }

    fn read(scheduler: &mut Scheduler, now: i64) -> Applied {
        let request = scheduler.request(now);
        let result = request.map(|(program, dir, from, to)| jobs::export(&program, &dir, from, to));
        scheduler.apply(now, result)
    }

    const T: i64 = 1_766_390_400;

    #[test]
    fn due_jobs_come_from_the_exports_occurrences_once_each() {
        let root = std::env::temp_dir().join(format!("zydra-scheduler-due-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let json = format!(
            r#"{{"jobs":[{{"id":"a","file":"jobs.org","heading":"* TODO Digest","title":"Digest","tags":["agent"],"properties":{{"ID":"a"}},"body":"Sum up.","schedule":"<2026-12-22 Tue 08:00 +1h>","next":[{},{},{}]}},
            {{"id":null,"file":"jobs.org","heading":"* Plain","title":"Plain","tags":["agent"],"properties":{{}},"body":"","schedule":"<2026-12-22 Tue 09:00>","next":[{}]}}]}}"#,
            T,
            T + 3600,
            T + 7200,
            T + 3600
        );
        let path = fake_export(&root, &json);
        let mut scheduler = Scheduler::new(root.join("notes"), path, &root);
        // First read, an hour before the first occurrence.
        let applied = read(&mut scheduler, T - 3600);
        assert!(applied.changed && applied.error.is_none());
        let log = std::fs::read_to_string(root.join("export.log")).unwrap();
        assert_eq!(log.trim(), format!("{} {} {}", root.join("notes").display(), T - 3600 - 61, T - 3600 + 7 * 24 * 3600));
        let wire = scheduler.wire(T - 3600);
        assert_eq!(wire.iter().map(|job| (job.id.as_str(), job.next, job.approved)).collect::<Vec<_>>(), [("a", Some(T), false), ("jobs.org::Plain", Some(T + 3600), false)]);
        assert!(scheduler.due(T - 3600).is_empty());
        // At the first occurrence: due once.
        assert_eq!(scheduler.due(T), [("a".to_owned(), T)]);
        assert!(scheduler.due(T + 60).is_empty());
        // Past two more occurrences at once (asleep): the latest, once.
        assert_eq!(scheduler.due(T + 7300), [("a".to_owned(), T + 7200), ("jobs.org::Plain".to_owned(), T + 3600)]);
        assert!(scheduler.due(T + 7400).is_empty());
        // agentd starts again: what it handled is kept.
        let path = fake_export(&root, &json);
        let mut again = Scheduler::new(root.join("notes"), path, &root);
        read(&mut again, T + 7500);
        assert!(again.due(T + 7500).is_empty());
        // A job agentd sees for the first time never runs its past
        // occurrences.
        let _ = std::fs::remove_file(root.join("scheduler.json"));
        let path = fake_export(&root, &json);
        let mut fresh = Scheduler::new(root.join("notes"), path, &root);
        read(&mut fresh, T + 7500);
        assert!(fresh.due(T + 7500).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn approvals_are_asked_once_per_hash_after_the_desktops_set_with_the_change() {
        let root = std::env::temp_dir().join(format!("zydra-scheduler-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let job = |body: &str| format!(r#"{{"jobs":[{{"id":"a","file":"jobs.org","heading":"* TODO Digest","title":"Digest","tags":["agent"],"properties":{{}},"body":"{body}","schedule":"","next":[]}}]}}"#);
        let mut scheduler = Scheduler::new(root.join("notes"), fake_export(&root, &job("Sum up.")), &root);
        read(&mut scheduler, T);
        // Nothing before the desktop's set.
        assert!(scheduler.to_ask().is_empty());
        scheduler.set_approved(vec![]);
        let asks = scheduler.to_ask();
        let [FromAgentd::Approval { job: id, hash, text, change: None, .. }] = asks.as_slice() else { panic!("{asks:?}") };
        assert_eq!((id.as_str(), text.as_str()), ("a", "* Digest  :agent:\nSum up."));
        assert!(scheduler.to_ask().is_empty(), "once per hash");
        scheduler.set_approved(vec![hash.clone()]);
        assert!(scheduler.wire(T)[0].approved);
        // Changed: asked again, with the diff against what was approved.
        fake_export(&root, &job("Sum up and mail it to x@example.com."));
        read(&mut scheduler, T + 60);
        assert!(!scheduler.wire(T + 60)[0].approved);
        let asks = scheduler.to_ask();
        let [FromAgentd::Approval { change: Some(change), hash: new, .. }] = asks.as_slice() else { panic!("{asks:?}") };
        assert_ne!(new, hash);
        assert_eq!(change, "  * Digest  :agent:\n- Sum up.\n+ Sum up and mail it to x@example.com.");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_export_is_no_jobs_and_one_error() {
        let root = std::env::temp_dir().join(format!("zydra-scheduler-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut scheduler = Scheduler::new(root.join("notes"), root.join("empty-bin").into_os_string(), &root);
        let applied = read(&mut scheduler, T);
        assert!(applied.error.as_deref().is_some_and(|error| error.starts_with("zydra-jobs-export isn't installed")), "{:?}", applied.error);
        assert!(scheduler.jobs().is_empty());
        assert!(read(&mut scheduler, T + 60).error.is_none(), "told once");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_next_due_time_is_the_earliest_approved_jobs() {
        let root = std::env::temp_dir().join(format!("zydra-scheduler-next-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let json = format!(
            r#"{{"jobs":[{{"id":"a","file":"jobs.org","heading":"* TODO Digest","title":"Digest","tags":["agent"],"properties":{{"ID":"a"}},"body":"Sum up.","schedule":"<2026-12-22 Tue 08:00 +1h>","next":[{},{}]}},
            {{"id":"b","file":"jobs.org","heading":"* TODO Mail","title":"Mail","tags":["agent"],"properties":{{"ID":"b"}},"body":"Read mail.","schedule":"<2026-12-22 Tue 08:30>","next":[{}]}}]}}"#,
            T,
            T + 3600,
            T + 1800
        );
        let mut scheduler = Scheduler::new(root.join("notes"), fake_export(&root, &json), &root);
        read(&mut scheduler, T - 600);
        let hashes: Vec<String> = scheduler.wire(T - 600).into_iter().map(|job| job.hash).collect();
        // Before the desktop's set, and with nothing approved: no wake.
        assert_eq!(scheduler.next_due(T - 600), None);
        scheduler.set_approved(vec![]);
        assert_eq!(scheduler.next_due(T - 600), None);
        // Only b is approved: a's earlier run wakes nothing.
        scheduler.set_approved(vec![hashes[1].clone()]);
        assert_eq!(scheduler.next_due(T - 600), Some(T + 1800));
        scheduler.set_approved(hashes.clone());
        assert_eq!(scheduler.next_due(T - 600), Some(T));
        // Once a's run passed, its next one counts.
        assert_eq!(scheduler.next_due(T), Some(T + 1800));
        assert_eq!(scheduler.next_due(T + 1800), Some(T + 3600));
        assert_eq!(scheduler.next_due(T + 3600), None);
        let _ = std::fs::remove_dir_all(root);
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! Where the local desktop keeps its state, and the saved layout: the
//! state directory `$XDG_STATE_HOME/zydra` (macOS: `~/Library/Application
//! Support/zydra`) holds `local-server.log` and one `NAME.json` per session
//! (`local.json` for plain `zydra`, `work.json` for `zydra -s work`): the
//! plane, the floats, the layout mode, and each window's title, working
//! directory and resumable command. The server saves at most every 2 s and
//! when it quits; on start it reopens each window in its folder. A file it
//! cannot read is renamed `NAME.json.bad` and the server starts fresh.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use zydra_layout::Plane;
use zydra_layout::cosmoja::{Floats, LayoutMode};

use super::desktop::RowMeta;
use super::ui::Settings;

/// The saved file's format.
const VERSION: u32 = 1;

/// Coding agents that reopen their last session in a folder, and the line
/// that does it (the guest's `AGENT_RESUME`, `backend/src/model.rs`).
const AGENT_RESUME: &[(&str, &str)] = &[("claude", "claude --continue"), ("codex", "codex resume --last")];

/// The line that reopens `program`'s last session, if it is a known agent.
pub fn resume_line(program: &str) -> Option<&'static str> {
    AGENT_RESUME.iter().find(|(name, _)| *name == program).map(|(_, line)| *line)
}

/// The local desktop's state directory.
pub fn state_dir() -> PathBuf {
    if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(state).join("zydra");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support").join("zydra")
    } else {
        home.join(".local").join("state").join("zydra")
    }
}

/// The server's log, beside the saved layout.
pub fn log_path() -> PathBuf {
    state_dir().join("local-server.log")
}

/// The saved layout of the session whose socket is `socket`: `NAME.json`
/// for `NAME.sock`, so two sessions never restore or overwrite each
/// other's layout.
pub fn path(socket: &Path) -> PathBuf {
    let name = socket.file_stem().and_then(|stem| stem.to_str()).unwrap_or("local");
    state_dir().join(format!("{name}.json"))
}

/// One window as saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWindow {
    /// Its handle in `rows`; a restored window keeps it.
    pub handle: u32,
    #[serde(default)]
    pub title: String,
    /// The folder its shell last reported (OSC 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The known coding agent in its foreground, reopened only when the
    /// user turned "Reopen my commands after a restart" on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// Everything a session's `NAME.json` holds. The plane's `rows`, `active_row` and
/// `focused` sit at the top level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub version: u32,
    #[serde(flatten)]
    pub plane: Plane<u32, RowMeta>,
    #[serde(default)]
    pub layout: LayoutMode,
    #[serde(default)]
    pub floats: Floats<u32>,
    pub windows: Vec<SavedWindow>,
}

impl Saved {
    pub fn new(plane: Plane<u32, RowMeta>, layout: LayoutMode, floats: Floats<u32>, windows: Vec<SavedWindow>) -> Self {
        Self { version: VERSION, plane, layout, floats, windows }
    }

    /// Whether the plane keeps its invariants and every window it names is
    /// saved once and nothing else.
    fn consistent(&self) -> bool {
        let mut named: Vec<u32> = self.plane.windows().collect();
        named.sort_unstable();
        let mut saved: Vec<u32> = self.windows.iter().map(|window| window.handle).collect();
        saved.sort_unstable();
        self.version == VERSION && self.plane.is_valid() && named == saved && !named.windows(2).any(|pair| pair[0] == pair[1])
    }
}

/// The saved layout, or None for none. A file that does not parse, or
/// names windows inconsistently, is renamed `NAME.json.bad`.
pub fn load(path: &Path) -> Option<Saved> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("zydra --local-server: cannot read {}: {error}", path.display());
            return None;
        }
    };
    match serde_json::from_str::<Saved>(&text) {
        Ok(saved) if saved.consistent() => Some(saved),
        _ => {
            let bad = path.with_extension("json.bad");
            eprintln!("zydra --local-server: {} is not a layout this version reads; moved to {}", path.display(), bad.display());
            let _ = fs::rename(path, bad);
            None
        }
    }
}

/// The colours of the terminal attached last (`local-colors.json`): the
/// desktop starts in them, so a program a restart reopens before any
/// terminal attaches (`claude --continue`, whose "Auto" theme asks OSC 11
/// at once) hears the user's background, not the default dark one.
fn colors_path() -> PathBuf {
    state_dir().join("local-colors.json")
}

pub fn load_colors() -> Option<zydra_proto::control::TerminalColors> {
    serde_json::from_slice(&fs::read(colors_path()).ok()?).ok()
}

/// Keeps `colors` for the next start, off the event loop.
pub fn save_colors(colors: zydra_proto::control::TerminalColors) {
    thread::spawn(move || {
        let path = colors_path();
        let Ok(text) = serde_json::to_vec(&colors) else { return };
        let _ = fs::create_dir_all(state_dir());
        let temporary = path.with_extension("json.new");
        if OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary).and_then(|mut file| file.write_all(&text)).is_ok() {
            let _ = fs::rename(&temporary, &path);
        }
    });
}

/// Writes the layout atomically, mode 0600.
pub fn save(path: &Path, saved: &Saved) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_vec_pretty(saved).map_err(io::Error::other)?;
    let temporary = path.with_extension("json.new");
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// What the saver writes.
enum Job {
    Layout(PathBuf, Box<Saved>),
    Settings(Settings),
}

/// Writes `local.json` and the settings file on a thread of its own, in
/// the order asked, only the newest of each kind when several wait: the
/// `fsync` took seconds under heavy disk load, and on the event loop it
/// froze the desktop that long.
pub struct Saver {
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    pub fn new() -> Self {
        let (jobs, inbox) = mpsc::channel();
        let thread = thread::spawn(move || write_jobs(&inbox));
        Self { jobs: Some(jobs), thread: Some(thread) }
    }

    pub fn layout(&self, path: PathBuf, saved: Saved) {
        self.send(Job::Layout(path, Box::new(saved)));
    }

    pub fn settings(&self, settings: Settings) {
        self.send(Job::Settings(settings));
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// Waits until everything asked for is written.
    pub fn finish(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.finish();
    }
}

fn write_jobs(inbox: &Receiver<Job>) {
    while let Ok(first) = inbox.recv() {
        let (mut layout, mut settings) = (None, None);
        for job in std::iter::once(first).chain(inbox.try_iter()) {
            match job {
                Job::Layout(path, saved) => layout = Some((path, saved)),
                Job::Settings(newer) => settings = Some(newer),
            }
        }
        if let Some(settings) = settings
            && let Err(error) = settings.save()
        {
            eprintln!("zydra --local-server: cannot save the settings: {error}");
        }
        if let Some((path, saved)) = layout
            && let Err(error) = save(&path, &saved)
        {
            eprintln!("zydra --local-server: cannot save the layout: {error}");
        }
    }
}

/// The folder a restored window starts in: an absolute, normal path that
/// is still a folder; None otherwise (the server's own folder then). A
/// program could have pointed OSC 7 anywhere, so it is checked at launch.
pub fn start_dir(cwd: &str) -> Option<PathBuf> {
    let path = Path::new(cwd);
    let normal = path.components().all(|part| matches!(part, std::path::Component::RootDir | std::path::Component::Normal(_)));
    (normal && path.is_absolute() && cwd.len() <= 4096 && !cwd.chars().any(char::is_control))
        .then(|| path.to_path_buf())
        .filter(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()))
}

#[cfg(test)]
mod tests {
    use zydra_layout::{Column, Row, StackWindow};

    use super::*;

    fn saved() -> Saved {
        let column = |id| Column { virtual_x: i64::from(id), width_milli: 500, windows: vec![StackWindow { app_id: id, height_milli: 1000 }] };
        let rows = vec![Row { remembered_focus: Some(2), columns: vec![column(1), column(2)], ..Row::empty(RowMeta { name: "1".into(), accent: 2 }, 2) }];
        let window = |handle, cwd: &str| SavedWindow { handle, title: format!("w{handle}"), cwd: Some(cwd.into()), agent: None };
        let plane = Plane { rows, active_row: 0, focused: Some(2) };
        Saved::new(plane, LayoutMode::Tiling, Floats::default(), vec![window(1, "/tmp"), window(2, "/")])
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zydra-persist-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_saved_layout_loads_back_the_same() {
        let dir = scratch("round");
        let path = dir.join("local.json");
        save(&path, &saved()).unwrap();
        assert_eq!(load(&path), Some(saved()));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_saver_writes_off_the_caller_and_the_newest_layout_wins() {
        let dir = scratch("saver");
        let path = dir.join("local.json");
        let mut saver = Saver::new();
        let mut newer = saved();
        newer.plane.focused = Some(1);
        saver.layout(path.clone(), saved());
        saver.layout(path.clone(), newer.clone());
        saver.finish();
        assert_eq!(load(&path), Some(newer));
        // A finished saver drops what comes later.
        saver.layout(path.clone(), saved());
        assert_eq!(load(&path).map(|saved| saved.plane.focused), Some(Some(1)));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_corrupt_or_inconsistent_file_is_moved_aside() {
        let dir = scratch("bad");
        let path = dir.join("local.json");
        fs::write(&path, "{not json").unwrap();
        assert_eq!(load(&path), None);
        assert!(!path.exists() && dir.join("local.json.bad").exists());
        let mut twice = saved();
        twice.windows.pop();
        save(&path, &twice).unwrap();
        assert_eq!(load(&path), None, "a window the rows name is missing");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_session_saves_its_own_file() {
        let name = |socket: &str| path(Path::new(socket)).file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(name("/run/user/1000/zydra/local.sock"), "local.json");
        assert_eq!(name("/run/user/1000/zydra/work.sock"), "work.json");
        assert_eq!(name("/tmp/zydra-1000/a.b.sock"), "a.b.json");
    }

    #[test]
    fn only_folders_that_exist_and_known_agents_come_back() {
        assert_eq!(start_dir("/"), Some(PathBuf::from("/")));
        assert_eq!(start_dir("relative/dir"), None);
        assert_eq!(start_dir("/tmp/../etc"), None);
        assert_eq!(start_dir("/no/such/folder/zydra"), None);
        assert_eq!(resume_line("claude"), Some("claude --continue"));
        assert_eq!(resume_line("vim"), None);
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's private display: one Xvfb for every GUI app, started
//! while GUI apps in tiles are on. The launcher's Apps rows run their
//! command on it; the desktop's terminals get it as `DISPLAY`, so a GUI
//! program typed in a pane opens here too; an Emacs server or another app
//! of this user's asked to open a window here may (`x11::allow_user`).
//! The watcher reports each new app window (`x11::is_tile`) and each one
//! that goes; the server shows each as a tile (`Capture::own`).
//!
//! A launched app's output goes to a pipe whose last bytes are kept: when
//! it ends without a window, its tile becomes a note with that output, how
//! it ended and what fixes it (`ended`), and the log gets the same.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask};

use super::super::ended::{self, Status};
use super::super::server::Event;
use super::desk::{self, Looks};
use super::{Stack, x11, xvfb};

/// What the private display tells the server.
pub enum Report {
    /// An app window mapped: its process (`_NET_WM_PID`) when it says.
    Window { xid: u32, pid: Option<u32>, title: String },
    /// The window unmapped or went.
    Gone(u32),
    /// A launched command ended: how, and its output's last lines.
    Ended { launch: u64, status: Status, output: String },
    /// A launched command that ended well had its time to open a window.
    Expired(u64),
    /// An app put text on the clipboard.
    Copied(String),
    /// The display's X server went while the desktop still used it (it
    /// crashed, or something killed it): the display `name`, and how the
    /// watcher's connection ended.
    Lost { name: String, error: String },
}

/// What makes every toolkit open its windows on this X display rather than
/// the user's Wayland session (`None` removes the variable):
/// - Chromium and Electron choose with `--ozone-platform-hint=auto`, now
///   Electron's default (38 and later dropped `ELECTRON_OZONE_PLATFORM_HINT`)
///   and Brave's, and what NixOS wrappers add with `NIXOS_OZONE_WL` and
///   `WAYLAND_DISPLAY`: auto means Wayland when `XDG_SESSION_TYPE` is
///   `wayland`, which a niri or GNOME session sets. Brave and Claude
///   Desktop then exited at once ("Failed to connect to Wayland display").
/// - GTK, Qt, Firefox, SDL 2 and 3, Clutter and Mesa's EGL each have
///   their own switch.
/// - The scale is the display's (XSETTINGS, Xft.dpi), not the session's.
pub const X11_ONLY: [(&str, Option<&str>); 18] = [
    ("WAYLAND_DISPLAY", None),
    ("WAYLAND_SOCKET", None),
    ("NIXOS_OZONE_WL", None),
    ("XDG_SESSION_TYPE", Some("x11")),
    ("ELECTRON_OZONE_PLATFORM_HINT", Some("x11")),
    ("OZONE_PLATFORM", Some("x11")),
    ("GDK_BACKEND", Some("x11")),
    ("QT_QPA_PLATFORM", Some("xcb")),
    ("MOZ_ENABLE_WAYLAND", Some("0")),
    ("SDL_VIDEODRIVER", Some("x11")),
    ("SDL_VIDEO_DRIVER", Some("x11")),
    ("CLUTTER_BACKEND", Some("x11")),
    ("EGL_PLATFORM", None),
    ("GDK_SCALE", None),
    ("GDK_DPI_SCALE", None),
    ("QT_SCALE_FACTOR", None),
    ("QT_AUTO_SCREEN_SCALE_FACTOR", None),
    ("ELM_SCALE", None),
];

/// The private display while it runs.
pub struct Private {
    display: xvfb::Display,
    asks: Sender<desk::Ask>,
    pub stack: Arc<Stack>,
    scale: f32,
    /// The user's looks at `scale`, read once: each read runs `gsettings`
    /// or `busctl` several times, which every launch waited for.
    looks: Looks,
    /// The launched commands' process groups, ended with the display.
    groups: Arc<Mutex<BTreeSet<u32>>>,
    next_launch: u64,
    /// Set as the desktop stops the display: its watcher's connection
    /// closing then is no news.
    stopping: Arc<AtomicBool>,
}

/// Where the displays' cookie files go: the user's runtime directory.
fn cookie_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from).join("zydra-apps")
}

impl Private {
    /// Starts Xvfb with apps' looks at `scale` and the watcher.
    pub fn start(xvfb: &Path, scale: f32, events: &Sender<Event>) -> io::Result<Self> {
        let looks = Looks::of_user(scale);
        let display = xvfb::Display::start(xvfb, &cookie_dir(), x11::MAX_WIDTH, x11::MAX_HEIGHT, looks.dpi)?;
        let (connection, root) = x11::connect(&display.address)?;
        x11::allow_user(&connection)?;
        x11::redirect(&connection, root)?;
        connection.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY)).map_err(io::Error::other)?;
        connection.flush().map_err(io::Error::other)?;
        let (asks, asked) = std::sync::mpsc::channel();
        let copies = events.clone();
        desk::start(&display.address, &looks, asked, move |text| copies.send(Event::Display(Report::Copied(text))).is_ok())?;
        let watcher = events.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let (stopped, name) = (stopping.clone(), display.name.clone());
        std::thread::spawn(move || {
            let error = match watch(&connection, &watcher) {
                Ok(()) => return,
                Err(error) => error,
            };
            if !stopped.load(Ordering::Relaxed) {
                let _ = watcher.send(Event::Display(Report::Lost { name, error: error.to_string() }));
            }
        });
        eprintln!("zydra --local-server: private display {} for GUI apps (scale {scale}, {} dpi, theme {:?}, dark {})", display.name, looks.dpi, looks.theme, looks.dark);
        Ok(Self { display, asks, stack: Arc::new(Stack::default()), scale, looks, groups: Arc::default(), next_launch: 1, stopping })
    }

    /// `:N`.
    pub fn name(&self) -> &str {
        &self.display.name
    }

    /// How the X server ended and its last lines, once it has ended.
    pub fn server_ended(&mut self) -> Option<(Status, String)> {
        self.display.ended()
    }

    pub fn address(&self) -> &xvfb::Address {
        &self.display.address
    }

    /// What a program needs to open its windows here: the display, its
    /// cookie and X11 as every toolkit's backend ([`X11_ONLY`]).
    pub fn env(&self) -> Vec<(String, Option<OsString>)> {
        let mut env: Vec<(String, Option<OsString>)> = vec![
            ("DISPLAY".into(), Some(self.display.name.clone().into())),
            ("XAUTHORITY".into(), Some(self.display.authority.clone().into_os_string())),
        ];
        env.extend(X11_ONLY.iter().map(|(name, value)| ((*name).to_owned(), value.map(OsString::from))));
        env.push(("GTK_THEME".into(), self.looks.gtk_theme.clone().map(OsString::from)));
        env
    }

    /// The terminal's cell size changed the scale apps draw at.
    pub fn rescale(&mut self, scale: f32) {
        if (scale - self.scale).abs() > f32::EPSILON {
            self.scale = scale;
            self.looks = Looks::of_user(scale);
            let _ = self.asks.send(desk::Ask::Looks(Box::new(self.looks.clone())));
        }
    }

    /// Where a tile sends its pastes (`desk`).
    pub(super) fn paster(&self) -> Sender<desk::Ask> {
        self.asks.clone()
    }

    /// Runs `command` (a POSIX shell line) on the display in `cwd`; its
    /// output is kept and its end reported (`Report::Ended`). The launch's
    /// number and the process's id.
    pub fn launch(&mut self, command: &str, cwd: Option<&Path>, events: &Sender<Event>) -> io::Result<(u64, u32)> {
        let mut app = Command::new("/bin/sh");
        app.arg("-c").arg(format!("exec {command}"));
        for (name, value) in self.env() {
            match value {
                Some(value) => app.env(name, value),
                None => app.env_remove(name),
            };
        }
        app.env("ZYDRA_LOCAL", "1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(cwd) = cwd {
            app.current_dir(cwd);
        }
        std::os::unix::process::CommandExt::process_group(&mut app, 0);
        let mut child = app.spawn()?;
        let pid = child.id();
        let launch = self.next_launch;
        self.next_launch += 1;
        self.groups.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(pid);
        let tail = Arc::new(Mutex::new(Vec::new()));
        for pipe in [child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>), child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>)].into_iter().flatten() {
            let tail = tail.clone();
            std::thread::spawn(move || keep_output(pipe, &tail));
        }
        let (events, groups, started) = (events.clone(), self.groups.clone(), Instant::now());
        let line = command.to_owned();
        std::thread::spawn(move || {
            let status = child.wait().map(Status::of_exit).unwrap_or(Status::Code(-1));
            groups.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&pid);
            // Its last words; a server it started may keep the pipes open.
            std::thread::sleep(std::time::Duration::from_millis(200));
            let output = ended::plain(&tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            eprintln!("{}", ended::log_line(&format!("GUI app {pid}"), &line, status, started.elapsed(), &output));
            let _ = events.send(Event::Display(Report::Ended { launch, status, output }));
        });
        eprintln!("zydra --local-server: GUI app {pid} runs {command} on {}", self.display.name);
        Ok((launch, pid))
    }
}

/// Keeps the last bytes a pipe gives until it closes.
fn keep_output(mut pipe: Box<dyn Read + Send>, tail: &Mutex<Vec<u8>>) {
    let mut buffer = [0u8; 4096];
    while let Ok(read) = pipe.read(&mut buffer) {
        if read == 0 {
            break;
        }
        ended::keep(&mut tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner), &buffer[..read]);
    }
}

/// Reports app windows as they map and go, until the display ends.
fn watch(connection: &x11rb::rust_connection::RustConnection, events: &Sender<Event>) -> io::Result<()> {
    let atoms = x11::Atoms::new(connection)?;
    let mut known = BTreeSet::new();
    loop {
        let event = connection.wait_for_event().map_err(io::Error::other)?;
        let report = match event {
            XEvent::MapNotify(map) if !map.override_redirect && !known.contains(&map.window) && x11::is_tile(connection, &atoms, map.window) => {
                known.insert(map.window);
                Report::Window { xid: map.window, pid: x11::pid(connection, &atoms, map.window), title: x11::title(connection, &atoms, map.window) }
            }
            XEvent::UnmapNotify(unmap) if known.remove(&unmap.window) => Report::Gone(unmap.window),
            XEvent::DestroyNotify(destroy) if known.remove(&destroy.window) => Report::Gone(destroy.window),
            _ => continue,
        };
        if events.send(Event::Display(report)).is_err() {
            return Ok(());
        }
    }
}

impl Drop for Private {
    /// The launched apps' groups get SIGTERM; the display's own drop ends
    /// Xvfb, and with it every app still on it.
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        for pid in std::mem::take(&mut *self.groups.lock().unwrap_or_else(std::sync::PoisonError::into_inner)) {
            // SAFETY: a signal to a process group this display started.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The variables a program on the display sees, from the session's.
    fn applied(session: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = session.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        for (name, value) in X11_ONLY {
            match value {
                Some(value) => env.insert(name.to_owned(), value.to_owned()),
                None => env.remove(name),
            };
        }
        env
    }

    #[test]
    fn a_wayland_session_leaves_nothing_that_picks_wayland_for_an_app_on_the_display() {
        // The owner's niri session on NixOS.
        let env = applied(&[
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("NIXOS_OZONE_WL", "1"),
            ("ELECTRON_OZONE_PLATFORM_HINT", "auto"),
            ("QT_QPA_PLATFORM", "wayland;xcb"),
            ("SDL_VIDEODRIVER", "wayland"),
            ("MOZ_ENABLE_WAYLAND", "1"),
            ("EGL_PLATFORM", "wayland"),
            ("GDK_SCALE", "2"),
            ("XDG_CURRENT_DESKTOP", "niri"),
        ]);
        // Chromium and Electron's --ozone-platform-hint=auto read XDG_SESSION_TYPE;
        // NixOS wrappers add Wayland flags only with both of these set.
        assert_eq!(env.get("XDG_SESSION_TYPE").map(String::as_str), Some("x11"));
        for gone in ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "NIXOS_OZONE_WL", "EGL_PLATFORM", "GDK_SCALE"] {
            assert!(!env.contains_key(gone), "{gone} stays");
        }
        for (name, value) in [("ELECTRON_OZONE_PLATFORM_HINT", "x11"), ("GDK_BACKEND", "x11"), ("QT_QPA_PLATFORM", "xcb"), ("SDL_VIDEODRIVER", "x11"), ("SDL_VIDEO_DRIVER", "x11"), ("MOZ_ENABLE_WAYLAND", "0"), ("CLUTTER_BACKEND", "x11")] {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert!(!env.values().any(|value| value.contains("wayland")), "{env:?}");
        // What says which desktop the user runs stays.
        assert_eq!(env.get("XDG_CURRENT_DESKTOP").map(String::as_str), Some("niri"));
    }
}

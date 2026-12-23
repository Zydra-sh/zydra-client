// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra --local-server SOCKET`: the local desktop. One thread owns all
//! state; PTY readers, the listener, the client's reader and the signal
//! pipe feed it events over a channel. After each burst of events it sends
//! what changed: a scene snapshot when the layout or a title changed, and
//! per pane on screen only the damaged rows that differ from what the
//! client holds. It answers one client at a time; a new connection takes
//! over and the old one gets `Close { LEFT, "attached elsewhere" }`. A
//! client granted `WINDOW_PROVIDER` places the windows itself: it gets the
//! provider scene instead of the scene, sizes the windows it shows and
//! sends input addressed to a window (`provider_message`).
//!
//! Lifetime: it runs while any window is open. The last window closing
//! sends `Close { LEFT }` and ends it; so do Quit and SIGTERM, after every
//! window got SIGHUP (SIGKILL 3 s later). Detach closes the client with
//! `Close { LEFT, "detached" }` and keeps running.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use zydra_layout::cosmoja::LayoutMode;
use zydra_desktop_paint::brand::{Brand, Terminal};
use zydra_desktop_paint::palette::Colors;
use zydra_proto::control::{Capability, Close, Control, Limits, Resync, TerminalColors, Welcome, close, negotiate};
use zydra_proto::cosmoja::{Cosmoja, CosmojaInput, Dock, Glass};
use zydra_proto::frame::FrameReader;
use zydra_proto::input::{InputEvent, Key, KeyAction, Pointer, PointerAction, Scroll, mods};
use zydra_proto::scene::{Content, Edge, Notification, PanelDetail, PanelModel, Place, Rich, Scene, SceneSnapshot, Theme, Window as SceneWindow, window_flags};
use zydra_proto::provider::{Provider, ProviderSnapshot, ProvidedWindow, WindowEvent, WindowSize};
use zydra_proto::{ClipboardMessage, ClipboardTarget, Message, Rect, Screen};
use zydra_term_input::keymap::Command;

use super::capture::{self, Capture, Report};
use super::compat;
use super::embed;
use super::ended;
use super::cosmoja::{Act, Gestures as CosmojaGestures};
use super::desktop::{ACCENT_SLOTS, Desktop};
use super::emu;
use super::gestures::Gestures;
use super::keymap::{Dispatch, Keys};
use super::persist;
use super::overview::{self, Overview};
use super::socket;
use super::ui::{self, BarAction, RowView, View};
use super::window::{Launch, Window};
use crate::settings::{self, AppUse, Field, Loaded, Settings, Start};

mod docks;
mod frames;

/// How long Quit waits after SIGHUP before SIGKILL.
const HANGUP_GRACE: Duration = Duration::from_secs(3);
/// The log is moved aside past this size.
const LOG_LIMIT: u64 = 1 << 20;
/// Notifications the scene carries, the newest (as the guest sends).
const MAX_NOTIFICATIONS: usize = 16;
/// The most history rows one page answers (`Limits::history_page`).
const HISTORY_PAGE: u16 = 256;
/// The saved layout (`NAME.json`) is written at most this often.
const SAVE_EVERY: Duration = Duration::from_secs(2);
/// The session is looked at this often for changes no event reports.
const CENSUS_EVERY: Duration = Duration::from_secs(5);
/// Overlay handles start here, past any window's.
const OVERLAY_HANDLES: u32 = 1 << 30;
/// The client socket's send buffer, asked for (the kernel caps it at
/// `net.core.wmem_max`): a full-window picture in raw squares is about
/// 7 MB, which the default ~200 KB buffer took in about 35 turns between
/// the writer and the client, 13.6 ms a picture; at 4 MB, 3.3 ms
/// (2026-12-19, terminal-browser's animation).
const SEND_BUFFER: libc::c_int = 4 << 20;

pub(super) enum Event {
    Client(UnixStream),
    Bytes(u64, Vec<u8>),
    Gone(u64),
    /// A window's PTY output: handle, generation, bytes.
    Output(u32, u32, Vec<u8>),
    /// A window's PTY reached its end of output: handle, generation.
    Exited(u32, u32),
    /// A window's program ended: handle, generation, how.
    Status(u32, u32, ended::Status),
    /// The wait for the rest of an ended window's output is over.
    Settle(u32, u32),
    /// A playing video in the agent chat shows its next frame.
    VideoFrame,
    /// An open request in the chat can be allowed now.
    Answerable,
    /// SIGTERM.
    Terminate,
    /// Quit's grace is over.
    KillNow,
    /// Time for the layout save that waited.
    Save,
    /// The usage report's switch did not reach config.toml, and why.
    TelemetryUnsaved(String),
    /// Time to look for changes no event reports (`CENSUS_EVERY`).
    Census,
    /// A GUI app's capture: a picture, its title, or its end.
    Capture(u32, Report),
    /// The private display: an app window mapped or went, a launched app
    /// ended, an app copied.
    Display(capture::display::Report),
    /// A pixel app hosted in a window: joined, a picture, its title, left.
    Embed(u32, embed::Report),
    /// A terminal API request (`termapi`) and where its answer goes.
    TermApi(serde_json::Value, std::sync::mpsc::Sender<Result<serde_json::Value, String>>),
    /// A window's Kitty pictures drawn as its overlays (`overlay`).
    Overlay(u32, super::overlay::Drawn),
    /// A message from `zydra agentd` (`mux::agent`).
    Agent(zydra_agent_ui::wire::FromAgentd),
    /// agentd ended.
    AgentGone,
    /// No client came back in time: open cards are denied.
    CardsTimeout,
    /// An `offer_file` call's file was checked and hashed: the call,
    /// its session, and the file or why not (`context::prepare_offer`).
    Offered(u64, String, Result<zydra_agent_ui::context::Offer, String>),
}

/// What the client's writer thread writes, in order.
enum Out {
    /// Bytes, descriptors to pass with them (shared picture areas,
    /// `crate::shared`), and what to do once they are in the socket (a
    /// pixel window's grab may take its next picture).
    Bytes(Vec<u8>, Vec<std::os::fd::OwnedFd>, Option<Box<dyn FnOnce() + Send>>),
    /// The last bytes; then the connection ends.
    Close(Vec<u8>),
}

/// Writes to the client on a thread of its own, so a big picture going out
/// to a busy client never holds up the server's loop: keys, the pointer
/// and other windows' output go on meanwhile.
fn writer(mut stream: UnixStream) -> (Sender<Out>, thread::JoinHandle<()>) {
    let (send, outs) = std::sync::mpsc::channel::<Out>();
    let thread = thread::spawn(move || {
        for out in outs {
            match out {
                Out::Bytes(bytes, fds, done) => {
                    let started = std::time::Instant::now();
                    if send_bytes(&stream, &bytes, &fds).is_err() {
                        // The reader sees the end and reports it.
                        let _ = stream.shutdown(Shutdown::Both);
                        return;
                    }
                    if let Some(done) = done {
                        if capture::trace() {
                            eprintln!("writer: {} B in {:.2} ms at {:.3}", bytes.len(), started.elapsed().as_secs_f64() * 1000.0, capture::stamp());
                        }
                        done();
                    }
                }
                Out::Close(bytes) => {
                    let _ = stream.write_all(&bytes);
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
            }
        }
    });
    (send, thread)
}

/// `bytes` to the client, `fds` passed with them.
fn send_bytes(mut stream: &UnixStream, bytes: &[u8], fds: &[std::os::fd::OwnedFd]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if !fds.is_empty() {
        return crate::shared::send(stream, bytes, fds);
    }
    let _ = fds;
    stream.write_all(bytes)
}

/// The ping `Server::ask_to_notice` sends.
const NOTICE_PING: u64 = 0x6e6f_7469_6365;

/// Marks the pings that follow a scene with another agent chat in it: the
/// answer says the client has that scene. The rest is the chat's frame.
const SCENE_PING: u64 = 1 << 63;

struct Client {
    id: u64,
    stream: UnixStream,
    writer: Sender<Out>,
    /// The writer thread: `close_client` waits for it to write the `Close`.
    written: thread::JoinHandle<()>,
    reader: FrameReader,
    welcomed: bool,
    /// Asked for its [`NOTICE_PING`]'s answer.
    pinged: bool,
    rich: bool,
    clipboard: bool,
    /// Granted `PANEL_MODEL`: menus go as items too.
    models: bool,
    /// Granted `COSMOJA` (with the rich scene): the scene goes as a
    /// `CosmojaSnapshot` and the client draws the top bar, the dock and
    /// the frames.
    cosmoja: bool,
    /// Granted `TILE_RGBA` (offered by the local client alone): captured
    /// apps send raw 64x64 squares instead of PNGs.
    raw: bool,
    /// Granted `LOCAL_PACING`: a pixel window's next picture waits for the
    /// client's `TileShown` of its last.
    paced: bool,
    /// Granted `TILE_SHM`: pixel windows' pictures go in shared memory.
    shm: bool,
    /// The shared picture areas passed to this client, by id.
    passed: std::collections::HashSet<u32>,
    /// Granted `FILE_OFFER`: an agent's download button offers it the file.
    files: bool,
    /// Granted `PICTURES`: the chat's pictures go as scene images.
    pictures: bool,
    /// Granted `WINDOW_PROVIDER`: the client places the windows itself
    /// (`provider`), gets the provider scene instead of the scene and sends
    /// input addressed to a window.
    provider: bool,
    /// Granted `PROVIDER_DOCKS` (with `provider`): the side chat and the
    /// Feed go as docked panels the client places (`docks`), not as cards.
    docks: bool,
    /// Granted `CHAT_MODEL` (with `docks`): the side chat's dock comes as
    /// data as well (`docks::provider_chats`).
    chat_model: bool,
}

/// The menu or the launcher, when one is open over the desktop.
enum Open {
    Menu(ui::Menu),
    Launcher(ui::Launcher),
    /// Alt+Q's question, as the cloud asks it.
    Kill(ui::KillDialog),
}

struct Server {
    events: Sender<Event>,
    client: Option<Client>,
    next_client: u64,
    windows: BTreeMap<u32, Window>,
    /// GUI apps shown by capture, by window handle (`capture.rs`).
    captures: BTreeMap<u32, Capture>,
    /// A line to type into a new window once its shell first draws (its
    /// line editor is up then, so the terminal does not echo it twice).
    prefill: BTreeMap<u32, Vec<u8>>,
    desktop: Desktop,
    next_handle: u32,
    /// The last handle an overlay (a pane's pictures) took; far above the
    /// windows'.
    next_overlay: u32,
    revision: u64,
    scene_dirty: bool,
    out: Vec<u8>,
    keys: Keys,
    settings: Settings,
    /// `config.toml`, None without a home.
    config: Option<PathBuf>,
    /// The settings as the file holds them, as far as this server knows:
    /// what it read last and what it asked the saver to write since.
    synced: Settings,
    /// What the file got wrong, last shown.
    config_warnings: Vec<String>,
    /// The colours of the attached terminal (`Control::TerminalColors`),
    /// the defaults until one says.
    terminal_colors: TerminalColors,
    /// The colours the desktop draws in: the terminal's with
    /// `config.toml`'s `[theme]` over them.
    colors: TerminalColors,
    /// How often and when the launcher opened each app.
    app_use: BTreeMap<String, AppUse>,
    quitting: bool,
    /// The newest notifications the windows raised, oldest first.
    notifications: Vec<Notification>,
    next_notification: u64,
    /// This session's saved layout, `NAME.json` (`persist::path`).
    saved_path: PathBuf,
    /// The layout changed since the saved layout was written.
    persist_dirty: bool,
    /// An `Event::Save` is on its way.
    save_pending: bool,
    last_save: Instant,
    /// The window a pressed button's reports go to until its release.
    pointer_grab: Option<u32>,
    /// The window the last focus report went to.
    focus_reported: Option<u32>,
    /// Tiling's mouse gestures in progress.
    gestures: Gestures,
    /// Alt+M's menu or Alt+P's launcher.
    open: Option<Open>,
    /// Alt+E's workspace name editor in the status bar.
    editor: Option<ui::WorkspaceEditor>,
    /// The one-line pointers for what only a cloud desktop does.
    pointers: ui::CloudPointers,
    /// Cosmoja's drags, title bar presses and Alt+Tab in progress.
    cosmoja: CosmojaGestures,
    /// Writes `local.json` and the settings off the event loop.
    saver: persist::Saver,
    /// The windows' recognised programs, for the usage report.
    programs: super::programs::Watch,
    /// What the attached rich client holds: the next scene goes as the
    /// ops from it. `None` sends a snapshot.
    sent: Option<Sent>,
    /// A focus move found nothing that way: the next delta says so.
    bounce: Option<Edge>,
    /// Alt+Space's overview, while it is open.
    overview: Option<Overview>,
    /// The key whose press closed the overview: its release reaches no
    /// program (the guest's `suppress_key_release`).
    held_release: Option<String>,
    /// The private display GUI apps run on, while they are on.
    private: Option<capture::Private>,
    /// Apps the launcher started, until they end and their tile has its
    /// window or its note.
    launches: Vec<Launched>,
    /// Each pixel window's ring of shared pictures it last sent from
    /// (`crate::shared`): the client's `TileShown` frees its slots.
    rings: BTreeMap<u32, std::sync::Weak<crate::shared::Ring>>,
    /// Descriptors that go with the next write to the client.
    fds: Vec<std::os::fd::OwnedFd>,
    /// The agent: agentd, its sessions, the prompt box.
    agent: super::agent::Agent,
    /// The GUI apps the launcher started, by their tiles: name and command,
    /// what a restart opens again.
    apps: BTreeMap<u32, (String, String)>,
    /// The page each restored terminal-browser window was at, until the
    /// saver hears its live one.
    pages: BTreeMap<u32, String>,
    /// Each terminal's kept text and the `Window::output` it was taken at
    /// ("Keep terminal text").
    kept: BTreeMap<u32, (u64, String)>,
    /// What the restore at start did, for the first client once its first
    /// scene is out (a client takes the notifications in its first scene as
    /// history and shows no toast for them).
    notice: Option<(String, String)>,
    /// The provider scene a provider client holds: the next goes as the ops
    /// from it. `None` sends a snapshot.
    provider_sent: Option<ProviderSnapshot>,
    /// The window a provider client gives the keyboard (`Provider::Focus`),
    /// none while its focus is on another source's window: the window
    /// programs hear focus reports for.
    provider_focus: Option<u32>,
    /// The window whose Alt+Shift+S opened the side chat on a provider
    /// client: the side chat is its card and takes its keys.
    side_window: Option<u32>,
    /// The size a docks client gave each dock (`docks`), by dock handle.
    dock_sizes: BTreeMap<u32, WindowSize>,
    /// A playing video in the chat waits for its next frame's
    /// `Event::VideoFrame`.
    video_timer: bool,
    /// An open request waits until it can be allowed ([`Event::Answerable`]).
    answer_timer: bool,
    /// What the client's screen shows of the agent chat, and the panels of
    /// the scene being made.
    chat_output: zydra_agent_ui::output::Output,
    chat_sheets: std::cell::RefCell<Vec<zydra_agent_ui::output::Sheet>>,
    /// The side chat model's pictures as sent, by decoded file and frame
    /// ([`Server::provider_chats`]): the file is read and scaled once.
    chat_frames: std::cell::RefCell<std::collections::HashMap<(String, u32), (u16, u16, Vec<u8>)>>,
}

/// An app the launcher started on the private display.
struct Launched {
    launch: u64,
    pid: u32,
    /// Its tile, which takes the first app window it opens.
    handle: u32,
    name: String,
    command: String,
    started: Instant,
    /// Its tile has a window.
    shown: bool,
    /// It ended well with no window yet: how, and its output.
    ended: Option<(ended::Status, String)>,
}

/// A command line run as the launcher runs it: through the user's shell,
/// named `name` (its program, so the dock's pinned item finds it running);
/// a pixel app the window hosts (`embed`: terminal-browser, tode) runs
/// through `compat`, which gives its prebuilt Electron what NixOS lacks.
fn command_launch(command: &str, name: String, embed: bool, cwd: Option<PathBuf>) -> Launch {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let line = if embed { compat::shell_line(command) } else { format!("exec {command}") };
    Launch { program: Some(shell), args: vec!["-c".into(), line.into()], cwd, name: Some(name), embed, note: None, relaunch: None, line: Some(command.to_owned()) }
}

/// Whether process `pid` is `ancestor` or one of its descendants.
fn descends(pid: u32, ancestor: u32) -> bool {
    let mut pid = pid;
    for _ in 0..32 {
        if pid == ancestor {
            return true;
        }
        let Some(parent) = super::process::parent(pid) else { return false };
        if parent <= 1 {
            return false;
        }
        pid = parent;
    }
    false
}

/// The middle of content cell `cell` in pixels, for a GUI app's pointer
/// when the client sent no pixel position.
fn cell_centre(cell: (u32, u32), screen: Screen) -> (u32, u32) {
    let (width, height) = (u32::from(screen.cell_width.max(1)), u32::from(screen.cell_height.max(1)));
    (cell.0 * width + width / 2, cell.1 * height + height / 2)
}

/// The physical key a press and its release share: its code, else its
/// name.
fn key_identity(key: &Key) -> String {
    if key.code.is_empty() { key.key.clone() } else { key.code.clone() }
}

/// The edge a focus move goes towards, for the bounce when nothing is there.
fn bounce_edge(command: Command) -> Option<Edge> {
    match command {
        Command::FocusLeft => Some(Edge::Left),
        Command::FocusRight => Some(Edge::Right),
        Command::WorkspaceUp => Some(Edge::Top),
        Command::WorkspaceDown => Some(Edge::Bottom),
        _ => None,
    }
}

/// The scene a rich client was last sent.
#[derive(Clone)]
struct Sent {
    scene: SceneSnapshot,
    rich: Rich,
    cosmoja: Option<Cosmoja>,
    models: Vec<PanelModel>,
}

/// The brand scheme the desktop draws in: with "Zydra colours", the one
/// for the attached terminal's brightness.
fn brand_of(settings: &Settings, terminal: TerminalColors) -> Option<&'static Brand> {
    settings.zydra_colors.then(|| Brand::for_background(terminal.background))
}

/// The colours the desktop's programs are told and its default cells draw
/// in: the brand's terminal with "Zydra colours", else the attached
/// terminal's; `[theme]`'s over either.
fn desktop_colors(settings: &Settings, terminal: TerminalColors) -> TerminalColors {
    let base = match brand_of(settings, terminal) {
        Some(brand) => TerminalColors { foreground: brand.terminal.foreground, background: brand.terminal.background, palette: brand.terminal.palette },
        None => terminal,
    };
    settings.theme.apply(base)
}

/// Points stderr at the server's log, moving a log over 1 MiB aside first.
fn log_to_file() {
    let path = persist::log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > LOG_LIMIT) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        // SAFETY: both descriptors are open; dup2 replaces stderr atomically.
        unsafe {
            libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO);
        }
    }
}

static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_terminate(_: libc::c_int) {
    let fd = SIGNAL_PIPE.load(Ordering::Relaxed);
    let byte = 1u8;
    // SAFETY: write is async-signal-safe; the pipe outlives the process.
    unsafe {
        libc::write(fd, (&byte as *const u8).cast(), 1);
    }
}

/// SIGHUP is ignored (the server outlives the terminal that started it);
/// SIGTERM becomes `Event::Terminate`.
fn handle_signals(events: Sender<Event>) -> io::Result<()> {
    let mut fds = [0; 2];
    // SAFETY: fds has room for both ends.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    SIGNAL_PIPE.store(fds[1], Ordering::Relaxed);
    // SAFETY: SIG_IGN and a handler that only writes to a pipe.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGTERM, on_terminate as *const () as libc::sighandler_t);
    }
    let read = fds[0];
    thread::spawn(move || {
        let mut byte = 0u8;
        // SAFETY: reads one byte into a valid buffer.
        while unsafe { libc::read(read, (&mut byte as *mut u8).cast(), 1) } == 1 {
            if events.send(Event::Terminate).is_err() {
                break;
            }
        }
    });
    Ok(())
}

/// Runs the local desktop until its last window closes. `updated`: it takes
/// the place of an older zydra's, which its restore notice says.
pub fn serve(socket: &Path, updated: bool) -> io::Result<()> {
    log_to_file();
    let bound = socket::bind(socket).inspect_err(|error| eprintln!("zydra --local-server: {error}"))?;
    let (events, inbox) = mpsc::channel();
    if let Some(dir) = socket.parent() {
        embed::set_dir(dir);
        if let Err(error) = super::termapi::listen(dir.join(format!("terminal-browser-{}.sock", std::process::id())), events.clone()) {
            eprintln!("zydra --local-server: no terminal API: {error}");
        }
    }
    handle_signals(events.clone())?;
    let listener = bound.listener.try_clone()?;
    let accept = events.clone();
    let own = socket::own_uid();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // Another user's process is closed before a byte is read.
            if !socket::admit(socket::peer_uid(&stream), own) {
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
            if accept.send(Event::Client(stream)).is_err() {
                break;
            }
        }
    });
    let screen = Screen { cols: 120, rows: 40, cell_width: 0, cell_height: 0 };
    let config = settings::path();
    let Loaded { settings, warnings, .. } = config.as_deref().map(settings::load).unwrap_or_default();
    let app_use = config.as_deref().and_then(Path::parent).map(settings::load_app_use).unwrap_or_default();
    let terminal_colors = persist::load_colors().unwrap_or_else(emu::default_colors);
    // terminal-browser's and tode's Electron on NixOS (`compat`).
    compat::prepare();
    let unsaved = events.clone();
    let mut server = Server {
        events,
        client: None,
        next_client: 1,
        windows: BTreeMap::new(),
        captures: BTreeMap::new(),
        prefill: BTreeMap::new(),
        desktop: Desktop::new(screen),
        next_handle: 1,
        next_overlay: OVERLAY_HANDLES,
        revision: 0,
        scene_dirty: true,
        out: Vec::new(),
        keys: Keys::new(&settings.keys),
        colors: desktop_colors(&settings, terminal_colors),
        terminal_colors,
        synced: settings.clone(),
        settings,
        config_warnings: Vec::new(),
        app_use,
        quitting: false,
        notifications: Vec::new(),
        next_notification: 1,
        saved_path: persist::path(socket),
        persist_dirty: false,
        save_pending: false,
        last_save: Instant::now(),
        pointer_grab: None,
        focus_reported: None,
        gestures: Gestures::default(),
        open: None,
        editor: None,
        pointers: ui::CloudPointers::default(),
        cosmoja: CosmojaGestures::default(),
        saver: persist::Saver::new(config.clone(), move |error| {
            let _ = unsaved.send(Event::TelemetryUnsaved(error));
        }),
        programs: super::programs::Watch::start(),
        config,
        sent: None,
        bounce: None,
        overview: None,
        held_release: None,
        private: None,
        launches: Vec::new(),
        rings: BTreeMap::new(),
        fds: Vec::new(),
        agent: super::agent::Agent::new(socket.file_stem().and_then(|stem| stem.to_str()).unwrap_or("local")),
        apps: BTreeMap::new(),
        pages: BTreeMap::new(),
        kept: BTreeMap::new(),
        notice: None,
        provider_sent: None,
        provider_focus: None,
        side_window: None,
        dock_sizes: BTreeMap::new(),
        video_timer: false,
        answer_timer: false,
        chat_output: zydra_agent_ui::output::Output::default(),
        chat_sheets: std::cell::RefCell::default(),
        chat_frames: Default::default(),
    };
    server.agent.harness = server.settings.agent.clone();
    server.desktop.set_boxy(server.settings.boxy);
    if capture::wanted(&server.settings) {
        server.start_private();
    }
    // "Restore my windows after a restart" off: nothing saved is kept.
    let loaded = if server.settings.restore { persist::load(&server.saved_path) } else { persist::Loaded::Nothing };
    if !server.settings.restore {
        persist::remove(&server.saved_path);
    }
    server.notice = persist::unrestored(&loaded, updated);
    if let persist::Loaded::Saved(saved) = loaded {
        server.restore(saved, updated);
    }
    // The layout config.toml names, over a restored desktop's too: the
    // menu saves every switch there, so it differs only after an edit.
    server.set_layout(server.settings.layout);
    server.show_config_warnings(warnings);
    // Every few seconds the session is looked at for what no event
    // reports: a `cd` without OSC 7, an agent started, a browser's page.
    let census = server.events.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(CENSUS_EVERY);
            if census.send(Event::Census).is_err() {
                break;
            }
        }
    });
    if server.windows.is_empty() {
        // The spike's echo harness opens several columns at once.
        let columns = std::env::var("ZYDRA_LOCAL_COLUMNS").ok().and_then(|count| count.parse().ok());
        let zpkm = columns.is_none() && server.captures.is_empty() && server.settings.start.or_env() == Start::Zpkm && server.open_zpkm();
        if !zpkm {
            for _ in 0..columns.unwrap_or(1usize).clamp(1, 9) {
                server.open(Launch::shell(None))?;
            }
        }
    }
    let mut counted = 0;
    loop {
        if server.windows.len() != counted {
            counted = server.windows.len();
            bound.set_windows(counted);
        }
        let Ok(event) = inbox.recv() else { break };
        server.handle(event);
        while let Ok(event) = inbox.try_recv() {
            server.handle(event);
        }
        if server.windows.is_empty() && server.captures.is_empty() {
            let reason = if server.quitting { "the desktop quit" } else { "the last window closed" };
            // The private display ends with the server, quietly.
            eprintln!("zydra --local-server: the desktop ended: {reason}");
            server.close_client(close::LEFT, reason);
            break;
        }
        server.report_focus();
        server.flush();
        server.ask_to_notice();
        server.maybe_save();
    }
    // What waits to be written is on disk before the server ends.
    server.saver.finish();
    // Closing every window by hand ends the desktop: nothing to restore.
    // Quit saved the layout before it closed the windows.
    if !server.quitting {
        persist::remove(&server.saved_path);
    }
    drop(bound);
    Ok(())
}

impl Server {
    /// ZPKM's first screen (`Start::Zpkm`) on a desktop with nothing
    /// restored, where ZPKM is installed (`ui::zpkm_installed`): the agent
    /// chat docked on the left with the keys, and right of it Calendar
    /// above Brain (`Desktop::arrange_stacked`). The chat opens first, so
    /// the views start at their final size. False without ZPKM or when no
    /// window opened: the caller opens a shell, as plain Zydra starts.
    fn open_zpkm(&mut self) -> bool {
        let (Some(calendar), Some(brain)) = (ui::calendar_command(), ui::brain_command()) else { return false };
        self.open_side_chat(false);
        self.warm_agent();
        let mut opened = Vec::new();
        for command in [calendar, brain] {
            let handle = self.next_handle;
            if self.open(command_launch(&command, ui::program_name(&command).to_owned(), false, None)).is_ok() {
                opened.push(handle);
            }
        }
        match opened[..] {
            [] => {
                self.close_side_chat();
                return false;
            }
            [calendar, brain] => {
                self.desktop.arrange_stacked(calendar, brain);
                self.desktop.focus(calendar);
                self.after_layout();
            }
            _ => {}
        }
        true
    }

    /// A new window in a new column right of the focused one, focused.
    fn open(&mut self, launch: Launch) -> io::Result<()> {
        let handle = self.next_handle;
        self.next_handle += 1;
        self.desktop.insert(handle);
        let size = self.desktop.content_size(handle).unwrap_or_default();
        let accent = ((handle - 1) % ACCENT_SLOTS as u32) as u8;
        match Window::open(handle, size, self.cell(), launch, accent, self.emu_setup(), &self.events) {
            Ok(window) => {
                if let Some(embed) = window.embed.as_ref() {
                    embed.set_raw(self.client.as_ref().is_some_and(|client| client.raw));
                    embed.set_shm(self.client.as_ref().is_some_and(|client| client.shm));
                    embed.set_paced(self.client.as_ref().is_some_and(|client| client.paced));
                }
                self.windows.insert(handle, window);
                self.after_layout();
                Ok(())
            }
            Err(error) => {
                self.desktop.remove(handle);
                eprintln!("zydra --local-server: cannot open a window: {error}");
                Err(error)
            }
        }
    }

    /// Reopens a saved session (`persist::reopen`): each window with its
    /// old handle in its place, in its folder, running what the settings
    /// let come back; places nothing reopened go. What came back and what
    /// did not goes to the log, and to the first client as a notice.
    fn restore(&mut self, saved: persist::Saved, updated: bool) {
        use persist::{Kind, Reopen};
        // Before any window opens: their agent ids carry the epoch.
        self.agent.set_epoch(&saved.epoch);
        self.desktop.restore(saved.plane, saved.floats);
        let texts = if self.settings.keep_text { persist::load_texts(&self.saved_path) } else { BTreeMap::new() };
        let gui = capture::wanted(&self.settings);
        let commands = self.settings.resume_commands;
        let placed: Vec<u32> = self.desktop.plane.windows().collect();
        let mut summary = persist::Summary { updated, text_kept: self.settings.keep_text, ..persist::Summary::default() };
        for entry in saved.windows {
            let handle = entry.handle;
            if !placed.contains(&handle) || self.windows.contains_key(&handle) || self.captures.contains_key(&handle) {
                continue;
            }
            self.next_handle = self.next_handle.max(handle.saturating_add(1));
            let what = if !entry.title.is_empty() {
                entry.title.clone()
            } else {
                entry.name.clone().or_else(|| entry.command.clone()).unwrap_or_else(|| format!("window {handle}"))
            };
            let cwd = entry.cwd.as_deref().and_then(persist::start_dir);
            if let (Some(folder), None) = (&entry.cwd, &cwd) {
                summary.gone_folders.push(folder.clone());
            }
            // The folder it reported, until its shell reports again.
            let reported = entry.cwd.clone().filter(|_| cwd.is_some());
            // A plain shell comes back without the title its last program
            // set (a shell that ran Brain is not Brain); what reruns keeps
            // its title until it sets one again.
            let mut keep_title = true;
            let launch = match persist::reopen(&entry, commands, gui) {
                Reopen::No(why) => {
                    summary.lost.push((what, why.into()));
                    continue;
                }
                Reopen::App { name, command } => {
                    if self.open_app_in(Some(handle), &name, &command, cwd.as_deref()) {
                        summary.back += 1;
                        summary.reopened.push(name);
                    } else {
                        summary.lost.push((name, "it did not start".into()));
                    }
                    continue;
                }
                Reopen::Shell { resume } => {
                    let held = match entry.kind {
                        Kind::Command => entry.command.as_deref().map(|line| ui::program_name(line).to_owned()),
                        _ => entry.agent.clone().filter(|agent| persist::resume_line(agent).is_some()),
                    };
                    if let Some(held) = held.filter(|_| !commands) {
                        summary.as_shells.push(held);
                    }
                    keep_title = resume.is_some();
                    let mut launch = Launch::shell(cwd);
                    if let Some(line) = resume {
                        let shell = std::env::var_os("ZYDRA_LOCAL_SHELL").or_else(|| std::env::var_os("SHELL")).unwrap_or_else(|| "/bin/sh".into());
                        launch.program = Some(shell.clone());
                        launch.args = vec!["-c".into(), format!("{line}; exec \"$0\"").into(), shell];
                        summary.resumed.push(line.to_owned());
                    }
                    launch
                }
                Reopen::Command { line, name, embed } => {
                    summary.reopened.push(match (entry.kind, entry.url.as_deref()) {
                        (Kind::Browser, Some(url)) => format!("{name} at {url}"),
                        _ => name.clone(),
                    });
                    command_launch(&line, name, embed, cwd)
                }
            };
            let size = self.desktop.content_size(handle).unwrap_or_default();
            let accent = ((handle.saturating_sub(1)) % ACCENT_SLOTS as u32) as u8;
            match Window::open(handle, size, self.cell(), launch, accent, self.emu_setup(), &self.events) {
                Ok(mut window) => {
                    if keep_title {
                        window.title = entry.title;
                    }
                    window.cwd = reported;
                    if let Some(text) = texts.get(&handle) {
                        window.show_kept_text(text);
                    }
                    if let (Kind::Browser, Some(url)) = (entry.kind, entry.url) {
                        self.pages.insert(handle, url);
                    }
                    summary.back += 1;
                    self.windows.insert(handle, window);
                }
                Err(error) => {
                    eprintln!("zydra --local-server: cannot reopen window {handle}: {error}");
                    summary.lost.push((what, "it did not start".into()));
                }
            }
        }
        let gone: Vec<u32> = self.desktop.plane.windows().filter(|handle| !self.windows.contains_key(handle) && !self.captures.contains_key(handle)).collect();
        for handle in gone {
            self.desktop.remove(handle);
        }
        summary.workspaces = self.desktop.plane.rows.iter().filter(|row| !row.columns.is_empty()).count();
        self.after_layout();
        let (title, body) = summary.notice();
        eprintln!("zydra --local-server: {title}: {body}");
        self.notice = Some((title, body));
    }

    /// With the restore's notice to tell, pings a client behind its first
    /// scene. A client takes what its first read holds for history and shows
    /// no toast for it, so the notice goes once the client answers: it has
    /// read that scene.
    fn ask_to_notice(&mut self) {
        if self.notice.is_none() || self.scene_dirty {
            return;
        }
        let Some(client) = self.client.as_mut().filter(|client| client.welcomed && !client.pinged) else { return };
        client.pinged = true;
        self.send(&Message::Control(Control::Ping(NOTICE_PING)));
        self.write_out();
    }

    /// A window whose program ended closes, or holds (`ended`): its
    /// output stays with how it ended, until Enter, Esc or Alt+W.
    fn settle(&mut self, handle: u32) {
        let Some(window) = self.windows.get_mut(&handle) else { return };
        if window.end.held {
            return;
        }
        if window.holds() && !self.quitting {
            window.hold();
            if let Some(embed) = window.embed.as_mut().filter(|embed| embed.joined) {
                embed.left();
            }
            window.invalidate();
            self.scene_dirty = true;
            return;
        }
        if let (Some(status), false) = (window.end.status, window.end.closing.get()) {
            let command = window.launch().args.last().map_or_else(|| window.program.clone(), |line| line.to_string_lossy().into_owned());
            if status.failed() && window.launch().launched() {
                eprintln!("{}", ended::log_line(&format!("window {handle}"), &command, status, window.end.started.elapsed(), &ended::plain(&window.end.tail)));
            }
        }
        self.close_window(handle);
    }

    /// The rest of an ended program's output has a moment to arrive.
    fn settle_later(&self, handle: u32, generation: u32) {
        let events = self.events.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            let _ = events.send(Event::Settle(handle, generation));
        });
    }

    /// The window goes: its child reaped, its tile removed.
    fn close_window(&mut self, handle: u32) {
        if let Some(mut window) = self.windows.remove(&handle) {
            window.reap();
        }
        self.prefill.remove(&handle);
        self.agent.forget(handle);
        self.desktop.remove(handle);
        self.after_layout();
    }

    /// Gives every window its size (a provider's, else its tile's) and
    /// redraws the scene.
    fn after_layout(&mut self) {
        let screen = self.desktop.screen();
        let cell = (screen.cell_width, screen.cell_height);
        // Apps draw at the scale of the terminal's cells.
        if let Some(private) = self.private.as_mut().filter(|_| screen.cell_height > 0) {
            private.rescale(capture::scale_for(screen.cell_height));
        }
        for (handle, window) in &mut self.windows {
            if let Some(size) = self.desktop.content_size(*handle) {
                let changed = size != window.size;
                window.resize(size, cell);
                // A hosted pixel app draws at the window's new size.
                if let Some(embed) = window.embed.as_ref().filter(|embed| embed.joined && changed) {
                    embed.size("size", size.cols, size.rows, cell, None);
                }
            }
        }
        // A GUI app's window is its content in pixels.
        for (handle, capture) in &mut self.captures {
            if let Some((width, height)) = self.desktop.content_pixels(*handle) {
                capture.resize(width, height);
            }
        }
        self.scene_dirty = true;
        self.persist_dirty = true;
        self.refit_overview();
    }

    /// Starts the private display GUI apps run on, when it is not running
    /// and Xvfb is here; from then on new terminals get it (`DISPLAY`).
    fn start_private(&mut self) -> bool {
        if self.private.is_some() {
            return true;
        }
        let Some(xvfb) = capture::find_xvfb() else { return false };
        let scale = capture::scale_for(self.desktop.screen().cell_height);
        match capture::Private::start(&xvfb, scale, &self.events) {
            Ok(private) => {
                capture::set_pane_env(private.env());
                self.private = Some(private);
                true
            }
            Err(error) => {
                eprintln!("zydra --local-server: cannot start the private display ({}): {error}", xvfb.display());
                self.notify(None, "GUI apps", &format!("The private display for GUI apps did not start: {error}"));
                false
            }
        }
    }

    /// A new pixel tile right of the focused window: its handle and size
    /// in pixels.
    fn new_tile(&mut self) -> (u32, (u32, u32), u8) {
        let handle = self.next_handle;
        self.next_handle += 1;
        // Edge to edge in its tile, as the guest's browser windows.
        self.desktop.set_pixels(handle);
        self.desktop.insert(handle);
        let size = self.desktop.content_size(handle).unwrap_or_default();
        let screen = self.desktop.screen();
        let pixels = (u32::from(size.cols) * u32::from(screen.cell_width.max(1)), u32::from(size.rows) * u32::from(screen.cell_height.max(1)));
        (handle, pixels, ((handle - 1) % ACCENT_SLOTS as u32) as u8)
    }

    /// Runs a GUI app (`name`, a POSIX shell `command`) on the private
    /// display; its tile shows its first window. False when there is no
    /// private display.
    fn open_app(&mut self, name: &str, command: &str) -> bool {
        let cwd = self.desktop.active().and_then(|handle| self.windows.get(&handle)).and_then(Window::folder).and_then(|dir| persist::start_dir(&dir));
        self.open_app_in(None, name, command, cwd.as_deref())
    }

    /// `open_app` in a new tile, or in the place `at` a restore kept for
    /// it; false when it did not start there.
    fn open_app_in(&mut self, at: Option<u32>, name: &str, command: &str, cwd: Option<&Path>) -> bool {
        if !self.start_private() {
            return false;
        }
        let Some(private) = self.private.as_mut() else { return false };
        let (launch, pid) = match private.launch(command, cwd, &self.events) {
            Ok(started) => started,
            Err(error) => {
                eprintln!("zydra --local-server: cannot start {command}: {error}");
                if at.is_some() {
                    return false;
                }
                self.notify(None, name, &format!("{name} did not start: {error}"));
                return true;
            }
        };
        let (handle, pixels, accent) = match at {
            Some(handle) => {
                self.desktop.mark_pixels(handle, true);
                let size = self.desktop.content_size(handle).unwrap_or_default();
                let screen = self.desktop.screen();
                let pixels = (u32::from(size.cols) * u32::from(screen.cell_width.max(1)), u32::from(size.rows) * u32::from(screen.cell_height.max(1)));
                (handle, pixels, ((handle.saturating_sub(1)) % ACCENT_SLOTS as u32) as u8)
            }
            None => {
                self.record_use(name);
                self.new_tile()
            }
        };
        let Some(private) = self.private.as_ref() else { return false };
        match Capture::own(handle, private, 0, Some(pid), name, accent, pixels, &self.events) {
            Ok(capture) => {
                capture.set_raw(self.client.as_ref().is_some_and(|client| client.raw));
                capture.set_shm(self.client.as_ref().is_some_and(|client| client.shm));
                capture.set_paced(self.client.as_ref().is_some_and(|client| client.paced));
                self.captures.insert(handle, capture);
                self.apps.insert(handle, (name.to_owned(), command.to_owned()));
                self.launches.push(Launched { launch, pid, handle, name: name.to_owned(), command: command.to_owned(), started: Instant::now(), shown: false, ended: None });
            }
            Err(error) => {
                eprintln!("zydra --local-server: cannot show {command}: {error}");
                self.desktop.remove(handle);
                if at.is_some() {
                    return false;
                }
            }
        }
        self.after_layout();
        true
    }

    /// The launcher's Apps rows list the most used first.
    fn record_use(&mut self, name: &str) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
        let used = self.app_use.entry(name.to_owned()).or_default();
        used.count = used.count.saturating_add(1);
        used.last = now;
        self.saver.app_use(self.app_use.clone());
    }

    /// Hands the settings the session changed since the file last had
    /// them to the saver, which writes just those into config.toml.
    fn save_settings(&mut self) {
        let fields = self.synced.changed(&self.settings);
        if fields.is_empty() {
            return;
        }
        self.synced = self.settings.clone();
        self.saver.settings(self.settings.clone(), fields);
    }

    /// Reads config.toml again (a terminal attached): each setting the file
    /// changed since this server last read or wrote it replaces the
    /// session's, and takes effect now. Not while a menu change is still on
    /// its way to the file (that would read as the file changing it back),
    /// nor from a file that does not parse.
    fn reload_settings(&mut self) {
        let Some(path) = self.config.clone() else { return };
        if self.saver.settings_pending() {
            return;
        }
        let loaded = settings::load(&path);
        self.show_config_warnings(loaded.warnings);
        if loaded.broken {
            return;
        }
        let fields = self.synced.changed(&loaded.settings);
        for &field in &fields {
            self.settings.take(&loaded.settings, field);
        }
        self.synced = loaded.settings;
        self.apply_settings(&fields);
    }

    /// Settings' usage report switch as the file has it now: `zydra
    /// telemetry off` typed in one of the windows changes it while a
    /// terminal stays attached.
    fn read_telemetry(&mut self) {
        if let Some(path) = &self.config
            && !self.saver.settings_pending()
        {
            let on = settings::telemetry(path);
            self.settings.telemetry = on;
            self.synced.telemetry = on;
        }
    }

    /// What settings changed from outside the menu do at once.
    fn apply_settings(&mut self, fields: &[Field]) {
        for field in fields {
            match field {
                Field::Keys => self.keys = Keys::new(&self.settings.keys),
                Field::Layout => self.set_layout(self.settings.layout),
                Field::Boxy => {
                    if self.desktop.set_boxy(self.settings.boxy) {
                        self.after_layout();
                    }
                }
                Field::Theme | Field::ZydraColors => self.apply_colors(),
                Field::GuiApps if capture::wanted(&self.settings) => {
                    self.start_private();
                }
                // As the menu's switches: restore off keeps nothing; on, or
                // its options changed, the next save says so.
                Field::Restore | Field::ResumeCommands | Field::KeepText => {
                    if !self.settings.restore {
                        self.saver.remove(self.saved_path.clone());
                    }
                    self.persist_dirty = true;
                }
                _ => {}
            }
        }
        if !fields.is_empty() {
            self.scene_dirty = true;
        }
    }

    /// What config.toml got wrong, as a notification and in the log, once
    /// per new set of warnings.
    fn show_config_warnings(&mut self, warnings: Vec<String>) {
        if warnings == self.config_warnings {
            return;
        }
        if !warnings.is_empty() {
            let name = self.config.as_deref().map_or_else(|| settings::FILE.to_owned(), |path| path.display().to_string());
            for warning in &warnings {
                eprintln!("zydra --local-server: {name}: {warning}");
            }
            self.notify(None, &format!("{} has a problem", settings::FILE), &warnings.join("\n"));
        }
        self.config_warnings = warnings;
    }

    /// What the private display reported.
    fn display_report(&mut self, report: capture::display::Report) {
        use capture::display::Report as Display;
        match report {
            Display::Window { xid, pid, title } => {
                if self.captures.values().any(|capture| capture.xid() == xid) {
                    return;
                }
                // The launch it belongs to: its process (or a child of it),
                // else the oldest launch still waiting for a window (an
                // Emacs server opens the frame emacsclient asked for).
                let index = self
                    .launches
                    .iter()
                    .position(|launched| !launched.shown && pid.is_some_and(|pid| descends(pid, launched.pid)))
                    .or_else(|| self.launches.iter().position(|launched| !launched.shown && launched.started.elapsed() < Duration::from_secs(120)));
                if let Some(index) = index {
                    let launched = &mut self.launches[index];
                    launched.shown = true;
                    let handle = launched.handle;
                    if let Some(capture) = self.captures.get_mut(&handle) {
                        capture.attach(xid);
                        if !title.is_empty() {
                            capture.title = title;
                        }
                        eprintln!("zydra --local-server: window {handle} shows window {xid:#x} of {}", self.launches[index].command);
                        self.scene_dirty = true;
                        return;
                    }
                }
                // A window nobody here launched (typed in a terminal, or an
                // app's second window): a tile of its own.
                if self.private.is_none() {
                    return;
                }
                let name = pid.and_then(super::process::name).map(|name| name.trim_start_matches('.').trim_end_matches("-wrapped").to_owned()).filter(|name| !name.is_empty()).unwrap_or_else(|| "app".into());
                let (handle, pixels, accent) = self.new_tile();
                let Some(private) = self.private.as_ref() else { return };
                match Capture::own(handle, private, xid, None, &name, accent, pixels, &self.events) {
                    Ok(mut capture) => {
                        if !title.is_empty() {
                            capture.title = title;
                        }
                        capture.set_raw(self.client.as_ref().is_some_and(|client| client.raw));
                        capture.set_shm(self.client.as_ref().is_some_and(|client| client.shm));
                        capture.set_paced(self.client.as_ref().is_some_and(|client| client.paced));
                        eprintln!("zydra --local-server: window {handle} shows window {xid:#x} ({name})");
                        self.captures.insert(handle, capture);
                    }
                    Err(error) => {
                        eprintln!("zydra --local-server: cannot show window {xid:#x}: {error}");
                        self.desktop.remove(handle);
                    }
                }
                self.after_layout();
            }
            Display::Gone(xid) => {
                let gone: Vec<u32> = self.captures.iter().filter(|(_, capture)| capture.xid() == xid).map(|(handle, _)| *handle).collect();
                for handle in gone {
                    self.captures.remove(&handle);
                    self.desktop.remove(handle);
                }
                self.after_layout();
            }
            Display::Ended { launch, status, output } => {
                let Some(index) = self.launches.iter().position(|launched| launched.launch == launch) else { return };
                if self.launches[index].shown {
                    self.launches.remove(index);
                } else if status.failed() {
                    let launched = self.launches.remove(index);
                    self.fail_launch(launched, status, &output);
                } else {
                    // It ended well with no window yet: a launcher that
                    // hands over to a running app (firefox, emacsclient -n)
                    // has a moment for the window to come.
                    let events = self.events.clone();
                    thread::spawn(move || {
                        thread::sleep(ended::QUICK);
                        let _ = events.send(Event::Display(Display::Expired(launch)));
                    });
                    self.launches[index].ended = Some((status, output));
                }
            }
            Display::Expired(launch) => {
                let Some(index) = self.launches.iter().position(|launched| launched.launch == launch) else { return };
                let mut launched = self.launches.remove(index);
                let (status, output) = launched.ended.take().unwrap_or((ended::Status::Code(0), String::new()));
                if !launched.shown {
                    self.fail_launch(launched, status, &output);
                }
            }
            Display::Copied(text) => {
                if text.len() <= zydra_proto::clipboard::MAX_TEXT && self.client.as_ref().is_some_and(|client| client.clipboard) {
                    self.send(&Message::Clipboard(ClipboardMessage::Copy { target: ClipboardTarget::Clipboard, text }));
                    self.write_out();
                }
            }
            Display::Lost { name, error } => {
                let Some(private) = self.private.as_mut().filter(|private| private.name() == name) else { return };
                // Xvfb has a moment to be reaped after its socket closed.
                let deadline = Instant::now() + Duration::from_millis(500);
                let mut ended = private.server_ended();
                while ended.is_none() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(20));
                    ended = private.server_ended();
                }
                let how = match &ended {
                    Some((status, said)) if said.is_empty() => format!("Xvfb ended with {}", status.words()),
                    Some((status, said)) => format!("Xvfb ended with {}: {said}", status.words()),
                    None => format!("its connection closed ({error})"),
                };
                eprintln!("zydra --local-server: the private display {name} went while in use: {how}; GUI apps get a new one");
                // Its tiles close as their grabs fail; terminals and apps
                // opened from now on get the new display.
                self.private = None;
                capture::set_pane_env(Vec::new());
                if capture::wanted(&self.settings) {
                    self.start_private();
                }
                self.notify(None, "GUI apps", &format!("The private display for GUI apps ended ({how}). Apps opened from now on start on a new one."));
            }
        }
    }

    /// A launched app ended with no window: its tile becomes a note with
    /// its output, how it ended and what fixes it, in the same place.
    fn fail_launch(&mut self, launched: Launched, status: ended::Status, output: &str) {
        let handle = launched.handle;
        if self.captures.remove(&handle).is_none() {
            return;
        }
        let ran = launched.started.elapsed();
        let hint = ended::hint(ui::program_name(&launched.command), status, output);
        if let Some(hint) = &hint {
            eprintln!("zydra --local-server: GUI app {}: {hint}", launched.pid);
        }
        let mut text = format!("\x1b[1m{}\x1b[0m did not open a window.\n\x1b[2m$ {}\x1b[0m\n", launched.name, launched.command);
        for line in ended::last_lines(output, 40) {
            text.push_str(line);
            text.push('\n');
        }
        if status.failed() || !output.trim().is_empty() {
            text.push_str(&ended::notice(&launched.name, status, ran, hint.as_deref()).replace("\r\n", "\n"));
        } else {
            text.push_str(&ended::notice(&launched.name, status, ran, Some("It ended without an error and without a window: an app that hands its windows to one already running elsewhere (on your own desktop) opens them there.")).replace("\r\n", "\n"));
        }
        self.desktop.mark_pixels(handle, false);
        let size = self.desktop.content_size(handle).unwrap_or_default();
        let accent = ((handle - 1) % ACCENT_SLOTS as u32) as u8;
        let launch = Launch::note(launched.name.clone(), text, Some((launched.name, launched.command)));
        match Window::open(handle, size, self.cell(), launch, accent, self.emu_setup(), &self.events) {
            Ok(window) => {
                self.windows.insert(handle, window);
            }
            Err(error) => {
                eprintln!("zydra --local-server: cannot open a note for window {handle}: {error}");
                self.desktop.remove(handle);
            }
        }
        self.after_layout();
    }

    /// "Capture a window": the desktop's own picker opens on the real
    /// screen; the tile shows the window it shares (`capture::portal`).
    fn open_window(&mut self, gst: PathBuf) {
        let handle = self.next_handle;
        self.next_handle += 1;
        self.desktop.set_pixels(handle);
        self.desktop.insert(handle);
        let size = self.desktop.content_size(handle).unwrap_or_default();
        let screen = self.desktop.screen();
        let pixels = (u32::from(size.cols) * u32::from(screen.cell_width.max(1)), u32::from(size.rows) * u32::from(screen.cell_height.max(1)));
        let accent = ((handle - 1) % ACCENT_SLOTS as u32) as u8;
        let capture = Capture::window(handle, accent, pixels, gst, &self.events);
        capture.set_raw(self.client.as_ref().is_some_and(|client| client.raw));
        capture.set_shm(self.client.as_ref().is_some_and(|client| client.shm));
        capture.set_paced(self.client.as_ref().is_some_and(|client| client.paced));
        self.captures.insert(handle, capture);
        self.after_layout();
        self.notify(Some(handle), "Capture a window", "Your desktop is asking which window to share: look for its dialog on your screen, outside this terminal.");
    }

    /// A notification of the local desktop's own, as the windows raise.
    fn notify(&mut self, window: Option<u32>, title: &str, body: &str) {
        if self.notifications.len() == MAX_NOTIFICATIONS {
            self.notifications.remove(0);
        }
        let id = self.next_notification;
        self.next_notification += 1;
        self.notifications.push(Notification { id, window, app: "zydra".into(), title: title.into(), body: body.into() });
        self.scene_dirty = true;
    }

    /// What a capture reported: a picture goes to the client as one commit
    /// of the tile family (a `Size` first when the client holds another);
    /// with no client, or the window off screen, it is dropped and the
    /// next goes whole.
    fn capture_report(&mut self, handle: u32, report: Report) {
        match report {
            Report::Exited => {
                if self.captures.remove(&handle).is_some() {
                    self.desktop.remove(handle);
                    self.after_layout();
                }
            }
            Report::Started { input } => {
                if let Some(capture) = self.captures.get_mut(&handle) {
                    capture.title = if input { "Shared window".into() } else { "Shared window (view only)".into() };
                    self.scene_dirty = true;
                }
                if !input {
                    self.notify(Some(handle), "View only", "Your desktop does not let Zydra click or type in other windows (it has no RemoteDesktop portal), so this tile shows the window without input.");
                }
            }
            Report::Failed(reason) => self.notify(None, "Capture a window", &reason),
            Report::Title(title) => {
                if let Some(capture) = self.captures.get_mut(&handle) {
                    capture.title = title;
                    self.scene_dirty = true;
                }
            }
            Report::Frame(frame) => {
                // The scene that makes it a pixel window goes first.
                if self.scene_dirty {
                    self.flush();
                }
                let on_screen = self.desktop.on_screen(handle);
                let attached = self.client.as_ref().is_some_and(|client| client.welcomed);
                // Raw squares and shared pictures only to a client that
                // took them (a new client may have come since the grab).
                let readable = frame.readable(self.client.as_ref().is_some_and(|client| client.raw), self.client.as_ref().is_some_and(|client| client.shm));
                let ring = frame.ring().cloned();
                let Some(capture) = self.captures.get_mut(&handle) else { return };
                let (count, bytes, grabbed, encoded) = (frame.rects.len(), frame.bytes(), frame.grabbed, frame.encoded);
                let messages = if attached && on_screen && readable { capture.sink.commit(handle, frame) } else { None };
                let Some(messages) = messages else {
                    capture.keyframe();
                    capture.consumed();
                    return;
                };
                if capture.sent_frames == 0 {
                    eprintln!("zydra --local-server: window {handle}'s first picture went {:.0} ms after its tile opened", capture.age() * 1000.0);
                }
                capture.sent_frames += 1;
                capture.sent_bytes += bytes as u64;
                // The spike's numbers: input to the picture that followed
                // it, grab to sent, and the running rate.
                if let Some(input) = capture.last_input.take() {
                    eprintln!(
                        "capture {handle}: input to picture {:.1} ms, grab to sent {:.1} ms, {count} rects {bytes} B, {} pictures in {:.1} s",
                        grabbed.saturating_duration_since(input).as_secs_f64() * 1000.0,
                        grabbed.elapsed().as_secs_f64() * 1000.0,
                        capture.sent_frames,
                        capture.age()
                    );
                } else if capture::trace() {
                    eprintln!(
                        "capture {handle}: picture {} at {:.3} s, encode {:.1} ms, grab to sent {:.1} ms, {count} rects {bytes} B",
                        capture.sink.commit,
                        capture.age(),
                        encoded.saturating_duration_since(grabbed).as_secs_f64() * 1000.0,
                        grabbed.elapsed().as_secs_f64() * 1000.0
                    );
                }
                self.pass_ring(handle, ring);
                for message in &messages {
                    self.send(message);
                }
                // The grab takes the next picture once this one is in the
                // socket.
                let done = self.captures.get(&handle).map(Capture::consumer);
                self.write_out_then(done);
            }
        }
    }

    /// What a window's hosted pixel app did: it joined (answered with
    /// `init`), drew a picture (one commit of the tile family, as a
    /// capture's), named its page, copied, or left (the window shows its
    /// cells again).
    fn embed_report(&mut self, handle: u32, report: embed::Report) {
        let screen = self.desktop.screen();
        let focused = self.desktop.active() == Some(handle);
        let colors = (self.colors.foreground, self.colors.background);
        match report {
            embed::Report::Joined => {
                // Edge to edge in its tile, as the guest's browser windows:
                // a picture the size of the terminal's inset was scaled
                // to the tile, and every Kitty tile image showed a seam.
                self.desktop.mark_pixels(handle, true);
                self.after_layout();
                let size = self.desktop.content_size(handle);
                let Some((window, size)) = self.windows.get_mut(&handle).zip(size) else { return };
                let Some(embed) = window.embed.as_mut() else { return };
                embed.joined = true;
                embed.resend();
                embed.size("init", size.cols, size.rows, (screen.cell_width, screen.cell_height), Some((focused, colors.0, colors.1)));
            }
            embed::Report::Frame(frame) => {
                // The scene that makes it a pixel window goes with the
                // first picture, before it.
                let attached = self.client.as_ref().is_some_and(|client| client.welcomed);
                let on_screen = self.desktop.on_screen(handle);
                let readable = frame.readable(self.client.as_ref().is_some_and(|client| client.raw), self.client.as_ref().is_some_and(|client| client.shm));
                let ring = frame.ring().cloned();
                let Some(embed) = self.windows.get_mut(&handle).and_then(|window| window.embed.as_mut()) else { return };
                let first = embed.sink.size.is_none();
                let messages = if attached && on_screen && readable && embed.joined { embed.sink.commit(handle, frame) } else { None };
                let Some(messages) = messages else {
                    // Off screen: it goes again when the window is back,
                    // as an app at rest sends no newer one.
                    embed.missed |= attached && !on_screen && embed.joined;
                    embed.keyframe();
                    embed.consumed();
                    return;
                };
                if first {
                    self.scene_dirty = true;
                    self.flush();
                }
                self.pass_ring(handle, ring);
                for message in &messages {
                    self.send(message);
                }
                let done = self.windows.get(&handle).and_then(|window| window.embed.as_ref()).map(embed::Embed::consumer);
                self.write_out_then(done);
            }
            embed::Report::Title(title) => {
                if let Some(window) = self.windows.get_mut(&handle) {
                    let title = super::osc::clean(&title, super::osc::MAX_TITLE);
                    if title != window.title {
                        window.title = title;
                        self.scene_dirty = true;
                    }
                }
            }
            embed::Report::Clipboard(text) => {
                if text.len() <= zydra_proto::clipboard::MAX_TEXT && self.client.as_ref().is_some_and(|client| client.clipboard) {
                    self.send(&Message::Clipboard(ClipboardMessage::Copy { target: zydra_proto::ClipboardTarget::Clipboard, text }));
                }
            }
            embed::Report::Left => {
                if let Some(window) = self.windows.get_mut(&handle)
                    && let Some(embed) = window.embed.as_mut()
                {
                    embed.left();
                    window.invalidate();
                    self.scene_dirty = true;
                }
                // Its cells again, inside the tile's border.
                self.desktop.mark_pixels(handle, false);
                self.after_layout();
            }
        }
    }

    /// A cell's size in pixels on the attached terminal.
    fn cell(&self) -> (u16, u16) {
        let screen = self.desktop.screen();
        (screen.cell_width, screen.cell_height)
    }

    /// The window whose pictures overlay `handle` is.
    fn overlay_owner(&self, handle: u32) -> Option<u32> {
        if handle < OVERLAY_HANDLES {
            return None;
        }
        self.windows.iter().find(|(_, window)| window.overlays.as_ref().is_some_and(|overlays| overlays.shown.iter().any(|shown| shown.handle == handle))).map(|(owner, _)| *owner)
    }

    /// A window's pictures drawn: the scene names its overlays (a new one
    /// before its first picture), then the pictures go.
    fn overlay_drawn(&mut self, handle: u32, drawn: super::overlay::Drawn) {
        use super::overlay::Shown;
        let attached = self.client.as_ref().is_some_and(|client| client.welcomed);
        let raw = self.client.as_ref().is_some_and(|client| client.raw);
        let Some(overlays) = self.windows.get_mut(&handle).and_then(|window| window.overlays.as_mut()) else { return };
        let mut old: Vec<Shown> = std::mem::take(&mut overlays.shown);
        let mut messages = Vec::new();
        let mut moved = old.len() != drawn.groups.len();
        let mut refused = false;
        for (overlay, rect, frame) in drawn.groups {
            let mut shown = match old.iter().position(|shown| shown.handle == overlay) {
                Some(at) => old.swap_remove(at),
                None => {
                    moved = true;
                    Shown { handle: overlay, rect, sink: Default::default() }
                }
            };
            moved |= shown.rect != rect;
            shown.rect = rect;
            match frame.filter(|_| attached) {
                // Raw squares drawn before a client that takes none
                // attached: whole again.
                Some(frame) if !frame.readable(raw, false) => refused = true,
                Some(frame) => {
                    let fresh = shown.sink.size.is_none();
                    match shown.sink.commit(overlay, frame) {
                        Some(sent) => {
                            moved |= fresh;
                            messages.extend(sent);
                        }
                        None => refused = true,
                    }
                }
                None => {}
            }
            overlays.shown.push(shown);
        }
        // A picture the client cannot take (it holds another size, or raw
        // squares it takes no more): all of them go whole next.
        if refused || !attached {
            overlays.resend();
        }
        if moved {
            self.scene_dirty = true;
            self.flush();
        }
        for message in &messages {
            self.send(message);
        }
        self.write_out();
        if let Some(overlays) = self.windows.get(&handle).and_then(|window| window.overlays.as_ref()) {
            overlays.consumed();
        }
    }

    /// Writes the saved layout when the layout changed, at most every 2 s.
    fn maybe_save(&mut self) {
        if !self.persist_dirty || self.save_pending || self.quitting {
            return;
        }
        let since = self.last_save.elapsed();
        if since >= SAVE_EVERY {
            self.save_now();
            return;
        }
        self.save_pending = true;
        let events = self.events.clone();
        thread::spawn(move || {
            thread::sleep(SAVE_EVERY - since);
            let _ = events.send(Event::Save);
        });
    }

    fn save_now(&mut self) {
        self.persist_dirty = false;
        self.last_save = Instant::now();
        if !self.settings.restore {
            return;
        }
        let handles: Vec<u32> = self.desktop.plane.windows().collect();
        self.apps.retain(|handle, _| self.captures.contains_key(handle));
        self.pages.retain(|handle, _| self.windows.contains_key(handle));
        self.kept.retain(|handle, _| self.windows.contains_key(handle));
        let mut windows = Vec::new();
        let mut browsers = Vec::new();
        for handle in handles {
            if let Some(window) = self.windows.get(&handle) {
                let launch = window.launch();
                // A window that holds an ended program's output, or a
                // note about an app that did not start, has nothing to run
                // again: its place goes at the restore.
                if window.end.held || launch.note.is_some() {
                    continue;
                }
                let kind = match (launch.embed, window.program.as_str()) {
                    (true, "terminal-browser") => persist::Kind::Browser,
                    (true, "tode") => persist::Kind::Code,
                    _ if launch.line.is_some() => persist::Kind::Command,
                    // terminal-browser typed in a shell comes back at its
                    // page, as the launcher's Web browser would open it.
                    _ if window.runs_browser() => persist::Kind::Browser,
                    _ => persist::Kind::Shell,
                };
                if kind == persist::Kind::Browser
                    && let Some(tty) = &window.tty
                {
                    browsers.push((handle, tty.clone()));
                }
                windows.push(persist::SavedWindow {
                    kind,
                    agent: if kind == persist::Kind::Shell { window.agent() } else { None },
                    command: launch.line.clone().filter(|_| kind == persist::Kind::Command),
                    url: self.pages.get(&handle).cloned().filter(|_| kind == persist::Kind::Browser),
                    ..persist::SavedWindow::shell(handle, window.title.clone(), window.folder())
                });
                if self.settings.keep_text
                    && matches!(kind, persist::Kind::Shell | persist::Kind::Command)
                    && self.kept.get(&handle).is_none_or(|(output, _)| *output != window.output)
                    && let Some(text) = window.kept_text()
                {
                    self.kept.insert(handle, (window.output, text));
                }
            } else if let Some(capture) = self.captures.get(&handle) {
                let app = self.apps.get(&handle);
                windows.push(persist::SavedWindow {
                    kind: if app.is_some() { persist::Kind::App } else { persist::Kind::Other },
                    name: app.map(|(name, _)| name.clone()),
                    command: app.map(|(_, command)| command.clone()),
                    ..persist::SavedWindow::shell(handle, capture.title.clone(), None)
                });
            }
        }
        let texts = self.settings.keep_text.then(|| self.kept.iter().map(|(handle, (_, text))| (*handle, text.clone())).collect());
        let floats = self.desktop.floats.clone();
        let mut saved = persist::Saved::new(self.desktop.plane.clone(), floats.mode, floats, windows);
        saved.epoch = self.agent.epoch().to_owned();
        self.saver.layout_with(self.saved_path.clone(), saved, persist::Extras { browsers, texts });
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Client(stream) => self.attach(stream),
            Event::Bytes(id, bytes) => {
                let Some(client) = self.client.as_mut().filter(|client| client.id == id) else { return };
                let mut input = &bytes[..];
                let mut messages = Vec::new();
                loop {
                    match client.reader.read(&mut input) {
                        Ok(Some(frame)) => match Message::decode_from_client(&frame) {
                            Ok(Some(message)) => messages.push(message),
                            Ok(None) => {}
                            Err(_) => {
                                self.close_client(close::PROTOCOL_ERROR, "a message the local desktop cannot read");
                                return;
                            }
                        },
                        Ok(None) => break,
                        Err(_) => {
                            self.close_client(close::PROTOCOL_ERROR, "a frame the local desktop cannot read");
                            return;
                        }
                    }
                }
                for message in messages {
                    self.message(message);
                }
            }
            Event::Gone(id) => {
                if self.client.as_ref().is_some_and(|client| client.id == id) {
                    self.client = None;
                    self.chat_output.left();
                    if !self.agent.cards.open.is_empty() {
                        let events = self.events.clone();
                        thread::spawn(move || {
                            thread::sleep(super::agent::cards::DETACHED_DENY);
                            let _ = events.send(Event::CardsTimeout);
                        });
                    }
                }
            }
            Event::Output(handle, generation, bytes) => {
                let Some(window) = self.windows.get_mut(&handle).filter(|window| window.generation == generation) else { return };
                let fed = window.feed(&bytes);
                if let Some(line) = self.prefill.remove(&handle) {
                    window.write(&line);
                }
                if fed.title {
                    self.scene_dirty = true;
                    self.persist_dirty = true;
                }
                if fed.cwd {
                    self.persist_dirty = true;
                }
                for (title, body) in fed.notifications {
                    if self.notifications.len() == MAX_NOTIFICATIONS {
                        self.notifications.remove(0);
                    }
                    let id = self.next_notification;
                    self.next_notification += 1;
                    self.notifications.push(Notification { id, window: Some(handle), app: "terminal".into(), title, body });
                    self.scene_dirty = true;
                }
                for (target, text) in fed.clipboard {
                    if text.len() <= zydra_proto::clipboard::MAX_TEXT && self.client.as_ref().is_some_and(|client| client.clipboard) {
                        self.send(&Message::Clipboard(ClipboardMessage::Copy { target, text }));
                    }
                }
            }
            Event::Exited(handle, generation) => {
                let Some(window) = self.windows.get_mut(&handle).filter(|window| window.generation == generation) else { return };
                window.end.eof = true;
                if window.end.status.is_some() {
                    self.settle(handle);
                } else {
                    self.settle_later(handle, generation);
                }
            }
            Event::Status(handle, generation, status) => {
                let Some(window) = self.windows.get_mut(&handle).filter(|window| window.generation == generation) else { return };
                window.end.status = Some(status);
                // A window that closes goes at once; one that holds waits
                // for the rest of the output first.
                if window.end.eof || !window.holds() {
                    self.settle(handle);
                } else {
                    self.settle_later(handle, generation);
                }
            }
            Event::Settle(handle, generation) => {
                if self.windows.get(&handle).is_some_and(|window| window.generation == generation) {
                    self.settle(handle);
                }
            }
            Event::Terminate => self.quit(),
            Event::KillNow => {
                for mut window in std::mem::take(&mut self.windows).into_values() {
                    window.signal(libc::SIGKILL);
                    window.reap();
                }
                for mut capture in std::mem::take(&mut self.captures).into_values() {
                    capture.kill();
                }
            }
            Event::Save => self.save_pending = false,
            // The saver writes nothing when nothing changed.
            Event::Census => {
                self.persist_dirty = true;
                // A desktop nobody is at is not in use: its programs would
                // make a day of their own.
                if self.client.as_ref().is_some_and(|client| client.welcomed) {
                    let windows = &self.windows;
                    self.programs.look(|| windows.values().filter_map(Window::foreground).collect());
                }
            }
            Event::TelemetryUnsaved(error) => {
                self.read_telemetry();
                self.notify(None, "The usage report setting was not saved", &format!("{error}. DO_NOT_TRACK=1 in your environment turns the report off too."));
            }
            Event::VideoFrame => {
                self.video_timer = false;
                self.scene_dirty = true;
            }
            Event::Answerable => {
                self.answer_timer = false;
                self.scene_dirty = true;
            }
            Event::Capture(handle, report) => self.capture_report(handle, report),
            Event::Display(report) => self.display_report(report),
            Event::Embed(handle, report) => self.embed_report(handle, report),
            Event::Overlay(handle, drawn) => self.overlay_drawn(handle, drawn),
            Event::TermApi(request, reply) => {
                let _ = reply.send(self.term_api(&request));
            }
            Event::Agent(zydra_agent_ui::wire::FromAgentd::Tool { call, session, turn, task, tool, args }) => self.tool_call(call, &session, turn, &task, &tool, args),
            Event::Agent(message) => {
                if let zydra_agent_ui::wire::FromAgentd::Auth { harness, state, label } = &message {
                    self.agent.auth.insert(harness.clone(), (state.clone(), label.clone()));
                }
                // A turn that ended takes its cards with it.
                if let zydra_agent_ui::wire::FromAgentd::Session { id, state, .. } = &message
                    && !matches!(state, zydra_agent_ui::wire::State::Running | zydra_agent_ui::wire::State::Starting)
                {
                    let ended = if *state == zydra_agent_ui::wire::State::Closed { self.agent.cards.session_closed(id) } else { self.agent.cards.turn_ended(id) };
                    self.deny_cards(ended, "Denied: the turn ended before an answer.");
                }
                self.agent.chats.apply(message);
                self.scene_dirty = true;
            }
            Event::Offered(call, session, result) => self.offered(call, &session, result),
            Event::CardsTimeout => {
                if self.client.is_none() {
                    let open = self.agent.cards.deny_all();
                    self.deny_cards(open, "Denied: nobody was attached to answer within 45 seconds.");
                }
            }
            Event::AgentGone => {
                self.agent.gone();
                self.scene_dirty = true;
            }
        }
    }

    /// A new client takes over from the one attached now.
    fn attach(&mut self, stream: UnixStream) {
        self.close_client(close::LEFT, "attached elsewhere");
        self.reload_settings();
        let id = self.next_client;
        self.next_client += 1;
        let size = SEND_BUFFER;
        // SAFETY: an open socket and an int-sized option; a refusal keeps
        // the default size.
        unsafe {
            libc::setsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, (&raw const size).cast(), std::mem::size_of::<libc::c_int>() as libc::socklen_t);
        }
        let Ok(mut read) = stream.try_clone() else { return };
        let events = self.events.clone();
        thread::spawn(move || {
            let mut buffer = vec![0; 64 << 10];
            loop {
                match read.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if events.send(Event::Bytes(id, buffer[..count].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = events.send(Event::Gone(id));
        });
        self.out.clear();
        self.chat_output.left();
        // Descriptors queued for the client before are not this one's.
        self.fds.clear();
        for ring in self.rings.values().filter_map(std::sync::Weak::upgrade) {
            ring.forget_sent();
        }
        self.gestures.reset();
        self.cosmoja.reset();
        self.pointer_grab = None;
        let Ok(write) = stream.try_clone() else { return };
        let (writer, written) = writer(write);
        self.client = Some(Client {
            id,
            writer,
            written,
            stream,
            reader: FrameReader::new(),
            welcomed: false,
            pinged: false,
            rich: false,
            clipboard: false,
            models: false,
            cosmoja: false,
            raw: false,
            paced: false,
            shm: false,
            passed: std::collections::HashSet::new(),
            files: false,
            pictures: false,
            provider: false,
            docks: false,
            chat_model: false,
        });
    }

    /// Ends the attached client's connection with `Close`, after what is
    /// queued for it.
    fn close_client(&mut self, code: u16, reason: &str) {
        let Some(client) = self.client.take() else { return };
        self.chat_output.left();
        let mut out = std::mem::take(&mut self.out);
        if !client.welcomed {
            out.clear();
        }
        let _ = Message::Control(Control::Close(Close { code, reason: reason.into() })).encode(&mut out);
        if client.writer.send(Out::Close(out)).is_err() {
            let _ = client.stream.shutdown(Shutdown::Both);
            return;
        }
        // The `Close` goes out before the server moves on (or ends: a
        // bare end would read as a lost connection, not as Quit or the
        // last window closing). A client that takes nothing for 500 ms
        // loses its connection instead.
        let deadline = Instant::now() + Duration::from_millis(500);
        while !client.written.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if !client.written.is_finished() {
            let _ = client.stream.shutdown(Shutdown::Both);
        }
    }

    fn message(&mut self, message: Message) {
        match message {
            Message::Control(Control::Hello(hello)) => {
                let supported = [
                    Capability::RICH_SCENE,
                    Capability::CLIPBOARD,
                    Capability::PANEL_MODEL,
                    Capability::COSMOJA,
                    Capability::COSMOJA_INPUT,
                    Capability::TERMINAL_COLORS,
                    // Captured GUI apps' changed squares go raw: this
                    // socket stays on the computer (`capture::Frame`).
                    Capability::TILE_RGBA,
                    // The client says when it showed each picture: the
                    // next one is taken then (`Control::TileShown`).
                    Capability::LOCAL_PACING,
                    // Pixel windows' pictures in shared memory, on Linux
                    // (`crate::shared`).
                    #[cfg(target_os = "linux")]
                    Capability::TILE_SHM,
                    // An agent's download button (`agent`).
                    Capability::FILE_OFFER,
                    // The agent chat's pictures (`agent::surface`).
                    Capability::PICTURES,
                    // The Ask button on Cosmoja's title bars (`agent`).
                    Capability::ASK_BUTTON,
                    // The client places the windows itself, among other
                    // sources' (`provider`). The local desktop has no relay
                    // before it, so it grants the client's id itself.
                    Capability::WINDOW_PROVIDER,
                    // Cosmoja v2: the side chat and Feed as docks (`docks`).
                    Capability::PROVIDER_DOCKS,
                    // The side chat as data beside its dock (`docks`).
                    Capability::CHAT_MODEL,
                ];
                let mut granted = negotiate(&hello.capabilities, &supported);
                let provider = granted.contains(&Capability::WINDOW_PROVIDER);
                if provider {
                    // The provider scene replaces the scene and its chrome.
                    let scene = [Capability::RICH_SCENE, Capability::PANEL_MODEL, Capability::COSMOJA, Capability::COSMOJA_INPUT, Capability::ASK_BUTTON];
                    granted.retain(|capability| !scene.contains(capability));
                } else {
                    // Docks are a provider connection's.
                    granted.retain(|capability| *capability != Capability::PROVIDER_DOCKS);
                }
                if !granted.contains(&Capability::PROVIDER_DOCKS) {
                    // The chat as data is a dock's.
                    granted.retain(|capability| *capability != Capability::CHAT_MODEL);
                }
                let welcome = Welcome {
                    protocol: 1,
                    viewer: 1,
                    capabilities: granted.clone(),
                    limits: Limits {
                        max_frame: zydra_proto::frame::MAX_FRAME as u32,
                        max_client_frame: 1 << 20,
                        max_text: 1 << 20,
                        credit: 1 << 30,
                        history_page: HISTORY_PAGE,
                    },
                };
                self.send(&Message::Control(Control::Welcome(welcome)));
                let raw = granted.contains(&Capability::TILE_RGBA);
                let paced = granted.contains(&Capability::LOCAL_PACING);
                let shm = granted.contains(&Capability::TILE_SHM);
                if let Some(client) = self.client.as_mut() {
                    client.welcomed = true;
                    client.rich = granted.contains(&Capability::RICH_SCENE);
                    client.clipboard = granted.contains(&Capability::CLIPBOARD);
                    client.models = client.rich && granted.contains(&Capability::PANEL_MODEL);
                    client.cosmoja = client.rich && granted.contains(&Capability::COSMOJA);
                    client.raw = raw;
                    client.paced = paced;
                    client.shm = shm;
                    client.files = granted.contains(&Capability::FILE_OFFER);
                    client.docks = granted.contains(&Capability::PROVIDER_DOCKS);
                    client.chat_model = granted.contains(&Capability::CHAT_MODEL);
                    client.pictures = granted.contains(&Capability::PICTURES);
                    client.provider = provider;
                }
                self.cosmoja.ask = granted.contains(&Capability::ASK_BUTTON);
                // A provider sizes the windows it shows; an ordinary client
                // gives every window its tile's size again.
                self.desktop.set_provider(provider);
                self.provider_focus = self.desktop.active().filter(|_| provider);
                self.side_window = None;
                // A provider sees only the launcher of the desktop's
                // panels: a menu left open would take keys it cannot show.
                if provider && !matches!(self.open, Some(Open::Launcher(_))) {
                    self.open = None;
                }
                for capture in self.captures.values() {
                    capture.set_raw(raw);
                    capture.set_shm(shm);
                    capture.set_paced(paced);
                }
                for window in self.windows.values() {
                    if let Some(embed) = &window.embed {
                        embed.set_raw(raw);
                        embed.set_shm(shm);
                        embed.set_paced(paced);
                    }
                    if let Some(overlays) = &window.overlays {
                        overlays.set_raw(raw);
                    }
                }
                self.desktop.set_screen(hello.viewer);
                self.after_layout();
                self.resync_all();
            }
            Message::Control(Control::Pong(NOTICE_PING)) => {
                if let Some((title, body)) = self.notice.take() {
                    self.notify(None, &title, &body);
                }
            }
            Message::Control(Control::Pong(value)) if value & SCENE_PING != 0 => {
                self.chat_output.arrived(value & !SCENE_PING);
                self.next_answerable();
            }
            Message::Control(Control::Ping(value)) => self.send(&Message::Control(Control::Pong(value))),
            Message::Control(Control::TerminalColors(colors)) => self.set_colors(colors),
            // The client showed this commit: the window's next picture may go.
            Message::Control(Control::FileAccept(id)) => self.send_file(id),
            Message::Control(Control::TileShown(shown)) => {
                if capture::trace() {
                    eprintln!("shown: window {} commit {} at {:.3}", shown.window, shown.commit, capture::stamp());
                }
                // The slots of that commit and older ones are free.
                if let Some(ring) = self.rings.get(&shown.window).and_then(std::sync::Weak::upgrade) {
                    ring.shown(shown.commit);
                }
                if let Some(capture) = self.captures.get(&shown.window) {
                    if shown.commit >= capture.sink.commit {
                        capture.consumed();
                    }
                } else if let Some(embed) = self.windows.get(&shown.window).and_then(|window| window.embed.as_ref())
                    && shown.commit >= embed.sink.commit
                {
                    embed.consumed();
                }
            }
            Message::Control(Control::Resync(Resync::Pane(pane))) => {
                if let Some(window) = self.windows.get_mut(&pane) {
                    window.invalidate();
                }
            }
            Message::Control(Control::Resync(Resync::All)) => self.resync_all(),
            // A keyframe at the size the client holds: a new `Size` would
            // blank the window until the keyframe lands.
            Message::Control(Control::Resync(Resync::Tile(window))) => {
                if let Some(capture) = self.captures.get(&window) {
                    capture.keyframe();
                } else if let Some(embed) = self.windows.get(&window).and_then(|window| window.embed.as_ref()) {
                    embed.keyframe();
                }
            }
            Message::Control(Control::Resync(_)) => {
                self.scene_dirty = true;
                self.sent = None;
                self.provider_sent = None;
            }
            Message::Control(Control::Close(_)) => {
                if let Some(client) = self.client.take() {
                    self.chat_output.left();
                    let _ = client.stream.shutdown(Shutdown::Both);
                }
            }
            // A provider client's input names its window; of the input
            // family only a pane's history means something to it.
            Message::Input(input) if self.is_provider() => {
                if let InputEvent::History(_) = input.event {
                    self.input(input.event);
                }
            }
            Message::Input(input) => self.input(input.event),
            Message::Provider(provider) if self.is_provider() => self.provider_message(provider),
            _ => {}
        }
    }

    /// The attached terminal's colours: the desktop draws in them from
    /// now on (with `[theme]`'s over them), as the guest draws in the
    /// colours its owner's terminal reports, and its programs get them when
    /// they ask (OSC 10, 11, 4).
    fn set_colors(&mut self, colors: TerminalColors) {
        if colors == self.terminal_colors {
            return;
        }
        self.terminal_colors = colors;
        persist::save_colors(colors);
        self.apply_colors();
    }

    /// The desktop's colours (`desktop_colors`) to every window.
    fn apply_colors(&mut self) {
        let colors = desktop_colors(&self.settings, self.terminal_colors);
        if colors == self.colors {
            return;
        }
        self.colors = colors;
        for window in self.windows.values_mut() {
            window.set_colors(colors);
        }
        self.scene_dirty = true;
    }

    /// What a new window's emulator starts with.
    fn emu_setup(&self) -> emu::Setup {
        emu::Setup { colors: self.colors, scrollback: self.settings.scrollback }
    }

    /// The theme the surfaces draw with. With Zydra colours, the brand's
    /// scheme for the attached terminal's brightness over the desktop's
    /// colours; else the desktop's default theme over them
    /// (`Colors::from_terminal`, as the guest's theme follows its owner's
    /// terminal).
    fn theme(&self) -> Colors {
        match brand_of(&self.settings, self.terminal_colors) {
            Some(brand) => brand.colors(&Terminal { foreground: self.colors.foreground, background: self.colors.background, palette: self.colors.palette }),
            None => Colors::from_terminal(self.colors.foreground, self.colors.background, self.colors.palette),
        }
    }

    fn resync_all(&mut self) {
        self.scene_dirty = true;
        // A snapshot next: the client holds nothing to move from.
        self.sent = None;
        self.provider_sent = None;
        for window in self.windows.values_mut() {
            window.invalidate();
        }
        for capture in self.captures.values_mut() {
            capture.resend();
        }
        for embed in self.windows.values_mut().filter_map(|window| window.embed.as_mut()) {
            embed.resend();
        }
        for overlays in self.windows.values_mut().filter_map(|window| window.overlays.as_mut()) {
            overlays.resend();
        }
    }

    fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Key(key) => self.key(&key),
            InputEvent::Text { text, paste } => {
                if self.overview.is_some() {
                    // Without key reports h/j/k/l and q come as text; a
                    // paste goes nowhere.
                    if !paste {
                        for char in text.chars() {
                            self.key(&Key { key: char.to_string(), code: String::new(), mods: 0, text: char.to_string(), action: KeyAction::Press });
                            if self.overview.is_none() {
                                break;
                            }
                        }
                    }
                    return;
                }
                if self.editing() {
                    let edit = self.editor.as_mut().map_or(ui::Edit::Unchanged, |editor| editor.text(&text));
                    self.edited(edit);
                    return;
                }
                if self.open.is_some() {
                    self.panel_text(&text, paste);
                    return;
                }
                if let Some(side) = self.agent.side.as_mut().filter(|side| side.focused) {
                    let outcome = side.text(&text);
                    self.side_outcome(outcome);
                    return;
                }
                if let Some(prompt) = self.agent.prompt.as_mut().filter(|prompt| prompt.strip) {
                    let outcome = prompt.text(&text);
                    self.prompt_outcome(outcome);
                    return;
                }
                if let Some(handle) = self.desktop.active() {
                    self.text_to_window(handle, text, paste);
                }
            }
            InputEvent::Resize(screen) => {
                if self.desktop.set_screen(screen) {
                    self.after_layout();
                }
            }
            // A card's click, as the guest's `client_focus`: the window
            // takes the focus and the overview closes. A pane's pictures
            // are its own: a click on them focuses it.
            InputEvent::Focus { window } => {
                let window = self.overlay_owner(window).unwrap_or(window);
                self.focus(window);
                if self.overview.is_some() && (self.windows.contains_key(&window) || self.captures.contains_key(&window)) {
                    self.close_overview();
                }
            }
            InputEvent::History(request) => {
                let Some(window) = self.windows.get_mut(&request.pane) else { return };
                for pane in window.history_page(request.start, request.count.min(HISTORY_PAGE)) {
                    self.send(&Message::Pane(pane));
                }
            }
            // The overview takes the pointer: only a card's click (a
            // `Focus`) does something while it is open.
            InputEvent::PanelAction { .. } | InputEvent::Cosmoja(_) | InputEvent::Pointer(_) | InputEvent::Scroll(_) if self.overview.is_some() => {}
            InputEvent::PanelAction { panel, action } => self.panel_action(panel, action),
            InputEvent::Cosmoja(input) => self.cosmoja_input(input),
            InputEvent::Pointer(pointer) => self.pointer(&pointer),
            InputEvent::Scroll(scroll) => self.scroll(&scroll),
            _ => {}
        }
    }

    fn focus(&mut self, handle: u32) {
        if (self.windows.contains_key(&handle) || self.captures.contains_key(&handle)) && self.desktop.focus(handle) {
            self.after_layout();
        }
    }

    /// Alt+Space: opens the overview on the focused window, or closes it.
    /// A client that draws no rich scene cannot show it, so it stays shut.
    fn toggle_overview(&mut self) {
        if self.overview.is_some() {
            self.close_overview();
            return;
        }
        if !self.client.as_ref().is_some_and(|client| client.rich) {
            return;
        }
        let Some(opened) = Overview::open(&self.scene_windows(), self.desktop.screen(), self.desktop.active()) else { return };
        // It takes the keyboard from the menu, the launcher, the name
        // editor and stack mode.
        self.open = None;
        self.editor = None;
        self.desktop.stack_mode = None;
        self.overview = Some(opened);
        self.scene_dirty = true;
    }

    fn close_overview(&mut self) {
        if self.overview.take().is_some() {
            self.scene_dirty = true;
        }
    }

    /// Keeps an open overview on a window it shows after a layout change;
    /// it closes when none is left.
    fn refit_overview(&mut self) {
        let Some(mut shown) = self.overview else { return };
        let kept = shown.refit(&self.scene_windows(), self.desktop.screen(), self.desktop.active());
        self.overview = kept.then_some(shown);
    }

    /// A key while the overview is open: none reaches a program.
    fn overview_key(&mut self, key: &Key, mut shown: Overview) {
        let command = match self.keys.dispatch(key) {
            Dispatch::Run(command) => Some(command),
            Dispatch::Swallow | Dispatch::Program => None,
        };
        match shown.key(key, command, &self.scene_windows(), self.desktop.screen()) {
            overview::Outcome::Captured => {}
            overview::Outcome::Moved => {
                self.overview = Some(shown);
                self.scene_dirty = true;
            }
            overview::Outcome::Close => {
                self.held_release = Some(key_identity(key));
                self.close_overview();
            }
            overview::Outcome::Open(handle) => {
                self.held_release = Some(key_identity(key));
                self.close_overview();
                self.focus(handle);
            }
        }
    }

    /// What the bars and menus are built from, over `rows` (`rows_view`).
    fn view<'r>(&self, rows: &'r [RowView]) -> View<'r> {
        View {
            rows,
            active_row: self.desktop.plane.active_row,
            layout: self.desktop.layout_mode(),
            screen: self.desktop.screen(),
            boxy: self.desktop.plane.boxy && !self.desktop.is_cosmoja(),
            theme: self.theme(),
            now_unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs()),
        }
    }

    /// Opens the menu or the launcher (closing the other, and the name
    /// editor).
    fn open_panel(&mut self, open: Open) {
        if matches!(open, Open::Menu(_)) {
            self.read_telemetry();
        }
        self.editor = None;
        self.open = Some(open);
        self.scene_dirty = true;
    }

    fn close_panel(&mut self) {
        if self.open.take().is_some() {
            self.scene_dirty = true;
        }
    }

    /// What the open menu or launcher answered.
    fn outcome(&mut self, outcome: ui::Outcome) {
        match outcome {
            ui::Outcome::Ignored => {}
            ui::Outcome::Redraw => self.scene_dirty = true,
            ui::Outcome::Changed => {
                self.scene_dirty = true;
                self.save_settings();
                // Restore turned off keeps nothing; on, or its options
                // changed, the next save says so.
                if !self.settings.restore {
                    self.saver.remove(self.saved_path.clone());
                }
                self.persist_dirty = true;
                if self.desktop.set_boxy(self.settings.boxy) {
                    self.after_layout();
                }
                // "GUI apps in tiles" turned on: terminals opened from now
                // on get the private display.
                if capture::wanted(&self.settings) {
                    self.start_private();
                }
                // "Zydra colours" switched.
                self.apply_colors();
            }
            ui::Outcome::Closed => self.close_panel(),
            ui::Outcome::Act(action) => {
                // The Keys page stays open after a change.
                if action.closes_panel() {
                    self.close_panel();
                } else {
                    self.scene_dirty = true;
                }
                self.act(action);
            }
        }
    }

    /// A key while the menu or the launcher is open.
    fn panel_key(&mut self, key: &Key) -> ui::Outcome {
        let rows = self.rows_view();
        let view = self.view(&rows);
        match &mut self.open {
            Some(Open::Menu(menu)) => menu.key(key, &view, &mut self.settings),
            Some(Open::Launcher(launcher)) => launcher.key(key, &view, &mut self.settings),
            Some(Open::Kill(dialog)) => dialog.key(key),
            None => ui::Outcome::Ignored,
        }
    }

    /// Typed or pasted text while the menu or the launcher is open: the
    /// launcher's search takes it; the menu reads each typed letter as its
    /// key (a terminal without key reports sends letters as text).
    fn panel_text(&mut self, text: &str, paste: bool) {
        if let Some(Open::Launcher(launcher)) = &mut self.open {
            let outcome = launcher.text(text);
            self.outcome(outcome);
            return;
        }
        if paste {
            return;
        }
        for char in text.chars() {
            let key = Key { key: char.to_string(), code: String::new(), mods: 0, text: char.to_string(), action: KeyAction::Press };
            let outcome = self.panel_key(&key);
            let done = matches!(outcome, ui::Outcome::Closed | ui::Outcome::Act(_));
            self.outcome(outcome);
            if done || self.open.is_none() {
                break;
            }
        }
    }

    /// A click on a target of the status bar, the menu or the launcher.
    fn panel_action(&mut self, panel: u32, action: u32) {
        if panel == zydra_agent_ui::side::SIDE_PANEL {
            let titles = self.window_titles();
            let title = |id: &str| titles.get(id).cloned();
            let Some(side) = self.agent.side.as_mut() else { return };
            let outcome = side.action(action, &self.agent.chats, &title);
            self.side_outcome(outcome);
            return;
        }
        if panel == zydra_agent_ui::prompt::PROMPT_PANEL {
            let Some(prompt) = self.agent.prompt.as_mut() else { return };
            let chat = self.agent.chats.by_window(&super::agent::window_key(prompt.handle, &self.agent.epoch));
            let outcome = prompt.action(action, chat);
            self.prompt_outcome(outcome);
            return;
        }
        if panel == ui::STATUS_PANEL {
            if let Some(action) = ui::bar_action(action) {
                self.bar(action);
            }
            return;
        }
        let rows = self.rows_view();
        let view = self.view(&rows);
        let outcome = match (&mut self.open, panel) {
            (Some(Open::Menu(menu)), ui::MENU_PANEL) => menu.action(action, &view, &mut self.settings),
            (Some(Open::Launcher(launcher)), ui::LAUNCHER_PANEL) => launcher.action(action),
            (Some(Open::Kill(dialog)), ui::KILL_PANEL) => dialog.action(action),
            _ => ui::Outcome::Ignored,
        };
        self.outcome(outcome);
    }

    /// A pointer event while the menu or the launcher is open: a press
    /// outside it closes it; nothing reaches the windows underneath.
    fn panel_pointer(&mut self, pointer: &Pointer) {
        let rows = self.rows_view();
        let view = self.view(&rows);
        let outcome = match &mut self.open {
            Some(Open::Menu(menu)) => menu.pointer(pointer, &view, &mut self.settings),
            Some(Open::Launcher(launcher)) => launcher.pointer(pointer, &view, &mut self.settings),
            Some(Open::Kill(dialog)) => dialog.pointer(pointer, &view),
            None => ui::Outcome::Ignored,
        };
        self.outcome(outcome);
    }

    /// A cloud-only command's one-line pointer, once per session.
    fn point_to_cloud(&mut self, what: ui::Unsupported) {
        let Some(notification) = self.pointers.take(what) else { return };
        if self.notifications.len() == MAX_NOTIFICATIONS {
            self.notifications.remove(0);
        }
        self.notifications.push(notification);
        self.scene_dirty = true;
    }

    /// A status bar or top bar target's action.
    fn bar(&mut self, action: BarAction) {
        match action {
            BarAction::Menu => self.open_panel(Open::Menu(ui::Menu::open(ui::Page::Main))),
            BarAction::Launcher => self.open_panel(Open::Launcher(ui::Launcher::open(&self.settings, &self.app_use))),
            BarAction::Keys => self.open_panel(Open::Menu(ui::Menu::open(ui::Page::Keys))),
            BarAction::Cloud => self.open_panel(Open::Menu(ui::Menu::open(ui::Page::Cloud))),
            BarAction::Rename => self.rename_workspace(),
            BarAction::Overview => self.toggle_overview(),
            BarAction::Ask => {
                if let Some(handle) = self.ask_target() {
                    self.focus(handle);
                    self.ask_box();
                }
            }
        }
    }

    /// Alt+Shift+C, Settings' Layout row and a client's switch: the desktop
    /// shows `mode`, and Settings keeps it.
    fn set_layout(&mut self, mode: LayoutMode) {
        if self.desktop.set_layout(mode) {
            self.cosmoja.reset();
            self.gestures.reset();
            self.pointer_grab = None;
            self.after_layout();
        }
        self.follow_layout();
    }

    /// Settings names the layout the desktop shows (a restored desktop
    /// keeps the one it had).
    fn follow_layout(&mut self) {
        let mode = self.desktop.layout_mode();
        if self.settings.layout == mode {
            return;
        }
        self.settings.layout = mode;
        self.scene_dirty = true;
        self.save_settings();
    }

    /// Changes a setting the Cosmoja scene shows and saves the settings.
    fn change_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings == before {
            return;
        }
        self.scene_dirty = true;
        self.save_settings();
    }

    /// A click or drag on the Cosmoja chrome the client draws, and its
    /// Settings rows (`CosmojaInput`), as the guest's
    /// `client_cosmoja_input` takes them.
    fn cosmoja_input(&mut self, input: CosmojaInput) {
        match input {
            CosmojaInput::Layout(mode) => self.set_layout(LayoutMode::from_wire(mode)),
            CosmojaInput::Glass(glass) => self.change_settings(|settings| {
                if glass == Glass::Solid {
                    settings.transparency = 0;
                    return;
                }
                if settings.transparency == 0 {
                    settings.transparency = Settings::TRANSPARENT;
                }
                settings.glass = glass == Glass::Frosted;
            }),
            CosmojaInput::Wallpaper { id } => {
                // The client's empty id is no wallpaper; the settings' empty
                // one is the default.
                if id.is_empty() {
                    self.change_settings(|settings| settings.wallpaper = "none".into());
                } else if settings::WALLPAPERS.iter().any(|(choice, _)| *choice == id) {
                    self.change_settings(|settings| settings.wallpaper = id);
                }
            }
            // No picture of the user's own and no timeline locally.
            CosmojaInput::WallpaperPicture { .. } | CosmojaInput::Timeline { .. } => {}
            // Chrome only exists while the desktop is Cosmoja.
            _ if !self.desktop.is_cosmoja() => {}
            CosmojaInput::Window { window, action } => {
                let act = self.cosmoja.window_action(&mut self.desktop, window, action);
                self.cosmoja_act(act);
            }
            CosmojaInput::Drag(drag) => {
                if self.cosmoja.drag(&mut self.desktop, drag.window, drag.edges, drag.geometry, drag.pointer, drag.phase) {
                    self.after_layout();
                }
            }
            CosmojaInput::Dock { item } => self.dock_click(item),
            CosmojaInput::TopBar { action } => {
                if let Some(action) = ui::top_bar_action(action) {
                    self.bar(action);
                }
            }
        }
    }

    fn cosmoja_act(&mut self, act: Act) {
        match act {
            Act::Changed(changed) => {
                if changed {
                    self.after_layout();
                }
            }
            Act::Close(handle) => {
                if self.windows.get(&handle).is_some_and(|window| window.end.held) {
                    self.close_window(handle);
                } else if let Some(window) = self.windows.get(&handle) {
                    window.signal(libc::SIGHUP);
                } else if let Some(capture) = self.captures.get_mut(&handle) {
                    capture.close();
                }
            }
            Act::Menu => self.bar(BarAction::Menu),
            Act::Ask(handle) => {
                if self.desktop.focus(handle) {
                    self.after_layout();
                }
                self.ask_box();
            }
            Act::Dock(index) => {
                if let Some(item) = self.dock().items.get(index).map(|item| item.id) {
                    self.dock_click(item);
                }
            }
        }
    }

    /// Cosmoja's dock as the client draws it.
    fn dock(&self) -> Dock {
        let rows = self.rows_view();
        ui::dock(&self.view(&rows), &self.settings)
    }

    /// A click on dock item `item` (by id), as the guest's `cosmoja_dock`.
    fn dock_click(&mut self, item: u32) {
        let rows = self.rows_view();
        let action = ui::dock_action(&self.view(&rows), &self.settings, item);
        match action {
            Some(ui::DockAction::Window(handle, action)) => {
                let act = self.cosmoja.window_action(&mut self.desktop, handle, action);
                self.cosmoja_act(act);
            }
            Some(ui::DockAction::Launcher) => self.bar(BarAction::Launcher),
            Some(ui::DockAction::Run(command)) => self.act(ui::Action::Run(command)),
            None => {}
        }
    }

    /// What Cosmoja adds to the scene: the layout always, and under Cosmoja
    /// the windows' places, the top bar, the dock and the snap preview.
    fn cosmoja_scene(&self) -> Cosmoja {
        let rows = self.rows_view();
        let view = self.view(&rows);
        let layout = ui::cosmoja_layout(&view, &self.settings);
        if !self.desktop.is_cosmoja() {
            return Cosmoja { layout, ..Cosmoja::default() };
        }
        Cosmoja {
            layout,
            windows: self.desktop.cosmoja_windows(),
            top_bar: ui::top_bar(&view, &self.settings),
            dock: ui::dock(&view, &self.settings),
            snap: self.cosmoja.preview(&self.desktop),
        }
    }

    /// The gestures first (a gap, Alt on a window), unless a program holds
    /// the pointer. A press on another window focuses it and goes no
    /// further; on the focused window's content it goes to the program if
    /// it asked for mouse reports, and the drag and release follow it there.
    fn pointer(&mut self, pointer: &Pointer) {
        self.hot_corner_pointer(pointer);
        if self.open.is_some() {
            self.panel_pointer(pointer);
            return;
        }
        if self.side_pointer(pointer) {
            return;
        }
        if self.pointer_grab.is_none() && self.desktop.is_cosmoja() {
            let dock = self.dock().items.len();
            if let Some(act) = self.cosmoja.pointer(&mut self.desktop, pointer, dock, Instant::now()) {
                self.cosmoja_act(act);
                return;
            }
        } else if self.pointer_grab.is_none()
            && let Some(changed) = self.gestures.pointer(&mut self.desktop, pointer, Instant::now())
        {
            if changed {
                self.after_layout();
            }
            return;
        }
        let (col, row) = (pointer.pos.col, pointer.pos.row);
        match pointer.action {
            PointerAction::Press => {
                self.pointer_grab = None;
                let Some(handle) = self.desktop.hit(col, row) else { return };
                if self.desktop.active() != Some(handle) {
                    self.focus(handle);
                    // A GUI app takes the click that focused it too.
                    if self.captures.contains_key(&handle) && self.report_pointer(handle, pointer, false) {
                        self.pointer_grab = Some(handle);
                    }
                } else if self.report_pointer(handle, pointer, false) {
                    self.pointer_grab = Some(handle);
                }
            }
            PointerAction::Release => {
                if let Some(handle) = self.pointer_grab.take() {
                    self.report_pointer(handle, pointer, true);
                }
            }
            PointerAction::Move => match self.pointer_grab {
                Some(handle) => {
                    self.report_pointer(handle, pointer, true);
                }
                None => {
                    // The bar's Ask item names the window the pointer was over.
                    if let Some(handle) = self.desktop.hit(col, row)
                        && self.agent.hovered != Some(handle)
                    {
                        self.agent.hovered = Some(handle);
                        self.scene_dirty = true;
                    }
                    // Hover reaches a GUI app under the pointer, focused or not.
                    if let Some(handle) = self.desktop.hit(col, row).filter(|handle| self.desktop.active() == Some(*handle) || self.captures.contains_key(handle)) {
                        self.report_pointer(handle, pointer, false);
                    }
                }
            },
        }
    }

    /// The pixel app window `handle` shows now, which takes its input.
    fn hosted(&self, handle: u32) -> Option<&embed::Embed> {
        self.windows.get(&handle)?.embed.as_ref().filter(|embed| embed.shown())
    }

    /// The workspace row each window is on, by handle.
    fn rows_of(&self) -> BTreeMap<u32, usize> {
        self.rows_view().iter().enumerate().flat_map(|(row, view)| view.windows.iter().map(move |window| (window.handle, row))).collect()
    }

    /// A terminal API request (`termapi`): terminal-browser and tode ask
    /// which window they run in, open a window beside one, find the coding
    /// agent's window and type into it, and focus windows.
    fn term_api(&mut self, request: &serde_json::Value) -> Result<serde_json::Value, String> {
        use super::termapi::{self, handle_of, pane};
        use serde_json::json;
        let params = &request["params"];
        let rows = self.rows_of();
        let pane_of = |handle: u32| rows.get(&handle).map(|row| pane(handle, *row));
        let window_of = |value: &serde_json::Value| handle_of(value).filter(|handle| self.windows.contains_key(handle)).ok_or_else(|| "no such pane".to_owned());
        match request["method"].as_str().unwrap_or("") {
            "hello" => Ok(json!({ "name": "zydra", "methods": termapi::METHODS })),
            "getCurrentPane" => {
                let owner = |tty: &Path| self.windows.values().find(|window| window.tty.as_deref() == Some(tty)).map(|window| window.handle);
                let direct = params["tty"].as_str().and_then(|tty| owner(Path::new(tty)));
                let pid = request["caller"]["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok());
                let found = direct.or_else(|| pid.and_then(|pid| termapi::ancestor_ttys(pid).iter().find_map(|tty| owner(tty))));
                Ok(json!({ "pane": found.and_then(pane_of) }))
            }
            "listPanes" => {
                let panes: Vec<_> = self
                    .windows
                    .values()
                    .filter_map(|window| {
                        let mut entry = pane_of(window.handle)?;
                        entry["tty"] = json!(window.tty.as_ref().map(|tty| tty.display().to_string()));
                        entry["command"] = json!(window.foreground().and_then(termapi::command_line));
                        Some(entry)
                    })
                    .collect();
                Ok(json!({ "panes": panes }))
            }
            "neighbor" => {
                let from = window_of(&params["from"])?;
                let row = self.rows_view().into_iter().find(|view| view.windows.iter().any(|window| window.handle == from));
                let order: Vec<u32> = row.map(|view| view.windows.iter().map(|window| window.handle).collect()).unwrap_or_default();
                let at = order.iter().position(|handle| *handle == from);
                let next = match (params["direction"].as_str(), at) {
                    (Some("right"), Some(at)) => order.get(at + 1).copied(),
                    (Some("left"), Some(at)) => at.checked_sub(1).and_then(|at| order.get(at).copied()),
                    _ => None,
                };
                Ok(json!({ "pane": next.and_then(pane_of) }))
            }
            "split" => {
                let from = window_of(&params["from"])?;
                let argv: Vec<String> = params["command"].as_array().map(|words| words.iter().filter_map(|word| word.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                let Some((program, args)) = argv.split_first() else { return Err("split has no command".into()) };
                let cwd = request["caller"]["cwd"].as_str().map(PathBuf::from).filter(|dir| dir.is_dir());
                // A pixel app's window (terminal-browser, tode) hosts it,
                // named for it; anything else (Brain's note window,
                // `zydra-emacs-view note ID`) is a plain terminal window.
                let line = argv.join(" ");
                let name = if line.contains("terminal-code") || line.contains("tode") { "tode" } else if line.contains("terminal-browser") { "terminal-browser" } else { ui::program_name(program) };
                let hosted = embed::HOSTED.contains(&name);
                // A pixel app on NixOS goes through `zydra compat-run`,
                // which gives its prebuilt Electron the libraries it needs
                // (`compat`).
                let (program, args) = if hosted { compat::command(program.into(), args.iter().map(Into::into).collect()) } else { (program.into(), args.iter().map(Into::into).collect()) };
                let launch = Launch { program: Some(program), args, cwd, name: Some(name.to_owned()), embed: hosted, note: None, relaunch: None, line: None };
                // A new window opens right of the focused one.
                self.desktop.focus(from);
                self.open(launch).map_err(|error| error.to_string())?;
                // The pane and the new window share the screen, as a split:
                // up and down stack it in the pane's column, above or below.
                let opened = self.next_handle - 1;
                let direction = params["direction"].as_str();
                let stacked = matches!(direction, Some("down" | "up")) && self.desktop.stack_beside(from, opened, direction == Some("down"));
                if !stacked {
                    let left = if direction == Some("left") {
                        self.desktop.tiling(Command::MoveLeft);
                        opened
                    } else {
                        from
                    };
                    // Even pairs the focused column with the one right of it.
                    self.desktop.focus(left);
                    self.desktop.tiling(Command::EvenPair);
                    self.desktop.focus(opened);
                }
                // Typed in the pane, its shell's foreground job asks, and the
                // new window takes the focus as a terminal's split does. A
                // coding agent's tool runs its commands in a session of its
                // own (Claude Code's have no terminal at all): the focus
                // stays with the pane, so the user's next prompt still goes
                // to the agent rather than into the page.
                let caller = request["caller"]["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok());
                let typed = caller.and_then(termapi::process_group).is_none_or(|group| self.windows.get(&from).and_then(|window| window.foreground()) == Some(group));
                if !typed {
                    self.desktop.focus(from);
                }
                self.after_layout();
                Ok(json!({}))
            }
            "sendText" => {
                let handle = window_of(&params["pane"])?;
                let text = params["text"].as_str().ok_or("sendText has no text")?;
                // As a paste (bracketed when the program asked for it), as
                // herdr's does: an agent takes the lines as one message and
                // does not send it before the user does.
                if let Some(window) = self.windows.get_mut(&handle) {
                    let mut bytes = Vec::new();
                    zydra_term_input::paste(text, &window.input_modes(), &mut bytes);
                    window.write(&bytes);
                }
                Ok(json!({}))
            }
            "pasteKey" => {
                let handle = window_of(&params["pane"])?;
                if let Some(window) = self.windows.get_mut(&handle) {
                    window.write(&[0x16]);
                }
                Ok(json!({}))
            }
            "focusPane" => {
                let handle = window_of(&params["pane"])?;
                self.focus(handle);
                Ok(json!({}))
            }
            method => Err(format!("{method} is not supported")),
        }
    }

    /// Writes a pointer report to the window's program when it asked for
    /// one (zydra-term-input's encoder); true when it did. With Alt held
    /// the pointer is the desktop's.
    fn report_pointer(&mut self, handle: u32, pointer: &Pointer, clamp: bool) -> bool {
        if pointer.mods & mods::ALT != 0 {
            return false;
        }
        let Some(cell) = self.desktop.content_cell(handle, pointer.pos.col, pointer.pos.row, clamp) else { return false };
        if let Some(capture) = self.captures.get_mut(&handle) {
            let screen = self.desktop.screen();
            capture.pointer(pointer, pointer.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return true;
        }
        if let Some(embed) = self.hosted(handle) {
            let screen = self.desktop.screen();
            embed.pointer(pointer, pointer.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return true;
        }
        let Some(window) = self.windows.get_mut(&handle) else { return false };
        let mut bytes = Vec::new();
        let px = window.pane_pixel(cell, pointer.pos.px);
        if !zydra_term_input::pointer(pointer, cell, Some(px), &window.input_modes(), &mut bytes) {
            return false;
        }
        window.write(&bytes);
        true
    }

    /// The wheel goes to the program under the pointer when it reads the
    /// mouse; otherwise the client scrolls its own copy of the history.
    fn scroll(&mut self, scroll: &Scroll) {
        let dock = self.side_rect();
        if let Some(side) = self.agent.side.as_mut()
            && scroll.pos.col < dock.width
        {
            let outcome = side.wheel(-i32::from(scroll.dy) * 3);
            self.side_outcome(outcome);
            return;
        }
        // And over the prompt box's sheet, the sheet.
        if let Some(rect) = self.prompt_rect()
            && (rect.left..rect.left + i32::from(rect.width)).contains(&i32::from(scroll.pos.col))
            && (rect.top..rect.top + i32::from(rect.height)).contains(&i32::from(scroll.pos.row))
            && let Some(prompt) = self.agent.prompt.as_mut()
        {
            let outcome = prompt.wheel(-i32::from(scroll.dy) * 3);
            self.prompt_outcome(outcome);
            return;
        }
        if !self.desktop.is_cosmoja()
            && let Some(changed) = self.gestures.scroll(&mut self.desktop, scroll)
        {
            if changed {
                self.after_layout();
            }
            return;
        }
        let (col, row) = (scroll.pos.col, scroll.pos.row);
        let Some(handle) = self.desktop.hit(col, row) else { return };
        let Some(cell) = self.desktop.content_cell(handle, col, row, false) else { return };
        if let Some(capture) = self.captures.get_mut(&handle) {
            let screen = self.desktop.screen();
            capture.scroll(scroll, scroll.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return;
        }
        if let Some(embed) = self.hosted(handle) {
            let screen = self.desktop.screen();
            embed.scroll(scroll, scroll.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return;
        }
        let Some(window) = self.windows.get_mut(&handle) else { return };
        let mut bytes = Vec::new();
        let px = window.pane_pixel(cell, scroll.pos.px);
        if zydra_term_input::scroll(scroll, cell, Some(px), &window.input_modes(), &mut bytes) {
            window.write(&bytes);
        }
    }

    /// Focus out to the window that lost the focus and in to the one that
    /// got it, for programs that asked (mode 1004).
    fn report_focus(&mut self) {
        let active = self.keyboard_window();
        // The prompt box belongs to its window: focus elsewhere closes it,
        // keeping what was typed.
        if self.agent.prompt.as_ref().is_some_and(|prompt| Some(prompt.handle) != active) {
            self.agent.close_prompt();
            self.scene_dirty = true;
        }
        if active == self.focus_reported {
            return;
        }
        for (handle, gained) in [(self.focus_reported, false), (active, true)] {
            if let Some(embed) = handle.and_then(|handle| self.windows.get(&handle)).and_then(|window| window.embed.as_ref()).filter(|embed| embed.joined) {
                embed.focus(gained);
                continue;
            }
            if let Some(window) = handle.and_then(|handle| self.windows.get_mut(&handle)) {
                let mut bytes = Vec::new();
                if zydra_term_input::focus(gained, &window.input_modes(), &mut bytes) {
                    window.write(&bytes);
                }
            }
        }
        self.focus_reported = active;
    }

    fn key(&mut self, key: &Key) {
        if key.action == KeyAction::Release && self.held_release.as_ref().is_some_and(|held| *held == key_identity(key)) {
            self.held_release = None;
            return;
        }
        // The open overview takes every key.
        if let Some(shown) = self.overview {
            self.overview_key(key, shown);
            return;
        }
        // The open menu or launcher reads keys first; what it leaves goes
        // to the desktop's commands only, never to a program.
        if self.open.is_some() {
            let outcome = self.panel_key(key);
            if outcome != ui::Outcome::Ignored {
                self.outcome(outcome);
            } else if let Dispatch::Run(command) = self.keys.dispatch(key) {
                self.command(command);
            }
            return;
        }
        if self.editing() {
            let edit = self.editor.as_mut().map_or(ui::Edit::Unchanged, |editor| editor.key(key));
            if edit != ui::Edit::Unchanged || key.action == KeyAction::Release {
                self.edited(edit);
                return;
            }
            // The desktop's own keys still work; nothing reaches a program.
            if let Dispatch::Run(command) = self.keys.dispatch(key) {
                self.command(command);
            }
            return;
        }
        // The focused side chat reads keys first, as the prompt box does.
        if self.agent.side.as_ref().is_some_and(|side| side.focused) {
            let titles = self.window_titles();
            let title = |id: &str| titles.get(id).cloned();
            let Some(side) = self.agent.side.as_mut() else { return };
            let outcome = side.key(key, &self.agent.chats, &title);
            if outcome != zydra_agent_ui::side::Outcome::Ignored {
                self.side_outcome(outcome);
            } else if let Dispatch::Run(command) = self.keys.dispatch(key) {
                self.command(command);
            }
            return;
        }
        // The open prompt box reads keys first; what it leaves goes to the
        // desktop's commands only, never to a program.
        if let Some(prompt) = self.agent.prompt.as_mut().filter(|prompt| prompt.strip) {
            let chat = self.agent.chats.by_window(&super::agent::window_key(prompt.handle, &self.agent.epoch));
            let outcome = prompt.key(key, chat);
            if outcome != zydra_agent_ui::prompt::Outcome::Ignored {
                self.prompt_outcome(outcome);
            } else if let Dispatch::Run(command) = self.keys.dispatch(key) {
                self.command(command);
            }
            return;
        }
        // With only the bubble showing, Esc stops a running turn and hides
        // it; the program never sees that Esc.
        if key.action == KeyAction::Press
            && key.key == "Escape"
            && key.mods == 0
            && let Some(handle) = self.agent.prompt.as_ref().map(|prompt| prompt.handle).filter(|handle| self.desktop.active() == Some(*handle))
        {
            if let Some(session) = self.agent.chat_of(handle).filter(|chat| chat.running()).map(|chat| chat.id.clone()) {
                self.agent_send(&zydra_agent_ui::wire::ToAgentd::Cancel { session });
            }
            self.agent.prompt = None;
            self.held_release = Some(key_identity(key));
            self.scene_dirty = true;
            return;
        }
        if self.desktop.stack_mode.is_some() {
            // A release acts on nothing in stack mode (the press already
            // did); letting go of Alt ends the mode, as in the guest.
            if key.action == KeyAction::Release {
                if key.key == "Alt" {
                    self.desktop.stack_mode = None;
                }
                return;
            }
            if let Some(chord) = zydra_term_input::chord::of_key(key)
                && let Some(changed) = self.desktop.stack_key(chord, Instant::now())
            {
                if changed {
                    self.after_layout();
                }
                return;
            }
        }
        match self.keys.dispatch(key) {
            Dispatch::Run(command) => self.command(command),
            Dispatch::Swallow => {}
            Dispatch::Program => {
                if let Some(handle) = self.desktop.active() {
                    self.key_to_window(handle, key);
                }
            }
        }
    }

    /// A key for window `handle`'s program.
    fn key_to_window(&mut self, handle: u32, key: &Key) {
        // Typing in the window hides the bubble; a running turn goes on in
        // the side chat.
        if key.action == KeyAction::Press && self.agent.prompt.as_ref().is_some_and(|prompt| prompt.handle == handle) {
            self.agent.prompt = None;
            self.scene_dirty = true;
        }
        if let Some(capture) = self.captures.get_mut(&handle) {
            capture.key(key);
            return;
        }
        if let Some(embed) = self.hosted(handle) {
            embed.key(key);
            return;
        }
        let Some(window) = self.windows.get_mut(&handle) else { return };
        // An ended program's window: Enter or Esc closes it.
        if window.end.held {
            if key.action == KeyAction::Press && matches!(key.key.as_str(), "Enter" | "Escape") {
                self.close_window(handle);
            }
            return;
        }
        let mut bytes = Vec::new();
        if zydra_term_input::key(key, &window.input_modes(), &mut bytes) {
            window.write(&bytes);
        }
    }

    /// Typed or pasted text for window `handle`'s program.
    fn text_to_window(&mut self, handle: u32, text: String, paste: bool) {
        if let Some(capture) = self.captures.get_mut(&handle) {
            // A paste goes through the app's clipboard (Ctrl+V), so long
            // text lands at once.
            if paste {
                capture.paste(text);
            } else {
                capture.text(&text);
            }
            return;
        }
        if let Some(embed) = self.hosted(handle) {
            embed.text(&text, paste);
            return;
        }
        let Some(window) = self.windows.get_mut(&handle) else { return };
        let mut bytes = Vec::new();
        if paste {
            zydra_term_input::paste(&text, &window.input_modes(), &mut bytes);
        } else {
            bytes.extend_from_slice(text.as_bytes());
        }
        window.write(&bytes);
    }

    /// One of the desktop's commands.
    fn command(&mut self, command: Command) {
        let focused = self.desktop.active();
        match command {
            Command::FocusLeft
            | Command::FocusRight
            | Command::MoveLeft
            | Command::MoveRight
            | Command::WorkspaceUp
            | Command::WorkspaceDown
            | Command::MoveUp
            | Command::MoveDown
            | Command::EvenPair
            | Command::Fullscreen
            | Command::LeaveFullscreen
            | Command::StackMode => {
                if self.desktop.tiling(command) {
                    self.after_layout();
                } else if let Some(edge) = bounce_edge(command).filter(|_| !self.desktop.is_cosmoja() && !self.settings.reduced_motion) {
                    // Nothing that way: the client nudges the view towards
                    // the edge and back, as the guest's desktop bounces.
                    self.bounce = Some(edge);
                    self.scene_dirty = true;
                }
            }
            Command::Launcher => {
                if matches!(self.open, Some(Open::Launcher(_))) {
                    self.close_panel();
                } else {
                    self.open_panel(Open::Launcher(ui::Launcher::open(&self.settings, &self.app_use)));
                }
            }
            Command::CloseWindow => {
                if let Some(handle) = focused.filter(|handle| self.windows.get(handle).is_some_and(|window| window.end.held)) {
                    self.close_window(handle);
                } else if let Some(window) = focused.and_then(|handle| self.windows.get(&handle)) {
                    window.signal(libc::SIGHUP);
                } else if let Some(capture) = focused.and_then(|handle| self.captures.get_mut(&handle)) {
                    capture.close();
                }
            }
            Command::KillWindow => {
                if let Some(handle) = focused.filter(|handle| self.windows.get(handle).is_some_and(|window| window.end.held)) {
                    // An app that already ended: nothing is lost.
                    self.close_window(handle);
                } else if let Some(handle) = focused {
                    // The cloud's question first (`ui::KillDialog`).
                    let named = if let Some(window) = self.windows.get(&handle) {
                        Some((window.program.clone(), window.shown_title().to_owned()))
                    } else {
                        // A GUI app goes by its window's title ("app" is all
                        // the launch knew of a program typed in a terminal).
                        self.captures.get(&handle).map(|capture| (capture.title.clone(), capture.program.clone()))
                    };
                    if let Some((program, title)) = named {
                        self.open_panel(Open::Kill(ui::KillDialog::new(handle, &program, &title)));
                    }
                }
            }
            Command::Restart => {
                // A GUI app's note opens the app again.
                if let Some((handle, (name, line))) = focused.and_then(|handle| Some((handle, self.windows.get(&handle)?.launch().relaunch.clone()?))) {
                    self.close_window(handle);
                    self.act(ui::Action::OpenApp(name, line));
                } else if let Some(window) = focused.and_then(|handle| self.windows.get_mut(&handle)) {
                    if let Err(error) = window.restart(&self.events) {
                        eprintln!("zydra --local-server: cannot restart window {}: {error}", window.handle);
                    }
                    window.invalidate();
                    self.scene_dirty = true;
                }
            }
            Command::Menu => {
                if matches!(self.open, Some(Open::Menu(_))) {
                    self.close_panel();
                } else {
                    self.open_panel(Open::Menu(ui::Menu::open(ui::Page::Main)));
                }
            }
            Command::Keys => self.open_panel(Open::Menu(ui::Menu::open(ui::Page::Keys))),
            Command::Ports => self.point_to_cloud(ui::Unsupported::Ports),
            Command::TimelinePin | Command::TimelinePause | Command::TimelineBack | Command::TimelineForward | Command::TimelineTree => {
                self.point_to_cloud(ui::Unsupported::Rewind);
            }
            Command::Layout => {
                let next = if self.desktop.is_cosmoja() { LayoutMode::Tiling } else { LayoutMode::Cosmoja };
                self.set_layout(next);
            }
            // Tiling has no stacking order to go back through: nothing.
            Command::CycleRecent => {
                if self.cosmoja.cycle_recent(&mut self.desktop, Instant::now()) {
                    self.after_layout();
                }
            }
            Command::Ask => self.ask_box(),
            Command::SideChat => self.toggle_side_chat(),
            Command::PinSideChat => self.pin_side_chat(),
            Command::Overview => self.toggle_overview(),
            Command::RenameWorkspace => self.rename_workspace(),
            // The guest's own.
            Command::Credentials | Command::Mailbox | Command::CancelMaintenance => {}
        }
    }

    /// Alt+E and a click on the workspace's name: the status bar's segment
    /// becomes the name editor, the name selected, as the guest's
    /// `open_workspace_editor`. Under Cosmoja there is no status bar.
    fn rename_workspace(&mut self) {
        if self.desktop.is_cosmoja() {
            return;
        }
        self.close_panel();
        let row = self.desktop.plane.active_row;
        let Some(name) = self.desktop.plane.rows.get(row).map(|row| row.meta.name.clone()) else { return };
        self.editor = Some(ui::WorkspaceEditor::new(row, &name));
        self.scene_dirty = true;
    }

    /// The name editor is open on the workspace shown; one left on another
    /// row (a move away) is dropped.
    fn editing(&mut self) -> bool {
        if self.editor.as_ref().is_some_and(|editor| editor.row != self.desktop.plane.active_row || self.desktop.is_cosmoja()) {
            self.editor = None;
            self.scene_dirty = true;
        }
        self.editor.is_some()
    }

    /// What a key or text did to the name editor.
    fn edited(&mut self, edit: ui::Edit) {
        match edit {
            ui::Edit::Unchanged => {}
            ui::Edit::Changed => self.scene_dirty = true,
            ui::Edit::Cancel => {
                self.editor = None;
                self.scene_dirty = true;
            }
            ui::Edit::Commit => {
                if let Some(editor) = self.editor.take()
                    && let Some(row) = self.desktop.plane.rows.get_mut(editor.row)
                {
                    row.meta.name = editor.name().to_owned();
                    self.persist_dirty = true;
                }
                self.scene_dirty = true;
            }
        }
    }

    /// What the menu and the launcher ask for.
    fn act(&mut self, action: ui::Action) {
        match action {
            ui::Action::Detach => self.close_client(close::LEFT, "detached"),
            ui::Action::Quit => self.quit(),
            ui::Action::OpenTerminal => {
                let _ = self.open(Launch::shell(None));
            }
            ui::Action::Run(command) => {
                // A GUI app shows in a tile by capture when that is on;
                // otherwise it opens on the user's own screen, with a
                // pointer to the cloud desktop, once.
                if ui::gui_program(&command) {
                    if capture::wanted(&self.settings) && self.open_app(ui::program_name(&command), &command) {
                        return;
                    }
                    self.point_to_cloud(ui::Unsupported::GuiApp);
                }
                // Named after its program (SPEC section 3), so the dock's
                // pinned item finds it running.
                let name = ui::program_name(&command).to_owned();
                // terminal-browser and tode draw through the window.
                let embed = embed::HOSTED.contains(&name.as_str());
                // In the folder of the window it was asked from (tode opens
                // that folder, as Code does on the cloud desktop).
                let cwd = self.desktop.active().and_then(|handle| self.windows.get(&handle)).and_then(Window::folder).and_then(|dir| persist::start_dir(&dir));
                let _ = self.open(command_launch(&command, name, embed, cwd));
            }
            // An Apps row (its desktop entry's name and `Exec` as a POSIX
            // shell line): in a tile when GUI apps in tiles are on; in a
            // terminal that opens its window on the user's screen otherwise.
            ui::Action::OpenApp(name, command) => {
                if capture::wanted(&self.settings) && self.open_app(&name, &command) {
                    return;
                }
                self.record_use(&name);
                self.point_to_cloud(ui::Unsupported::GuiApp);
                let cwd = self.desktop.active().and_then(|handle| self.windows.get(&handle)).and_then(Window::folder).and_then(|dir| persist::start_dir(&dir));
                let _ = self.open(Launch { program: Some("/bin/sh".into()), args: vec!["-c".into(), format!("exec {command}").into()], cwd, name: Some(name), embed: false, note: None, relaunch: None, line: Some(command) });
            }
            ui::Action::AgentSettings => {
                if self.agent.side.is_none() {
                    self.toggle_side_chat();
                }
                if let Some(side) = self.agent.side.as_mut() {
                    side.open_settings();
                }
                self.scene_dirty = true;
            }
            ui::Action::CaptureWindow => {
                if let Some(gst) = capture::gst(&self.settings) {
                    self.open_window(gst);
                }
            }
            ui::Action::OpenCloud(recipe) => self.open_panel(Open::Menu(ui::Menu::cloud(recipe))),
            ui::Action::BrowserHelp => self.open_panel(Open::Menu(ui::Menu::browser_help())),
            ui::Action::CodeHelp => self.open_panel(Open::Menu(ui::Menu::code_help())),
            ui::Action::GuiHelp => self.open_panel(Open::Menu(ui::Menu::gui_help())),
            ui::Action::Prefill(line) => {
                let handle = self.next_handle;
                if self.open(Launch::shell(None)).is_ok() {
                    self.prefill.insert(handle, line.into_bytes());
                }
            }
            ui::Action::OpenUrl(url) => {
                if let Err(error) = ui::open_url(&url) {
                    eprintln!("zydra --local-server: cannot open {url}: {error}");
                }
            }
            ui::Action::SetLayout(mode) => self.set_layout(mode),
            // The Keys page changed `settings.keys`.
            ui::Action::Rebind(..) => {
                self.keys = Keys::new(&self.settings.keys);
                self.save_settings();
            }
            // Alt+Q's question answered Kill: the app ends whether or not
            // it answers, as the cloud's Kill.
            ui::Action::Kill(handle) => {
                if let Some(window) = self.windows.get(&handle) {
                    window.signal(libc::SIGKILL);
                } else if let Some(capture) = self.captures.get_mut(&handle) {
                    capture.kill();
                }
            }
        }
    }

    /// Quit and SIGTERM: every window gets SIGHUP, and SIGKILL after 3 s;
    /// the loop ends once the last one is gone.
    fn quit(&mut self) {
        if self.quitting {
            return;
        }
        // The layout as it is now comes back at the next start.
        self.save_now();
        self.quitting = true;
        let held: Vec<u32> = self.windows.iter().filter(|(_, window)| window.end.held).map(|(handle, _)| *handle).collect();
        for handle in held {
            self.close_window(handle);
        }
        for window in self.windows.values() {
            window.signal(libc::SIGHUP);
        }
        for capture in self.captures.values_mut() {
            capture.close();
        }
        let events = self.events.clone();
        thread::spawn(move || {
            thread::sleep(HANGUP_GRACE);
            let _ = events.send(Event::KillNow);
        });
    }

    fn send(&mut self, message: &Message) {
        frames::put(&mut self.out, message);
    }

    fn write_out(&mut self) {
        self.write_out_then(None);
    }

    /// Hands what is queued to the writer thread; `done` runs once it is in
    /// the socket (at once when there is no client).
    fn write_out_then(&mut self, done: Option<Box<dyn FnOnce() + Send>>) {
        let out = std::mem::take(&mut self.out);
        let Some(client) = self.client.as_ref().filter(|_| !out.is_empty()) else {
            if let Some(done) = done {
                done();
            }
            return;
        };
        let fds = std::mem::take(&mut self.fds);
        if let Err(std::sync::mpsc::SendError(Out::Bytes(_, _, Some(done)))) = client.writer.send(Out::Bytes(out, fds, done)) {
            done();
        }
    }

    /// A pixel window's picture in `ring` goes with the next write: the
    /// client gets the ring's memfd with it unless it holds that ring, and
    /// its `TileShown`s for the window free the ring's slots.
    fn pass_ring(&mut self, window: u32, ring: Option<std::sync::Arc<crate::shared::Ring>>) {
        let Some(ring) = ring else { return };
        let Some(client) = self.client.as_mut() else { return };
        if client.passed.insert(ring.id()) {
            match ring.fd() {
                Ok(fd) => self.fds.push(fd),
                Err(error) => eprintln!("zydra --local-server: window {window}'s shared pictures could not be passed: {error}"),
            }
        }
        self.rings.insert(window, std::sync::Arc::downgrade(&ring));
    }

    /// Whether the attached client is a provider (`WINDOW_PROVIDER`).
    fn is_provider(&self) -> bool {
        self.client.as_ref().is_some_and(|client| client.provider)
    }

    /// The window keys and focus reports go to: a provider client's
    /// choice, else the focused window of the active row.
    fn keyboard_window(&self) -> Option<u32> {
        if self.is_provider() {
            return self.provider_focus.filter(|handle| self.windows.contains_key(handle) || self.captures.contains_key(handle));
        }
        self.desktop.active()
    }

    /// A provider client's message (`Capability::WINDOW_PROVIDER`).
    fn provider_message(&mut self, message: Provider) {
        let held = |server: &Self, handle: u32| server.windows.contains_key(&handle) || server.captures.contains_key(&handle);
        if self.dock_message(&message) {
            return;
        }
        match message {
            Provider::Provide(provide) if held(self, provide.window) => {
                let shown = self.desktop.on_screen(provide.window);
                let resized = self.desktop.provide(provide.window, provide.size);
                if !shown {
                    // Its pictures went nowhere while hidden: the next one
                    // goes whole.
                    if let Some(capture) = self.captures.get(&provide.window) {
                        capture.keyframe();
                    } else if let Some(embed) = self.windows.get(&provide.window).and_then(|window| window.embed.as_ref()) {
                        embed.keyframe();
                    }
                }
                if resized {
                    self.after_layout();
                }
            }
            Provider::Hide { window } => {
                self.desktop.hide(window);
            }
            Provider::Focus { window } => {
                let window = window.filter(|handle| held(self, *handle));
                self.provider_focus = window;
                if let Some(handle) = window
                    && self.desktop.focus(handle)
                {
                    self.after_layout();
                }
                self.scene_dirty = true;
            }
            Provider::Input(input) => match input.event {
                WindowEvent::Key(key) => self.provided_key(input.window, &key),
                WindowEvent::Text { text, paste } => self.provided_text(input.window, text, paste),
                WindowEvent::Pointer(pointer) => self.provided_pointer(input.window, &pointer),
                WindowEvent::Scroll(scroll) => self.provided_scroll(input.window, &scroll),
            },
            // A card's button: only the window's own card answers it.
            Provider::CardAction { window: Some(window), panel, action } => {
                let card = match panel {
                    zydra_agent_ui::prompt::PROMPT_PANEL => self.agent.prompt.as_ref().is_some_and(|prompt| prompt.handle == window),
                    zydra_agent_ui::side::SIDE_PANEL => self.agent.side.is_some() && self.side_window == Some(window),
                    _ => false,
                };
                if card {
                    self.panel_action(panel, action);
                }
            }
            // The launcher's rows: a card of the whole desktop.
            Provider::CardAction { window: None, panel: ui::LAUNCHER_PANEL, action } if matches!(self.open, Some(Open::Launcher(_))) => {
                self.panel_action(ui::LAUNCHER_PANEL, action);
            }
            _ => {}
        }
    }

    /// A key a provider client sent to window `handle`: the open launcher
    /// reads it first, then the window's open card (its side chat, its
    /// prompt box); Ask, the side chat and the launcher are the desktop's;
    /// everything else is the program's.
    fn provided_key(&mut self, handle: u32, key: &Key) {
        if !self.windows.contains_key(&handle) && !self.captures.contains_key(&handle) {
            return;
        }
        if matches!(self.open, Some(Open::Launcher(_))) {
            let outcome = self.panel_key(key);
            if outcome != ui::Outcome::Ignored {
                self.outcome(outcome);
            } else if let Dispatch::Run(command) = self.keys.dispatch_provided(key) {
                self.provided_command(handle, command);
            }
            return;
        }
        if self.side_window == Some(handle) && self.agent.side.as_ref().is_some_and(|side| side.focused) {
            let titles = self.window_titles();
            let title = |id: &str| titles.get(id).cloned();
            let Some(side) = self.agent.side.as_mut() else { return };
            let outcome = side.key(key, &self.agent.chats, &title);
            if outcome != zydra_agent_ui::side::Outcome::Ignored {
                self.side_outcome(outcome);
            } else if let Dispatch::Run(command) = self.keys.dispatch_provided(key) {
                self.provided_command(handle, command);
            }
            return;
        }
        if let Some(prompt) = self.agent.prompt.as_mut().filter(|prompt| prompt.strip && prompt.handle == handle) {
            let chat = self.agent.chats.by_window(&super::agent::window_key(prompt.handle, &self.agent.epoch));
            let outcome = prompt.key(key, chat);
            if outcome != zydra_agent_ui::prompt::Outcome::Ignored {
                self.prompt_outcome(outcome);
            } else if let Dispatch::Run(command) = self.keys.dispatch_provided(key) {
                self.provided_command(handle, command);
            }
            return;
        }
        // With only the bubble showing, Esc stops a running turn and hides
        // it; the program never sees that Esc.
        if key.action == KeyAction::Press && key.key == "Escape" && key.mods == 0 && self.agent.prompt.as_ref().is_some_and(|prompt| prompt.handle == handle) {
            if let Some(session) = self.agent.chat_of(handle).filter(|chat| chat.running()).map(|chat| chat.id.clone()) {
                self.agent_send(&zydra_agent_ui::wire::ToAgentd::Cancel { session });
            }
            self.agent.prompt = None;
            self.held_release = Some(key_identity(key));
            self.scene_dirty = true;
            return;
        }
        if key.action == KeyAction::Release && self.held_release.as_ref().is_some_and(|held| *held == key_identity(key)) {
            self.held_release = None;
            return;
        }
        match self.keys.dispatch_provided(key) {
            Dispatch::Run(command) => self.provided_command(handle, command),
            Dispatch::Swallow => {}
            Dispatch::Program => self.key_to_window(handle, key),
        }
    }

    /// Ask, the side chat or the launcher, from window `handle`: it takes
    /// the focus first, as the focused window is the one Ask is about and
    /// the one a new window opens beside.
    fn provided_command(&mut self, handle: u32, command: Command) {
        self.provider_focus = Some(handle);
        if self.desktop.focus(handle) {
            self.after_layout();
        }
        self.command(command);
        if command == Command::SideChat {
            self.side_window = self.agent.side.as_ref().map(|_| handle);
        }
    }

    /// Text a provider client sent to window `handle`: the open launcher's
    /// search, its open card's, or its program's.
    fn provided_text(&mut self, handle: u32, text: String, paste: bool) {
        if matches!(self.open, Some(Open::Launcher(_))) {
            self.panel_text(&text, paste);
            return;
        }
        if self.side_window == Some(handle)
            && let Some(side) = self.agent.side.as_mut().filter(|side| side.focused)
        {
            let outcome = side.text(&text);
            self.side_outcome(outcome);
            return;
        }
        if let Some(prompt) = self.agent.prompt.as_mut().filter(|prompt| prompt.strip && prompt.handle == handle) {
            let outcome = prompt.text(&text);
            self.prompt_outcome(outcome);
            return;
        }
        self.text_to_window(handle, text, paste);
    }

    /// Where a provider client's pointer at `cell` of window `handle`
    /// lands: the window that takes it and the cell of its content. A
    /// pane's pictures (an overlay) are its pane's, at their place in it.
    /// Positions past the content's edge (a drag that left it) take the
    /// nearest cell inside.
    fn provided_cell(&self, handle: u32, col: u16, row: u16) -> Option<(u32, (u32, u32))> {
        let (target, (col, row)) = match self.overlay_owner(handle) {
            Some(owner) => {
                let overlays = self.windows.get(&owner)?.overlays.as_ref()?;
                let shown = overlays.shown.iter().find(|shown| shown.handle == handle)?;
                (owner, (u32::from(shown.rect.0) + u32::from(col), u32::from(shown.rect.1) + u32::from(row)))
            }
            None => (handle, (u32::from(col), u32::from(row))),
        };
        let size = self.desktop.content_size(target)?;
        Some((target, (col.min(u32::from(size.cols) - 1), row.min(u32::from(size.rows) - 1))))
    }

    /// A pointer event a provider client sent to window `handle`, in that
    /// window's own cells and pixels: no hit test, no gesture.
    fn provided_pointer(&mut self, handle: u32, pointer: &Pointer) {
        let Some((target, cell)) = self.provided_cell(handle, pointer.pos.col, pointer.pos.row) else { return };
        let screen = self.desktop.screen();
        if pointer.action == PointerAction::Move {
            self.agent.hovered = Some(target);
        }
        if let Some(capture) = self.captures.get_mut(&target) {
            capture.pointer(pointer, pointer.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return;
        }
        if let Some(embed) = self.hosted(target) {
            embed.pointer(pointer, pointer.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return;
        }
        let Some(window) = self.windows.get_mut(&target) else { return };
        let px = window.pane_pixel(cell, pointer.pos.px);
        let mut bytes = Vec::new();
        if zydra_term_input::pointer(pointer, cell, Some(px), &window.input_modes(), &mut bytes) {
            window.write(&bytes);
        }
    }

    /// The wheel over window `handle`: its program's when it reads the
    /// mouse; otherwise the client scrolls its own copy of the history.
    fn provided_scroll(&mut self, handle: u32, scroll: &Scroll) {
        let Some((target, cell)) = self.provided_cell(handle, scroll.pos.col, scroll.pos.row) else { return };
        let screen = self.desktop.screen();
        if let Some(capture) = self.captures.get_mut(&target) {
            capture.scroll(scroll, scroll.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return;
        }
        if let Some(embed) = self.hosted(target) {
            embed.scroll(scroll, scroll.pos.px.unwrap_or_else(|| cell_centre(cell, screen)));
            return;
        }
        let Some(window) = self.windows.get_mut(&target) else { return };
        let px = window.pane_pixel(cell, scroll.pos.px);
        let mut bytes = Vec::new();
        if zydra_term_input::scroll(scroll, cell, Some(px), &window.input_modes(), &mut bytes) {
            window.write(&bytes);
        }
    }

    /// `drawn` is part of the scene being made, under `over`: the gate hears
    /// what it shows of a request once the client has the scene. Nothing
    /// counts under a menu or the overview.
    fn presented(&self, drawn: &zydra_agent_ui::Drawn, over: Option<Rect>) {
        let all = (self.open.is_some() || self.overview.is_some()).then_some(Rect { left: 0, top: 0, width: u16::MAX, height: u16::MAX });
        let over: Vec<Rect> = over.into_iter().chain(all).collect();
        self.chat_sheets.borrow_mut().push(drawn.sheet(&over));
    }

    /// After the scene went out: asks the client to say when it has it, where
    /// the chat in it is another.
    fn confirm_chat(&mut self) {
        let sheets = std::mem::take(self.chat_sheets.get_mut());
        if let Some(frame) = self.chat_output.next(sheets, Instant::now()) {
            self.send(&Message::Control(Control::Ping(SCENE_PING | frame)));
        }
    }

    /// Where the prompt box's sheet may be: up from the bar, right of the
    /// side chat.
    fn prompt_area(&self) -> Rect {
        let screen = self.desktop.screen();
        let dock = self.desktop.dock_rect().width.min(screen.cols);
        Rect { left: i32::from(dock), top: 0, width: screen.cols - dock, height: screen.rows.saturating_sub(1) }
    }

    /// The prompt box's sheet, while its window shows.
    fn prompt_sheet(&self, colors: &zydra_agent_ui::Colors, bar: bool) -> Option<zydra_agent_ui::Drawn> {
        let prompt = self.agent.prompt.as_ref()?;
        let chat = self.agent.chat_of(prompt.handle);
        prompt.draw(colors, self.prompt_area(), chat, &self.agent.harness_label(chat), !bar)
    }

    /// Where the sheet lies on the desktop, for the wheel.
    fn prompt_rect(&self) -> Option<Rect> {
        let bar = !(self.client.as_ref().is_some_and(|client| client.cosmoja) && self.desktop.is_cosmoja());
        Some(self.prompt_sheet(&zydra_agent_ui::Colors::new(&self.theme()), bar)?.rect)
    }

    /// Makes the scene again once an open request, or a job, can be allowed:
    /// its button shows it then.
    fn next_answerable(&mut self) {
        let next = [self.agent.side.as_ref(), self.agent.feed.as_ref()].into_iter().flatten().filter_map(zydra_agent_ui::side::SideChat::next_change).chain(self.agent.prompt.as_ref().and_then(|prompt| prompt.next_change())).min();
        let Some(at) = next.filter(|_| !self.answer_timer) else { return };
        self.answer_timer = true;
        let events = self.events.clone();
        thread::spawn(move || {
            thread::sleep(at.saturating_duration_since(Instant::now()));
            let _ = events.send(Event::Answerable);
        });
    }

    /// Makes the scene again after `gap`: a playing video's next frame.
    fn next_frame_after(&mut self, gap: std::time::Duration) {
        if self.video_timer {
            return;
        }
        self.video_timer = true;
        let events = self.events.clone();
        thread::spawn(move || {
            thread::sleep(gap);
            let _ = events.send(Event::VideoFrame);
        });
    }

    /// The provider scene: what brings the client from the one it holds to
    /// the one now ([`frames::provider`]).
    fn send_provider_scene(&mut self) {
        let (now, video) = self.provider_scene();
        if let Some(gap) = video {
            self.next_frame_after(gap);
        }
        let held = self.provider_sent.take();
        self.provider_sent = frames::provider(held, now, &mut self.revision, &mut |message| frames::put(&mut self.out, message));
    }

    /// The windows without places, oldest (lowest handle) first, a pane's
    /// pictures after every window; the focus the client gave; the
    /// notifications; the agent's panels as cards of their windows; and
    /// when a playing video in the chat wants its next frame.
    fn provider_scene(&self) -> (ProviderSnapshot, Option<std::time::Duration>) {
        let cell = self.cell();
        let pixels = |cols: u16, rows: u16| WindowSize { cols, rows, width_px: u32::from(cols) * u32::from(cell.0), height_px: u32::from(rows) * u32::from(cell.1) };
        let mut windows: Vec<ProvidedWindow> = Vec::new();
        let mut overlays: Vec<ProvidedWindow> = Vec::new();
        for (handle, window) in &self.windows {
            let hosted = window.embed.as_ref().is_some_and(embed::Embed::shown);
            let size = if hosted {
                let (width_px, height_px) = self.desktop.content_pixels(*handle).unwrap_or_default();
                WindowSize { width_px, height_px, ..pixels(window.size.cols, window.size.rows) }
            } else {
                pixels(window.size.cols, window.size.rows)
            };
            windows.push(ProvidedWindow {
                handle: *handle,
                id: format!("local-{handle}"),
                // ZPKM's Calendar and Brain go by their view, so a provider
                // client places them (the native window's right side).
                app: if hosted { "browser" } else { window.launch().line.as_deref().and_then(ui::zpkm_view).unwrap_or("terminal") }.into(),
                app_id: if hosted { window.program.clone() } else { String::new() },
                title: window.shown_title().to_owned(),
                icon: if hosted { 0 } else { ui::SHELL_ICON },
                content: if hosted { Content::Pixels } else { Content::Cells { pane: *handle } },
                size,
                ..ProvidedWindow::default()
            });
            if hosted {
                continue;
            }
            for overlay in window.overlays.iter().flat_map(|overlays| overlays.shown.iter()).filter(|overlay| overlay.sink.size.is_some()) {
                let (left, top, width, height) = overlay.rect;
                let width = width.min(window.size.cols.saturating_sub(left));
                let height = height.min(window.size.rows.saturating_sub(top));
                if width == 0 || height == 0 {
                    continue;
                }
                overlays.push(ProvidedWindow {
                    handle: overlay.handle,
                    id: format!("local-{handle}-picture-{}", overlay.handle),
                    app: "picture".into(),
                    title: window.shown_title().to_owned(),
                    content: Content::Pixels,
                    size: pixels(width, height),
                    parent: Some(*handle),
                    at: zydra_proto::CellPoint { col: left, row: top },
                    flags: zydra_proto::provider::window_flags::OVERLAY,
                    ..ProvidedWindow::default()
                });
            }
        }
        for (handle, capture) in &self.captures {
            let size = self.desktop.content_size(*handle).unwrap_or_default();
            let (width_px, height_px) = self.desktop.content_pixels(*handle).unwrap_or_default();
            windows.push(ProvidedWindow {
                handle: *handle,
                id: format!("local-{handle}"),
                app: "gui".into(),
                app_id: capture.program.clone(),
                title: capture.title.clone(),
                content: Content::Pixels,
                size: WindowSize { cols: size.cols, rows: size.rows, width_px, height_px },
                ..ProvidedWindow::default()
            });
        }
        windows.sort_by_key(|window| window.handle);
        overlays.sort_by_key(|window| window.handle);
        windows.extend(overlays);
        let mut images = ui::images(&self.theme());
        // The launcher's Apps rows' icons.
        if let Some(Open::Launcher(launcher)) = &self.open {
            images.extend(launcher.images(ui::icon_side(self.desktop.screen())));
        }
        let (chats, pictures, video) = self.provider_chats();
        images.extend(pictures);
        let snapshot = ProviderSnapshot {
            revision: 0,
            theme: self.scene_theme(),
            windows,
            focus: self.keyboard_window(),
            pointer: Default::default(),
            notifications: self.notifications.clone(),
            cards: self.provider_cards(),
            images,
            docks: self.provider_docks(),
            chats,
        };
        (snapshot, video)
    }

    /// The cards a provider client shows: the launcher, a card of the
    /// whole desktop; the prompt box over its window and the side chat
    /// over the window that opened it.
    fn provider_cards(&self) -> Vec<zydra_proto::provider::ProviderCard> {
        let colors = zydra_agent_ui::Colors::new(&self.theme());
        let content = |handle: u32| {
            let size = self.desktop.content_size(handle).unwrap_or_default();
            Rect { left: 0, top: 0, width: size.cols, height: size.rows }
        };
        let mut cards = Vec::new();
        if let Some(Open::Launcher(launcher)) = &self.open {
            let rows = self.rows_view();
            cards.push(zydra_proto::provider::ProviderCard { window: None, model: launcher.model(&self.view(&rows), &self.settings), cells: None });
        }
        if let Some(prompt) = self.agent.prompt.as_ref() {
            let chat = self.agent.chat_of(prompt.handle);
            // No bar under a provider card: the sheet ends in its ask line.
            if let Some(drawn) = prompt.draw(&colors, content(prompt.handle), chat, &self.agent.harness_label(chat), true) {
                self.presented(&drawn, None);
                cards.push(super::provider::card(&drawn, Some(prompt.handle), &format!("Ask about {}", prompt.title)));
            }
        }
        if let (Some(side), Some(handle)) = (self.agent.side.as_ref().filter(|_| !self.has_docks()), self.side_window) {
            let titles = self.window_titles();
            let title = |id: &str| titles.get(id).cloned();
            let chat = side.chat(&self.agent.chats);
            let harness = chat.map_or(self.agent.harness.as_str(), |chat| chat.harness.as_str());
            // At a side chat's width: the client docks it at the left of
            // the window's pane.
            let rect = content(handle);
            let rect = Rect { width: zydra_agent_ui::side::card_width(rect.width), ..rect };
            let drawn = side.draw(&colors, rect, &self.agent.chats, &title, &self.agent.harness_label(chat), self.agent.auth.get(harness));
            self.presented(&drawn, None);
            cards.push(super::provider::card(&drawn, Some(handle), "Chat"));
        }
        cards
    }

    /// Sends what changed since the last flush.
    fn flush(&mut self) {
        // Alt+Q's question about an app that went meanwhile goes with it.
        if let Some(Open::Kill(dialog)) = &self.open
            && !self.windows.contains_key(&dialog.handle)
            && !self.captures.contains_key(&dialog.handle)
        {
            self.open = None;
            self.scene_dirty = true;
        }
        let Some(client) = self.client.as_ref().filter(|client| client.welcomed) else {
            self.out.clear();
            return;
        };
        let (rich, models, cosmoja, provider, pictures) = (client.rich, client.models, client.cosmoja, client.provider, client.pictures);
        if self.scene_dirty && provider {
            self.scene_dirty = false;
            self.send_provider_scene();
            self.confirm_chat();
        } else if self.scene_dirty {
            self.scene_dirty = false;
            let (mut scene, details, panel_models, chat) = self.scene(cosmoja, pictures);
            if rich {
                let mut images = ui::images(&self.theme());
                // The launcher's Apps rows' icons.
                if let Some(Open::Launcher(launcher)) = &self.open {
                    images.extend(launcher.images(ui::icon_side(self.desktop.screen())));
                }
                // The agent chat's pictures; a playing video's next frame
                // makes the scene again.
                images.extend(chat.images);
                if let Some(gap) = chat.video {
                    self.next_frame_after(gap);
                }
                let rich = Rich {
                    details,
                    camera: self.desktop.camera(),
                    overview: self.overview.map(|shown| zydra_proto::scene::Overview { selected: Some(shown.selected) }),
                    reduced_motion: self.settings.reduced_motion,
                    images,
                    ..Rich::default()
                };
                let now = Sent { scene, rich, cosmoja: cosmoja.then(|| self.cosmoja_scene()), models: if models { panel_models } else { Vec::new() } };
                // What changed, as the guest sends it: the client moves from
                // what it shows (a pan, a focus change, a window opening)
                // instead of drawing a snapshot at once.
                let (held, bounce) = (self.sent.take(), self.bounce.take());
                self.sent = frames::rich(held, now, &mut self.revision, bounce, &mut |message| frames::put(&mut self.out, message));
            } else {
                self.revision += 1;
                scene.revision = self.revision;
                self.send(&Message::Scene(Scene::Snapshot(scene)));
            }
            self.confirm_chat();
        }
        let mut panes = Vec::new();
        // The pictures on screen for the overlay workers, when they changed.
        // A window whose content the scene hides (under a fullscreen
        // window, a stack's title row) has no pictures there, and the
        // client lets them go when they leave the scene: they go whole
        // again when it shows.
        let raw = self.client.as_ref().is_some_and(|client| client.raw);
        for (handle, window) in &mut self.windows {
            if self.desktop.content_hidden(*handle) {
                if let Some(overlays) = window.overlays.as_mut().filter(|overlays| overlays.shown.iter().any(|shown| shown.sink.size.is_some())) {
                    overlays.resend();
                }
                continue;
            }
            if self.desktop.on_screen(*handle) && window.embed.as_ref().is_none_or(|embed| !embed.shown()) {
                window.refresh_overlays(&self.events, &mut self.next_overlay, raw);
            }
        }
        for (handle, window) in &mut self.windows {
            // Rows go only for windows on screen; one coming on screen
            // gets a snapshot.
            if !self.desktop.on_screen(*handle) {
                window.invalidate();
                continue;
            }
            if let Some(embed) = window.embed.as_mut().filter(|embed| embed.missed) {
                embed.missed = false;
                embed.again();
            }
            if let Some(pane) = window.update() {
                panes.push(Message::Pane(pane));
            }
        }
        for message in &panes {
            self.send(message);
        }
        self.write_out();
    }

    fn rows_view(&self) -> Vec<RowView> {
        self.desktop.rows_view(|handle| {
            if let Some(capture) = self.captures.get(&handle) {
                return Some((capture.title.as_str(), capture.program.as_str(), capture.accent));
            }
            let window = self.windows.get(&handle)?;
            Some((window.shown_title(), window.program.as_str(), window.accent))
        })
    }

    /// The guest's `client_theme`: the terminal's colours, the interface
    /// accent as the selection, the theme's accents.
    fn scene_theme(&self) -> Theme {
        let theme = self.theme();
        Theme {
            foreground: self.colors.foreground,
            background: self.colors.background,
            cursor: self.colors.foreground,
            selection: theme.ui_accent,
            palette: self.colors.palette,
            accents: theme.accents.to_vec(),
        }
    }

    /// The scene, with the surfaces' paint data for a rich client and the
    /// menus' items for one that draws them.
    fn scene(&self, cosmoja: bool, pictures: bool) -> (SceneSnapshot, Vec<PanelDetail>, Vec<PanelModel>, super::agent::ChatPictures) {
        let screen = self.desktop.screen();
        let rows = self.rows_view();
        let view = self.view(&rows);
        let theme = view.theme;
        // Under Cosmoja the top bar replaces the status bar for a client
        // that draws Cosmoja (its items go in the Cosmoja scene).
        let bar = !(cosmoja && self.desktop.is_cosmoja());
        let editor = self.editor.as_ref().filter(|editor| editor.row == self.desktop.plane.active_row);
        let ask_name = self.ask_target().and_then(|handle| self.windows.get(&handle).map(|window| window.shown_title().to_owned()).or_else(|| self.captures.get(&handle).map(|capture| capture.title.clone())));
        let windows = self.scene_windows();
        // The prompt box open: the bar is its ask line, the turn grows up
        // from it; with no bar (Cosmoja), the sheet ends in the ask line.
        let asking = self.agent.prompt.as_ref().filter(|prompt| prompt.strip).map(|prompt| {
            let harness = self.agent.harness_label(self.agent.chat_of(prompt.handle));
            let colors = zydra_desktop_paint::status::FooterColors::new(&view.theme);
            let probe = zydra_desktop_paint::status::AskInput { window: &prompt.title, harness: &harness, text: "", cursor: None, placeholder: true };
            let line = prompt.ask_line(zydra_desktop_paint::status::ask_room(screen.cols, &probe, &colors), &harness);
            (prompt.title.clone(), harness, line)
        });
        let ask_line = asking.as_ref().map(|(window, harness, line)| zydra_desktop_paint::status::AskInput { window, harness, text: &line.text, cursor: Some(line.cursor), placeholder: line.placeholder });
        let mut surfaces: Vec<ui::Surface> = if bar { ui::status_bar(&view, editor, ask_name.as_deref(), ask_line.as_ref()).into_iter().collect() } else { Vec::new() };
        let chat_colors = zydra_agent_ui::Colors::new(&view.theme);
        // The side chat, docked left of the windows.
        let mut chat_pictures = super::agent::ChatPictures::new(pictures);
        // The prompt box's sheet, which goes over a floating side chat.
        let sheet = self.agent.prompt.as_ref().filter(|prompt| windows.iter().any(|window| window.handle == prompt.handle)).and_then(|_| self.prompt_sheet(&chat_colors, bar));
        if let Some(side) = self.agent.side.as_ref() {
            let titles = self.window_titles();
            let title = |id: &str| titles.get(id).cloned();
            let chat = side.chat(&self.agent.chats);
            let harness = chat.map_or(self.agent.harness.as_str(), |chat| chat.harness.as_str());
            let shown = side;
            let dock = self.side_rect();
            let drawn = shown.draw(&chat_colors, dock, &self.agent.chats, &title, &self.agent.harness_label(chat), self.agent.auth.get(harness));
            self.presented(&drawn, sheet.as_ref().map(|sheet| sheet.rect));
            let mut chat_surface = chat_pictures.surface(drawn);
            // Floating over the windows it lies on its raised ground with
            // its hairline in its cells; the glass sheet would show the
            // docked chat's ground and rim instead.
            chat_surface.panel.glass = !shown.floating;
            surfaces.push(chat_surface);
            // A picture opened full size covers the windows beside it.
            let area = Rect { left: i32::from(dock.width), top: dock.top, width: screen.cols.saturating_sub(dock.width), height: dock.height };
            if let Some(viewer) = shown.viewer(&chat_colors, area, &self.agent.chats) {
                surfaces.push(chat_pictures.surface(viewer));
            }
        }
        // The prompt box's sheet, under any menu: up from the bar, right of
        // the side chat.
        if let Some(drawn) = sheet {
            self.presented(&drawn, None);
            surfaces.push(chat_pictures.surface(drawn));
        }
        match &self.open {
            Some(Open::Menu(menu)) => surfaces.push(menu.surface(&view, &self.settings)),
            Some(Open::Launcher(launcher)) => surfaces.push(launcher.surface(&view, &self.settings)),
            Some(Open::Kill(dialog)) => surfaces.push(dialog.surface(&view)),
            None => {}
        }
        if self.overview.is_some() {
            surfaces.extend(overview::hint(&windows, screen, &theme));
        }
        let mut panels = Vec::with_capacity(surfaces.len());
        let mut details = Vec::with_capacity(surfaces.len());
        let mut models = Vec::new();
        for surface in surfaces {
            panels.push(surface.panel);
            details.push(surface.detail);
            models.extend(surface.model);
        }
        chat_pictures.settle(self.sent.as_ref().map_or(&[], |sent| &sent.rich.images), &mut details);
        let scene = SceneSnapshot {
            revision: self.revision,
            screen,
            theme: self.scene_theme(),
            workspaces: self.desktop.workspaces(),
            active_workspace: self.desktop.plane.active_row as u32,
            windows,
            focus: self.desktop.focused(),
            panels,
            pointer: Default::default(),
            notifications: self.notifications.clone(),
        };
        (scene, details, models, chat_pictures)
    }

    /// The scene's windows, back to front.
    fn scene_windows(&self) -> Vec<zydra_proto::scene::Window> {
        let mut windows = self.desktop.windows(|handle| {
            if let Some(capture) = self.captures.get(&handle) {
                return Some((capture.title.as_str(), capture.accent));
            }
            let window = self.windows.get(&handle)?;
            Some((window.shown_title(), window.accent))
        });
        // A GUI app's tile, and a window while it hosts a pixel app, are
        // pixel windows (the tile family).
        for window in &mut windows {
            if self.captures.contains_key(&window.handle) {
                window.content = Content::Pixels;
                window.app = "gui".into();
            } else if self.windows.get(&window.handle).and_then(|shown| shown.embed.as_ref()).is_some_and(embed::Embed::shown) {
                window.content = Content::Pixels;
                window.app = "browser".into();
            }
        }
        // A pane's Kitty pictures: pixel windows over its text, right
        // after it, in screen cells inside its content.
        let mut with_overlays = Vec::with_capacity(windows.len());
        for window in windows {
            let shown = self.windows.get(&window.handle).filter(|_| matches!(window.content, Content::Cells { .. }) && window.flags & (window_flags::TITLE_ONLY | window_flags::CONTENT_HIDDEN) == 0).and_then(|shown| shown.overlays.as_ref());
            let overlays: Vec<SceneWindow> = shown
                .into_iter()
                .flat_map(|overlays| overlays.shown.iter())
                .filter(|overlay| overlay.sink.size.is_some())
                .filter_map(|overlay| {
                    let content = window.place.rect;
                    let (left, top, width, height) = overlay.rect;
                    let width = width.min(content.width.saturating_sub(left));
                    let height = height.min(content.height.saturating_sub(top));
                    (width > 0 && height > 0).then(|| SceneWindow {
                        handle: overlay.handle,
                        id: format!("{}-picture-{}", window.id, overlay.handle),
                        app: "picture".into(),
                        title: window.title.clone(),
                        place: Place {
                            rect: Rect { left: content.left + i32::from(left), top: content.top + i32::from(top), width, height },
                            workspace: window.place.workspace,
                            column: window.handle,
                            stack: 0,
                            chrome: None,
                        },
                        flags: window_flags::OVERLAY,
                        content: Content::Pixels,
                    })
                })
                .collect();
            with_overlays.push(window);
            with_overlays.extend(overlays);
        }
        with_overlays
    }

    /// Alt+Shift+A and the bar's Ask button: the prompt box on the focused
    /// window.
    fn ask_box(&mut self) {
        let Some(handle) = self.desktop.active() else { return };
        let title = match (self.windows.get(&handle), self.captures.get(&handle)) {
            (Some(window), _) => window.shown_title().to_owned(),
            (None, Some(capture)) => capture.title.clone(),
            (None, None) => return,
        };
        self.agent.open_prompt(handle, &title);
        self.scene_dirty = true;
    }

    /// The window the bar's Ask item names: the one the pointer was over
    /// when it left the windows (on the active row), else the focused one.
    fn ask_target(&self) -> Option<u32> {
        let active_row = self.desktop.plane.active_row;
        let shown = |handle: &u32| (self.windows.contains_key(handle) || self.captures.contains_key(handle)) && self.desktop.plane.locate(*handle).is_some_and(|(row, _, _)| row == active_row);
        self.agent.hovered.filter(shown).or_else(|| self.desktop.active())
    }

    /// What a key, text or click in the prompt box asked for.
    fn prompt_outcome(&mut self, outcome: zydra_agent_ui::prompt::Outcome) {
        use zydra_agent_ui::prompt::Outcome;
        match outcome {
            Outcome::Ignored => {}
            Outcome::Redraw | Outcome::Closed => self.scene_dirty = true,
            Outcome::Send(text) => {
                self.ask_agent(text);
                self.scene_dirty = true;
            }
            Outcome::Answer(answer) => self.answer(&answer),
            Outcome::Download(id) => self.offer_to_client(id),
            Outcome::LoadMedia { session, src } => self.agent_send(&zydra_agent_ui::wire::ToAgentd::LoadMedia { session, src }),
        }
    }

    /// Sends your message on the prompt box's window, with the window's
    /// content as its context: pressing Enter is the consent to send it
    /// once.
    fn ask_agent(&mut self, text: String) {
        let Some(handle) = self.agent.prompt.as_ref().map(|prompt| prompt.handle) else { return };
        self.ask_window(handle, text);
    }

    /// Sends your message on window `handle`'s session, with the window's
    /// content as its context when it changed since the last message.
    fn ask_window(&mut self, handle: u32, text: String) {
        use super::agent;
        let (title, folder, context) = if let Some(window) = self.windows.get(&handle) {
            let folder = window.folder();
            let command = window.foreground().and_then(zydra_agent_ui::context::command_line);
            let context = zydra_agent_ui::context::with_emacs(window.foreground(), zydra_agent_ui::context::terminal_context(window.shown_title(), folder.as_deref(), command.as_deref(), &window.emu().text(zydra_agent_ui::context::SCROLLBACK)), std::path::Path::new("emacsclient"), "zydra");
            (window.shown_title().to_owned(), folder, context)
        } else if let Some(capture) = self.captures.get(&handle) {
            (capture.title.clone(), None, format!("Window: {} (a graphical app; its picture goes with this message)", zydra_agent_ui::text::plain(&capture.title)))
        } else {
            return;
        };
        let mut context = self.agent.context_once(handle, context);
        if let Some(picture) = self.picture_of(handle) {
            context.extend(self.agent.picture_once(handle, picture));
        }
        let message = zydra_agent_ui::wire::ToAgentd::Ask { window: Some(self.agent.window_id(handle)), title, cwd: folder, context, text, harness: Some(self.settings.agent.clone()) };
        self.agent_send(&message);
    }

    /// The open windows' titles by agentd window id, for the side chat's
    /// tabs.
    fn window_titles(&self) -> std::collections::HashMap<String, String> {
        let mut titles: std::collections::HashMap<String, String> = self.windows.iter().map(|(handle, window)| (self.agent.window_id(*handle), window.shown_title().to_owned())).collect();
        titles.extend(self.captures.iter().map(|(handle, capture)| (self.agent.window_id(*handle), capture.title.clone())));
        titles
    }

    /// Alt+Shift+S: opens the side chat on the focused window's tab (General
    /// with none), beside the windows or over them as Settings says, gives
    /// the focus to the open one, or closes the focused one.
    fn toggle_side_chat(&mut self) {
        use zydra_agent_ui::side::Tab;
        let tab = self.desktop.active().filter(|handle| self.windows.contains_key(handle) || self.captures.contains_key(handle)).map_or(Tab::General, |handle| Tab::Window(self.agent.window_id(handle)));
        // One place takes the keys at a time.
        if let Some(prompt) = self.agent.prompt.as_mut() {
            prompt.strip = false;
        }
        match self.agent.side.as_mut() {
            Some(side) if side.focused => self.close_side_chat(),
            Some(side) => {
                side.focused = true;
                side.show(tab);
                self.scene_dirty = true;
            }
            None => {
                self.open_side_chat(self.settings.side_chat_overlay);
                self.warm_agent();
            }
        }
    }

    /// Alt+Shift+F: pins the open side chat (the windows make room) or lets
    /// it float over them again, and gives it the focus; opens it pinned.
    fn pin_side_chat(&mut self) {
        if let Some(prompt) = self.agent.prompt.as_mut() {
            prompt.strip = false;
        }
        let Some(side) = self.agent.side.as_mut() else {
            self.open_side_chat(false);
            return;
        };
        side.focused = true;
        self.agent.side_overlay = !self.agent.side_overlay;
        side.floating = self.agent.side_overlay;
        self.dock_side_chat();
    }

    /// The top-left hot corner: opens the side chat over the windows; with
    /// it open, does what Alt+Shift+S does.
    fn hot_corner(&mut self) {
        if self.agent.side.is_some() {
            self.toggle_side_chat();
            return;
        }
        if let Some(prompt) = self.agent.prompt.as_mut() {
            prompt.strip = false;
        }
        self.open_side_chat(true);
    }

    /// A pointer event, for the hot corner: a push into the top-left corner
    /// opens the side chat, unless Settings turned it off or something else
    /// has the pointer (a fullscreen window, an open panel, a drag, a GUI
    /// app or program holding the pointer).
    fn hot_corner_pointer(&mut self, pointer: &Pointer) {
        let held = pointer.action != PointerAction::Move || pointer.button != zydra_proto::input::Button::None;
        let now = Instant::now();
        let origin = *self.agent.corner_origin.get_or_insert(now);
        let (col, row) = (f32::from(pointer.pos.col) + 0.5, f32::from(pointer.pos.row) + 0.5);
        if !self.agent.corner.pointer(now.saturating_duration_since(origin), col, row, held) {
            return;
        }
        let busy = self.desktop.fullscreen.is_some() || self.open.is_some() || self.pointer_grab.is_some() || self.agent.side_drag;
        if self.settings.hot_corner && !busy {
            self.hot_corner();
        }
    }

    /// Opens the side chat with the keys on the focused window's tab,
    /// floating over the windows when `overlay`.
    fn open_side_chat(&mut self, overlay: bool) {
        use zydra_agent_ui::side::{SideChat, Tab};
        let tab = self.desktop.active().filter(|handle| self.windows.contains_key(handle) || self.captures.contains_key(handle)).map_or(Tab::General, |handle| Tab::Window(self.agent.window_id(handle)));
        let mut side = SideChat::open(tab);
        side.floating = overlay;
        self.agent.side = Some(side);
        self.agent.side_overlay = overlay;
        // Local models on this machine: an honest word without a GPU
        // (spec 5.2). No recipes are offered here: the local desktop
        // has no recipe runner.
        if self.agent.chats.machine_note.is_none() && super::ui::on_path("nvidia-smi").is_none() && !std::path::Path::new("/dev/kfd").exists() {
            self.agent.chats.machine_note = Some("No GPU found here: local models run slowly on this machine, good for small tasks.".into());
        }
        self.dock_side_chat();
    }

    /// Starts the agent host for the side chat Alt+Shift+S or ZPKM's first
    /// screen opened, so its sign-in state shows. The hot corner and
    /// Alt+Shift+F start nothing, as on the cloud desktop: it starts there
    /// with a message or a sign-in.
    fn warm_agent(&mut self) {
        if let Err(why) = self.agent.warm(&self.events) {
            self.notify(None, "Agent", &why);
        }
    }

    /// Closes the side chat; the windows take their room back.
    fn close_side_chat(&mut self) {
        self.agent.side = None;
        self.agent.side_drag = false;
        self.dock_side_chat();
    }

    /// The windows make room for the side chat while it is open and pinned;
    /// a floating one leaves them be.
    fn dock_side_chat(&mut self) {
        if self.agent.side.is_none() {
            self.agent.side_overlay = false;
        }
        let width = if self.agent.side.is_some() && !self.agent.side_overlay { self.side_width(self.settings.side_width) } else { 0 };
        self.desktop.set_dock(width);
        self.after_layout();
    }

    /// The side chat's place: the dock's columns pinned, as many over the
    /// windows floating.
    fn side_rect(&self) -> zydra_proto::Rect {
        let mut rect = self.desktop.dock_rect();
        if self.agent.side_overlay {
            rect.width = self.side_width(self.settings.side_width);
        }
        rect
    }

    /// `width` held between the side chat's narrowest and 60% of the
    /// screen.
    fn side_width(&self, width: u16) -> u16 {
        use zydra_agent_ui::side::{MAX_SHARE, MIN_WIDTH};
        let cols = self.desktop.screen().cols;
        width.clamp(MIN_WIDTH.min(cols / 2), (u32::from(cols) * u32::from(MAX_SHARE) / 100).max(u32::from(MIN_WIDTH)) as u16)
    }

    /// A pointer event on the side chat: a press focuses it, a press on its
    /// right edge drags its width (kept in Settings), a press on a window
    /// gives the focus back to the windows, and closes a floating side
    /// chat. True when the side chat took it.
    fn side_pointer(&mut self, pointer: &Pointer) -> bool {
        if self.agent.side.is_none() {
            return false;
        }
        let dock = self.side_rect();
        let col = pointer.pos.col;
        let inside = col < dock.width && i32::from(pointer.pos.row) >= dock.top && i32::from(pointer.pos.row) < dock.top + i32::from(dock.height);
        let Some(side) = self.agent.side.as_mut() else { return false };
        match pointer.action {
            PointerAction::Press if inside && pointer.button == zydra_proto::input::Button::Left && col + 1 == dock.width => {
                self.agent.side_drag = true;
                true
            }
            PointerAction::Press if inside => {
                if !side.focused {
                    side.focused = true;
                    self.scene_dirty = true;
                }
                true
            }
            // The click goes on to what it is on.
            PointerAction::Press if self.agent.side_overlay => {
                self.close_side_chat();
                false
            }
            PointerAction::Press => {
                if side.focused {
                    side.focused = false;
                    self.scene_dirty = true;
                }
                false
            }
            PointerAction::Move if self.agent.side_drag => {
                self.settings.side_width = self.side_width(col + 1);
                if self.agent.side_overlay {
                    self.scene_dirty = true;
                } else if self.desktop.set_dock(self.settings.side_width) {
                    self.after_layout();
                }
                true
            }
            // The width changed as it was dragged: kept now.
            PointerAction::Release if self.agent.side_drag => {
                self.agent.side_drag = false;
                self.save_settings();
                true
            }
            // Over the chat no window is hovered: the bar's Ask item names
            // the focused window again, not the one the pointer left.
            PointerAction::Move if inside => {
                if self.agent.hovered.take().is_some() {
                    self.scene_dirty = true;
                }
                true
            }
            _ => inside,
        }
    }

    /// What a key, text or click in the side chat asked for.
    fn side_outcome(&mut self, outcome: zydra_agent_ui::side::Outcome) {
        use zydra_agent_ui::side::{Outcome, Tab};
        let Some(side) = self.agent.side.as_mut() else { return };
        let tab = side.tab.clone();
        match outcome {
            Outcome::Ignored => {}
            Outcome::SignIn => {
                let (program, args) = zydra_agent_ui::context::login_command(&self.agent.harness);
                let mut launch = Launch::shell(None);
                launch.program = Some(program.into());
                launch.args = args.iter().map(Into::into).collect();
                launch.name = Some(format!("Sign in to {}", zydra_agent_ui::context::label_of(&self.agent.harness)));
                if let Err(error) = self.open(launch) {
                    self.notify(None, "Sign in", &format!("{program} didn't start: {error}"));
                }
            }
            // With Nix, a terminal installs the adapter where the user sees
            // it happen; without, the chat's line already says how.
            Outcome::Install => {
                let command = zydra_agent_ui::context::install_command(&self.agent.harness);
                if super::ui::on_path("nix").is_none() {
                    self.notify(None, "Install", "Nix isn't installed here: install the adapter as the chat says.");
                } else {
                    let mut launch = Launch::shell(None);
                    launch.program = Some(command[0].clone().into());
                    launch.args = command[1..].iter().map(Into::into).collect();
                    launch.name = Some(format!("Install {}", zydra_agent_ui::context::label_of(&self.agent.harness)));
                    if let Err(error) = self.open(launch) {
                        self.notify(None, "Install", &format!("nix didn't start: {error}"));
                    }
                }
            }
            Outcome::SwitchHarness => {
                let next = if self.agent.harness == "codex" { "claude" } else { "codex" };
                self.agent.harness = next.into();
                self.change_settings(|settings| settings.agent = next.into());
                if let Err(why) = self.agent.warm(&self.events) {
                    self.notify(None, "Agent", &why);
                }
                self.scene_dirty = true;
            }
            // The example feed is a cloud demo's; opening an item only redraws.
            Outcome::Redraw | Outcome::Example(_) => self.scene_dirty = true,
            Outcome::SetSlots(slots) => self.agent_send(&zydra_agent_ui::wire::ToAgentd::SetSlots { slots }),
            Outcome::Switch(harness) => {
                if let Some(session) = side.chat(&self.agent.chats).map(|chat| chat.id.clone()) {
                    self.agent_send(&zydra_agent_ui::wire::ToAgentd::Switch { session, harness });
                }
            }
            Outcome::Remember => {
                if let Some(session) = side.chat(&self.agent.chats).map(|chat| chat.id.clone()) {
                    self.agent_send(&zydra_agent_ui::wire::ToAgentd::Remember { session });
                }
            }
            // Nothing is offered on the local desktop (no recipe runner).
            Outcome::Launch(_) => {}
            // Esc closes a floating side chat; a pinned one gives the keys
            // back to the windows.
            Outcome::Unfocus if self.agent.side_overlay => self.close_side_chat(),
            Outcome::Unfocus => {
                side.focused = false;
                self.scene_dirty = true;
            }
            // Only a phone's view has the chip back; the local desktop has none.
            Outcome::Hide => {}
            Outcome::Send(text) => {
                match &tab {
                    Tab::General => {
                        let message = zydra_agent_ui::wire::ToAgentd::Ask { window: None, title: "General".into(), cwd: None, context: Vec::new(), text, harness: Some(self.settings.agent.clone()) };
                        self.agent_send(&message);
                    }
                    Tab::Window(id) => match self.agent.window_handle(id).filter(|handle| self.windows.contains_key(handle) || self.captures.contains_key(handle)) {
                        Some(handle) => self.ask_window(handle, text),
                        // The window closed: the session goes on without it.
                        None => {
                            let title = self.agent.chats.by_window(id).map_or_else(String::new, |chat| chat.title.clone());
                            let message = zydra_agent_ui::wire::ToAgentd::Ask { window: Some(id.clone()), title, cwd: None, context: Vec::new(), text, harness: Some(self.settings.agent.clone()) };
                            self.agent_send(&message);
                        }
                    },
                    // The Feed takes no typing; a run's reply line is `Reply`.
                    Tab::Feed | Tab::Run(_) => {}
                }
                self.scene_dirty = true;
            }
            Outcome::Answer(answer) => self.answer(&answer),
            Outcome::Download(id) => self.offer_to_client(id),
            Outcome::Cancel => {
                if let Some(session) = side.chat(&self.agent.chats).filter(|chat| chat.running()).map(|chat| chat.id.clone()) {
                    self.agent_send(&zydra_agent_ui::wire::ToAgentd::Cancel { session });
                }
            }
            Outcome::Close(closing) => {
                let session = match &closing {
                    Tab::Window(id) => self.agent.chats.by_window(id).map(|chat| chat.id.clone()),
                    // A job's session goes on when its run's tab closes.
                    Tab::General | Tab::Feed | Tab::Run(_) => None,
                };
                side.closed(&closing);
                if let Some(session) = session {
                    self.agent_send(&zydra_agent_ui::wire::ToAgentd::Close { session });
                }
                self.scene_dirty = true;
            }
            Outcome::Approve(approval) => {
                self.agent.chats.decided(approval.job(), approval.hash());
                match self.agent.approved.approve(approval.hash()) {
                    Ok(()) => {
                        let approvals = self.agent.approved.message();
                        self.agent_send(&approvals);
                    }
                    Err(error) => self.notify(None, "Agent", &format!("The job's approval wasn't kept: {error}")),
                }
                self.scene_dirty = true;
            }
            Outcome::Reject { job, hash } => {
                self.agent.chats.decided(&job, &hash);
                self.scene_dirty = true;
            }
            Outcome::RunNow(job) => self.agent_send(&zydra_agent_ui::wire::ToAgentd::RunNow { job }),
            Outcome::Reply { run, text } => self.agent_send(&zydra_agent_ui::wire::ToAgentd::Reply { run, text }),
            // Phones approve only cloud desktops' job requests; a local
            // desktop's settings show no "Passkey for" row.
            Outcome::PasskeyFrom(_) => {}
            Outcome::LoadMedia { session, src } => self.agent_send(&zydra_agent_ui::wire::ToAgentd::LoadMedia { session, src }),
        }
    }

    /// Your answer to a permission request: agentd's (the agent's own
    /// `session/request_permission`), or a tool card's, as the gate let it
    /// through (`zydra_agent_ui::gate`).
    fn answer(&mut self, answer: &zydra_agent_ui::gate::Answer) {
        let (request, option) = (answer.request(), answer.option().to_owned());
        // Only what the card offered (a job's offers no "always").
        if !self.agent.chats.answerable(request, &option) {
            return;
        }
        self.agent.chats.answered(request);
        self.scene_dirty = true;
        if request < super::agent::cards::CARD_BASE {
            self.agent_send(&zydra_agent_ui::wire::ToAgentd::PermissionAnswer { request, option: Some(option), revision: answer.revision() });
            return;
        }
        let Some((calls, allowed)) = self.agent.cards.answer(request, &option, Instant::now()) else { return };
        for call in calls {
            let (content, error) = if allowed { self.run_tool(&call.tool, &call.args) } else { (tool_text("Denied by the user."), true) };
            self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call: call.call, content, error });
        }
    }

    /// Cards that end unanswered: their calls are denied.
    fn deny_cards(&mut self, cards: Vec<super::agent::cards::Card>, why: &str) {
        for card in cards {
            self.agent.chats.answered(card.id);
            for call in card.calls {
                self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call: call.call, content: tool_text(why), error: true });
            }
        }
        self.scene_dirty = true;
    }

    /// A session's agent called a zydra MCP tool: run it, or ask with a
    /// card (`agent::cards`) and run it once allowed.
    fn tool_call(&mut self, call: u64, session: &str, turn: u64, task: &str, tool: &str, args: serde_json::Value) {
        use super::agent::cards::{Asked, Call, kind_of};
        // A job's session runs with nobody watching: agentd gives it no
        // window tools, and whatever asks for one anyway is refused here,
        // before any grant or card (ZPKM v2 spec 7).
        if self.agent.chats.get(session).and_then(|chat| chat.window.as_deref()).is_some_and(|window| zydra_agent_ui::wire::job_of_window(window).is_some()) {
            self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call, content: tool_text("An unattended job can't use the desktop's window tools."), error: true });
            return;
        }
        if tool == "offer_file" {
            self.offer_file(call, session, &args);
            return;
        }
        let Some(kind) = kind_of(tool) else {
            let (content, error) = self.run_tool(tool, &args);
            self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call, content, error });
            return;
        };
        let Some(handle) = args["window"].as_str().and_then(|id| self.agent.window_handle(id)).filter(|handle| self.windows.contains_key(handle) || self.captures.contains_key(handle)) else {
            self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call, content: tool_text("No such window; list_windows names them."), error: true });
            return;
        };
        let terminal = self.windows.contains_key(&handle) && self.hosted(handle).is_none();
        let call = Call { call, tool: tool.to_owned(), args };
        match self.agent.cards.ask(session, turn, task, (handle, terminal), kind, call.clone(), Instant::now()) {
            Asked::Run => {
                let (content, error) = self.run_tool(&call.tool, &call.args);
                self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call: call.call, content, error });
            }
            Asked::Card(id) | Asked::Folded(id) => {
                let title = self.window_titles().get(&self.agent.window_id(handle)).cloned().unwrap_or_default();
                let harness = self.agent.harness_label(self.agent.chats.get(session));
                if let Some(card) = self.agent.cards.open.iter().find(|card| card.id == id) {
                    let (request, options) = card.as_request(&harness, &title);
                    self.agent.chats.card(session, id, request, options);
                }
                self.show_session(session);
                self.scene_dirty = true;
            }
        }
    }

    /// Makes `session`'s chat visible, for a card: its window's prompt box
    /// or the side chat already show it; else the bubble on its window when
    /// that is focused, else the side chat on its tab.
    fn show_session(&mut self, session: &str) {
        use zydra_agent_ui::side::{SideChat, Tab};
        let Some(chat) = self.agent.chats.get(session) else { return };
        let window = chat.window.clone();
        let handle = window.as_deref().and_then(|id| self.agent.window_handle(id));
        if handle.is_some() && self.agent.prompt.as_ref().map(|prompt| prompt.handle) == handle {
            return;
        }
        let Some(tab) = zydra_agent_ui::side::tab_of(&self.agent.chats, session) else { return };
        if let Some(side) = self.agent.side.as_mut() {
            side.show(tab);
            return;
        }
        if let Some(handle) = handle.filter(|handle| self.desktop.active() == Some(*handle)) {
            let title = self.window_titles().get(&self.agent.window_id(handle)).cloned().unwrap_or_default();
            self.agent.open_prompt(handle, &title);
            if let Some(prompt) = self.agent.prompt.as_mut() {
                prompt.strip = false;
            }
            return;
        }
        let mut side = SideChat::open(tab);
        side.focused = false;
        self.agent.side = Some(side);
        self.agent.side_overlay = false;
        self.dock_side_chat();
    }

    /// Runs one zydra MCP tool on the local desktop: its content blocks
    /// and whether it failed.
    fn run_tool(&mut self, tool: &str, args: &serde_json::Value) -> (serde_json::Value, bool) {
        use super::agent;
        let handle = args["window"].as_str().and_then(|id| self.agent.window_handle(id));
        match tool {
            "list_windows" => {
                let active = self.desktop.active();
                let mut list = Vec::new();
                for (handle, window) in &self.windows {
                    list.push(serde_json::json!({"id": self.agent.window_id(*handle), "title": window.shown_title(), "program": window.program, "folder": window.folder(), "kind": "terminal", "focused": active == Some(*handle)}));
                }
                for (handle, capture) in &self.captures {
                    list.push(serde_json::json!({"id": self.agent.window_id(*handle), "title": capture.title, "program": capture.program, "kind": "gui", "focused": active == Some(*handle)}));
                }
                (tool_text(&serde_json::Value::Array(list).to_string()), false)
            }
            "screenshot_window" => match handle {
                Some(handle) if self.captures.contains_key(&handle) => match self.picture_of(handle) {
                    Some(data) => (serde_json::json!([{"type": "image", "mimeType": "image/png", "data": data}]), false),
                    None => (tool_text("This window's picture can't be read (a window shared from your own desktop)."), true),
                },
                Some(handle) if self.windows.contains_key(&handle) => self.run_tool("read_window", args),
                _ => (tool_text("No such window."), true),
            },
            "read_window" => match handle {
                Some(handle) if self.windows.contains_key(&handle) => {
                    let window = &self.windows[&handle];
                    let command = window.foreground().and_then(zydra_agent_ui::context::command_line);
                    let text = zydra_agent_ui::context::terminal_context(window.shown_title(), window.folder().as_deref(), command.as_deref(), &window.emu().text(zydra_agent_ui::context::SCROLLBACK));
                    (tool_text(&text), false)
                }
                Some(handle) if self.captures.contains_key(&handle) => (tool_text(&format!("Window: {} (a graphical app; its picture can't be read as text yet)", zydra_agent_ui::text::plain(&self.captures[&handle].title))), false),
                _ => (tool_text("No such window."), true),
            },
            "send_text" | "type" => {
                let text = args["text"].as_str().unwrap_or("");
                match handle {
                    Some(handle) if self.windows.contains_key(&handle) => {
                        // A newline is Enter.
                        let bytes = text.replace("\r\n", "\r").replace('\n', "\r");
                        if let Some(window) = self.windows.get_mut(&handle) {
                            window.write(bytes.as_bytes());
                        }
                        (tool_text("Sent."), false)
                    }
                    Some(handle) if self.captures.contains_key(&handle) => {
                        if let Some(capture) = self.captures.get_mut(&handle) {
                            capture.text(text);
                        }
                        (tool_text("Typed."), false)
                    }
                    _ => (tool_text("No such window."), true),
                }
            }
            "send_keys" => {
                let Some(handle) = handle.filter(|handle| self.windows.contains_key(handle) || self.captures.contains_key(handle)) else { return (tool_text("No such window."), true) };
                let mut pressed = 0;
                for name in args["keys"].as_array().into_iter().flatten().filter_map(|key| key.as_str()) {
                    let Some(key) = agent::key_of(name) else { return (tool_text(&format!("Not a key: {name}")), true) };
                    if let Some(capture) = self.captures.get_mut(&handle) {
                        capture.key(&key);
                    } else if let Some(window) = self.windows.get_mut(&handle) {
                        let mut bytes = Vec::new();
                        if zydra_term_input::key(&key, &window.input_modes(), &mut bytes) {
                            window.write(&bytes);
                        }
                    }
                    pressed += 1;
                }
                (tool_text(&format!("Pressed {pressed} keys.")), false)
            }
            "click" => {
                let Some(capture) = handle.and_then(|handle| self.captures.get_mut(&handle)) else { return (tool_text("click is for GUI windows; use send_keys or send_text in a terminal."), true) };
                let (x, y) = (args["x"].as_u64().unwrap_or(0) as u32, args["y"].as_u64().unwrap_or(0) as u32);
                for action in [PointerAction::Press, PointerAction::Release] {
                    let pointer = Pointer { pos: zydra_proto::input::PointerPos { col: 0, row: 0, px: Some((x, y)) }, button: zydra_proto::input::Button::Left, action, mods: 0 };
                    capture.pointer(&pointer, (x, y));
                }
                (tool_text("Clicked."), false)
            }
            "notify" => {
                let title = zydra_agent_ui::text::cap(args["title"].as_str().unwrap_or("Agent"), 200).to_owned();
                let body = zydra_agent_ui::text::cap(args["body"].as_str().unwrap_or(""), 2000).to_owned();
                self.notify(None, &zydra_agent_ui::text::visible(&title), &zydra_agent_ui::text::visible(&body));
                (tool_text("Shown."), false)
            }
            other => (tool_text(&format!("No tool called {other}.")), true),
        }
    }

    /// `offer_file`: the file is checked and hashed off the event loop
    /// (`context::prepare_offer`); `Event::Offered` brings it back.
    fn offer_file(&mut self, call: u64, session: &str, args: &serde_json::Value) {
        let Some(path) = args["path"].as_str().map(str::to_owned) else {
            self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call, content: tool_text("offer_file needs a path."), error: true });
            return;
        };
        let name = args["name"].as_str().map(str::to_owned);
        let mut roots: Vec<PathBuf> = std::env::var_os("HOME").map(PathBuf::from).into_iter().collect();
        let window = self.agent.chats.get(session).and_then(|chat| chat.window.as_deref()).and_then(|id| self.agent.window_handle(id));
        if let Some(folder) = window.and_then(|handle| self.windows.get(&handle)).and_then(Window::folder) {
            roots.push(PathBuf::from(folder));
        }
        let events = self.events.clone();
        let session = session.to_owned();
        thread::spawn(move || {
            let result = zydra_agent_ui::context::prepare_offer(&path, name.as_deref(), &roots);
            let _ = events.send(Event::Offered(call, session, result));
        });
    }

    /// An offered file is ready: a download button in the session's chat.
    fn offered(&mut self, call: u64, session: &str, result: Result<zydra_agent_ui::context::Offer, String>) {
        let (content, error) = match result {
            Ok(offer) => {
                let (answer, sha256) = (offer.answer(), offer.sha256_hex());
                let zydra_agent_ui::context::Offer { path, name, size, .. } = offer;
                let id = self.agent.offered.last().map_or(1, |last| last.id + 1);
                self.agent.offered.push(super::agent::Offered { id, session: session.to_owned(), path, name: name.clone(), size, sha256 });
                self.agent.chats.download(session, id, &name, size);
                self.show_session(session);
                self.scene_dirty = true;
                (tool_text(&answer), false)
            }
            Err(why) => (tool_text(&why), true),
        };
        self.agent_send(&zydra_agent_ui::wire::ToAgentd::ToolResult { call, content, error });
    }

    /// A download button: the client you look through asks you, with its
    /// own card, where the file goes (`Capability::FILE_OFFER`). A client
    /// without it is told where the file is.
    fn offer_to_client(&mut self, id: u64) {
        let Some(offered) = self.agent.offered.iter().find(|offered| offered.id == id).cloned() else { return };
        if self.client.as_ref().is_some_and(|client| client.files) {
            let offer = zydra_proto::control::FileOffer { id, name: offered.name, size: offered.size, sha256: offered.sha256, source: host_name() };
            self.send(&Message::Control(Control::FileOffer(offer)));
            self.write_out();
        } else {
            self.notify(None, "Download", &format!("This client can't save files. The file is at {} on {}.", offered.path.display(), host_name()));
        }
    }

    /// The client said yes to offer `id`: its file goes in chunks from a
    /// thread, each written to the socket before the next is read, then
    /// `FileDone`.
    fn send_file(&mut self, id: u64) {
        use zydra_proto::control::{FileChunk, MAX_FILE_CHUNK};
        let Some(offered) = self.agent.offered.iter().find(|offered| offered.id == id).cloned() else { return };
        let Some(writer) = self.client.as_ref().filter(|client| client.files).map(|client| client.writer.clone()) else { return };
        thread::spawn(move || {
            use std::io::Read;
            let Ok(mut file) = std::fs::File::open(&offered.path) else {
                let mut out = Vec::new();
                let _ = Message::Control(Control::FileDone(id)).encode(&mut out);
                let _ = writer.send(Out::Bytes(out, Vec::new(), None));
                return;
            };
            let mut offset = 0u64;
            let mut buffer = vec![0u8; MAX_FILE_CHUNK];
            loop {
                let read = match file.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                let mut out = Vec::new();
                if Message::Control(Control::FileChunk(FileChunk { id, offset, bytes: buffer[..read].to_vec() })).encode(&mut out).is_err() {
                    break;
                }
                offset += read as u64;
                // The next chunk waits for this one to be in the socket.
                let (sent, written) = mpsc::sync_channel::<()>(1);
                if writer.send(Out::Bytes(out, Vec::new(), Some(Box::new(move || {
                    let _ = sent.send(());
                })))).is_err() || written.recv().is_err()
                {
                    return;
                }
            }
            let mut out = Vec::new();
            let _ = Message::Control(Control::FileDone(id)).encode(&mut out);
            let _ = writer.send(Out::Bytes(out, Vec::new(), None));
        });
    }

    /// A GUI window's picture as base64 PNG (`agent::picture_png`).
    fn picture_of(&self, handle: u32) -> Option<String> {
        let (width, height, rgba) = self.captures.get(&handle)?.picture(self.private.as_ref()?)?;
        super::agent::picture_png(width, height, &rgba)
    }

    /// One message to agentd; a failure shows as a notification.
    fn agent_send(&mut self, message: &zydra_agent_ui::wire::ToAgentd) {
        if let Err(why) = self.agent.send(message, &self.events) {
            self.notify(None, "Agent", &why);
        }
    }
}

/// One text block of a tool's answer.
fn tool_text(text: &str) -> serde_json::Value {
    serde_json::json!([{"type": "text", "text": text}])
}

/// This machine's name, for where an offered file comes from.
fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its length.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
    let name = if result == 0 { String::from_utf8_lossy(&buffer[..end]).into_owned() } else { String::new() };
    if name.is_empty() { "this computer".into() } else { zydra_agent_ui::text::clean_name(&name) }
}

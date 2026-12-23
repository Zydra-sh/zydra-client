// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra window`: the client opens an OS window of its own and draws the
//! desktop there as an app of panes, with the CPU into shared memory. It is
//! a provider client as the mixed view is (`WINDOW_PROVIDER` and
//! `PROVIDER_DOCKS`): the desktop sends its windows and docks without
//! places, [`view::View`] places them in font cells and pixels,
//! [`paint::Painter`] draws the frame into [`fb::Fb`], and a backend
//! ([`wayland`], [`x11`]) shows the damaged rects and turns the window
//! system's input into the protocol's.
//!
//! The loop polls the display's socket and a pipe the network thread
//! writes to when a batch arrives, so an idle window sleeps.

mod clip;
pub mod fb;
pub mod font;
pub mod gui;
pub mod keys;
pub mod paint;
mod saves;
mod script;
mod select;
pub mod view;
mod wayland;
mod x11;
mod xkb;

use std::collections::HashMap;
use std::io::Write as _;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use zydra_proto::control::{Control, TileShown};
use zydra_proto::input::{Button, Key, PointerAction};
use zydra_proto::{Capability, Message, Screen};

use crate::cli::{Args, Target};
use crate::frame::{ImageKey, ImageStore, SourceId};
use crate::session::{self, Net, NetOptions, Update};
use crate::surfaces::Surfaces;
use crate::telemetry::{Fact, Run};
use crate::transport::{self, Prompt, SharedPrompt};
use fb::{Fb, PxRect};
use font::Fonts;
use paint::{Painter, Picture, Scene, Status};
use view::{Cursor, Metrics, View};

/// What a backend reports.
#[derive(Clone, Debug, PartialEq)]
pub enum WinEvent {
    /// The window's size in device pixels and its scale.
    Configure { width: u32, height: u32, scale: f64 },
    Close,
    /// Device pixels from the window's top-left.
    Pointer { x: f64, y: f64, action: PointerAction, button: Button },
    Wheel { x: f64, y: f64, dx: i16, dy: i16 },
    Key(Key),
    /// Typed text (a script's `text`).
    Text(String),
    /// Draw everything again (an X11 expose).
    Redraw,
}

pub trait Backend {
    /// The display connection's descriptor, for poll.
    fn fd(&self) -> RawFd;
    /// Sends queued requests.
    fn flush(&mut self) -> anyhow::Result<()>;
    /// Reads and handles what the display sent, without blocking.
    fn dispatch(&mut self, out: &mut Vec<WinEvent>) -> anyhow::Result<()>;
    /// Whether a frame can go now (a buffer is free and the compositor
    /// asked for the next frame).
    fn can_present(&self) -> bool;
    fn present(&mut self, fb: &Fb, damage: &[PxRect]) -> anyhow::Result<()>;
    fn set_cursor(&mut self, cursor: Cursor);
    /// The protocol's modifier bits held now.
    fn mods(&self) -> u8;
    /// When [`Backend::tick`] wants to run (key repeat).
    fn deadline(&self) -> Option<Instant> {
        None
    }
    fn tick(&mut self, _now: Instant, _out: &mut Vec<WinEvent>) {}
    fn name(&self) -> &'static str;
}

/// The local source: the spike shows one desktop.
const SOURCE: SourceId = SourceId(0);

/// The network thread's updates, and the pipe that wakes the loop.
struct Wake {
    read: OwnedFd,
    write: Arc<OwnedFd>,
}

fn wake_pipe() -> std::io::Result<Wake> {
    let mut fds = [0; 2];
    // SAFETY: fds is a valid array of two descriptors for pipe2 to fill.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    use std::os::fd::FromRawFd;
    // SAFETY: pipe2 returned two fresh descriptors this process owns.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    Ok(Wake { read, write: Arc::new(write) })
}

/// Wakes the loop from another thread.
fn waker(wake: &Wake) -> impl Fn() + Send + 'static {
    let write = wake.write.clone();
    move || {
        // SAFETY: one byte from a stack array to the pipe's write end.
        unsafe { libc::write(write.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }
}

/// How long the bar shows a notice.
const NOTICE: Duration = Duration::from_secs(8);

fn drain(fd: RawFd) {
    let mut buffer = [0u8; 256];
    // SAFETY: reads into a stack buffer of its length from a nonblocking pipe.
    while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
}

/// Questions the connection asks: the window has no terminal, so a local
/// desktop needs none and anything else is refused (logged).
struct Quiet;

impl Prompt for Quiet {
    fn interactive(&self) -> bool {
        false
    }
    fn passphrase(&mut self, _key: &std::path::Path) -> Option<String> {
        None
    }
    fn confirm(&mut self, question: &str) -> bool {
        session::log(format_args!("window: refused {question}"));
        false
    }
    fn notice(&mut self, line: &str) {
        session::log(line);
    }
}

/// HH:MM in local time.
fn clock() -> String {
    // SAFETY: time(NULL) and localtime_r into a zeroed tm on the stack.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

/// Resident memory in KiB (`/proc/self/status`).
pub fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| status.lines().find(|line| line.starts_with("VmRSS:")).and_then(|line| line.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0)
}

/// The text size in device pixels at `scale`: `ZYDRA_WINDOW_FONT_PX`
/// logical pixels, else 13.
fn font_px(scale: f64) -> f32 {
    let logical = std::env::var("ZYDRA_WINDOW_FONT_PX").ok().and_then(|value| value.parse::<f32>().ok()).filter(|px| (6.0..=48.0).contains(px)).unwrap_or(font::DEFAULT_PX);
    (logical * scale as f32).round()
}

/// One line per frame for `ZYDRA_WINDOW_STATS`.
struct Stats {
    file: Option<std::fs::File>,
}

impl Stats {
    fn line(&mut self, text: std::fmt::Arguments) {
        if let Some(file) = &mut self.file {
            let _ = writeln!(file, "{text}");
        }
    }
}

/// `zydra window`.
pub fn run(args: &Args) -> ExitCode {
    let mut usage = Run::launch();
    let result = window(args, &mut usage);
    usage.ended();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zydra window: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Why the window can't show a desktop that granted `granted`: one from
/// before the provider family's version 2 sends its scene, which the window
/// doesn't draw. Says what to do instead, with the command for `args`'
/// desktop in a terminal.
fn too_old(granted: &[Capability], args: &Args) -> Option<String> {
    if granted.contains(&Capability::WINDOW_PROVIDER) {
        return None;
    }
    let host = args.user.as_ref().map_or_else(|| args.host.clone(), |user| format!("{user}@{}", args.host));
    let port = args.port.map_or_else(String::new, |port| format!(" -p {port}"));
    let command = match &args.target {
        Target::Local(name) if name == crate::cli::DEFAULT_SESSION => "zydra".to_owned(),
        Target::Local(name) => format!("zydra -s {name}"),
        Target::Cloud => format!("zydra --host {host}{port}"),
        Target::Ssh(_) => format!("zydra ssh {host}{port}"),
    };
    Some(format!("This desktop runs an older Zydra. Restart it to use it in the window, or run: {command}"))
}

fn open_backend() -> anyhow::Result<Box<dyn Backend>> {
    let wanted = std::env::var("ZYDRA_WINDOW_BACKEND").unwrap_or_default();
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    if wanted != "x11" && (wayland || wanted == "wayland") {
        match wayland::Wayland::connect() {
            Ok(backend) => return Ok(Box::new(backend)),
            Err(error) if wanted == "wayland" || std::env::var_os("DISPLAY").is_none() => return Err(error),
            Err(error) => session::log(format_args!("window: Wayland: {error:#}; trying X11")),
        }
    }
    Ok(Box::new(x11::X11::connect()?))
}

#[allow(clippy::too_many_lines)]
fn window(args: &Args, usage: &mut Run) -> anyhow::Result<()> {
    let mut backend = open_backend()?;
    let wake = wake_pipe()?;
    let (to_ui, from_net) = mpsc::channel::<Update>();
    let prompt: SharedPrompt = Arc::new(Mutex::new(Quiet));
    let plan = transport::plan(args, prompt)?;
    let colors = zydra_desktop_paint::palette::Colors::from_terminal(paint::TERMINAL.foreground, paint::TERMINAL.background, paint::TERMINAL.palette);
    let mut capabilities = crate::app::offered(false, Some(&colors), args.desk());
    capabilities.extend([Capability::WINDOW_PROVIDER, Capability::PROVIDER_DOCKS, Capability::CHAT_MODEL]);
    session::log(format_args!("window: {} backend, offering {capabilities:?}", backend.name()));
    let woken = waker(&wake);
    let viewer = Screen { cols: 160, rows: 48, cell_width: 8, cell_height: 17 };
    let net = Net::spawn(plan, NetOptions { viewer, capabilities, retry: true, sign_in_first: false }, move |update| {
        let _ = to_ui.send(update);
        woken();
    })?;
    let clip = clip::Clip::start(waker(&wake))?;
    let mut saves = saves::Saves::default();
    let workspace = match &args.target {
        Target::Local(name) => name.clone(),
        Target::Cloud => "cloud".into(),
        Target::Ssh(_) => args.host.clone(),
    };
    let outlines = std::env::var_os("ZYDRA_WINDOW_OUTLINES").is_some_and(|value| value == "1");
    let mut stats = Stats { file: std::env::var_os("ZYDRA_WINDOW_STATS").and_then(|path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok()) };
    let mut script = match std::env::var("ZYDRA_WINDOW_SCRIPT") {
        Ok(path) => Some(script::Script::load(&path).map_err(|error| anyhow::anyhow!("ZYDRA_WINDOW_SCRIPT {path}: {error}"))?),
        Err(_) => None,
    };

    let mut size = (0u32, 0u32);
    let mut scale = 1.0;
    let mut fonts = Fonts::load(font_px(scale), waker(&wake));
    session::log(format_args!("window: font {} cell {:?}", fonts.source, fonts.cell));
    let mut view = View::new(Metrics::new(scale, fonts.cell), size);
    let mut painter = Painter::default();
    let mut gui = gui::Gui::default();
    painter.outlines = outlines;
    let mut fb = Fb::new(1, 1);
    let mut surfaces = Surfaces::default();
    let mut images = ImageStore::default();
    let mut reported: HashMap<u32, u64> = HashMap::new();
    let mut status = Status { workspace, clock: clock(), agent: false, connected: false, notice: String::new() };
    let mut notice_until: Option<Instant> = None;
    let mut welcomed = false;
    let mut dirty = true;
    // The chat's request can be allowed then: its button shows it.
    let mut opens: Option<Instant> = None;
    let mut events = Vec::new();
    let mut frames = 0u64;
    // The side chat docks left at the start (`ZYDRA_WINDOW_CHAT=0`: not):
    // asked for once, when the desktop sent none a moment after its welcome.
    let mut chat_wanted = std::env::var_os("ZYDRA_WINDOW_CHAT").is_none_or(|value| value != "0");
    let mut welcomed_at: Option<Instant> = None;
    loop {
        backend.flush()?;
        let now = Instant::now();
        let mut deadline = backend.deadline();
        // The clock's next minute; a drag's pending sizes; the script.
        let next_minute = now + Duration::from_secs(60 - (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs()) % 60));
        deadline = Some(deadline.map_or(next_minute, |at| at.min(next_minute)));
        if let Some(at) = notice_until {
            deadline = Some(deadline.map_or(at, |deadline| deadline.min(at)));
        }
        if view.dragging() {
            deadline = Some(now + Duration::from_millis(16));
        }
        if let Some(due) = script.as_ref().and_then(script::Script::deadline) {
            deadline = Some(deadline.map_or(due, |at| at.min(due)));
        }
        if chat_wanted && let Some(at) = welcomed_at {
            let due = at + Duration::from_millis(1500);
            deadline = Some(deadline.map_or(due, |at| at.min(due)));
        }
        if let Some(at) = opens {
            deadline = Some(deadline.map_or(at, |deadline| deadline.min(at)));
        }
        let timeout = deadline.map_or(-1, |at| at.saturating_duration_since(now).as_millis().min(60_000) as i32);
        let mut fds = [libc::pollfd { fd: backend.fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake.read.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        // SAFETY: fds is a valid array of two pollfds.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        drain(wake.read.as_raw_fd());
        backend.dispatch(&mut events)?;
        backend.tick(Instant::now(), &mut events);
        if status.clock != clock() {
            status.clock = clock();
            dirty = true;
        }

        if notice_until.is_some_and(|at| at <= Instant::now()) {
            notice_until = None;
            status.notice.clear();
            dirty = true;
        }
        if opens.is_some_and(|at| at <= Instant::now()) {
            opens = None;
            dirty = true;
        }
        // Text drawn blank for want of a face draws whole now.
        if fonts.arrived() {
            if gui.text.adopt(fonts.found()) {
                gui.chat.refresh();
            }
            painter.invalidate();
            dirty = true;
        }

        // The network's batches.
        while let Ok(update) = from_net.try_recv() {
            match update {
                Update::Batch { events: batch, .. } => {
                    if let Some(why) = batch.welcome.as_ref().and_then(|welcome| too_old(&welcome.capabilities, args)) {
                        net.quit();
                        anyhow::bail!(why);
                    }
                    if batch.welcome.is_some() {
                        welcomed = true;
                        welcomed_at = Some(Instant::now());
                        // No terminal draws it, so no tier or terminal.
                        usage.opened(Fact::opened(args.desk()), false);
                        status.connected = true;
                        surfaces.clear(SOURCE, &mut images);
                        reported.clear();
                        view.forget();
                        // A desktop that started anew has its chat closed: it
                        // opens again if it was.
                        chat_wanted |= status.agent;
                        saves.abandon();
                        painter.invalidate();
                        session::log("window: welcome");
                        let colors = zydra_proto::control::TerminalColors { foreground: paint::TERMINAL.foreground, background: paint::TERMINAL.background, palette: paint::TERMINAL.palette };
                        let _ = net.send(Message::Control(Control::TerminalColors(colors)));
                    }
                    if let Some(composed) = surfaces.apply(SOURCE, &batch.tiles, &mut images) {
                        for window in composed.misses() {
                            let _ = net.send(Message::Control(Control::Resync(zydra_proto::control::Resync::Tile(*window))));
                        }
                    }
                    for copy in &batch.clipboard {
                        clip.ask(clip::Ask::Copy(copy.target, copy.text.clone()));
                    }
                    if !batch.files.is_empty() {
                        let (accept, mut notices) = saves.take(&batch.files, &crate::download::downloads());
                        for id in accept {
                            let _ = net.send(Message::Control(Control::FileAccept(id)));
                        }
                        if let Some(notice) = notices.pop() {
                            status.notice = notice;
                            notice_until = Some(Instant::now() + NOTICE);
                        }
                    }
                    if view.marked.is_some() {
                        net.with_session(|session| view.check_mark(session.mirror()));
                    }
                    if batch.provider.is_some() {
                        net.with_session(|session| {
                            let mirror = session.mirror();
                            if let Some(provider) = mirror.provider() {
                                view.sync(provider);
                                if let Some(path) = std::env::var_os("ZYDRA_WINDOW_DUMP") {
                                    let _ = std::fs::write(path, format!("{:#?}", provider.docks));
                                }
                                status.agent = provider.docks.iter().any(|dock| dock.kind == zydra_proto::provider::dock_kind::SIDE_CHAT);
                            }
                            surfaces.retain(&mut images, |key| mirror.tile(key.window).is_some());
                        });
                    }
                    dirty = true;
                }
                // The connection went quiet or came back: the window keeps the
                // desktop and the bar says so.
                Update::Quiet(quiet) => {
                    status.connected = !quiet;
                    dirty = true;
                }
                Update::Connecting | Update::Retrying { .. } => {
                    status.connected = false;
                    welcomed = false;
                    dirty = true;
                }
                Update::Stopped { reason, .. } => anyhow::bail!("the desktop closed: {}", reason.as_str()),
                Update::Failed { message } => anyhow::bail!("{}", message.as_str()),
                Update::Refused { hint, .. } => anyhow::bail!("refused: {}", hint.as_str()),
                Update::NoKey | Update::CodeUser | Update::Passthrough(_) => anyhow::bail!("this desktop needs the terminal client"),
            }
        }

        // The window's events, and the script's.
        let mut sends = Vec::new();
        while let Some(text) = clip.pasted() {
            for piece in crate::term::input::pasted(text.as_bytes()) {
                sends.extend(net.with_session(|session| view.text(&piece, true, session.mirror().provider(), session.mirror())));
            }
        }
        if let Some(script) = &mut script {
            let grip = view.layout.grips.iter().find(|(_, grip)| matches!(grip, view::Grip::Pane { axis: zydra_layout::panes::Axis::Horizontal, .. })).map(|(rect, _)| *rect);
            let played = script.poll(Instant::now(), welcomed && size.0 > 0 && !view.layout.boxes.is_empty(), grip, scale);
            events.extend(played.events);
            for mark in played.marks {
                stats.line(format_args!("mark {mark}"));
                session::log(format_args!("window: mark {mark}"));
            }
            if played.quit {
                events.push(WinEvent::Close);
            }
        }
        if chat_wanted && welcomed_at.is_some_and(|at| at.elapsed() >= Duration::from_millis(1500)) {
            chat_wanted = false;
            if !status.agent {
                sends.push(zydra_proto::provider::Provider::CardAction { window: None, panel: zydra_proto::provider::DOCK_TOGGLE, action: u32::from(zydra_proto::provider::dock_kind::SIDE_CHAT) });
            }
        }
        for event in events.drain(..) {
            match event {
                WinEvent::Close => {
                    net.quit();
                    session::log(format_args!("window: closed after {frames} frames, {} KiB resident", rss_kib()));
                    return Ok(());
                }
                WinEvent::Configure { width, height, scale: new_scale } => {
                    if (new_scale - scale).abs() > f64::EPSILON {
                        scale = new_scale;
                        fonts.resize(font_px(scale));
                    }
                    size = (width, height);
                    net.with_session(|session| view.resize(Metrics::new(scale, fonts.cell), size, session.mirror().provider()));
                    painter.invalidate();
                    dirty = true;
                }
                WinEvent::Redraw => {
                    painter.invalidate();
                    dirty = true;
                }
                WinEvent::Pointer { x, y, action, button } => {
                    let mods = backend.mods();
                    let before = view.layout.clone();
                    let menu = gui.chrome.open;
                    sends.extend(net.with_session(|session| {
                        let (provider, mirror) = (session.mirror().provider(), session.mirror());
                        match gui::input::pointer(&mut gui, &mut view, x as i32, y as i32, action, button, provider, mirror) {
                            gui::input::Took::Not => view.pointer(x as i32, y as i32, action, button, mods, provider, mirror),
                            gui::input::Took::Sends(sends) => sends,
                        }
                    }));
                    if gui.chrome.open != menu {
                        painter.invalidate();
                    }
                    backend.set_cursor(view.cursor);
                    dirty = true;
                    let _ = before;
                }
                WinEvent::Wheel { x, y, dx, dy } => {
                    let mods = backend.mods();
                    let scrolled = net.with_session(|session| gui::input::wheel(&mut gui, &view, x as i32, y as i32, dy, session.mirror().provider()));
                    if scrolled {
                        dirty = true;
                    } else {
                        sends.extend(net.with_session(|session| view.wheel(x as i32, y as i32, dx, dy, mods, session.mirror().provider(), session.mirror())));
                    }
                }
                WinEvent::Text(text) => {
                    sends.extend(net.with_session(|session| view.text(&text, false, session.mirror().provider(), session.mirror())));
                }
                WinEvent::Key(key) if gui.chrome.open.is_some() && key.key == "Escape" => {
                    if key.action == zydra_proto::input::KeyAction::Press {
                        gui.chrome.open = None;
                        painter.invalidate();
                        dirty = true;
                    }
                }
                WinEvent::Key(key) if net.with_session(|session| gui::input::clipboard_key(&gui, &mut view, &key, session.mirror().provider())) => {}
                WinEvent::Key(key) if let Some(answer) = net.with_session(|session| gui::input::answer_key(&mut gui, &view, &key, session.mirror().provider())) => {
                    sends.extend(answer);
                    dirty = true;
                }
                WinEvent::Key(key) => {
                    let before = view.layout.clone();
                    sends.extend(net.with_session(|session| view.key(&key, session.mirror().provider(), session.mirror())));
                    dirty |= view.layout != before;
                }
            }
        }

        for ask in view.clip.drain(..) {
            clip.ask(ask);
        }
        net.with_session(|session| saves.sent(&sends, session.mirror().provider()));
        if welcomed {
            sends.extend(net.with_session(|session| view.sends(session.mirror().provider(), Instant::now())));
        }
        for message in sends {
            if let zydra_proto::provider::Provider::Focus { window } = &message {
                session::log(format_args!("window: keys to {window:?}"));
            }
            if let Err(error) = net.send(Message::Provider(message)) {
                session::log(format_args!("window: send: {error}"));
            }
        }

        if dirty && size.0 > 0 && backend.can_present() {
            let paint_started = Instant::now();
            let painted = net.with_session(|session| {
                let mirror = session.mirror();
                let mut pictures: HashMap<u32, Picture> = HashMap::new();
                if let Some(provider) = mirror.provider() {
                    // Pixel windows' pictures, and the pictures of the panes'
                    // programs (overlays) over them.
                    let shown = |handle: u32| view.layout.boxes.iter().any(|boxed| boxed.window == handle);
                    for window in &provider.windows {
                        let overlay = window.flags & zydra_proto::provider::window_flags::OVERLAY != 0 && window.parent.is_some_and(shown);
                        if !(overlay || window.content == zydra_proto::scene::Content::Pixels && shown(window.handle)) {
                            continue;
                        }
                        let Some(commit) = mirror.tile(window.handle).and_then(|tile| tile.last_commit()) else { continue };
                        let key = ImageKey::tile(SOURCE, window.handle, commit);
                        if let (Some((width, height)), Some(rgba)) = (images.size(key), images.rgba(key)) {
                            pictures.insert(window.handle, Picture { width, height, rgba, commit });
                        }
                    }
                }
                let lookup = |window: u32| pictures.get(&window).map(|picture| Picture { width: picture.width, height: picture.height, rgba: picture.rgba.clone(), commit: picture.commit });
                let scene = Scene { provider: mirror.provider(), mirror, pictures: &lookup, status: &status, marked: view.marked.as_ref() };
                painter.paint(&mut fb, &mut fonts, &mut gui, &view.layout, &scene)
            });
            for character in std::mem::take(&mut gui.text.missing) {
                fonts.want(character);
            }
            let paint_took = paint_started.elapsed();
            let present_started = Instant::now();
            if !painted.damage.is_empty() {
                backend.present(&fb, &painted.damage)?;
            }
            let present_took = present_started.elapsed();
            for (window, commit) in painted.shown {
                if reported.insert(window, commit) != Some(commit) {
                    let _ = net.send(Message::Control(Control::TileShown(TileShown { window, commit })));
                }
            }
            opens = gui.chat.gate.next_change();
            frames += 1;
            let area: u64 = painted.damage.iter().map(|rect| rect.area()).sum();
            stats.line(format_args!(
                "frame={frames} size={}x{} scale={scale} paint_ms={:.3} present_ms={:.3} damage_px={area} rects={} drag={} rss_kib={}",
                size.0,
                size.1,
                paint_took.as_secs_f64() * 1000.0,
                present_took.as_secs_f64() * 1000.0,
                painted.damage.len(),
                view.dragging(),
                rss_kib()
            ));
            dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::control::negotiate;

    /// `zydra window --host` on a desktop from before the provider family's
    /// version 2 stops with what to do: it stayed open and empty.
    #[test]
    fn a_window_on_an_older_desktop_says_so_and_names_the_terminal_command() {
        let args = |words: &[&str]| match crate::cli::parse(words.iter().map(std::ffi::OsString::from)) {
            Ok(crate::cli::Command::Window(args)) => args,
            other => panic!("{other:?}"),
        };
        let offered = [Capability::RICH_SCENE, Capability::WINDOW_PROVIDER, Capability::PROVIDER_DOCKS];
        let old = negotiate(&offered, &[Capability::RICH_SCENE, Capability(54), Capability(55)]);
        let new = negotiate(&offered, &[Capability::RICH_SCENE, Capability::WINDOW_PROVIDER]);
        for (words, command) in [
            (&["window", "--host", "box.example"][..], "zydra --host box.example"),
            (&["window", "--host", "me@box.example", "-p", "2222"], "zydra --host me@box.example -p 2222"),
            (&["window"], "zydra"),
            (&["window", "-s", "work"], "zydra -s work"),
        ] {
            let args = args(words);
            assert_eq!(too_old(&new, &args), None);
            assert_eq!(too_old(&old, &args).unwrap(), format!("This desktop runs an older Zydra. Restart it to use it in the window, or run: {command}"), "{words:?}");
        }
    }
}

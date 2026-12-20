//! "Capture a window": a window already on the user's Wayland desktop, by
//! the desktop portal. ScreenCast's own dialog is the picker (the desktop
//! shows it on the real screen, outside the terminal); the window's frames
//! come over PipeWire, and pointer and keys go back through RemoteDesktop
//! where the desktop has it (GNOME, KDE). Where it has none (niri,
//! wlroots desktops with xdg-desktop-portal-wlr) the tile is view only and
//! says so.
//!
//! PipeWire is a C library this static binary cannot load, so the spike
//! reads frames from GStreamer's `pipewiresrc` in a `gst-launch-1.0`
//! child (`ZYDRA_GST` names it): RGBA at the window's own size on a pipe,
//! fitted into the tile here. The child lives as long as the capture (the
//! desktop ends the cast when its only reader goes).
//! The D-Bus side is zbus on a current-thread Tokio runtime of its own.

use std::collections::HashMap;
use std::io::{self, BufRead, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::{Report, Shared};
use crate::mux::pixels::{self, Frame};
use crate::mux::server::Event;

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
/// `SelectSources` types: a window. `SelectDevices` types: keyboard and
/// pointer. `cursor_mode`: drawn into the frames.
const SOURCE_WINDOW: u32 = 2;
const DEVICES: u32 = 1 | 2;
const CURSOR_EMBEDDED: u32 = 2;

/// The GStreamer launcher the frames come through, when "Capture a window"
/// can work here: capture on ([`super::wanted`]), a Wayland session with a
/// session bus, and `gst-launch-1.0` (`ZYDRA_GST`) to read PipeWire with.
pub fn gst(settings: &crate::settings::Settings) -> Option<PathBuf> {
    if !super::wanted(settings) || std::env::var_os("WAYLAND_DISPLAY").is_none() || std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return None;
    }
    if let Some(path) = std::env::var_os("ZYDRA_GST").filter(|path| !path.is_empty()) {
        return Some(path.into());
    }
    crate::mux::ui::on_path("gst-launch-1.0")
}

/// What the server asks of a portal capture.
#[derive(Debug)]
pub enum Ask {
    /// The pointer at a tile pixel.
    Motion(u32, u32),
    /// A Linux button code (`BTN_LEFT` ...) pressed or released.
    Button(u32, bool),
    /// Wheel steps, positive down and right, as the portal counts.
    Axis { dx: i32, dy: i32 },
    /// An X keysym pressed or released.
    Keysym(u32, bool),
    Stop,
}

/// A portal capture as the server holds it.
pub struct Session {
    asks: UnboundedSender<Ask>,
}

impl Session {
    /// Starts the portal dance on a thread of its own; the desktop's
    /// dialog may wait for the user for minutes. Reports go to `events`.
    pub fn start(handle: u32, gst: PathBuf, shared: Arc<Shared>, events: std::sync::mpsc::Sender<Event>) -> Self {
        let (asks, asked) = unbounded_channel();
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!("zydra --local-server: no runtime for the portal: {error}");
                    let _ = events.send(Event::Capture(handle, Report::Exited));
                    return;
                }
            };
            let result = runtime.block_on(run(handle, gst, shared, events.clone(), asked));
            if let Err(error) = result {
                eprintln!("zydra --local-server: window capture {handle} ended: {error}");
                let _ = events.send(Event::Capture(handle, Report::Failed(error.to_string())));
            }
            let _ = events.send(Event::Capture(handle, Report::Exited));
        });
        Self { asks }
    }

    pub fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.asks.send(Ask::Stop);
    }
}

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// A portal call that answers through a Request object: subscribes to its
/// `Response` first, calls, and waits. An answer other than 0 is the user
/// cancelling (1) or the desktop refusing (2).
async fn request<B>(connection: &Connection, sender: &str, token: &str, interface: &str, method: &str, body: &B) -> io::Result<HashMap<String, OwnedValue>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let path = format!("{PATH}/request/{sender}/{token}");
    let proxy = zbus::Proxy::new(connection, DESTINATION, path.as_str(), "org.freedesktop.portal.Request").await.map_err(other)?;
    let mut responses = proxy.receive_signal("Response").await.map_err(other)?;
    connection.call_method(Some(DESTINATION), PATH, Some(interface), method, body).await.map_err(other)?;
    let message = std::future::poll_fn(|context| futures_core_next(&mut responses, context)).await.ok_or_else(|| other("the portal went away"))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize().map_err(other)?;
    match code {
        0 => Ok(results),
        1 => Err(io::Error::new(io::ErrorKind::Interrupted, "the window picker was cancelled")),
        _ => Err(io::Error::new(io::ErrorKind::PermissionDenied, "the desktop refused to share a window")),
    }
}

fn futures_core_next<S: zbus::export::futures_core::Stream + Unpin>(stream: &mut S, context: &mut std::task::Context<'_>) -> std::task::Poll<Option<S::Item>> {
    std::pin::Pin::new(stream).poll_next(context)
}

/// A property of the portal, when it has the interface.
async fn property(connection: &Connection, interface: &str, name: &str) -> Option<u32> {
    let reply = connection.call_method(Some(DESTINATION), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(interface, name)).await.ok()?;
    let value: OwnedValue = reply.body().deserialize().ok()?;
    u32::try_from(value).ok()
}

/// The first stream of `Start`'s results: its PipeWire node and its size.
fn first_stream(results: &HashMap<String, OwnedValue>) -> Option<(u32, (u32, u32))> {
    let streams = results.get("streams")?.try_clone().ok()?;
    let streams = <Vec<(u32, HashMap<String, OwnedValue>)>>::try_from(streams).ok()?;
    let (node, properties) = streams.into_iter().next()?;
    let size = properties.get("size").and_then(|size| size.try_clone().ok()).and_then(|size| <(i32, i32)>::try_from(size).ok()).map_or((0, 0), |(width, height)| (width.max(0) as u32, height.max(0) as u32));
    Some((node, size))
}

async fn run(handle: u32, gst: PathBuf, shared: Arc<Shared>, events: std::sync::mpsc::Sender<Event>, mut asks: UnboundedReceiver<Ask>) -> io::Result<()> {
    let connection = Connection::session().await.map_err(other)?;
    let sender = connection.unique_name().map(|name| name.as_str().trim_start_matches(':').replace('.', "_")).ok_or_else(|| other("no unique bus name"))?;
    let tokens = |what: &str| format!("zydra_{}_{handle}_{what}", std::process::id());
    let remote = property(&connection, REMOTE_DESKTOP, "AvailableDeviceTypes").await.is_some_and(|types| types & DEVICES != 0);
    let cursor = property(&connection, SCREEN_CAST, "AvailableCursorModes").await.is_some_and(|modes| modes & CURSOR_EMBEDDED != 0);
    let create_interface = if remote { REMOTE_DESKTOP } else { SCREEN_CAST };
    let token = tokens("create");
    let session_token = tokens("session");
    let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str())), ("session_handle_token", Value::from(session_token.as_str()))]);
    let created = request(&connection, &sender, &token, create_interface, "CreateSession", &(options,)).await?;
    // A string in the specification, an object path from older portals.
    let session = created
        .get("session_handle")
        .and_then(|value| match &**value {
            Value::Str(text) => Some(text.to_string()),
            Value::ObjectPath(path) => Some(path.to_string()),
            _ => None,
        })
        .ok_or_else(|| other("no session handle"))?;
    let session = OwnedObjectPath::try_from(session).map_err(other)?;
    if remote {
        let token = tokens("devices");
        let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str())), ("types", Value::from(DEVICES))]);
        request(&connection, &sender, &token, REMOTE_DESKTOP, "SelectDevices", &(&session, options)).await?;
    }
    let token = tokens("sources");
    let mut options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str())), ("types", Value::from(SOURCE_WINDOW)), ("multiple", Value::from(false))]);
    if cursor {
        options.insert("cursor_mode", Value::from(CURSOR_EMBEDDED));
    }
    request(&connection, &sender, &token, SCREEN_CAST, "SelectSources", &(&session, options)).await?;
    let token = tokens("start");
    let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let started = request(&connection, &sender, &token, create_interface, "Start", &(&session, "", options)).await?;
    let (node, size) = first_stream(&started).ok_or_else(|| other("the desktop shared no window"))?;
    let devices = started.get("devices").and_then(|value| value.try_clone().ok()).and_then(|value| u32::try_from(value).ok()).unwrap_or(0);
    let input = remote && devices & DEVICES != 0;
    let reply = connection.call_method(Some(DESTINATION), PATH, Some(SCREEN_CAST), "OpenPipeWireRemote", &(&session, HashMap::<&str, Value>::new())).await.map_err(other)?;
    let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(other)?;
    let fd: OwnedFd = fd.into();
    eprintln!("zydra --local-server: window capture {handle}: PipeWire node {node}, {}x{} px, {}", size.0, size.1, if input { "pointer and keys" } else { "view only" });
    let _ = events.send(Event::Capture(handle, Report::Started { input }));
    // The window's size in its frames, as GStreamer's caps say (a resize
    // of the window renegotiates them); the pointer maps into it.
    let native = Arc::new(AtomicU64::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    {
        let (shared, events, stopped, native) = (shared.clone(), events.clone(), stopped.clone(), native.clone());
        std::thread::spawn(move || {
            // The remote stays open while the child reads from it.
            let read = launch(&gst, &fd, node).and_then(|launched| frames(handle, launched, &shared, &native, &events, &stopped));
            drop(fd);
            if let Err(error) = read {
                eprintln!("zydra --local-server: window capture {handle}: frames ended: {error}");
            }
            stopped.store(true, Ordering::Relaxed);
            let _ = events.send(Event::Capture(handle, Report::Exited));
        });
    }
    let call = |method: &'static str| zbus::Message::method_call(session_path(&session), method).and_then(|builder| builder.destination(DESTINATION)).and_then(|builder| builder.interface(REMOTE_DESKTOP)).and_then(|builder| builder.with_flags(zbus::message::Flags::NoReplyExpected));
    let empty = || HashMap::<&str, Value>::new();
    while let Some(ask) = asks.recv().await {
        if stopped.load(Ordering::Relaxed) {
            break;
        }
        let message = match ask {
            Ask::Stop => break,
            _ if !input => continue,
            Ask::Motion(x, y) => {
                let tile = shared.size();
                let packed = native.load(Ordering::Acquire);
                let Some((x, y)) = stream_point((x, y), tile, ((packed >> 32) as u32, packed as u32)) else { continue };
                call("NotifyPointerMotionAbsolute").and_then(|builder| builder.build(&(&session, empty(), node, x, y)))
            }
            Ask::Button(button, pressed) => call("NotifyPointerButton").and_then(|builder| builder.build(&(&session, empty(), button as i32, u32::from(pressed)))),
            Ask::Axis { dx, dy } => {
                let (axis, steps) = if dy != 0 { (0u32, dy) } else { (1u32, dx) };
                call("NotifyPointerAxisDiscrete").and_then(|builder| builder.build(&(&session, empty(), axis, steps)))
            }
            Ask::Keysym(keysym, pressed) => call("NotifyKeyboardKeysym").and_then(|builder| builder.build(&(&session, empty(), keysym as i32, u32::from(pressed)))),
        };
        match message {
            Ok(message) => connection.send(&message).await.map_err(other)?,
            Err(error) => eprintln!("zydra --local-server: window capture {handle}: {error}"),
        }
    }
    stopped.store(true, Ordering::Relaxed);
    let _ = connection.call_method(Some(DESTINATION), session_path(&session), Some("org.freedesktop.portal.Session"), "Close", &()).await;
    Ok(())
}

fn session_path(session: &OwnedObjectPath) -> &str {
    session.as_str()
}

/// A tile pixel in the stream's own pixels: the frames are scaled to fit
/// the tile on black, centred ([`letterbox`]). `None` over a border or
/// before the size is known.
pub fn stream_point((x, y): (u32, u32), (width, height): (u32, u32), (stream_width, stream_height): (u32, u32)) -> Option<(f64, f64)> {
    if width == 0 || height == 0 || stream_width == 0 || stream_height == 0 {
        return None;
    }
    let scale = (f64::from(width) / f64::from(stream_width)).min(f64::from(height) / f64::from(stream_height));
    let (shown_width, shown_height) = (f64::from(stream_width) * scale, f64::from(stream_height) * scale);
    let (left, top) = ((f64::from(width) - shown_width) / 2.0, (f64::from(height) - shown_height) / 2.0);
    let (sx, sy) = ((f64::from(x) + 0.5 - left) / scale, (f64::from(y) + 0.5 - top) / scale);
    ((0.0..f64::from(stream_width)).contains(&sx) && (0.0..f64::from(stream_height)).contains(&sy)).then_some((sx, sy))
}

/// The GStreamer child reading node `node` on the PipeWire remote `fd`:
/// RGBA frames at the window's own size on its fd 4 (`frames`), and on
/// stdout (`-v`) the caps it negotiates, which carry that size. The child
/// lives as long as the capture: the desktop ends the cast when its only
/// reader goes, so a tile resize scales here instead of restarting it.
/// PipeWire's buffers go back at once (`use-bufferpool=false`) and a
/// leaky queue drops frames this side is too slow for: a reader blocked
/// on the pipe held every buffer, the desktop logged "out of buffers" and
/// the picture froze for good.
fn launch(gst: &PathBuf, fd: &OwnedFd, node: u32) -> io::Result<(Child, std::fs::File)> {
    // Both ends close on exec until dup2 (std's pipe: pipe2 where the OS
    // has it, macOS has none).
    let (read, write) = io::pipe()?;
    let (read, write) = (OwnedFd::from(read), OwnedFd::from(write));
    let (remote, frames) = (fd.as_raw_fd(), write.as_raw_fd());
    let mut command = Command::new(gst);
    command
        .args(["-v", "pipewiresrc", "fd=3", &format!("path={node}"), "always-copy=true", "use-bufferpool=false", "!", "videoconvert", "!", "video/x-raw,format=RGBA", "!", "queue", "leaky=downstream", "max-size-buffers=1", "!", "fdsink", "fd=4", "sync=false"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: only dup2 and prctl between fork and exec: the remote
    // becomes fd 3 and the frames' pipe fd 4 (dup2 clears close-on-exec),
    // and the child dies with the thread that reads it (a local server
    // ending left its GStreamer children running).
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(remote, 3) < 0 || libc::dup2(frames, 4) < 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(write);
    Ok((child, std::fs::File::from(read)))
}

/// The size in the caps line `gst-launch -v` prints for the sink's pad:
/// `.../GstFdSink:fdsink0.GstPad:sink: caps = video/x-raw, format=(string)RGBA, width=(int)1280, height=(int)800, ...`.
fn caps_size(line: &str) -> Option<(u32, u32)> {
    if !line.contains("GstFdSink") || !line.contains("caps = video/x-raw") {
        return None;
    }
    let field = |name: &str| line.split(name).nth(1)?.split(|char: char| !char.is_ascii_digit()).next()?.parse().ok();
    Some((field("width=(int)")?, field("height=(int)")?))
}

/// `source` (`width` x `height` RGBA) scaled to fit `(tile_width,
/// tile_height)`, centred on black: what [`stream_point`] maps the pointer
/// back through. Shrinking averages the source pixels each tile pixel
/// covers (a shrunk window's small text stays legible); growing is
/// bilinear. Separable: rows, then columns.
pub fn letterbox(source: &[u8], (width, height): (u32, u32), (tile_width, tile_height): (u32, u32)) -> Vec<u8> {
    let mut out = vec![0u8; tile_width as usize * tile_height as usize * 4];
    for pixel in out.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    if width == 0 || height == 0 || tile_width == 0 || tile_height == 0 {
        return out;
    }
    let scale = (f64::from(tile_width) / f64::from(width)).min(f64::from(tile_height) / f64::from(height));
    let (shown_width, shown_height) = (((f64::from(width) * scale) as u32).clamp(1, tile_width), ((f64::from(height) * scale) as u32).clamp(1, tile_height));
    let (left, top) = ((tile_width - shown_width) / 2, (tile_height - shown_height) / 2);
    let (columns, rows) = (taps(width, shown_width, scale), taps(height, shown_height, scale));
    // Rows first: every source row, `shown_width` wide.
    let mut across = vec![0u8; shown_width as usize * height as usize * 4];
    for y in 0..height as usize {
        let row = &source[y * width as usize * 4..(y + 1) * width as usize * 4];
        for (x, weights) in columns.iter().enumerate() {
            blend(weights.iter().map(|&(index, weight)| (&row[index * 4..index * 4 + 4], weight)), &mut across[(y * shown_width as usize + x) * 4..][..4]);
        }
    }
    let stride = shown_width as usize * 4;
    for (y, weights) in rows.iter().enumerate() {
        let to = ((top as usize + y) * tile_width as usize + left as usize) * 4;
        for x in 0..shown_width as usize {
            blend(weights.iter().map(|&(index, weight)| (&across[index * stride + x * 4..index * stride + x * 4 + 4], weight)), &mut out[to + x * 4..to + x * 4 + 4]);
        }
    }
    out
}

/// Fixed-point weights (summing to 1 << 16) of the source pixels each of
/// `shown` output pixels takes along one axis of `length` source pixels:
/// the source span it covers when shrinking, its two neighbours when
/// growing.
fn taps(length: u32, shown: u32, scale: f64) -> Vec<Vec<(usize, u32)>> {
    let last = length as usize - 1;
    (0..shown)
        .map(|at| {
            let mut weights: Vec<(usize, f64)> = if scale < 1.0 {
                let (start, end) = (f64::from(at) / scale, (f64::from(at + 1) / scale).min(f64::from(length)));
                (start.floor() as usize..(end.ceil() as usize).min(length as usize))
                    .map(|index| (index, (end.min(index as f64 + 1.0) - start.max(index as f64)).max(0.0)))
                    .collect()
            } else {
                let centre = ((f64::from(at) + 0.5) / scale - 0.5).max(0.0);
                let (first, fraction) = (centre.floor() as usize, centre.fract());
                vec![(first.min(last), 1.0 - fraction), ((first + 1).min(last), fraction)]
            };
            if weights.iter().map(|(_, weight)| weight).sum::<f64>() <= 0.0 {
                weights = vec![((((f64::from(at) + 0.5) / scale) as usize).min(last), 1.0)];
            }
            let total: f64 = weights.iter().map(|(_, weight)| weight).sum();
            weights.into_iter().map(|(index, weight)| (index, (weight / total * 65536.0).round() as u32)).collect()
        })
        .collect()
}

/// The weighted sum of RGBA pixels into `out`.
fn blend<'a>(pixels: impl Iterator<Item = (&'a [u8], u32)>, out: &mut [u8]) {
    let mut sum = [0u32; 4];
    for (pixel, weight) in pixels {
        for (channel, value) in sum.iter_mut().zip(pixel) {
            *channel += u32::from(*value) * weight;
        }
    }
    for (to, channel) in out.iter_mut().zip(sum) {
        *to = ((channel + (1 << 15)) >> 16).min(255) as u8;
    }
}

/// Reads frames from the GStreamer child into tile commits, as the X11
/// grab does: each frame fitted into the tile, then the changed squares
/// of each picture the server is ready for. `native` gets the window's
/// size as the caps say, for the pointer.
fn frames(handle: u32, (mut child, mut pipe): (Child, std::fs::File), shared: &Shared, native: &Arc<AtomicU64>, events: &std::sync::mpsc::Sender<Event>, stopped: &AtomicBool) -> io::Result<()> {
    if let Some(stdout) = child.stdout.take() {
        let native = native.clone();
        std::thread::spawn(move || {
            for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some((width, height)) = caps_size(&line) {
                    native.store((u64::from(width) << 32) | u64::from(height), Ordering::Release);
                }
            }
        });
    }
    let mut before: Option<(u32, u32, Vec<u8>)> = None;
    // The pictures in shared memory, while the client takes them.
    let mut ring = None;
    let result = loop {
        if stopped.load(Ordering::Relaxed) {
            break Ok(());
        }
        let size = native.load(Ordering::Acquire);
        let (width, height) = ((size >> 32) as u32, size as u32);
        if width == 0 || height == 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            if child.try_wait()?.is_some() {
                break Err(other("GStreamer ended before its first frame"));
            }
            continue;
        }
        let mut frame = vec![0u8; width as usize * height as usize * 4];
        if let Err(error) = pipe.read_exact(&mut frame) {
            break Err(error);
        }
        let grabbed = Instant::now();
        // The server takes one picture at a time; between, the newest wins.
        if !shared.consumed.load(Ordering::Acquire) {
            continue;
        }
        let tile = shared.size();
        let rgba = letterbox(&frame, (width, height), tile);
        let (width, height) = tile;
        let whole = shared.keyframe.swap(false, Ordering::Relaxed) || before.as_ref().is_none_or(|(w, h, _)| (*w, *h) != tile);
        let previous = if whole { None } else { before.as_ref().map(|(_, _, pixels)| pixels.as_slice()) };
        let carry = pixels::carry(&mut ring, shared.shm.load(Ordering::Relaxed), shared.raw.load(Ordering::Relaxed), (width, height));
        let frame = Frame::of(previous, &rgba, width, height, grabbed, carry);
        before = Some((width, height, rgba));
        let Some(frame) = frame else { continue };
        shared.consumed.store(false, Ordering::Release);
        if events.send(Event::Capture(handle, Report::Frame(frame))).is_err() {
            break Ok(());
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_pixel_maps_into_the_letterboxed_stream() {
        // A 1000x500 window in a 500x500 tile: scaled by half, 125 px
        // borders above and below.
        assert_eq!(stream_point((250, 250), (500, 500), (1000, 500)), Some((501.0, 251.0)));
        assert_eq!(stream_point((0, 125), (500, 500), (1000, 500)), Some((1.0, 1.0)));
        assert_eq!(stream_point((250, 100), (500, 500), (1000, 500)), None, "a border");
        assert_eq!(stream_point((10, 10), (500, 500), (0, 0)), None, "no size yet");
    }

    #[test]
    fn frames_fit_the_tile_on_black_and_the_caps_line_gives_their_size() {
        // A 4x2 red window in a 4x4 tile: one black row above and below.
        let red = [255u8, 0, 0, 255].repeat(8);
        let fitted = letterbox(&red, (4, 2), (4, 4));
        assert_eq!(&fitted[..16], &[0, 0, 0, 255].repeat(4)[..]);
        assert_eq!(&fitted[16..48], &red[..]);
        assert_eq!(&fitted[48..], &[0, 0, 0, 255].repeat(4)[..]);
        // Shrunk, a black-and-white check averages to grey instead of
        // picking one of its pixels; grown, the step between two pixels
        // becomes a ramp.
        let check = [[0u8, 0, 0, 255], [255, 255, 255, 255], [255, 255, 255, 255], [0, 0, 0, 255]].concat();
        assert_eq!(letterbox(&check, (2, 2), (1, 1)), [128, 128, 128, 255]);
        let step = [[0u8, 0, 0, 255], [200, 200, 200, 255]].concat();
        let ramp: Vec<u8> = letterbox(&step, (2, 1), (4, 2)).chunks(4).take(4).map(|pixel| pixel[0]).collect();
        assert_eq!(ramp, [0, 50, 150, 200]);
        let line = "/GstPipeline:pipeline0/GstFdSink:fdsink0.GstPad:sink: caps = video/x-raw, format=(string)RGBA, width=(int)1280, height=(int)800, framerate=(fraction)0/1";
        assert_eq!(caps_size(line), Some((1280, 800)));
        assert_eq!(caps_size("/GstPipeline:pipeline0/GstVideoConvert:videoconvert0.GstPad:src: caps = video/x-raw, width=(int)1, height=(int)1"), None);
    }
}

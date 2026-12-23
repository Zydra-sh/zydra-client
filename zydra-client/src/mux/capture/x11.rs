// SPDX-License-Identifier: AGPL-3.0-only
//! The X11 side of the desktop's GUI apps: one private display (Xvfb)
//! where every window draws into a picture of its own (COMPOSITE, manual
//! redirection: nothing is drawn to the screen itself), so each app's
//! window is a tile while all of them share the display. A tile's thread
//! keeps its window at the top-left, as large as the tile, with its dialogs
//! centred in it, and grabs the window with its dialogs and popup menus
//! over it (MIT-SHM, woken by DAMAGE). Input goes in with XTEST after the
//! tile's window is raised over the others. A display of its own means the
//! apps never show on the user's screen and XTEST moves no pointer of the
//! user's.

use std::collections::HashMap;
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, Blanking, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask, Exposures, Family, HostMode, ImageFormat, InputFocus, MapState, ScreenSaver, StackMode, Window,
    WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::{DefaultStream, RustConnection};
use zydra_proto::common::PixelRect;
use x11rb::wrapper::ConnectionExt as _;

use super::super::pixels::{self, Frame, SQUARE};
use super::xvfb::Address;
use super::{Shared, Stack};

/// The display's size: room for a tile on a big terminal at a small font.
/// Every window sits at its top-left; popups stay inside it.
pub const MAX_WIDTH: u32 = 3840;
pub const MAX_HEIGHT: u32 = 2160;

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// Connects to the display with its cookie, waiting up to 5 s for its
/// server to listen.
pub fn connect(address: &Address) -> io::Result<(RustConnection, Window)> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let path = format!("/tmp/.X11-unix/X{}", address.number);
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                let (stream, _) = DefaultStream::from_unix_stream(stream).map_err(other)?;
                let connection = RustConnection::connect_to_stream_with_auth_info(stream, 0, Address::COOKIE_NAME.to_vec(), address.cookie.to_vec()).map_err(other)?;
                let root = connection.setup().roots[0].root;
                return Ok((connection, root));
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Window `window`'s picture now, as RGBA rows (width, height, pixels):
/// an agent's screenshot of a GUI app (`mux::agent`). The tiles' own
/// pictures go to the client in pieces; this reads the window whole.
pub fn picture(address: &Address, window: Window) -> io::Result<(u32, u32, Vec<u8>)> {
    let (connection, _) = connect(address)?;
    let geometry = connection.get_geometry(window).map_err(other)?.reply().map_err(other)?;
    let image = connection.get_image(ImageFormat::Z_PIXMAP, window, 0, 0, geometry.width, geometry.height, !0).map_err(other)?.reply().map_err(other)?;
    let (width, height) = (u32::from(geometry.width), u32::from(geometry.height));
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    bgrx_to_rgba(&image.data, &mut rgba);
    Ok((width, height, rgba))
}

/// The atoms the tiles and the watcher read.
#[derive(Clone, Copy)]
pub struct Atoms {
    net_wm_name: u32,
    utf8: u32,
    window_type: u32,
    type_normal: u32,
    type_dialog: u32,
    net_wm_pid: u32,
    protocols: u32,
    delete_window: u32,
}

impl Atoms {
    pub fn new(connection: &RustConnection) -> io::Result<Self> {
        let atom = |name: &[u8]| -> io::Result<u32> { Ok(connection.intern_atom(false, name).map_err(other)?.reply().map_err(other)?.atom) };
        Ok(Self {
            net_wm_name: atom(b"_NET_WM_NAME")?,
            utf8: atom(b"UTF8_STRING")?,
            window_type: atom(b"_NET_WM_WINDOW_TYPE")?,
            type_normal: atom(b"_NET_WM_WINDOW_TYPE_NORMAL")?,
            type_dialog: atom(b"_NET_WM_WINDOW_TYPE_DIALOG")?,
            net_wm_pid: atom(b"_NET_WM_PID")?,
            protocols: atom(b"WM_PROTOCOLS")?,
            delete_window: atom(b"WM_DELETE_WINDOW")?,
        })
    }
}

fn property(connection: &RustConnection, window: Window, name: u32, kind: u32, length: u32) -> Option<x11rb::protocol::xproto::GetPropertyReply> {
    connection.get_property(false, window, name, kind, 0, length).ok()?.reply().ok()
}

/// The window this one is a dialog of (`WM_TRANSIENT_FOR`), 0 for none.
fn transient_for(connection: &RustConnection, window: Window) -> Window {
    property(connection, window, AtomEnum::WM_TRANSIENT_FOR.into(), AtomEnum::WINDOW.into(), 1).and_then(|reply| reply.value32().and_then(|mut values| values.next())).unwrap_or(0)
}

/// The window's title: `_NET_WM_NAME`, else `WM_NAME`.
pub fn title(connection: &RustConnection, atoms: &Atoms, window: Window) -> String {
    let read = |name: u32, kind: u32| property(connection, window, name, kind, 256).filter(|reply| reply.value_len > 0).map(|reply| String::from_utf8_lossy(&reply.value).into_owned());
    read(atoms.net_wm_name, atoms.utf8).or_else(|| read(AtomEnum::WM_NAME.into(), AtomEnum::STRING.into())).unwrap_or_default()
}

/// The process that made the window (`_NET_WM_PID`), when it says.
pub fn pid(connection: &RustConnection, atoms: &Atoms, window: Window) -> Option<u32> {
    property(connection, window, atoms.net_wm_pid, AtomEnum::CARDINAL.into(), 1).and_then(|reply| reply.value32().and_then(|mut values| values.next()))
}

/// Whether a top-level window just mapped is an app's window of its own,
/// a tile: not override-redirect (menus, tooltips), not a dialog of
/// another window (`WM_TRANSIENT_FOR`), a normal or dialog type or no type
/// with `WM_HINTS`. A mapped window with no type and no `WM_HINTS` is a
/// toolkit's helper (Firefox maps 10x10 ones).
pub fn is_tile(connection: &RustConnection, atoms: &Atoms, window: Window) -> bool {
    let Ok(Ok(attributes)) = connection.get_window_attributes(window).map(|cookie| cookie.reply()) else { return false };
    if attributes.override_redirect || attributes.class == WindowClass::INPUT_ONLY {
        return false;
    }
    if transient_for(connection, window) != 0 {
        return false;
    }
    let types: Vec<u32> = property(connection, window, atoms.window_type, AtomEnum::ATOM.into(), 16).and_then(|reply| reply.value32().map(Iterator::collect)).unwrap_or_default();
    if types.is_empty() {
        return property(connection, window, AtomEnum::WM_HINTS.into(), AtomEnum::WM_HINTS.into(), 9).is_some_and(|reply| reply.value_len > 0);
    }
    types.contains(&atoms.type_normal) || types.contains(&atoms.type_dialog)
}

/// Lets every process of this user connect without the cookie (the
/// server-interpreted `localuser`), as an X session does: an Emacs server
/// or another app started outside this desktop, asked to open a window
/// here, has no cookie of this display. Other accounts stay out.
pub fn allow_user(connection: &RustConnection) -> io::Result<()> {
    // SAFETY: getpwuid returns a pointer into static storage or null; the
    // name is copied out before anything else runs on this thread.
    let name = unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() {
            return Err(io::Error::other("no passwd entry for this user"));
        }
        std::ffi::CStr::from_ptr((*entry).pw_name).to_bytes().to_vec()
    };
    let mut address = b"localuser\0".to_vec();
    address.extend_from_slice(&name);
    connection.change_hosts(HostMode::INSERT, Family::SERVER_INTERPRETED, &address).map_err(other)?.check().map_err(other)
}

/// Redirects every window of the display into a picture of its own, for
/// as long as `connection` lives (the watcher's).
pub fn redirect(connection: &RustConnection, root: Window) -> io::Result<()> {
    connection.composite_query_version(0, 4).map_err(other)?.reply().map_err(other)?;
    connection.composite_redirect_subwindows(root, Redirect::MANUAL).map_err(other)?.check().map_err(other)
}

/// A window drawn into the tile's picture, where it is on the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Member {
    window: Window,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    /// A popup or menu (override-redirect): keys go to the window under it.
    popup: bool,
}

/// Where a tile's window of this kind goes.
enum Place {
    /// The tile's own window: the top-left, as large as the tile.
    Fill,
    /// A dialog: centred, no larger than the tile.
    Centre,
    /// A popup or menu: where its app put it.
    Keep,
}

/// The windows of the tile whose window is `main`, bottom to top: `main`
/// at the top-left, `width` x `height`; its dialogs (transient for it or
/// for one of them) centred in it; the popups and menus of its app (the
/// same X client) while this tile had the last input among the app's
/// tiles. None when `main` is gone or unmapped.
fn arrange(connection: &RustConnection, root: Window, main: Window, (width, height): (u32, u32), stack: &Stack) -> io::Result<Option<Vec<Member>>> {
    let tree = connection.query_tree(root).map_err(other)?.reply().map_err(other)?;
    if !tree.children.contains(&main) {
        return Ok(None);
    }
    let mask = connection.setup().resource_id_mask;
    let client = |window: Window| window & !mask;
    let last = stack.last_input.load(Ordering::Relaxed);
    let popups_here = last == main || last == 0 || client(last) != client(main);
    let mut members: Vec<Member> = Vec::new();
    let mut ours = vec![main];
    for window in tree.children {
        let Ok(attributes) = connection.get_window_attributes(window).map_err(other)?.reply() else { continue };
        if attributes.map_state != MapState::VIEWABLE || attributes.class == WindowClass::INPUT_ONLY {
            if window == main {
                return Ok(None);
            }
            continue;
        }
        let place = if window == main {
            Place::Fill
        } else if attributes.override_redirect {
            if !(popups_here && client(window) == client(main)) {
                continue;
            }
            Place::Keep
        } else {
            let parent = transient_for(connection, window);
            if parent == 0 || !ours.contains(&parent) {
                continue;
            }
            ours.push(window);
            Place::Centre
        };
        let Ok(geometry) = connection.get_geometry(window).map_err(other)?.reply() else { continue };
        let now = (i32::from(geometry.x), i32::from(geometry.y), u32::from(geometry.width), u32::from(geometry.height));
        let wanted = match place {
            Place::Fill => (0, 0, width, height),
            Place::Centre => {
                let (w, h) = (now.2.min(width), now.3.min(height));
                (((width - w) / 2) as i32, ((height - h) / 2) as i32, w, h)
            }
            Place::Keep => now,
        };
        if wanted != now {
            connection.configure_window(window, &ConfigureWindowAux::new().x(wanted.0).y(wanted.1).width(wanted.2).height(wanted.3).border_width(0)).map_err(other)?;
        }
        members.push(Member { window, x: wanted.0, y: wanted.1, width: wanted.2, height: wanted.3, popup: matches!(place, Place::Keep) });
    }
    connection.flush().map_err(other)?;
    Ok(Some(members))
}

/// A System V shared memory segment the X server writes pictures into.
struct Segment {
    id: i32,
    address: *mut u8,
    size: usize,
    seg: u32,
}

impl Segment {
    fn new(connection: &RustConnection, size: usize) -> io::Result<Self> {
        // SAFETY: a new private segment of `size` bytes, attached here and
        // marked for removal at once, so it goes when both sides detach.
        unsafe {
            let id = libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600);
            if id < 0 {
                return Err(io::Error::last_os_error());
            }
            let address = libc::shmat(id, std::ptr::null(), 0);
            if address as isize == -1 {
                let error = io::Error::last_os_error();
                libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut());
                return Err(error);
            }
            let seg = connection.generate_id().map_err(other)?;
            let attached = connection.shm_attach(seg, id as u32, false).map_err(other).and_then(|cookie| cookie.check().map_err(other));
            libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut());
            if let Err(error) = attached {
                libc::shmdt(address);
                return Err(error);
            }
            Ok(Self { id, address: address.cast(), size, seg })
        }
    }

    /// `length` bytes from `offset`, clipped to the segment.
    fn bytes(&self, offset: usize, length: usize) -> &[u8] {
        let offset = offset.min(self.size);
        // SAFETY: the segment is `size` bytes, mapped while self lives; the
        // server finished writing when its reply came.
        unsafe { std::slice::from_raw_parts(self.address.add(offset), length.min(self.size - offset)) }
    }

    fn detach(self, connection: &RustConnection) {
        let _ = connection.shm_detach(self.seg);
        let _ = connection.flush();
        // SAFETY: mapped by `new`, not used after this.
        unsafe {
            libc::shmdt(self.address.cast());
        }
        let _ = self.id;
    }
}

/// What the grab loop hands on.
pub enum Grab {
    /// What changed of the tile's picture since the last one sent.
    Picture(Frame),
    /// The tile's window's title changed.
    Title(String),
}

/// A rect of the tile, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Area {
    /// The part of `self` inside `other`, None when they do not meet.
    fn meet(self, other: Area) -> Option<Area> {
        let (left, top) = (self.x.max(other.x), self.y.max(other.y));
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        (right > left && bottom > top).then_some(Area { x: left, y: top, width: right - left, height: bottom - top })
    }

    /// A window-relative rect `(x, y, w, h)` of a window at `(at_x, at_y)`,
    /// inside a tile `width` x `height`.
    fn of(at_x: i32, at_y: i32, (x, y, w, h): (i32, i32, u32, u32), (width, height): (u32, u32)) -> Option<Area> {
        let (left, top) = ((at_x + x).max(0), (at_y + y).max(0));
        let right = (i64::from(at_x + x) + i64::from(w)).min(i64::from(width)) as i32;
        let bottom = (i64::from(at_y + y) + i64::from(h)).min(i64::from(height)) as i32;
        (right > left && bottom > top).then_some(Area { x: left as u32, y: top as u32, width: (right - left) as u32, height: (bottom - top) as u32 })
    }
}

/// The squares (`pixels::SQUARE`) of a tile, those to look at this grab.
struct Grid {
    columns: u32,
    rows: u32,
    marked: Vec<bool>,
}

impl Grid {
    fn new(width: u32, height: u32) -> Self {
        let (columns, rows) = (width.div_ceil(SQUARE), height.div_ceil(SQUARE));
        Self { columns, rows, marked: vec![false; (columns * rows) as usize] }
    }

    fn mark(&mut self, area: Area) {
        for row in area.y / SQUARE..(area.y + area.height).div_ceil(SQUARE).min(self.rows) {
            for column in area.x / SQUARE..(area.x + area.width).div_ceil(SQUARE).min(self.columns) {
                self.marked[(row * self.columns + column) as usize] = true;
            }
        }
    }

    /// The marked squares, top to bottom and left to right, as rects of a
    /// tile `width` x `height`.
    fn squares(&self, width: u32, height: u32) -> Vec<PixelRect> {
        let mut squares = Vec::new();
        for row in 0..self.rows {
            for column in 0..self.columns {
                if self.marked[(row * self.columns + column) as usize] {
                    let (x, y) = (column * SQUARE, row * SQUARE);
                    squares.push(PixelRect { x, y, width: SQUARE.min(width - x), height: SQUARE.min(height - y) });
                }
            }
        }
        squares
    }
}

/// BGRX pixels (depth 24, 32 bits a pixel, little-endian: what the server
/// puts in the segment) as RGBA, opaque: 16 bytes a step with SSSE3's or
/// NEON's byte shuffle (the client's build is size-optimised, so a plain
/// loop is not vectorised: 1740x986 px took about 5 ms), else a pixel a
/// step.
fn bgrx_to_rgba(from: &[u8], to: &mut [u8]) {
    let length = from.len().min(to.len()) / 4 * 4;
    let mut done = 0;
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: SSSE3 is there; every load and store is 16 bytes inside
        // both slices.
        unsafe {
            done = bgrx_ssse3(&from[..length], &mut to[..length]);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is part of aarch64; loads and stores stay inside.
        unsafe {
            done = bgrx_neon(&from[..length], &mut to[..length]);
        }
    }
    for (to, from) in to[done..length].chunks_exact_mut(4).zip(from[done..length].chunks_exact(4)) {
        to.copy_from_slice(&[from[2], from[1], from[0], 255]);
    }
}

/// [`bgrx_to_rgba`] in 16-byte steps; the bytes done.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn bgrx_ssse3(from: &[u8], to: &mut [u8]) -> usize {
    use std::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8, _mm_shuffle_epi8, _mm_storeu_si128};
    let order = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
    let opaque = _mm_set1_epi32(0xff00_0000_u32 as i32);
    let steps = from.len() / 16;
    for step in 0..steps {
        // SAFETY: `step * 16 + 16 <= len` of both.
        unsafe {
            let pixels = _mm_loadu_si128(from.as_ptr().add(step * 16).cast::<__m128i>());
            _mm_storeu_si128(to.as_mut_ptr().add(step * 16).cast::<__m128i>(), _mm_or_si128(_mm_shuffle_epi8(pixels, order), opaque));
        }
    }
    steps * 16
}

/// [`bgrx_to_rgba`] in 16-byte steps; the bytes done.
#[cfg(target_arch = "aarch64")]
unsafe fn bgrx_neon(from: &[u8], to: &mut [u8]) -> usize {
    use std::arch::aarch64::{vdupq_n_u32, vld1q_u8, vorrq_u8, vqtbl1q_u8, vreinterpretq_u8_u32, vst1q_u8};
    const ORDER: [u8; 16] = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
    let steps = from.len() / 16;
    // SAFETY: loads and stores of 16 bytes at `step * 16 + 16 <= len`.
    unsafe {
        let order = vld1q_u8(ORDER.as_ptr());
        let opaque = vreinterpretq_u8_u32(vdupq_n_u32(0xff00_0000));
        for step in 0..steps {
            let pixels = vld1q_u8(from.as_ptr().add(step * 16));
            vst1q_u8(to.as_mut_ptr().add(step * 16), vorrq_u8(vqtbl1q_u8(pixels, order), opaque));
        }
    }
    steps * 16
}

/// Waits until the X connection has bytes or `wake` was signalled, at most
/// `timeout`; clears `wake`.
fn wait(connection: &RustConnection, wake: &super::Wake, timeout: Duration) {
    use std::os::fd::AsRawFd;
    let mut fds = [
        libc::pollfd { fd: connection.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake.fd(), events: libc::POLLIN, revents: 0 },
    ];
    let millis = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
    // SAFETY: two valid pollfds for the call's length.
    unsafe {
        libc::poll(fds.as_mut_ptr(), 2, millis);
    }
    if fds[1].revents & libc::POLLIN != 0 {
        wake.clear();
    }
}

/// Grabs what changed of the tile's picture (its window with its dialogs
/// and popups), woken by DAMAGE: only the damaged rects are read from the
/// server (MIT-SHM, one round trip for all of them) into the tile's
/// picture, and only the squares whose pixels changed go to `send`, at
/// most one picture per `interval` and while the server took the last.
/// False from `send` ends the loop. It waits for its window while
/// `shared.main` is 0 (an app still starting) and ends when the window goes.
pub fn run(address: &Address, shared: Arc<Shared>, stack: Arc<Stack>, interval: Duration, mut send: impl FnMut(Grab) -> bool) -> io::Result<()> {
    let (connection, root) = connect(address)?;
    connection.xfixes_query_version(5, 0).map_err(other)?.reply().map_err(other)?;
    connection.damage_query_version(1, 1).map_err(other)?.reply().map_err(other)?;
    // Windows mapping, moving and going change what the tile shows.
    connection.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY)).map_err(other)?;
    let atoms = Atoms::new(&connection)?;
    let segment = Segment::new(&connection, (MAX_WIDTH * MAX_HEIGHT * 4) as usize)?;
    // Each window's damage since the last grab is fetched through this.
    let region = connection.generate_id().map_err(other)?;
    connection.xfixes_create_region(region, &[]).map_err(other)?;
    let mut damages: HashMap<Window, u32> = HashMap::new();
    let mut members: Vec<Member> = Vec::new();
    let mut damaged = true;
    // The whole tile goes into the next grab: a new arrangement or size.
    let mut whole = true;
    let mut changed = true;
    let mut title = String::new();
    let mut last_arrange = Instant::now() - Duration::from_secs(1);
    let mut last_grab = Instant::now() - interval;
    let mut placed = (0, 0, 0);
    // The tile's picture as the client holds it, RGBA rows.
    let mut picture: Vec<u8> = Vec::new();
    // One row read, converted, before it is compared and kept.
    let mut row: Vec<u8> = Vec::new();
    // The pictures in shared memory, while the client takes them.
    let mut ring = None;
    while !shared.stop.load(Ordering::Relaxed) {
        while let Some(event) = connection.poll_for_event().map_err(other)? {
            match event {
                XEvent::DamageNotify(_) => damaged = true,
                XEvent::MapNotify(_) | XEvent::UnmapNotify(_) | XEvent::ConfigureNotify(_) | XEvent::DestroyNotify(_) => changed = true,
                _ => {}
            }
        }
        let main = shared.main.load(Ordering::Relaxed);
        let (width, height) = shared.size();
        if main == 0 || width == 0 || height == 0 {
            wait(&connection, &shared.wake, Duration::from_millis(50));
            continue;
        }
        if changed || (main, width, height) != placed || last_arrange.elapsed() >= Duration::from_millis(250) {
            changed = false;
            last_arrange = Instant::now();
            let Some(now) = arrange(&connection, root, main, (width, height), &stack)? else { break };
            if now != members {
                whole = true;
            }
            members = now;
            // DAMAGE on each window drawn here: with every window
            // redirected, the root sees none of their drawing.
            damages.retain(|window, damage| {
                let kept = members.iter().any(|member| member.window == *window);
                if !kept {
                    let _ = connection.damage_destroy(*damage);
                }
                kept
            });
            for member in &members {
                if let std::collections::hash_map::Entry::Vacant(entry) = damages.entry(member.window) {
                    let damage = connection.generate_id().map_err(other)?;
                    connection.damage_create(damage, member.window, ReportLevel::NON_EMPTY).map_err(other)?;
                    entry.insert(damage);
                }
            }
            // Keys go to the topmost dialog, else the window.
            let focus = members.iter().rev().find(|member| !member.popup).map_or(main, |member| member.window);
            shared.focus.store(focus, Ordering::Relaxed);
            let now = super::x11::title(&connection, &atoms, main);
            if now != title {
                title = now;
                if !send(Grab::Title(title.clone())) {
                    break;
                }
            }
            if (main, width, height) != placed {
                placed = (main, width, height);
                whole = true;
                shared.keyframe.store(true, Ordering::Relaxed);
            }
        }
        let keyframe = shared.keyframe.load(Ordering::Relaxed);
        let want = damaged || whole || keyframe;
        let early = interval.saturating_sub(last_grab.elapsed());
        // Taken: the server sent the last picture and the client showed it
        // (or did not say so in time).
        let left = shared.pace.left();
        let taken = shared.consumed.load(Ordering::Acquire) || left.is_some_and(|left| left.is_zero());
        if !want || !taken || !early.is_zero() {
            let idle = Duration::from_millis(250).saturating_sub(last_arrange.elapsed());
            let timeout = match (want, taken) {
                (true, true) => early,
                (true, false) => left.map_or(idle, |left| left.min(idle)),
                _ => idle,
            };
            wait(&connection, &shared.wake, timeout);
            continue;
        }
        shared.keyframe.store(false, Ordering::Relaxed);
        let tile = Area { x: 0, y: 0, width, height };
        let fresh = picture.len() != (width * height * 4) as usize;
        if fresh {
            picture = vec![0; (width * height * 4) as usize];
        }
        // What each window drew since the last grab, in the tile's pixels;
        // all of it for a new arrangement, size or client.
        let mut dirty: Vec<Area> = Vec::new();
        let cookies: Vec<_> = members
            .iter()
            .filter_map(|member| {
                let damage = *damages.get(&member.window)?;
                connection.damage_subtract(damage, x11rb::NONE, region).ok()?;
                Some((member, connection.xfixes_fetch_region(region).ok()?))
            })
            .collect();
        for (member, cookie) in cookies {
            let Ok(reply) = cookie.reply() else { continue };
            for rect in reply.rectangles {
                let rect = (i32::from(rect.x), i32::from(rect.y), u32::from(rect.width), u32::from(rect.height));
                dirty.extend(Area::of(member.x, member.y, rect, (width, height)));
            }
        }
        damaged = false;
        let full = whole || keyframe || fresh;
        whole = false;
        if full {
            dirty = vec![tile];
        }
        if dirty.is_empty() {
            continue;
        }
        last_grab = Instant::now();
        let mut grid = Grid::new(width, height);
        for area in &dirty {
            grid.mark(*area);
        }
        let marked = grid.squares(width, height);
        // Each marked square is drawn again whole, bottom to top: black
        // where no window is (only when the window leaves some of the tile
        // bare), then each window's part of it. A square changed when a
        // row of it read differs from what it held.
        let areas: Vec<Area> = pixels::runs(&marked).into_iter().map(|run| Area { x: run.x, y: run.y, width: run.width, height: run.height }).collect();
        let stride = width as usize * 4;
        let covered = members.first().is_some_and(|member| member.x <= 0 && member.y <= 0 && member.x + member.width as i32 >= width as i32 && member.y + member.height as i32 >= height as i32);
        let mut altered = Grid::new(width, height);
        if !covered {
            for area in &areas {
                for row in area.y..area.y + area.height {
                    let start = row as usize * stride + area.x as usize * 4;
                    let mut black = false;
                    for pixel in picture[start..start + area.width as usize * 4].chunks_exact_mut(4) {
                        black |= pixel != [0, 0, 0, 255];
                        pixel.copy_from_slice(&[0, 0, 0, 255]);
                    }
                    if black {
                        altered.mark(Area { x: area.x, y: row, width: area.width, height: 1 });
                    }
                }
            }
        }
        // Every read goes out at once, each to its own place in the
        // segment; then the replies, in order, and the pixels.
        let mut reads: Vec<(Area, usize)> = Vec::new();
        let mut offset = 0usize;
        let mut gone = false;
        let mut pending = Vec::new();
        for member in &members {
            let Some(window) = Area::of(member.x, member.y, (0, 0, member.width, member.height), (width, height)) else { continue };
            for area in areas.iter().filter_map(|area| area.meet(window)) {
                let size = (area.width * area.height * 4) as usize;
                if offset + size > segment.size {
                    // The segment is full: these reads land first.
                    gone |= finish(&mut pending, &segment, &mut picture, width, &mut reads, &mut altered, &mut row);
                    offset = 0;
                }
                let (x, y) = (area.x as i32 - member.x, area.y as i32 - member.y);
                let cookie = connection.shm_get_image(member.window, x as i16, y as i16, area.width as u16, area.height as u16, !0, ImageFormat::Z_PIXMAP.into(), segment.seg, offset as u32);
                if let Ok(cookie) = cookie {
                    pending.push(cookie);
                    reads.push((area, offset));
                }
                offset += size;
            }
        }
        gone |= finish(&mut pending, &segment, &mut picture, width, &mut reads, &mut altered, &mut row);
        let grabbed = Instant::now();
        // A window that went since the arrangement answered an error.
        changed |= gone;
        let squares = if full { marked } else { altered.squares(width, height) };
        let changed_squares = squares.len();
        let carry = pixels::carry(&mut ring, shared.shm.load(Ordering::Relaxed), shared.raw.load(Ordering::Relaxed), (width, height));
        let Some(frame) = Frame::of_squares(&picture, width, height, squares, full, grabbed, carry) else { continue };
        if super::trace() {
            eprintln!(
                "grab {main:#x}: {} damage rects, {} squares read, {changed_squares} changed, read {:.2} ms, squares out {:.2} ms",
                dirty.len(),
                areas.iter().map(|area| (area.width * area.height) as usize).sum::<usize>().div_ceil((SQUARE * SQUARE) as usize),
                grabbed.duration_since(last_grab).as_secs_f64() * 1000.0,
                frame.encoded.duration_since(grabbed).as_secs_f64() * 1000.0
            );
        }
        shared.consumed.store(false, Ordering::Release);
        shared.pace.sending();
        if !send(Grab::Picture(frame)) {
            break;
        }
    }
    for damage in damages.into_values() {
        let _ = connection.damage_destroy(damage);
    }
    let _ = connection.xfixes_destroy_region(region);
    segment.detach(&connection);
    Ok(())
}

/// The replies to `pending` reads, each one's pixels from its place in the
/// segment (`reads`) into `picture` (`width` wide), marking in `altered`
/// each square whose pixels changed (`row`: a row's room); true when a read
/// failed (its window went).
#[allow(clippy::too_many_arguments)]
fn finish(
    pending: &mut Vec<x11rb::cookie::Cookie<'_, RustConnection, x11rb::protocol::shm::GetImageReply>>,
    segment: &Segment,
    picture: &mut [u8],
    width: u32,
    reads: &mut Vec<(Area, usize)>,
    altered: &mut Grid,
    row: &mut Vec<u8>,
) -> bool {
    let mut failed = false;
    let stride = width as usize * 4;
    let side = SQUARE as usize * 4;
    for (cookie, (area, offset)) in pending.drain(..).zip(reads.drain(..)) {
        if cookie.reply().is_err() {
            failed = true;
            continue;
        }
        let row_bytes = area.width as usize * 4;
        row.resize(row_bytes, 0);
        let bgrx = segment.bytes(offset, row_bytes * area.height as usize);
        for (index, from) in bgrx.chunks_exact(row_bytes).enumerate() {
            bgrx_to_rgba(from, row);
            let y = area.y + index as u32;
            let start = y as usize * stride + area.x as usize * 4;
            let held = &mut picture[start..start + row_bytes];
            // Compared a square's width at a time, square-aligned in the
            // tile: the first part may be narrower.
            let mut at = 0usize;
            while at < row_bytes {
                let x = area.x as usize + at / 4;
                let end = (at + side - (x % SQUARE as usize) * 4).min(row_bytes);
                if held[at..end] != row[at..end] {
                    altered.mark(Area { x: x as u32, y, width: ((end - at) / 4) as u32, height: 1 });
                }
                at = end;
            }
            held.copy_from_slice(row);
        }
    }
    failed
}

/// XTEST input on the private display for one tile, from the server's thread.
pub struct Input {
    connection: RustConnection,
    root: Window,
    /// Keysym to keycode, and whether it takes Shift.
    keys: HashMap<u32, (u8, bool)>,
    /// Keycodes with no keysym, for keysyms the keyboard lacks.
    spare: Vec<u8>,
    next_spare: usize,
    per_keycode: u8,
    atoms: Atoms,
    pointer: (i16, i16),
}

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const MOTION: u8 = 6;

impl Input {
    pub fn new(address: &Address) -> io::Result<Self> {
        let (connection, root) = connect(address)?;
        connection.xtest_get_version(2, 2).map_err(other)?.reply().map_err(other)?;
        // No screen saver: Xvfb blanked the whole display within a minute
        // of starting, and the picture was black while the app drew.
        connection.set_screen_saver(0, 0, Blanking::NOT_PREFERRED, Exposures::ALLOWED).map_err(other)?;
        connection.force_screen_saver(ScreenSaver::RESET).map_err(other)?;
        let atoms = Atoms::new(&connection)?;
        let (min, max) = (connection.setup().min_keycode, connection.setup().max_keycode);
        let mapping = connection.get_keyboard_mapping(min, max - min + 1).map_err(other)?.reply().map_err(other)?;
        let per = mapping.keysyms_per_keycode;
        let mut keys = HashMap::new();
        let mut spare = Vec::new();
        for (index, syms) in mapping.keysyms.chunks(usize::from(per.max(1))).enumerate() {
            let code = min + index as u8;
            if syms.iter().all(|sym| *sym == 0) {
                spare.push(code);
                continue;
            }
            for (level, sym) in syms.iter().take(2).enumerate() {
                if *sym != 0 {
                    keys.entry(*sym).or_insert((code, level == 1));
                }
            }
        }
        Ok(Self { connection, root, keys, spare, next_spare: 0, per_keycode: per, atoms, pointer: (0, 0) })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) {
        let _ = self.connection.xtest_fake_input(kind, detail, 0, self.root, x, y, 0);
    }

    /// Puts the tile's window `main` over the others with its dialogs and
    /// gives the keyboard to `focus` (its topmost dialog, else itself),
    /// when another tile had them: every tile's window sits at the
    /// display's top-left, and XTEST's pointer reaches the topmost.
    pub fn take(&mut self, main: Window, focus: Window, stack: &Stack) {
        if main == 0 {
            return;
        }
        stack.last_input.store(main, Ordering::Relaxed);
        if stack.top.swap(main, Ordering::Relaxed) != main {
            let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            let _ = self.connection.configure_window(main, &above);
            if let Ok(Ok(tree)) = self.connection.query_tree(self.root).map(|cookie| cookie.reply()) {
                let mut ours = vec![main];
                for window in tree.children {
                    let parent = transient_for(&self.connection, window);
                    if parent != 0 && ours.contains(&parent) {
                        ours.push(window);
                        let _ = self.connection.configure_window(window, &above);
                    }
                }
            }
        }
        if focus != 0 && stack.focused.swap(focus, Ordering::Relaxed) != focus {
            let _ = self.connection.set_input_focus(InputFocus::PARENT, focus, x11rb::CURRENT_TIME);
        }
        let _ = self.connection.flush();
    }

    /// Asks the window to close as a window manager does
    /// (`WM_DELETE_WINDOW`), or ends its app's connection when it takes no
    /// such request.
    pub fn close(&mut self, window: Window) {
        let polite = property(&self.connection, window, self.atoms.protocols, AtomEnum::ATOM.into(), 32)
            .and_then(|reply| reply.value32().map(|mut atoms| atoms.any(|atom| atom == self.atoms.delete_window)))
            .unwrap_or(false);
        if polite {
            let message = ClientMessageEvent::new(32, window, self.atoms.protocols, [self.atoms.delete_window, x11rb::CURRENT_TIME, 0, 0, 0]);
            let _ = self.connection.send_event(false, window, EventMask::NO_EVENT, message);
        } else {
            let _ = self.connection.kill_client(window);
        }
        let _ = self.connection.flush();
    }

    /// Ends the window's app's connection to the display (`XKillClient`).
    pub fn kill(&mut self, window: Window) {
        let _ = self.connection.kill_client(window);
        let _ = self.connection.flush();
    }

    pub fn motion(&mut self, x: i16, y: i16) {
        self.pointer = (x, y);
        self.fake(MOTION, 0, x, y);
        let _ = self.connection.flush();
    }

    pub fn button(&mut self, x: i16, y: i16, button: u8, press: bool) {
        self.pointer = (x, y);
        self.fake(MOTION, 0, x, y);
        self.fake(if press { BUTTON_PRESS } else { BUTTON_RELEASE }, button, x, y);
        let _ = self.connection.flush();
    }

    /// `steps` clicks of a wheel button (4 up, 5 down, 6 left, 7 right).
    pub fn wheel(&mut self, x: i16, y: i16, button: u8, steps: u16) {
        self.fake(MOTION, 0, x, y);
        for _ in 0..steps.min(20) {
            self.fake(BUTTON_PRESS, button, x, y);
            self.fake(BUTTON_RELEASE, button, x, y);
        }
        let _ = self.connection.flush();
    }

    /// The keycode for `keysym` and whether it needs Shift; a spare
    /// keycode takes a keysym the keyboard lacks.
    fn code(&mut self, keysym: u32) -> Option<(u8, bool)> {
        if let Some(found) = self.keys.get(&keysym) {
            return Some(*found);
        }
        let code = *self.spare.get(self.next_spare % self.spare.len().max(1))?;
        self.next_spare += 1;
        let syms = vec![keysym; usize::from(self.per_keycode.max(1))];
        self.connection.change_keyboard_mapping(1, code, self.per_keycode, &syms).ok()?;
        self.keys.retain(|_, (held, _)| *held != code);
        self.keys.insert(keysym, (code, false));
        let _ = self.connection.sync();
        Some((code, false))
    }

    /// One key press and release, with the modifiers in `modifiers` (X
    /// keysyms) held around it.
    pub fn key(&mut self, keysym: u32, modifiers: &[u32]) {
        let Some((code, shift)) = self.code(keysym) else { return };
        let mut held: Vec<u8> = modifiers.iter().filter_map(|sym| self.keys.get(sym).map(|(code, _)| *code)).collect();
        if shift && !modifiers.contains(&SHIFT_L) {
            held.extend(self.keys.get(&SHIFT_L).map(|(code, _)| *code));
        }
        let (x, y) = self.pointer;
        for code in &held {
            self.fake(KEY_PRESS, *code, x, y);
        }
        self.fake(KEY_PRESS, code, x, y);
        self.fake(KEY_RELEASE, code, x, y);
        for code in held.iter().rev() {
            self.fake(KEY_RELEASE, *code, x, y);
        }
        let _ = self.connection.flush();
    }
}

pub const SHIFT_L: u32 = 0xffe1;
pub const CONTROL_L: u32 = 0xffe3;
pub const ALT_L: u32 = 0xffe9;
pub const SUPER_L: u32 = 0xffeb;

/// The X keysym of a character.
pub fn char_keysym(char: char) -> u32 {
    let code = char as u32;
    match code {
        0x20..=0x7e | 0xa0..=0xff => code,
        _ => 0x0100_0000 | code,
    }
}

/// The X keysym of a key the protocol names (W3C `KeyboardEvent.key`).
pub fn named_keysym(name: &str) -> Option<u32> {
    Some(match name {
        "Enter" => 0xff0d,
        "Escape" => 0xff1b,
        "Backspace" => 0xff08,
        "Tab" => 0xff09,
        "Delete" => 0xffff,
        "Insert" => 0xff63,
        "Home" => 0xff50,
        "End" => 0xff57,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        "ArrowLeft" => 0xff51,
        "ArrowUp" => 0xff52,
        "ArrowRight" => 0xff53,
        "ArrowDown" => 0xff54,
        " " | "Space" => 0x20,
        name if name.len() >= 2 && name.starts_with('F') => {
            let number: u32 = name[1..].parse().ok().filter(|number| (1..=24).contains(number))?;
            0xffbe + number - 1
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_x_keysyms() {
        assert_eq!([char_keysym('a'), char_keysym('Z'), char_keysym('é'), char_keysym('€')], [0x61, 0x5a, 0xe9, 0x0100_20ac]);
        assert_eq!([named_keysym("Enter"), named_keysym("ArrowLeft"), named_keysym("F12"), named_keysym(" ")], [Some(0xff0d), Some(0xff51), Some(0xffc9), Some(0x20)]);
        assert_eq!((named_keysym("F0"), named_keysym("F25"), named_keysym("a")), (None, None, None));
    }

    #[test]
    fn bgrx_rows_become_opaque_rgba_at_any_length() {
        for pixels in [1usize, 3, 4, 5, 17, 64] {
            let from: Vec<u8> = (0..pixels * 4).map(|byte| (byte * 7 % 251) as u8).collect();
            let mut to = vec![0u8; from.len()];
            bgrx_to_rgba(&from, &mut to);
            for (to, from) in to.chunks_exact(4).zip(from.chunks_exact(4)) {
                assert_eq!(to, [from[2], from[1], from[0], 255], "{pixels} pixels");
            }
        }
    }

    #[test]
    fn damage_marks_the_squares_it_touches() {
        let mut grid = Grid::new(200, 130);
        grid.mark(Area { x: 63, y: 64, width: 2, height: 1 });
        grid.mark(Area { x: 199, y: 129, width: 1, height: 1 });
        assert_eq!(grid.squares(200, 130), vec![
            PixelRect { x: 0, y: 64, width: 64, height: 64 },
            PixelRect { x: 64, y: 64, width: 64, height: 64 },
            PixelRect { x: 192, y: 128, width: 8, height: 2 },
        ]);
        assert_eq!(Area::of(-10, 5, (0, 0, 30, 30), (200, 130)), Some(Area { x: 0, y: 5, width: 20, height: 30 }));
        assert_eq!(Area::of(300, 0, (0, 0, 30, 30), (200, 130)), None);
    }
}

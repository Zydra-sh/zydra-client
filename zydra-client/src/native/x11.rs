// SPDX-License-Identifier: AGPL-3.0-only
//! The native window on X11 (and XWayland): a plain top-level window, the
//! frame's damaged rects copied into a memfd the server maps through
//! MIT-SHM and shown with `ShmPutImage` (core `PutImage` without the
//! extension); the next frame waits for the server's completion event, so
//! the server never reads a picture half overwritten. Scale from `Xft.dpi`;
//! keys from the XKEYBOARD keymap ([`super::xkb`]; the core keyboard mapping
//! without the extension; an evdev key code is the X key code minus 8), the
//! same `Key` as on Wayland.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use anyhow::{Context as _, anyhow};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, ImageFormat, PropMode, WindowClass};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use zydra_proto::input::{Button, KeyAction, PointerAction, mods};

use super::fb::{Fb, PxRect};
use super::view::Cursor;
use super::xkb::{self, Keymap};
use super::{Backend, WinEvent};

struct Segment {
    seg: shm::Seg,
    map: *mut u8,
    len: usize,
    width: u32,
    height: u32,
}

pub struct X11 {
    conn: RustConnection,
    window: xproto::Window,
    gc: xproto::Gcontext,
    depth: u8,
    delete: xproto::Atom,
    protocols: xproto::Atom,
    size: (u32, u32),
    scale: f64,
    shm: bool,
    segment: Option<Segment>,
    /// A ShmPutImage the server has not finished reading.
    in_flight: usize,
    /// None without the XKEYBOARD extension.
    keymap: Option<Keymap>,
    keysyms: Vec<u32>,
    /// The keys down: another press of one is its repeat.
    down: std::collections::HashSet<u8>,
    per_code: usize,
    min_code: u8,
    state: u16,
    cursors: [xproto::Cursor; 3],
    cursor: Cursor,
    started: bool,
}

impl Drop for X11 {
    fn drop(&mut self) {
        if let Some(segment) = self.segment.take() {
            let _ = self.conn.shm_detach(segment.seg);
            // SAFETY: the mapping made for this segment.
            unsafe { libc::munmap(segment.map.cast(), segment.len) };
        }
    }
}

/// `Xft.dpi` from the root window's resources, as a scale of 96.
fn xft_scale(conn: &RustConnection, root: xproto::Window) -> f64 {
    let Ok(reply) = conn.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16).map_err(|_| ()).and_then(|cookie| cookie.reply().map_err(|_| ())) else { return 1.0 };
    let text = String::from_utf8_lossy(&reply.value);
    text.lines()
        .find_map(|line| line.strip_prefix("Xft.dpi:").and_then(|dpi| dpi.trim().parse::<f64>().ok()))
        .map_or(1.0, |dpi| (dpi / 96.0 * 4.0).round() / 4.0)
        .clamp(1.0, 4.0)
}

impl X11 {
    pub fn connect() -> anyhow::Result<Self> {
        let (conn, screen_number) = x11rb::connect(None).context("no X11 display")?;
        let screen = conn.setup().roots[screen_number].clone();
        let scale = std::env::var("ZYDRA_WINDOW_SCALE").ok().and_then(|value| value.parse::<f64>().ok()).unwrap_or_else(|| xft_scale(&conn, screen.root));
        let size = ((1280.0 * scale) as u32, (800.0 * scale) as u32);
        let window = conn.generate_id()?;
        let events = EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY | EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION | EventMask::FOCUS_CHANGE;
        conn.create_window(
            screen.root_depth,
            window,
            screen.root,
            0,
            0,
            size.0 as u16,
            size.1 as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().background_pixel(0x1a1310).event_mask(events),
        )?;
        let atom = |name: &str| -> anyhow::Result<xproto::Atom> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
        let (protocols, delete, net_name, utf8) = (atom("WM_PROTOCOLS")?, atom("WM_DELETE_WINDOW")?, atom("_NET_WM_NAME")?, atom("UTF8_STRING")?);
        conn.change_property32(PropMode::REPLACE, window, protocols, AtomEnum::ATOM, &[delete])?;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"Zydra")?;
        conn.change_property8(PropMode::REPLACE, window, net_name, utf8, "Zydra".as_bytes())?;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"zydra\0Zydra\0")?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, window, &xproto::CreateGCAux::new().graphics_exposures(0))?;
        let shm = conn.extension_information(shm::X11_EXTENSION_NAME)?.is_some() && conn.shm_query_version()?.reply().is_ok_and(|version| (version.major_version, version.minor_version) >= (1, 2));
        // The cursor font's left_ptr, sb_h_double_arrow, sb_v_double_arrow.
        let font = conn.generate_id()?;
        conn.open_font(font, b"cursor")?;
        let mut cursors = [0; 3];
        for (cursor, glyph) in cursors.iter_mut().zip([68u16, 108, 116]) {
            *cursor = conn.generate_id()?;
            conn.create_glyph_cursor(*cursor, font, font, glyph, glyph + 1, 0, 0, 0, 0xffff, 0xffff, 0xffff)?;
        }
        conn.close_font(font)?;
        conn.change_window_attributes(window, &xproto::ChangeWindowAttributesAux::new().cursor(cursors[0]))?;
        let setup = conn.setup();
        let (min_code, max_code) = (setup.min_keycode, setup.max_keycode);
        let mapping = conn.get_keyboard_mapping(min_code, max_code - min_code + 1)?.reply()?;
        let keymap = xkb::enable(&conn).and_then(|()| Keymap::load(&conn)).inspect_err(|error| crate::session::log(format_args!("window: {error:#}; the core keyboard mapping"))).ok();
        conn.map_window(window)?;
        conn.flush()?;
        Ok(Self {
            depth: screen.root_depth,
            conn,
            window,
            gc,
            delete,
            protocols,
            size,
            scale,
            shm,
            segment: None,
            in_flight: 0,
            per_code: usize::from(mapping.keysyms_per_keycode),
            keymap,
            keysyms: mapping.keysyms,
            down: Default::default(),
            min_code,
            state: 0,
            cursors,
            cursor: Cursor::Default,
            started: false,
        })
    }

    fn segment(&mut self, width: u32, height: u32) -> anyhow::Result<()> {
        if self.segment.as_ref().is_some_and(|segment| (segment.width, segment.height) == (width, height)) {
            return Ok(());
        }
        if let Some(old) = self.segment.take() {
            self.conn.shm_detach(old.seg)?;
            // SAFETY: the mapping made for that segment.
            unsafe { libc::munmap(old.map.cast(), old.len) };
        }
        let len = width as usize * height as usize * 4;
        // SAFETY: memfd_create with a static NUL-terminated name.
        let raw = unsafe { libc::memfd_create(c"zydra-window".as_ptr(), libc::MFD_CLOEXEC) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error()).context("memfd_create");
        }
        // SAFETY: a fresh descriptor this process owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: ftruncate and a shared mapping of the descriptor just made.
        let map = unsafe {
            if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) != 0 {
                return Err(std::io::Error::last_os_error()).context("ftruncate");
            }
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("mmap");
        }
        let seg = self.conn.generate_id()?;
        self.conn.shm_attach_fd(seg, fd, true)?;
        self.segment = Some(Segment { seg, map: map.cast(), len, width, height });
        Ok(())
    }

    fn key(&self, code: u8, state: u16, action: KeyAction) -> Option<WinEvent> {
        let keysym = match &self.keymap {
            Some(keymap) => keymap.keysym(code, state)?,
            None => self.core_keysym(code, state)?,
        };
        super::keys::key(u32::from(code) - 8, keysym, mods_of(state), action).map(WinEvent::Key)
    }

    fn core_keysym(&self, code: u8, state: u16) -> Option<u32> {
        let index = usize::from(code.checked_sub(self.min_code)?) * self.per_code;
        let syms = self.keysyms.get(index..index + self.per_code.min(2))?;
        let shift = state & u16::from(xproto::KeyButMask::SHIFT) != 0;
        let lock = state & u16::from(xproto::KeyButMask::LOCK) != 0;
        let base = *syms.first()?;
        let shifted = syms.get(1).copied().filter(|sym| *sym != 0).unwrap_or(base);
        let letter = xkeysym::Keysym::new(base).key_char().is_some_and(char::is_alphabetic);
        let keysym = if shift != (lock && letter) { shifted } else { base };
        // An unshifted letter's lowercase when the map gives only capitals.
        Some(match xkeysym::Keysym::new(keysym).key_char() {
            Some(character) if character.is_ascii_uppercase() && !(shift != (lock && letter)) => character.to_ascii_lowercase() as u32,
            _ => keysym,
        })
    }
}

fn mods_of(state: u16) -> u8 {
    let held = |mask: xproto::KeyButMask| state & u16::from(mask) != 0;
    (if held(xproto::KeyButMask::SHIFT) { mods::SHIFT } else { 0 })
        | (if held(xproto::KeyButMask::CONTROL) { mods::CTRL } else { 0 })
        | (if held(xproto::KeyButMask::MOD1) { mods::ALT } else { 0 })
        | (if held(xproto::KeyButMask::MOD4) { mods::SUPER } else { 0 })
}

impl Backend for X11 {
    fn fd(&self) -> RawFd {
        self.conn.stream().as_raw_fd()
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.conn.flush()?;
        Ok(())
    }

    fn dispatch(&mut self, out: &mut Vec<WinEvent>) -> anyhow::Result<()> {
        if !self.started {
            self.started = true;
            out.push(WinEvent::Configure { width: self.size.0, height: self.size.1, scale: self.scale });
        }
        let button = |detail: u8| match detail {
            1 => Some(Button::Left),
            2 => Some(Button::Middle),
            3 => Some(Button::Right),
            8 => Some(Button::Back),
            9 => Some(Button::Forward),
            _ => None,
        };
        while let Some(event) = self.conn.poll_for_event()? {
            match event {
                Event::Expose(expose) if expose.count == 0 => out.push(WinEvent::Redraw),
                Event::ConfigureNotify(configure) => {
                    let size = (u32::from(configure.width), u32::from(configure.height));
                    if size != self.size {
                        self.size = size;
                        out.push(WinEvent::Configure { width: size.0, height: size.1, scale: self.scale });
                    }
                }
                Event::ClientMessage(message) if message.type_ == self.protocols && message.data.as_data32()[0] == self.delete => out.push(WinEvent::Close),
                Event::KeyPress(key) => {
                    self.state = key.state.into();
                    let action = if self.down.insert(key.detail) { KeyAction::Press } else { KeyAction::Repeat };
                    out.extend(self.key(key.detail, key.state.into(), action));
                }
                Event::KeyRelease(key) => {
                    self.state = key.state.into();
                    self.down.remove(&key.detail);
                    out.extend(self.key(key.detail, key.state.into(), KeyAction::Release));
                }
                Event::ButtonPress(press) => {
                    self.state = press.state.into();
                    let (x, y) = (f64::from(press.event_x), f64::from(press.event_y));
                    match press.detail {
                        4 => out.push(WinEvent::Wheel { x, y, dx: 0, dy: 1 }),
                        5 => out.push(WinEvent::Wheel { x, y, dx: 0, dy: -1 }),
                        6 => out.push(WinEvent::Wheel { x, y, dx: -1, dy: 0 }),
                        7 => out.push(WinEvent::Wheel { x, y, dx: 1, dy: 0 }),
                        detail => out.extend(button(detail).map(|button| WinEvent::Pointer { x, y, action: PointerAction::Press, button })),
                    }
                }
                Event::ButtonRelease(release) => {
                    self.state = release.state.into();
                    let (x, y) = (f64::from(release.event_x), f64::from(release.event_y));
                    out.extend(button(release.detail).map(|button| WinEvent::Pointer { x, y, action: PointerAction::Release, button }));
                }
                Event::MotionNotify(motion) => {
                    self.state = motion.state.into();
                    out.push(WinEvent::Pointer { x: f64::from(motion.event_x), y: f64::from(motion.event_y), action: PointerAction::Move, button: Button::None });
                }
                // Releases elsewhere are not told.
                Event::FocusOut(_) => self.down.clear(),
                Event::ShmCompletion(_) => self.in_flight = self.in_flight.saturating_sub(1),
                // Another keyboard, or another layout set on this one.
                Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => match Keymap::load(&self.conn) {
                    Ok(keymap) => self.keymap = Some(keymap),
                    Err(error) => crate::session::log(format_args!("window: the keymap: {error:#}")),
                },
                Event::MappingNotify(_) if self.keymap.is_none() => {
                    let setup = self.conn.setup();
                    let (min_code, max_code) = (setup.min_keycode, setup.max_keycode);
                    if let Ok(mapping) = self.conn.get_keyboard_mapping(min_code, max_code - min_code + 1)?.reply() {
                        self.per_code = usize::from(mapping.keysyms_per_keycode);
                        self.keysyms = mapping.keysyms;
                    }
                }
                Event::Error(error) => return Err(anyhow!("X11: {error:?}")),
                _ => {}
            }
        }
        Ok(())
    }

    fn can_present(&self) -> bool {
        self.in_flight == 0
    }

    fn present(&mut self, fb: &Fb, damage: &[PxRect]) -> anyhow::Result<()> {
        let bounds = fb.bounds();
        if !self.shm {
            // Core PutImage, a band of rows at a time under the request limit.
            let limit = (self.conn.maximum_request_bytes() / 2).max(4096);
            for rect in damage.iter().map(|rect| rect.intersect(bounds)).filter(|rect| !rect.is_empty()) {
                let rows = (limit / (rect.w as usize * 4)).max(1) as u32;
                let mut y = rect.y as u32;
                while y < rect.bottom() as u32 {
                    let band = rows.min(rect.bottom() as u32 - y);
                    let mut bytes = Vec::with_capacity(rect.w as usize * 4 * band as usize);
                    for row in y..y + band {
                        bytes.extend_from_slice(fb.row_bytes(row, rect.x as u32, rect.w));
                    }
                    self.conn.put_image(ImageFormat::Z_PIXMAP, self.window, self.gc, rect.w as u16, band as u16, rect.x as i16, y as i16, 0, self.depth, &bytes)?;
                    y += band;
                }
            }
            return Ok(());
        }
        self.segment(fb.width, fb.height)?;
        let Some(segment) = &self.segment else { return Ok(()) };
        let stride = fb.width as usize * 4;
        for rect in damage.iter().map(|rect| rect.intersect(bounds)).filter(|rect| !rect.is_empty()) {
            for y in rect.y..rect.bottom() {
                let bytes = fb.row_bytes(y as u32, rect.x as u32, rect.w);
                // SAFETY: the row lies inside the mapping, sized for this picture.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), segment.map.add(y as usize * stride + rect.x as usize * 4), bytes.len()) };
            }
        }
        let rects: Vec<PxRect> = damage.iter().map(|rect| rect.intersect(bounds)).filter(|rect| !rect.is_empty()).collect();
        for (index, rect) in rects.iter().enumerate() {
            let last = index + 1 == rects.len();
            self.conn.shm_put_image(
                self.window,
                self.gc,
                fb.width as u16,
                fb.height as u16,
                rect.x as u16,
                rect.y as u16,
                rect.w as u16,
                rect.h as u16,
                rect.x as i16,
                rect.y as i16,
                self.depth,
                ImageFormat::Z_PIXMAP.into(),
                last,
                segment.seg,
                0,
            )?;
        }
        if !rects.is_empty() {
            self.in_flight += 1;
        }
        Ok(())
    }

    fn set_cursor(&mut self, cursor: Cursor) {
        if self.cursor == cursor {
            return;
        }
        self.cursor = cursor;
        let glyph = match cursor {
            Cursor::Default | Cursor::Text | Cursor::Pointer => self.cursors[0],
            Cursor::ColResize => self.cursors[1],
            Cursor::RowResize => self.cursors[2],
        };
        let _ = self.conn.change_window_attributes(self.window, &xproto::ChangeWindowAttributesAux::new().cursor(glyph));
    }

    fn mods(&self) -> u8 {
        mods_of(self.state)
    }

    fn name(&self) -> &'static str {
        "X11"
    }
}

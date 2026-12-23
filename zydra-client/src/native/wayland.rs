// SPDX-License-Identifier: AGPL-3.0-only
//! The native window on Wayland: an xdg-shell toplevel with server-side
//! decorations where the compositor offers them (niri does), two `wl_shm`
//! buffers in one memfd, each frame's damaged rects copied in from the
//! [`Fb`] (plus what the other buffer missed meanwhile), presented on the
//! compositor's frame callback. Fractional scale through
//! `wp_fractional_scale_v1` and `wp_viewporter` (the buffer at device
//! pixels, the surface at logical ones), else the surface's preferred
//! integer scale. Keys through xkbcommon from the compositor's keymap,
//! with the compositor's repeat rate; the pointer's shape through
//! `wp_cursor_shape_v1`.

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use xkbcommon::xkb;
use zydra_proto::input::{Button, KeyAction, PointerAction, mods};

use super::fb::{Fb, PxRect};
use super::view::Cursor;
use super::{Backend, WinEvent};

/// The window's logical size until the compositor picks one.
const DEFAULT_SIZE: (u32, u32) = (1280, 800);

struct Buffer {
    buffer: wl_buffer::WlBuffer,
    busy: bool,
    /// Rects drawn into the other buffer since this one was last updated.
    stale: Vec<PxRect>,
}

/// One memfd holding both buffers, mapped.
struct Pool {
    pool: wl_shm_pool::WlShmPool,
    map: *mut u8,
    len: usize,
    width: u32,
    height: u32,
    buffers: Vec<Buffer>,
    _fd: OwnedFd,
}

impl Drop for Pool {
    fn drop(&mut self) {
        for buffer in &self.buffers {
            buffer.buffer.destroy();
        }
        self.pool.destroy();
        // SAFETY: map and len are what mmap returned for this pool.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

struct Repeat {
    evdev: u32,
    keysym: u32,
    next: Instant,
}

struct State {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    viewport: Option<wp_viewport::WpViewport>,
    cursor_shapes: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    cursor_device: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// Logical size from the last configure.
    logical: (u32, u32),
    pending: Option<(u32, u32)>,
    configured: bool,
    /// Scale in 120ths (fractional) or whole (`buffer_scale`).
    fractional: Option<u32>,
    buffer_scale: i32,
    frame_pending: bool,
    pool: Option<Pool>,
    xkb_context: xkb::Context,
    xkb: Option<(xkb::Keymap, xkb::State)>,
    mods: u8,
    repeat_rate: u32,
    repeat_delay: u32,
    repeat: Option<Repeat>,
    pointer_at: (f64, f64),
    enter_serial: u32,
    cursor: Cursor,
    wheel: (f64, f64),
    wheel_discrete: (i32, i32),
    events: Vec<WinEvent>,
}

impl State {
    fn scale(&self) -> f64 {
        match self.fractional {
            Some(scale) => f64::from(scale) / 120.0,
            None => f64::from(self.buffer_scale.max(1)),
        }
    }

    fn device(&self) -> (u32, u32) {
        let scale = self.scale();
        ((f64::from(self.logical.0) * scale).round() as u32, (f64::from(self.logical.1) * scale).round() as u32)
    }

    fn configure_event(&mut self) {
        let (width, height) = self.device();
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(self.logical.0 as i32, self.logical.1 as i32);
        }
        if self.fractional.is_none() {
            self.surface.set_buffer_scale(self.buffer_scale.max(1));
        }
        self.events.push(WinEvent::Configure { width, height, scale: self.scale() });
    }

    fn set_shape(&self) {
        use wp_cursor_shape_device_v1::Shape;
        if let Some(device) = &self.cursor_device {
            let shape = match self.cursor {
                Cursor::Default => Shape::Default,
                Cursor::ColResize => Shape::ColResize,
                Cursor::RowResize => Shape::RowResize,
                Cursor::Text => Shape::Text,
                Cursor::Pointer => Shape::Pointer,
            };
            device.set_shape(self.enter_serial, shape);
        }
    }

    fn key(&mut self, evdev: u32, action: KeyAction) {
        let Some((_, state)) = &self.xkb else { return };
        let keysym = state.key_get_one_sym(xkb::Keycode::new(evdev + 8)).raw();
        if let Some(key) = super::keys::key(evdev, keysym, self.mods, action) {
            self.events.push(WinEvent::Key(key));
        }
    }
}

pub struct Wayland {
    conn: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    state: State,
}

fn bind<I: wayland_client::Proxy + 'static>(globals: &GlobalList, qh: &QueueHandle<State>, versions: std::ops::RangeInclusive<u32>) -> Option<I>
where
    State: Dispatch<I, ()>,
{
    globals.bind::<I, State, ()>(qh, versions, ()).ok()
}

impl Wayland {
    pub fn connect() -> anyhow::Result<Self> {
        let conn = Connection::connect_to_env().context("no Wayland display")?;
        let (globals, queue) = registry_queue_init::<State>(&conn).context("the Wayland registry")?;
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = bind(&globals, &qh, 4..=6).ok_or_else(|| anyhow!("no wl_compositor 4"))?;
        let shm: wl_shm::WlShm = bind(&globals, &qh, 1..=1).ok_or_else(|| anyhow!("no wl_shm"))?;
        let wm_base: xdg_wm_base::XdgWmBase = bind(&globals, &qh, 1..=5).ok_or_else(|| anyhow!("no xdg_wm_base"))?;
        let seat: Option<wl_seat::WlSeat> = bind(&globals, &qh, 5..=7);
        let decorations: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1> = bind(&globals, &qh, 1..=1);
        let fractional: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1> = bind(&globals, &qh, 1..=1);
        let viewporter: Option<wp_viewporter::WpViewporter> = bind(&globals, &qh, 1..=1);
        let cursor_shapes: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1> = bind(&globals, &qh, 1..=1);

        let surface = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title("Zydra".into());
        toplevel.set_app_id("sh.zydra.Zydra".into());
        if let Some(decorations) = &decorations {
            decorations.get_toplevel_decoration(&toplevel, &qh, ()).set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        }
        let (viewport, fractional_on) = match (&fractional, &viewporter) {
            (Some(fractional), Some(viewporter)) => {
                fractional.get_fractional_scale(&surface, &qh, ());
                (Some(viewporter.get_viewport(&surface, &qh, ())), true)
            }
            _ => (None, false),
        };
        surface.commit();
        let state = State {
            compositor,
            shm,
            surface,
            toplevel,
            viewport,
            cursor_shapes,
            cursor_device: None,
            pointer: None,
            keyboard: None,
            logical: DEFAULT_SIZE,
            pending: None,
            configured: false,
            fractional: fractional_on.then_some(120),
            buffer_scale: 1,
            frame_pending: false,
            pool: None,
            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb: None,
            mods: 0,
            repeat_rate: 25,
            repeat_delay: 600,
            repeat: None,
            pointer_at: (0.0, 0.0),
            enter_serial: 0,
            cursor: Cursor::Default,
            wheel: (0.0, 0.0),
            wheel_discrete: (0, 0),
            events: Vec::new(),
        };
        let _ = (&seat, &xdg);
        let mut wayland = Self { conn, queue, qh, state };
        // The first configure (and the scale) before the first frame.
        while !wayland.state.configured {
            wayland.queue.blocking_dispatch(&mut wayland.state).context("waiting for the first configure")?;
        }
        Ok(wayland)
    }

    /// Two buffers of the device size, made anew when it changes.
    fn ensure_pool(&mut self, width: u32, height: u32) -> anyhow::Result<()> {
        if self.state.pool.as_ref().is_some_and(|pool| (pool.width, pool.height) == (width, height)) {
            return Ok(());
        }
        self.state.pool = None;
        let stride = width as usize * 4;
        let one = stride * height as usize;
        let len = one * 2;
        // SAFETY: memfd_create with a static NUL-terminated name.
        let raw = unsafe { libc::memfd_create(c"zydra-window".as_ptr(), libc::MFD_CLOEXEC) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error()).context("memfd_create");
        }
        // SAFETY: memfd_create returned a fresh descriptor this process owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: ftruncate on the descriptor just made.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(std::io::Error::last_os_error()).context("ftruncate");
        }
        // SAFETY: a shared read-write mapping of the whole file just sized.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("mmap");
        }
        let pool = self.state.shm.create_pool(fd.as_fd(), len as i32, &self.qh, ());
        let buffers = (0..2)
            .map(|index| Buffer {
                buffer: pool.create_buffer((index * one) as i32, width as i32, height as i32, stride as i32, wl_shm::Format::Xrgb8888, &self.qh, index),
                busy: false,
                stale: vec![PxRect::new(0, 0, width, height)],
            })
            .collect();
        self.state.pool = Some(Pool { pool, map: map.cast(), len, width, height, buffers, _fd: fd });
        Ok(())
    }
}

impl Backend for Wayland {
    fn fd(&self) -> RawFd {
        self.conn.backend().poll_fd().as_raw_fd()
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        match self.conn.flush() {
            Ok(()) => Ok(()),
            Err(wayland_client::backend::WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(anyhow!("Wayland: {error}")),
        }
    }

    fn dispatch(&mut self, out: &mut Vec<WinEvent>) -> anyhow::Result<()> {
        self.queue.dispatch_pending(&mut self.state).map_err(|error| anyhow!("Wayland: {error}"))?;
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(anyhow!("Wayland: {error}")),
            }
        }
        self.queue.dispatch_pending(&mut self.state).map_err(|error| anyhow!("Wayland: {error}"))?;
        out.append(&mut self.state.events);
        Ok(())
    }

    fn can_present(&self) -> bool {
        !self.state.frame_pending && self.state.pool.as_ref().is_none_or(|pool| pool.buffers.iter().any(|buffer| !buffer.busy))
    }

    fn present(&mut self, fb: &Fb, damage: &[PxRect]) -> anyhow::Result<()> {
        self.ensure_pool(fb.width, fb.height)?;
        let qh = self.qh.clone();
        let state = &mut self.state;
        let Some(pool) = state.pool.as_mut() else { return Ok(()) };
        let Some(index) = pool.buffers.iter().position(|buffer| !buffer.busy) else { return Ok(()) };
        let stride = fb.width as usize * 4;
        let one = stride * fb.height as usize;
        let bounds = fb.bounds();
        let mut rects: Vec<PxRect> = std::mem::take(&mut pool.buffers[index].stale);
        rects.extend_from_slice(damage);
        if rects.len() > 32 {
            rects = vec![bounds];
        }
        for rect in &rects {
            let rect = rect.intersect(bounds);
            for y in rect.y..rect.bottom() {
                let bytes = fb.row_bytes(y as u32, rect.x as u32, rect.w);
                let at = index * one + y as usize * stride + rect.x as usize * 4;
                // SAFETY: at + bytes.len() stays inside buffer `index` of the
                // mapping (rect is within the picture this pool was made for).
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), pool.map.add(at), bytes.len()) };
            }
        }
        for (other, buffer) in pool.buffers.iter_mut().enumerate() {
            if other != index {
                buffer.stale.extend_from_slice(damage);
            }
        }
        let buffer = &mut pool.buffers[index];
        buffer.busy = true;
        state.surface.attach(Some(&buffer.buffer), 0, 0);
        for rect in damage {
            state.surface.damage_buffer(rect.x, rect.y, rect.w as i32, rect.h as i32);
        }
        state.surface.frame(&qh, ());
        state.frame_pending = true;
        state.surface.commit();
        Ok(())
    }

    fn set_cursor(&mut self, cursor: Cursor) {
        if self.state.cursor != cursor {
            self.state.cursor = cursor;
            self.state.set_shape();
        }
    }

    fn mods(&self) -> u8 {
        self.state.mods
    }

    fn deadline(&self) -> Option<Instant> {
        self.state.repeat.as_ref().map(|repeat| repeat.next)
    }

    fn tick(&mut self, now: Instant, out: &mut Vec<WinEvent>) {
        let state = &mut self.state;
        let Some(repeat) = &mut state.repeat else { return };
        if now < repeat.next || state.repeat_rate == 0 {
            return;
        }
        repeat.next = now + Duration::from_millis(u64::from(1000 / state.repeat_rate.max(1)));
        let (evdev, keysym) = (repeat.evdev, repeat.keysym);
        if let Some(key) = super::keys::key(evdev, keysym, state.mods, KeyAction::Repeat) {
            out.push(WinEvent::Key(key));
        }
    }

    fn name(&self) -> &'static str {
        "Wayland"
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

/// Objects whose events the window has no use for.
macro_rules! ignore {
    ($($interface:ty),*) => {$(
        impl Dispatch<$interface, ()> for State {
            fn event(_: &mut Self, _: &$interface, _: <$interface as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}

ignore!(
    wl_compositor::WlCompositor,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_viewporter::WpViewporter,
    wp_viewport::WpViewport,
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    wp_cursor_shape_device_v1::WpCursorShapeDeviceV1
);

impl Dispatch<wl_buffer::WlBuffer, usize> for State {
    fn event(state: &mut Self, _: &wl_buffer::WlBuffer, event: wl_buffer::Event, index: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event
            && let Some(buffer) = state.pool.as_mut().and_then(|pool| pool.buffers.get_mut(*index))
        {
            buffer.busy = false;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(state: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = event {
            state.frame_pending = false;
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(state: &mut Self, _: &wl_surface::WlSurface, event: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_surface::Event::PreferredBufferScale { factor } = event
            && state.fractional.is_none()
            && factor != state.buffer_scale
        {
            state.buffer_scale = factor.max(1);
            if state.configured {
                state.configure_event();
            }
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for State {
    fn event(state: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && state.fractional != Some(scale)
        {
            state.fractional = Some(scale.max(1));
            if state.configured {
                state.configure_event();
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(_: &mut Self, base: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(state: &mut Self, surface: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            let size = state.pending.take().unwrap_or(state.logical);
            if !state.configured || size != state.logical {
                state.logical = size;
                state.configured = true;
                state.configure_event();
            } else {
                state.events.push(WinEvent::Redraw);
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(state: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                let width = if width > 0 { width as u32 } else { state.logical.0 };
                let height = if height > 0 { height as u32 } else { state.logical.1 };
                state.pending = Some((width, height));
            }
            xdg_toplevel::Event::Close => state.events.push(WinEvent::Close),
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(state: &mut Self, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(capabilities) } = event {
            if capabilities.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                let pointer = seat.get_pointer(qh, ());
                state.cursor_device = state.cursor_shapes.as_ref().map(|shapes| shapes.get_pointer(&pointer, qh, ()));
                state.pointer = Some(pointer);
            }
            if capabilities.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(state: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let scale = state.scale();
        match event {
            wl_pointer::Event::Enter { serial, surface_x, surface_y, .. } => {
                state.enter_serial = serial;
                state.pointer_at = (surface_x * scale, surface_y * scale);
                state.set_shape();
                let (x, y) = state.pointer_at;
                state.events.push(WinEvent::Pointer { x, y, action: PointerAction::Move, button: Button::None });
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                state.pointer_at = (surface_x * scale, surface_y * scale);
                let (x, y) = state.pointer_at;
                state.events.push(WinEvent::Pointer { x, y, action: PointerAction::Move, button: Button::None });
            }
            wl_pointer::Event::Button { button, state: pressed, .. } => {
                let button = match button {
                    0x110 => Button::Left,
                    0x111 => Button::Right,
                    0x112 => Button::Middle,
                    0x113 => Button::Back,
                    0x114 => Button::Forward,
                    _ => return,
                };
                let action = match pressed {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => PointerAction::Press,
                    _ => PointerAction::Release,
                };
                let (x, y) = state.pointer_at;
                state.events.push(WinEvent::Pointer { x, y, action, button });
            }
            wl_pointer::Event::Axis { axis, value, .. } => match axis {
                WEnum::Value(wl_pointer::Axis::VerticalScroll) => state.wheel.1 += value,
                WEnum::Value(wl_pointer::Axis::HorizontalScroll) => state.wheel.0 += value,
                _ => {}
            },
            wl_pointer::Event::AxisDiscrete { axis, discrete } => match axis {
                WEnum::Value(wl_pointer::Axis::VerticalScroll) => state.wheel_discrete.1 += discrete,
                WEnum::Value(wl_pointer::Axis::HorizontalScroll) => state.wheel_discrete.0 += discrete,
                _ => {}
            },
            wl_pointer::Event::Frame => {
                // A notch is one row; a touchpad's 15 px are one too. Positive
                // `dy` in the protocol scrolls toward older content (up).
                let step = |discrete: i32, value: f64| if discrete != 0 { discrete } else { (value / 15.0).trunc() as i32 };
                let (dx, dy) = (step(state.wheel_discrete.0, state.wheel.0), step(state.wheel_discrete.1, state.wheel.1));
                if dx != 0 || dy != 0 {
                    let (x, y) = state.pointer_at;
                    state.events.push(WinEvent::Wheel { x, y, dx: dx as i16, dy: -dy as i16 });
                    if state.wheel_discrete == (0, 0) {
                        state.wheel.0 -= f64::from(dx) * 15.0;
                        state.wheel.1 -= f64::from(dy) * 15.0;
                    } else {
                        state.wheel = (0.0, 0.0);
                    }
                }
                state.wheel_discrete = (0, 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(state: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => {
                // SAFETY: the compositor's keymap fd and size, as the protocol gives them.
                if let Ok(Some(keymap)) = unsafe { xkb::Keymap::new_from_fd(&state.xkb_context, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) } {
                    let xkb_state = xkb::State::new(&keymap);
                    state.xkb = Some((keymap, xkb_state));
                }
            }
            wl_keyboard::Event::Key { key, state: pressed, .. } => {
                let press = matches!(pressed, WEnum::Value(wl_keyboard::KeyState::Pressed));
                state.key(key, if press { KeyAction::Press } else { KeyAction::Release });
                if press {
                    let keycode = xkb::Keycode::new(key + 8);
                    let repeats = state.xkb.as_ref().is_some_and(|(keymap, _)| keymap.key_repeats(keycode));
                    let keysym = state.xkb.as_ref().map_or(0, |(_, xkb_state)| xkb_state.key_get_one_sym(keycode).raw());
                    state.repeat = (repeats && state.repeat_rate > 0).then(|| Repeat { evdev: key, keysym, next: Instant::now() + Duration::from_millis(u64::from(state.repeat_delay)) });
                } else if state.repeat.as_ref().is_some_and(|repeat| repeat.evdev == key) {
                    state.repeat = None;
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                if let Some((_, xkb_state)) = &mut state.xkb {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    let active = |name: &str| xkb_state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
                    state.mods = (if active(xkb::MOD_NAME_SHIFT) { mods::SHIFT } else { 0 })
                        | (if active(xkb::MOD_NAME_ALT) { mods::ALT } else { 0 })
                        | (if active(xkb::MOD_NAME_CTRL) { mods::CTRL } else { 0 })
                        | (if active(xkb::MOD_NAME_LOGO) { mods::SUPER } else { 0 });
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_rate = rate.max(0) as u32;
                state.repeat_delay = delay.max(0) as u32;
            }
            wl_keyboard::Event::Leave { .. } => state.repeat = None,
            _ => {}
        }
    }
}

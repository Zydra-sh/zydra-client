// SPDX-License-Identifier: AGPL-3.0-only
//! The scale GUI apps draw at on the private display: the user's screen's,
//! so an app in a tile is as large as the same app in a window of its own
//! beside the terminal, its pixels 1:1 with the tile's.
//!
//! The terminal's cell height says nothing about it: a 29 px cell is an
//! 11 pt font at 1.5x or a 16 pt font at 1x, and the owner's 13x29 px cells
//! on a 1x screen made every app 1.5x ("zoomed in", 2026-12-14). In order:
//! `ZYDRA_GUI_SCALE`; the session's own `GDK_SCALE` x `GDK_DPI_SCALE` or
//! `QT_SCALE_FACTOR`; the Wayland compositor's outputs (each output's mode
//! against its logical size, `zxdg_output_v1`, so fractional scales count;
//! else `wl_output.scale`); the user's X display's `Xft.dpi`; else 1.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// The scale for apps on a terminal whose cells are `cell_height` px tall.
pub fn host(cell_height: u16) -> f32 {
    let parse = |name: &str| std::env::var(name).ok().and_then(|value| value.trim().parse::<f32>().ok()).filter(|scale| (0.5..=4.0).contains(scale));
    if let Some(scale) = parse("ZYDRA_GUI_SCALE") {
        return scale;
    }
    if let Some(scale) = parse("GDK_SCALE") {
        return clamp(scale * parse("GDK_DPI_SCALE").unwrap_or(1.0));
    }
    if let Some(scale) = parse("QT_SCALE_FACTOR") {
        return clamp(scale);
    }
    if let Some(scale) = wayland_outputs().ok().and_then(|scales| pick(&scales, cell_height)) {
        return scale;
    }
    if let Some(dpi) = super::desk::user_dpi() {
        return clamp(dpi / 96.0);
    }
    1.0
}

fn clamp(scale: f32) -> f32 {
    ((scale * 100.0).round() / 100.0).clamp(1.0, 4.0)
}

/// One output's scale; with several that differ, the one under which the
/// terminal's cells are nearest a usual 1x terminal line (about 22 px),
/// so the guess only has to tell the screens apart.
fn pick(scales: &[f32], cell_height: u16) -> Option<f32> {
    let mut best: Option<f32> = None;
    for scale in scales.iter().copied().map(clamp) {
        let distance = |scale: f32| (f32::from(cell_height) / scale - 22.0).abs();
        if best.is_none_or(|best| distance(scale) < distance(best)) {
            best = Some(scale);
        }
    }
    best
}

/// The session's Wayland socket: `WAYLAND_DISPLAY`, relative to
/// `XDG_RUNTIME_DIR` unless absolute.
fn socket() -> Option<PathBuf> {
    let name = std::env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty())?;
    let path = PathBuf::from(name);
    if path.is_absolute() {
        return Some(path);
    }
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(path))
}

/// A Wayland wire-protocol writer and reader, enough for the registry,
/// `wl_output` and `zxdg_output_v1`.
struct Wire {
    stream: UnixStream,
    read: Vec<u8>,
    next_id: u32,
}

/// An event: the object, its opcode and its arguments' bytes.
struct Message {
    object: u32,
    opcode: u16,
    body: Vec<u8>,
}

impl Wire {
    fn request(&mut self, object: u32, opcode: u16, args: &[u8]) -> io::Result<()> {
        let size = 8 + args.len();
        let mut message = Vec::with_capacity(size);
        message.extend_from_slice(&object.to_ne_bytes());
        message.extend_from_slice(&(((size as u32) << 16) | u32::from(opcode)).to_ne_bytes());
        message.extend_from_slice(args);
        self.stream.write_all(&message)
    }

    fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    fn next(&mut self) -> io::Result<Message> {
        loop {
            if self.read.len() >= 8 {
                let object = u32::from_ne_bytes(self.read[0..4].try_into().unwrap_or_default());
                let word = u32::from_ne_bytes(self.read[4..8].try_into().unwrap_or_default());
                let size = (word >> 16) as usize;
                if size < 8 {
                    return Err(io::Error::other("bad Wayland message"));
                }
                if self.read.len() >= size {
                    let body = self.read[8..size].to_vec();
                    self.read.drain(..size);
                    return Ok(Message { object, opcode: word as u16, body });
                }
            }
            let mut buffer = [0u8; 4096];
            let count = self.stream.read(&mut buffer)?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.read.extend_from_slice(&buffer[..count]);
        }
    }

    /// Asks `wl_display.sync` and hands every event to `each` until its
    /// callback is done.
    fn roundtrip(&mut self, mut each: impl FnMut(&Message)) -> io::Result<()> {
        let callback = self.id();
        self.request(1, 0, &callback.to_ne_bytes())?;
        loop {
            let message = self.next()?;
            if message.object == 1 && message.opcode == 0 {
                return Err(io::Error::other("Wayland protocol error"));
            }
            if message.object == callback && message.opcode == 0 {
                return Ok(());
            }
            each(&message);
        }
    }
}

fn word(body: &[u8], at: usize) -> u32 {
    body.get(at..at + 4).and_then(|bytes| bytes.try_into().ok()).map_or(0, u32::from_ne_bytes)
}

/// A string argument at `at`: the text and where the next argument starts.
fn string(body: &[u8], at: usize) -> (String, usize) {
    let length = word(body, at) as usize;
    let text = body.get(at + 4..at + 4 + length.saturating_sub(1)).map(|bytes| String::from_utf8_lossy(bytes).into_owned()).unwrap_or_default();
    (text, at + 4 + length.div_ceil(4) * 4)
}

fn string_arg(text: &str) -> Vec<u8> {
    let mut out = ((text.len() + 1) as u32).to_ne_bytes().to_vec();
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out
}

#[derive(Default)]
struct Output {
    id: u32,
    xdg: u32,
    integer: i32,
    mode: (i32, i32),
    logical: (i32, i32),
}

impl Output {
    fn scale(&self) -> f32 {
        let (mode, logical) = (self.mode.0.max(self.mode.1), self.logical.0.max(self.logical.1));
        if mode > 0 && logical > 0 { mode as f32 / logical as f32 } else { self.integer.max(1) as f32 }
    }
}

/// Each output's scale, as the compositor says.
fn wayland_outputs() -> io::Result<Vec<f32>> {
    let path = socket().ok_or_else(|| io::Error::other("no Wayland session"))?;
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut wire = Wire { stream, read: Vec::new(), next_id: 1 };
    let registry = wire.id();
    wire.request(1, 1, &registry.to_ne_bytes())?;
    let mut globals: Vec<(u32, String, u32)> = Vec::new();
    wire.roundtrip(|message| {
        if message.object == registry && message.opcode == 0 {
            let name = word(&message.body, 0);
            let (interface, at) = string(&message.body, 4);
            globals.push((name, interface, word(&message.body, at)));
        }
    })?;
    let bind = |wire: &mut Wire, name: u32, interface: &str, version: u32| -> io::Result<u32> {
        let id = wire.id();
        let mut args = name.to_ne_bytes().to_vec();
        args.extend_from_slice(&string_arg(interface));
        args.extend_from_slice(&version.to_ne_bytes());
        args.extend_from_slice(&id.to_ne_bytes());
        wire.request(registry, 0, &args)?;
        Ok(id)
    };
    let mut outputs: Vec<Output> = Vec::new();
    for (name, interface, version) in &globals {
        if interface == "wl_output" {
            outputs.push(Output { id: bind(&mut wire, *name, "wl_output", (*version).min(2))?, ..Output::default() });
        }
    }
    if let Some((name, _, version)) = globals.iter().find(|(_, interface, _)| interface == "zxdg_output_manager_v1") {
        let manager = bind(&mut wire, *name, "zxdg_output_manager_v1", (*version).min(2))?;
        for output in &mut outputs {
            output.xdg = wire.id();
            let mut args = output.xdg.to_ne_bytes().to_vec();
            args.extend_from_slice(&output.id.to_ne_bytes());
            wire.request(manager, 1, &args)?;
        }
    }
    wire.roundtrip(|message| {
        for output in &mut outputs {
            match (message.object, message.opcode) {
                // wl_output.mode, the current one.
                (id, 1) if id == output.id && word(&message.body, 0) & 1 != 0 => output.mode = (word(&message.body, 4) as i32, word(&message.body, 8) as i32),
                (id, 3) if id == output.id => output.integer = word(&message.body, 0) as i32,
                // zxdg_output_v1.logical_size.
                (id, 1) if id == output.xdg => output.logical = (word(&message.body, 0) as i32, word(&message.body, 4) as i32),
                _ => {}
            }
        }
    })?;
    Ok(outputs.iter().map(Output::scale).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_scale_not_the_font_decides() {
        // The owner's 13x29 px cells on a 1x screen: 1, not 1.5.
        assert_eq!(pick(&[1.0], 29), Some(1.0));
        assert_eq!(pick(&[1.25], 29), Some(1.25));
        // A laptop at 2x and a monitor at 1x: the terminal's cells say
        // which one it is on.
        assert_eq!(pick(&[2.0, 1.0], 44), Some(2.0));
        assert_eq!(pick(&[2.0, 1.0], 22), Some(1.0));
        assert_eq!(pick(&[], 22), None);
        let output = Output { mode: (2880, 1800), logical: (1920, 1200), integer: 2, ..Output::default() };
        assert_eq!(output.scale(), 1.5);
        assert_eq!(Output { integer: 2, ..Output::default() }.scale(), 2.0);
    }

    #[test]
    fn strings_go_padded_with_their_nul() {
        assert_eq!(string_arg("wl_output"), [10, 0, 0, 0, b'w', b'l', b'_', b'o', b'u', b't', b'p', b'u', b't', 0, 0, 0]);
        let (text, next) = string(&string_arg("wl_output"), 0);
        assert_eq!((text.as_str(), next), ("wl_output", 16));
    }
}

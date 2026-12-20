// SPDX-License-Identifier: AGPL-3.0-only
//! What a desktop session gives an X app besides pictures, so an app on
//! its own display does not look or behave foreign:
//!
//! - **Looks.** The display is an XSETTINGS manager (`_XSETTINGS_S0`) with
//!   the user's GTK theme, icons, cursor, font and dark preference (read
//!   from `gsettings`, else the desktop portal's Settings), and the scale:
//!   `Gdk/WindowScalingFactor` and `Xft/DPI`. `RESOURCE_MANAGER` carries
//!   the Xft lines of the user's own X display (antialiasing, hinting,
//!   subpixel order) with the DPI, for Xlib and Qt apps. Fonts need
//!   nothing: the app reads the user's fontconfig as any app does.
//! - **Clipboard.** A copy in the app (a new `CLIPBOARD` owner, XFIXES)
//!   is read as UTF-8 and goes to the server, which hands it to the
//!   client's terminal clipboard. A paste from the terminal makes this
//!   thread the `CLIPBOARD` owner with the text, then presses Ctrl+V in
//!   the app, so long text arrives at once instead of typed key by key.

use std::io;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent, Window, WindowClass};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use super::xvfb::Address;

/// The most text one copy or paste carries (a property read whole, no
/// INCR transfers in the spike).
pub const MAX_TEXT: usize = 1 << 20;
/// How often the thread looks for a paste while X is quiet.
const IDLE: Duration = Duration::from_millis(30);

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// The looks the user's desktop has, for the app's display.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Looks {
    pub theme: Option<String>,
    /// `GTK_THEME` for the app: `NAME:dark` when the user prefers dark and
    /// the theme has no separate `-dark` theme.
    pub gtk_theme: Option<String>,
    pub icons: Option<String>,
    pub cursor: Option<String>,
    pub cursor_size: Option<u32>,
    /// Pango's "Family Size", as `font-name` has it.
    pub font: Option<String>,
    pub dark: bool,
    /// The whole-number part of the scale GTK draws at.
    pub window_scale: u32,
    /// Font DPI after the window scale (96 at 1x, 144 at 1.5x).
    pub dpi: u32,
    /// `Xft.*` lines of the user's X resources, the DPI left out.
    pub xft: Vec<(String, String)>,
}

impl Looks {
    /// The user's looks at `scale` (1.0, 1.5, 2.0 ...).
    pub fn of_user(scale: f32) -> Self {
        let read = |key: &str| setting("org.gnome.desktop.interface", key);
        let dark = read("color-scheme").is_some_and(|scheme| scheme.contains("dark")) || portal_prefers_dark();
        let window_scale = (scale.floor() as u32).max(1);
        let theme = read("gtk-theme").map(|theme| dark_variant(&theme, dark));
        // A theme with its dark variant inside (Adwaita's gtk-dark.css)
        // goes dark by `NAME:dark`; XSETTINGS has no name for it.
        let gtk_theme = theme.as_ref().filter(|theme| dark && !theme.ends_with("-dark")).map(|theme| format!("{theme}:dark"));
        Self {
            theme,
            gtk_theme,
            icons: read("icon-theme"),
            cursor: read("cursor-theme"),
            cursor_size: read("cursor-size").and_then(|size| size.parse().ok()),
            font: read("font-name"),
            dark,
            window_scale,
            dpi: (96.0 * scale).round() as u32,
            xft: user_xft(),
        }
    }

    /// The app's `RESOURCE_MANAGER`: the user's Xft lines and the DPI.
    pub fn resources(&self) -> String {
        let mut text = String::new();
        for (key, value) in &self.xft {
            text.push_str(&format!("{key}:\t{value}\n"));
        }
        if !self.xft.iter().any(|(key, _)| key == "Xft.antialias") {
            text.push_str("Xft.antialias:\t1\nXft.hinting:\t1\nXft.hintstyle:\thintslight\nXft.rgba:\tnone\n");
        }
        text.push_str(&format!("Xft.dpi:\t{}\n", self.dpi));
        if let Some(cursor) = &self.cursor {
            text.push_str(&format!("Xcursor.theme:\t{cursor}\n"));
        }
        if let Some(size) = self.cursor_size {
            text.push_str(&format!("Xcursor.size:\t{}\n", size * self.window_scale));
        }
        text
    }

    /// The `_XSETTINGS_SETTINGS` property (little-endian, serial 0).
    pub fn xsettings(&self) -> Vec<u8> {
        let mut settings: Vec<(&str, Value)> = Vec::new();
        let mut text = |name: &'static str, value: &Option<String>| {
            if let Some(value) = value {
                settings.push((name, Value::Text(value.clone())));
            }
        };
        text("Net/ThemeName", &self.theme);
        text("Net/IconThemeName", &self.icons);
        text("Gtk/CursorThemeName", &self.cursor);
        text("Gtk/FontName", &self.font);
        if let Some(size) = self.cursor_size {
            settings.push(("Gtk/CursorThemeSize", Value::Int(size as i32)));
        }
        let xft = |key: &str| self.xft.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str());
        settings.push(("Xft/Antialias", Value::Int(i32::from(xft("Xft.antialias").is_none_or(|value| value != "0" && value != "false")))));
        settings.push(("Xft/Hinting", Value::Int(i32::from(xft("Xft.hinting").is_none_or(|value| value != "0" && value != "false")))));
        settings.push(("Xft/HintStyle", Value::Text(xft("Xft.hintstyle").unwrap_or("hintslight").to_owned())));
        settings.push(("Xft/RGBA", Value::Text(xft("Xft.rgba").unwrap_or("none").to_owned())));
        // GTK draws at the window scale and divides the DPI back by it.
        settings.push(("Gdk/WindowScalingFactor", Value::Int(self.window_scale as i32)));
        settings.push(("Gdk/UnscaledDPI", Value::Int((self.dpi * 1024 / self.window_scale) as i32)));
        settings.push(("Xft/DPI", Value::Int((self.dpi * 1024) as i32)));
        encode_xsettings(&settings)
    }
}

enum Value {
    Int(i32),
    Text(String),
}

fn pad4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// The XSETTINGS wire format: byte order, serial, count, then each
/// setting's type, name, last-change serial and value, padded to 4.
fn encode_xsettings(settings: &[(&str, Value)]) -> Vec<u8> {
    let mut out = vec![0u8, 0, 0, 0];
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(settings.len() as u32).to_le_bytes());
    for (name, value) in settings {
        out.push(match value {
            Value::Int(_) => 0,
            Value::Text(_) => 1,
        });
        out.push(0);
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        pad4(&mut out);
        out.extend_from_slice(&0u32.to_le_bytes());
        match value {
            Value::Int(number) => out.extend_from_slice(&number.to_le_bytes()),
            Value::Text(text) => {
                out.extend_from_slice(&(text.len() as u32).to_le_bytes());
                out.extend_from_slice(text.as_bytes());
                pad4(&mut out);
            }
        }
    }
    out
}

/// A GNOME setting as text, unquoted: `gsettings`, else the desktop
/// portal's Settings (what Wayland desktops without dconf tools answer).
fn setting(schema: &str, key: &str) -> Option<String> {
    let output = |command: &mut Command| {
        let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output().ok().filter(|output| output.status.success())?;
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    if let Some(text) = output(Command::new("gsettings").args(["get", schema, key])) {
        return Some(text.trim_matches('\'').to_owned()).filter(|text| !text.is_empty());
    }
    let json = output(Command::new("busctl").args([
        "--user",
        "--json=short",
        "call",
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
        "ReadOne",
        "ss",
        schema,
        key,
    ]))?;
    portal_value(&json)
}

/// The value of busctl's JSON answer to `Settings.ReadOne`
/// (`{"type":"v","data":[{"type":"s","data":"Adwaita"}]}`), as text.
fn portal_value(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let inner = value.get("data")?.get(0)?.get("data")?;
    match inner {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The portal's `color-scheme`: 1 is "prefer dark".
fn portal_prefers_dark() -> bool {
    setting("org.freedesktop.appearance", "color-scheme").is_some_and(|value| value == "1")
}

/// `theme`'s separate dark theme (`NAME-dark`) when the user prefers dark
/// and one is installed.
fn dark_variant(theme: &str, dark: bool) -> String {
    if !dark || theme.ends_with("-dark") {
        return theme.to_owned();
    }
    let wanted = format!("{theme}-dark");
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("XDG_DATA_DIRS")
        .map(|dirs| std::env::split_paths(&dirs).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(std::path::PathBuf::from(&home).join(".themes"));
        dirs.push(std::path::PathBuf::from(home).join(".local/share"));
    }
    let installed = dirs.iter().any(|dir| dir.join("themes").join(&wanted).is_dir() || dir.join(&wanted).is_dir());
    if installed { wanted } else { theme.to_owned() }
}

/// The resources (`RESOURCE_MANAGER`) of the user's own X display, when
/// there is one (an X11 session, or Xwayland under Wayland).
fn user_resources() -> Option<String> {
    std::env::var_os("DISPLAY")?;
    let (connection, screen) = x11rb::connect(None).ok()?;
    let root = connection.setup().roots[screen].root;
    let reply = connection.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16).map_err(other).and_then(|cookie| cookie.reply().map_err(other)).ok()?;
    Some(String::from_utf8_lossy(&reply.value).into_owned())
}

/// The `Xft.*` resources of the user's own X display, the DPI left out.
fn user_xft() -> Vec<(String, String)> {
    user_resources().map(|resources| parse_xft(&resources)).unwrap_or_default()
}

/// The user's X display's `Xft.dpi`, when it sets one.
pub fn user_dpi() -> Option<f32> {
    parse_dpi(&user_resources()?)
}

fn parse_dpi(resources: &str) -> Option<f32> {
    resources.lines().filter_map(|line| line.split_once(':')).find(|(key, _)| key.trim() == "Xft.dpi").and_then(|(_, value)| value.trim().parse().ok()).filter(|dpi: &f32| (48.0..=480.0).contains(dpi))
}

fn parse_xft(resources: &str) -> Vec<(String, String)> {
    resources
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .filter(|(key, _)| key.starts_with("Xft.") && key != "Xft.dpi")
        .collect()
}

/// What the server asks of the thread.
pub enum Ask {
    /// Text the user pasted into an app's tile (focused already).
    Paste(String),
    /// The looks at a new scale (the terminal's cell size changed).
    Looks(Box<Looks>),
}

/// The thread's X state: its window, atoms and the text it holds.
struct Desk {
    connection: RustConnection,
    root: Window,
    window: Window,
    /// CLIPBOARD, UTF8_STRING, TARGETS, TEXT, ZYDRA_SELECTION.
    atoms: [u32; 5],
    /// `_XSETTINGS_SETTINGS`, on `window`.
    settings_atom: u32,
    /// The text this thread serves while it owns CLIPBOARD.
    held: Option<String>,
    /// Control_L's and v's keycodes, for the paste.
    control: u8,
    v: u8,
}

/// Sets the display's looks and runs the clipboard bridge until the
/// display goes or `copied` returns false. The looks are on the display
/// when this returns `Ok` (the app starts after it).
pub fn start(address: &Address, looks: &Looks, asks: Receiver<Ask>, copied: impl FnMut(String) -> bool + Send + 'static) -> io::Result<()> {
    let (connection, root) = super::x11::connect(address)?;
    let atom = |name: &[u8]| -> io::Result<u32> { Ok(connection.intern_atom(false, name).map_err(other)?.reply().map_err(other)?.atom) };
    let atoms = [atom(b"CLIPBOARD")?, atom(b"UTF8_STRING")?, atom(b"TARGETS")?, atom(b"TEXT")?, atom(b"ZYDRA_SELECTION")?];
    let (manager, settings_atom, selection) = (atom(b"MANAGER")?, atom(b"_XSETTINGS_SETTINGS")?, atom(b"_XSETTINGS_S0")?);
    let window = connection.generate_id().map_err(other)?;
    connection
        .create_window(0, window, root, -1, -1, 1, 1, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE))
        .map_err(other)?;
    connection.change_property8(PropMode::REPLACE, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, looks.resources().as_bytes()).map_err(other)?;
    connection.change_property8(PropMode::REPLACE, window, settings_atom, settings_atom, &looks.xsettings()).map_err(other)?;
    connection.set_selection_owner(window, selection, CURRENT_TIME).map_err(other)?;
    let announce = ClientMessageEvent::new(32, root, manager, [CURRENT_TIME, selection, window, 0, 0]);
    connection.send_event(false, root, EventMask::STRUCTURE_NOTIFY, announce).map_err(other)?;
    connection.xfixes_query_version(5, 0).map_err(other)?.reply().map_err(other)?;
    connection.xfixes_select_selection_input(window, atoms[0], SelectionEventMask::SET_SELECTION_OWNER).map_err(other)?;
    let (control, v) = keycodes(&connection)?;
    connection.sync().map_err(other)?;
    let mut desk = Desk { connection, root, window, atoms, settings_atom, held: None, control, v };
    std::thread::spawn(move || {
        if let Err(error) = desk.run(asks, copied) {
            eprintln!("zydra --local-server: an app's clipboard bridge ended: {error}");
        }
    });
    Ok(())
}

/// Control_L's and v's keycodes on the display's keyboard.
fn keycodes(connection: &RustConnection) -> io::Result<(u8, u8)> {
    let (min, max) = (connection.setup().min_keycode, connection.setup().max_keycode);
    let mapping = connection.get_keyboard_mapping(min, max - min + 1).map_err(other)?.reply().map_err(other)?;
    let per = usize::from(mapping.keysyms_per_keycode.max(1));
    let find = |keysym: u32| mapping.keysyms.chunks(per).position(|syms| syms.first() == Some(&keysym)).map(|index| min + index as u8);
    Ok((find(0xffe3).unwrap_or(37), find(0x76).unwrap_or(55)))
}

impl Desk {
    fn run(&mut self, asks: Receiver<Ask>, mut copied: impl FnMut(String) -> bool) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        loop {
            while let Some(event) = self.connection.poll_for_event().map_err(other)? {
                if let Some(text) = self.event(event)?
                    && !copied(text)
                {
                    return Ok(());
                }
            }
            match asks.try_recv() {
                Ok(Ask::Paste(text)) => self.paste(text)?,
                Ok(Ask::Looks(looks)) => self.looks(&looks)?,
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => {
                    let mut poll = libc::pollfd { fd: self.connection.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 };
                    // SAFETY: one valid pollfd.
                    unsafe {
                        libc::poll(&mut poll, 1, IDLE.as_millis() as i32);
                    }
                    if poll.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// One X event; the text of a copy the app made.
    fn event(&mut self, event: XEvent) -> io::Result<Option<String>> {
        let [clipboard, utf8, targets, text_atom, property] = self.atoms;
        match event {
            // Someone else owns CLIPBOARD now: ask for its text.
            XEvent::XfixesSelectionNotify(notify) if notify.owner != self.window && notify.owner != NONE => {
                self.held = None;
                self.connection.convert_selection(self.window, clipboard, utf8, property, notify.selection_timestamp).map_err(other)?;
                self.connection.flush().map_err(other)?;
            }
            XEvent::SelectionNotify(notify) if notify.requestor == self.window && notify.property != NONE => {
                let reply = self.connection.get_property(true, self.window, notify.property, AtomEnum::ANY, 0, (MAX_TEXT / 4) as u32).map_err(other)?.reply().map_err(other)?;
                if reply.type_ == utf8 || reply.type_ == u32::from(AtomEnum::STRING) {
                    let text = String::from_utf8_lossy(&reply.value).into_owned();
                    if !text.is_empty() {
                        return Ok(Some(text));
                    }
                }
            }
            // An app asks for the text this thread holds.
            XEvent::SelectionRequest(request) => {
                let held = self.held.as_deref().filter(|_| request.selection == clipboard);
                let answered = match held {
                    Some(_) if request.target == targets => {
                        self.connection.change_property32(PropMode::REPLACE, request.requestor, request.property, AtomEnum::ATOM, &[targets, utf8, AtomEnum::STRING.into(), text_atom]).map_err(other)?;
                        true
                    }
                    Some(text) if [utf8, text_atom, AtomEnum::STRING.into()].contains(&request.target) => {
                        let kind = if request.target == u32::from(AtomEnum::STRING) { AtomEnum::STRING.into() } else { utf8 };
                        self.connection.change_property8(PropMode::REPLACE, request.requestor, request.property, kind, text.as_bytes()).map_err(other)?;
                        true
                    }
                    _ => false,
                };
                let notify = SelectionNotifyEvent {
                    response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: if answered { request.property } else { NONE },
                };
                self.connection.send_event(false, request.requestor, EventMask::NO_EVENT, notify).map_err(other)?;
                self.connection.flush().map_err(other)?;
            }
            XEvent::SelectionClear(_) => self.held = None,
            _ => {}
        }
        Ok(None)
    }

    /// New looks for the apps: GTK reads XSETTINGS again when it changes;
    /// `RESOURCE_MANAGER` reaches apps started after.
    fn looks(&mut self, looks: &Looks) -> io::Result<()> {
        self.connection.change_property8(PropMode::REPLACE, self.root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, looks.resources().as_bytes()).map_err(other)?;
        self.connection.change_property8(PropMode::REPLACE, self.window, self.settings_atom, self.settings_atom, &looks.xsettings()).map_err(other)?;
        self.connection.flush().map_err(other)
    }

    /// Owns CLIPBOARD with `text`, then Ctrl+V in the app (on this
    /// connection, so the app asks only after the ownership landed).
    fn paste(&mut self, mut text: String) -> io::Result<()> {
        if text.len() > MAX_TEXT {
            let mut end = MAX_TEXT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        self.held = Some(text);
        self.connection.set_selection_owner(self.window, self.atoms[0], CURRENT_TIME).map_err(other)?;
        for (kind, code) in [(2u8, self.control), (2, self.v), (3, self.v), (3, self.control)] {
            self.connection.xtest_fake_input(kind, code, 0, self.root, 0, 0, 0).map_err(other)?;
        }
        self.connection.flush().map_err(other)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xsettings_carry_each_setting_padded_to_four_bytes() {
        let bytes = encode_xsettings(&[("Net/ThemeName", Value::Text("Adwaita-dark".into())), ("Xft/DPI", Value::Int(98304))]);
        assert_eq!(&bytes[..12], &[0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0]);
        // Type 1 (string), name length 13, the name padded to 16, serial 0,
        // the value's length 12 and the value (already a multiple of 4).
        assert_eq!(&bytes[12..16], &[1, 0, 13, 0]);
        assert_eq!(&bytes[16..29], b"Net/ThemeName");
        assert_eq!(&bytes[32..40], &[0, 0, 0, 0, 12, 0, 0, 0]);
        assert_eq!(&bytes[40..52], b"Adwaita-dark");
        assert_eq!(&bytes[52..56], &[0, 0, 7, 0]);
        assert_eq!(&bytes[56..63], b"Xft/DPI");
        assert_eq!(&bytes[64..72], &[0, 0, 0, 0, 0, 0x80, 1, 0]);
        assert_eq!(bytes.len(), 72);
    }

    #[test]
    fn the_resources_keep_the_users_xft_lines_and_set_the_dpi() {
        let xft = parse_xft("Xft.dpi:\t192\nXft.antialias:\t1\nXft.rgba:\trgb\nXTerm*faceName: mono\n");
        assert_eq!(xft, [("Xft.antialias".to_owned(), "1".to_owned()), ("Xft.rgba".to_owned(), "rgb".to_owned())]);
        assert_eq!(parse_dpi("Xft.dpi:\t192\nXft.antialias:\t1\n"), Some(192.0));
        assert_eq!(parse_dpi("Xft.antialias:\t1\n"), None);
        let looks = Looks { xft, dpi: 144, window_scale: 1, ..Looks::default() };
        assert_eq!(looks.resources(), "Xft.antialias:\t1\nXft.rgba:\trgb\nXft.dpi:\t144\n");
    }

    #[test]
    fn a_portal_answer_gives_its_value() {
        assert_eq!(portal_value(r#"{"type":"v","data":[{"type":"s","data":"Adwaita"}]}"#).as_deref(), Some("Adwaita"));
        assert_eq!(portal_value(r#"{"type":"v","data":[{"type":"u","data":1}]}"#).as_deref(), Some("1"));
        assert_eq!(dark_variant("Adwaita", true), "Adwaita", "Adwaita's dark variant is inside it");
        assert_eq!(dark_variant("Adwaita", false), "Adwaita");
    }
}

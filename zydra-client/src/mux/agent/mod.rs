// SPDX-License-Identifier: AGPL-3.0-only
//! The agent in the local desktop (ZPKM v2 phase 1): the link to `zydra
//! agentd`, the cards of its zydra MCP tools ([`cards`]) and what a window
//! sends as its context. The transcripts, the prompt box and the side chat
//! are `zydra-agent-ui`'s, shared with the guest; they come out as panels
//! ([`surface`]), so every client tier shows them.
//!
//! agentd starts with the first message and lives as long as the desktop.

pub mod cards;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;

use zydra_agent_ui::wire::{self, Context, FromAgentd, ToAgentd};
use zydra_agent_ui::{Drawn, chat, composer, context, prompt, side};
use zydra_proto::scene::{Decoration, Panel, PanelDetail, PanelKind};

use super::server::Event;
use super::ui::Surface;
use crate::render::cell_rows;

/// A chat panel as the scene carries it: its rows, and a rich client's
/// detail: the backgrounds its cells were painted with (`zydra-ui` paints
/// every block's ground) and its own rules and edges.
pub fn surface(drawn: Drawn) -> Surface {
    let mut detail = cell_rows::detail(drawn.id, &drawn.rows, drawn.tint, drawn.base, None, drawn.roles);
    // The cells' backgrounds are in the detail already.
    detail.decorations.extend(drawn.decorations.into_iter().filter(|decoration| !matches!(decoration, Decoration::Fill { radius: 0, .. })));
    let rows = drawn.rows.iter().map(cell_rows::row).collect();
    let panel = Panel { id: drawn.id, kind: PanelKind::OTHER, rect: drawn.rect, rows, targets: drawn.targets, selected: None, caret: drawn.caret, glass: true };
    Surface { panel, detail, model: None }
}

/// The agent chat's pictures as the scene carries them to a client that
/// granted `Capability::PICTURES`: each a `Graphic::Image` over its cells
/// and a scene image of its frame now. Other clients get the rows alone,
/// whose text says what each picture is.
pub struct ChatPictures {
    on: bool,
    pub images: Vec<zydra_proto::scene::Image>,
    /// The shortest frame gap of a playing video shown: the scene is made
    /// again then.
    pub video: Option<std::time::Duration>,
}

/// The chat pictures' image ids, past the launcher's icons.
const PICTURE_FIRST: u32 = 5000;
/// A chat picture's longest side as sent. Under the client's own limit
/// (`MAX_PICTURE_SIDE`), whose square alone is a frame and a few bytes: at
/// this side a picture and its delta always fit one.
pub const CHAT_PICTURE_SIDE: u32 = 1000;
const _: () = assert!((CHAT_PICTURE_SIDE * CHAT_PICTURE_SIDE * 4) as usize + 4096 <= zydra_proto::frame::MAX_FRAME && CHAT_PICTURE_SIDE <= zydra_proto::scene::MAX_PICTURE_SIDE as u32);
/// How many of the pictures on screen go at that side; those after them go
/// at an icon's, and the client holds at most [`PICTURES`]. Together they
/// stay under the bytes a client keeps for a scene's images, with room for
/// the launcher's icons, whatever it still holds from before.
const LARGE: usize = 10;
const PICTURES: usize = 64;
const _: () = assert!(LARGE * (CHAT_PICTURE_SIDE * CHAT_PICTURE_SIDE * 4) as usize + (PICTURES - LARGE) * 128 * 128 * 4 < zydra_proto::scene::MAX_IMAGE_BYTES - (4 << 20));

impl ChatPictures {
    pub fn new(on: bool) -> Self {
        Self { on, images: Vec::new(), video: None }
    }

    /// `drawn` as a panel ([`surface`]), with its pictures.
    pub fn surface(&mut self, mut drawn: Drawn) -> Surface {
        use zydra_proto::scene::{Graphic, Image, MAX_IMAGE_SIDE, PanelGraphic};
        let base = drawn.base;
        let pictures = std::mem::take(&mut drawn.pictures);
        let mut shown = surface(drawn);
        if !self.on {
            return shown;
        }
        for picture in pictures {
            if self.images.len() == PICTURES {
                break;
            }
            let frame = zydra_agent_ui::rich_view::frame_now(&picture.media, picture.playing);
            let source = picture.source();
            // The crop at its own pixels, at most the side a frame takes;
            // the client fits it to the cells.
            let side = if self.images.len() < LARGE { CHAT_PICTURE_SIDE } else { u32::from(MAX_IMAGE_SIDE) };
            let (width, height) = (source.2.max(1), source.3.max(1));
            let scale = |value: u32| ((u64::from(value) * u64::from(side) / u64::from(width.max(height))) as u32).max(1);
            let (width, height) = if width.max(height) > side { (scale(width), scale(height)) } else { (width, height) };
            let (Ok(row), Ok(col)) = (u16::try_from(picture.rect.top), u16::try_from(picture.rect.left)) else { continue };
            let Some(pixels) = zydra_agent_ui::rich_view::pixels(&picture.media, frame, source, width, height, base) else { continue };
            let id = PICTURE_FIRST + self.images.len() as u32;
            self.images.push(Image { id, width: width as u16, height: height as u16, rgba: pixels.rgba().to_vec() });
            shown.detail.graphics.push(PanelGraphic { row, col, cols: picture.rect.width, rows: picture.rect.height, graphic: Graphic::Image { image: id, round: false } });
            if picture.playing && picture.media.frames > 1 {
                let gap = std::time::Duration::from_millis(u64::from(picture.media.gap_ms.max(40)));
                self.video = Some(self.video.map_or(gap, |shortest| shortest.min(gap)));
            }
        }
        shown
    }

    /// Gives the pictures their final ids, in `details` too: one that
    /// `held` (what the client was last sent) has keeps its id there and
    /// does not go again, the others take the first ids left. So a picture
    /// that scrolls away never passes its id, and for a moment its place on
    /// screen, to the one below it.
    pub fn settle(&mut self, held: &[zydra_proto::scene::Image], details: &mut [PanelDetail]) {
        use zydra_proto::scene::Graphic;
        // The large ones keep to the first ids: a client holds an image
        // until its id is used again.
        let ids = |index: usize| if index < LARGE { PICTURE_FIRST..PICTURE_FIRST + LARGE as u32 } else { PICTURE_FIRST + LARGE as u32..PICTURE_FIRST + PICTURES as u32 };
        let mut taken = std::collections::BTreeSet::new();
        let mut settled: Vec<Option<u32>> = Vec::with_capacity(self.images.len());
        for (index, image) in self.images.iter().enumerate() {
            let same = |old: &&zydra_proto::scene::Image| ids(index).contains(&old.id) && !taken.contains(&old.id) && (old.width, old.height) == (image.width, image.height) && old.rgba == image.rgba;
            let id = held.iter().find(same).map(|old| old.id);
            taken.extend(id);
            settled.push(id);
        }
        for (index, id) in settled.iter_mut().enumerate() {
            if id.is_none() {
                *id = ids(index).find(|id| taken.insert(*id));
            }
        }
        for graphic in details.iter_mut().flat_map(|detail| &mut detail.graphics) {
            if let Graphic::Image { image, .. } = &mut graphic.graphic
                && let Some(id) = image.checked_sub(PICTURE_FIRST).and_then(|index| *settled.get(index as usize)?)
            {
                *image = id;
            }
        }
        for (image, id) in self.images.iter_mut().zip(settled) {
            image.id = id.unwrap_or(image.id);
        }
    }
}

/// The window id agentd keys a window session by, and agents name the
/// window by: its handle and the desktop's epoch (`w3-1a2b3c4d`). The
/// epoch lasts as long as the resurrect record (`persist::Saved::epoch`):
/// a restored window keeps its handle and so finds its session again,
/// while a fresh desktop, whose handles start again at 1, has a new epoch,
/// so its first window never takes an old session of `w1` (or that
/// session's "Always" grants).
pub fn window_key(handle: u32, epoch: &str) -> String {
    format!("w{handle}-{epoch}")
}

/// The window handle of an agentd window id of this `epoch`; None for
/// another epoch's, and for a bare `wN`.
pub fn handle_in(id: &str, epoch: &str) -> Option<u32> {
    let (handle, of) = id.strip_prefix('w')?.split_once('-')?;
    (of == epoch).then(|| handle.parse().ok()).flatten()
}

/// A new desktop's epoch: 8 random hex digits.
pub fn new_epoch() -> String {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).expect("the system's random source");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An epoch a record may carry: 8 lower-case hex digits.
pub fn valid_epoch(epoch: &str) -> bool {
    epoch.len() == 8 && epoch.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Named keys `send_keys` takes, as the web's `KeyboardEvent.key` names them.
const NAMED_KEYS: &[&str] = &[
    "Enter", "Escape", "Tab", "Backspace", "Delete", "Insert", "Home", "End", "PageUp", "PageDown", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
];

/// A key `send_keys` names: `Enter`, `a`, `ctrl+c`, `alt+shift+Tab`,
/// `space`; modifiers are ctrl, alt, shift and super.
pub fn key_of(name: &str) -> Option<zydra_proto::input::Key> {
    use zydra_proto::input::{Key, KeyAction, mods};
    let mut parts: Vec<&str> = name.split('+').collect();
    // "ctrl++" is Ctrl and the plus key.
    if name.ends_with("++") {
        parts.retain(|part| !part.is_empty());
        parts.push("+");
    }
    let last = parts.pop()?;
    let mut bits = 0;
    for part in parts {
        bits |= match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods::CTRL,
            "alt" | "meta" | "option" => mods::ALT,
            "shift" => mods::SHIFT,
            "super" | "cmd" => mods::SUPER,
            _ => return None,
        };
    }
    let key = match last {
        "space" | "Space" => " ".to_owned(),
        "esc" | "Esc" => "Escape".to_owned(),
        "return" | "Return" | "enter" => "Enter".to_owned(),
        named if NAMED_KEYS.iter().any(|known| known.eq_ignore_ascii_case(named)) => NAMED_KEYS.iter().find(|known| known.eq_ignore_ascii_case(named))?.to_string(),
        single if single.chars().count() == 1 => single.to_owned(),
        _ => return None,
    };
    let printable = key.chars().count() == 1;
    let text = if printable && bits & (mods::CTRL | mods::ALT | mods::SUPER) == 0 { if bits & mods::SHIFT != 0 { key.to_uppercase() } else { key.clone() } } else { String::new() };
    let code = if printable && key.chars().all(|char| char.is_ascii_alphabetic()) { format!("Key{}", key.to_ascii_uppercase()) } else { String::new() };
    Some(Key { key, code, mods: bits, text, action: KeyAction::Press })
}

/// A file an agent offered (`offer_file`), ready to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    pub id: u64,
    pub session: String,
    pub path: std::path::PathBuf,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// The long side of a window's picture sent to an agent, at most.
pub const PICTURE_SIDE: u32 = 1568;

/// A window's RGBA picture as base64 PNG, scaled (nearest pixel) so its
/// long side is at most [`PICTURE_SIDE`].
pub fn picture_png(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    if width == 0 || height == 0 || rgba.len() < width as usize * height as usize * 4 {
        return None;
    }
    let scale = (f64::from(PICTURE_SIDE) / f64::from(width.max(height))).min(1.0);
    let (out_width, out_height) = (((f64::from(width) * scale) as u32).max(1), ((f64::from(height) * scale) as u32).max(1));
    let mut pixels = Vec::with_capacity(out_width as usize * out_height as usize * 4);
    for y in 0..out_height {
        let from_y = (u64::from(y) * u64::from(height) / u64::from(out_height)) as usize;
        for x in 0..out_width {
            let from_x = (u64::from(x) * u64::from(width) / u64::from(out_width)) as usize;
            let at = (from_y * width as usize + from_x) * 4;
            pixels.extend_from_slice(&rgba[at..at + 4]);
        }
    }
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, out_width, out_height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&pixels).ok()?;
    }
    Some(base64(&png))
}

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> shift) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The running agentd.
struct Link {
    child: Child,
    stdin: ChildStdin,
}

/// The desktop's agent state.
pub struct Agent {
    link: Option<Link>,
    /// The desktop's name (`-s`), for agentd's state folder.
    name: String,
    pub chats: chat::Chats,
    /// The open prompt box, or the closed strip's bubble.
    pub prompt: Option<prompt::PromptBox<u32>>,
    /// The side chat, while it is docked.
    pub side: Option<side::SideChat>,
    /// Cosmoja v2's Feed dock: a side chat of its own on its Feed tab
    /// (`server::docks`).
    pub feed: Option<side::SideChat>,
    /// The open side chat floats over the windows (the hot corner's, or
    /// Alt+Shift+S's with Settings' "over windows"): Esc or a click
    /// outside closes it. False while it is pinned, when the windows make
    /// room beside it, and while it is closed.
    pub side_overlay: bool,
    /// The top-left hot corner's reading of the pointer, and the time its
    /// reports count from.
    pub corner: zydra_term_input::hot_corner::HotCorner,
    pub corner_origin: Option<std::time::Instant>,
    /// Its right edge is being dragged.
    pub side_drag: bool,
    /// The window the pointer was last over: the bar's Ask item names it.
    pub hovered: Option<u32>,
    /// Cards for the agents' tool calls, grouped per task.
    pub cards: cards::Cards,
    /// Files agents offered, by id.
    pub offered: Vec<Offered>,
    /// Each harness's sign-in state and words (`FromAgentd::Auth`).
    pub auth: std::collections::BTreeMap<String, (String, String)>,
    /// The harness new sessions use (Settings' `agent`).
    pub harness: String,
    /// Unsent messages of windows whose box closed.
    drafts: HashMap<u32, composer::Composer>,
    /// What each window sent last.
    sent: context::Sent<u32>,
    /// The jobs you approved, in the desktop's state folder; agentd gets
    /// the set when it starts and after every `Warm`.
    pub approved: zydra_agent_ui::approvals::Approved,
    /// The desktop's epoch ([`window_key`]): new here, the resurrect
    /// record's after a restore ([`Agent::set_epoch`]); set only there.
    pub(super) epoch: String,
}

impl Agent {
    pub fn new(name: &str) -> Self {
        let epoch = new_epoch();
        let cards = cards::Cards::kept_in(super::persist::state_dir().join("agent-always.json"), &epoch);
        Self { epoch, link: None, name: name.to_owned(), chats: chat::Chats::default(), prompt: None, side: None, feed: None, side_overlay: false, corner: Default::default(), corner_origin: None, side_drag: false, hovered: None, cards, auth: std::collections::BTreeMap::new(), harness: "claude".into(), offered: Vec::new(), drafts: HashMap::new(), sent: context::Sent::default(), approved: zydra_agent_ui::approvals::Approved::load(super::persist::state_dir().join("agent-approvals.json")) }
    }

    /// The desktop's epoch, kept in its resurrect record.
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// A restored desktop takes its record's epoch back, so its windows
    /// find their sessions and "Always" grants again; an epoch that is not
    /// one keeps the new.
    pub fn set_epoch(&mut self, epoch: &str) {
        if valid_epoch(epoch) {
            self.epoch = epoch.to_owned();
            self.cards.set_epoch(epoch);
        }
    }

    /// Window `handle`'s id for agentd and agents.
    pub fn window_id(&self, handle: u32) -> String {
        window_key(handle, &self.epoch)
    }

    /// The handle of window id `id`, if it is one of this desktop's.
    pub fn window_handle(&self, id: &str) -> Option<u32> {
        handle_in(id, &self.epoch)
    }

    /// The session's harness, else the one new sessions use, as its chip
    /// names it.
    pub fn harness_label(&self, chat: Option<&chat::Chat>) -> String {
        context::label_of(chat.map_or(self.harness.as_str(), |chat| chat.harness.as_str())).into()
    }

    /// Starts agentd now (the side chat opened), and the harness's adapter
    /// with it, so the tabs come back and the sign-in state is known.
    pub fn warm(&mut self, events: &Sender<Event>) -> Result<(), String> {
        let harness = self.harness.clone();
        self.send(&ToAgentd::Warm { harness }, events)
    }

    /// Starts agentd if it isn't running; its messages arrive as
    /// `Event::Agent`.
    fn ensure(&mut self, events: &Sender<Event>) -> std::io::Result<()> {
        if let Some(link) = self.link.as_mut()
            && matches!(link.child.try_wait(), Ok(None))
        {
            return Ok(());
        }
        let log_path = super::persist::state_dir().join("agentd.log");
        if let Some(dir) = log_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path)?;
        let exe = std::env::current_exe()?;
        let mut child = Command::new(exe).arg("agentd").arg("-s").arg(&self.name).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(log)).spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let events = events.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<FromAgentd>(&line) {
                    Ok(message) => {
                        if events.send(Event::Agent(message)).is_err() {
                            return;
                        }
                    }
                    Err(error) => eprintln!("zydra --local-server: agentd said something else: {error}"),
                }
            }
            let _ = events.send(Event::AgentGone);
        });
        self.link = Some(Link { child, stdin });
        Ok(())
    }

    /// Sends one message to agentd, starting it first.
    /// A new agentd gets the jobs you approved first, and again after
    /// every `Warm`: it runs no job before it has them.
    pub fn send(&mut self, message: &ToAgentd, events: &Sender<Event>) -> Result<(), String> {
        let started = self.link.as_mut().is_some_and(|link| matches!(link.child.try_wait(), Ok(None)));
        self.ensure(events).map_err(|error| format!("The agent host didn't start: {error}"))?;
        let first = (!started).then(|| self.approved.message());
        let after = matches!(message, ToAgentd::Warm { .. }).then(|| self.approved.message());
        let mut lines = String::new();
        for message in first.iter().chain([message]).chain(after.iter()) {
            lines.push_str(&wire::line(message));
        }
        let link = self.link.as_mut().expect("started");
        link.stdin.write_all(lines.as_bytes()).and_then(|()| link.stdin.flush()).map_err(|error| format!("The agent host stopped: {error}"))
    }

    /// agentd ended: its sessions show as not running.
    pub fn gone(&mut self) {
        if let Some(mut link) = self.link.take() {
            let _ = link.child.wait();
        }
        for chat in &mut self.chats.chats {
            if chat.running() {
                chat.state = wire::State::Idle;
                chat.entries.push(chat::Entry::Error { text: "The agent host stopped; your next message starts it again.".into() });
            }
            chat.asked.clear();
        }
    }

    /// Takes the box of window `handle` back from the drafts, or a new one.
    pub fn open_prompt(&mut self, handle: u32, title: &str) {
        if self.prompt.as_ref().is_some_and(|prompt| prompt.handle == handle) {
            if let Some(prompt) = self.prompt.as_mut() {
                prompt.strip = true;
            }
            return;
        }
        self.close_prompt();
        let draft = self.drafts.remove(&handle).unwrap_or_default();
        self.prompt = Some(prompt::PromptBox::open(handle, title, draft));
    }

    /// The box goes, its unsent text kept for the next time.
    pub fn close_prompt(&mut self) {
        if let Some(prompt) = self.prompt.take()
            && !prompt.composer.text().is_empty()
        {
            self.drafts.insert(prompt.handle, prompt.composer);
        }
    }

    /// A window closed.
    pub fn forget(&mut self, handle: u32) {
        if self.prompt.as_ref().is_some_and(|prompt| prompt.handle == handle) {
            self.prompt = None;
        }
        if self.hovered == Some(handle) {
            self.hovered = None;
        }
        self.drafts.remove(&handle);
        self.sent.forget(&handle);
        // A window that closed with no session loses its tab; one with a
        // session keeps it, marked closed.
        let id = self.window_id(handle);
        if self.chats.by_window(&id).is_none()
            && let Some(side) = self.side.as_mut()
        {
            side.forget(&id);
        }
    }

    /// The context to send for window `handle`, or none when it didn't
    /// change since the last prompt.
    pub fn context_once(&mut self, handle: u32, context: String) -> Vec<Context> {
        let id = self.window_id(handle);
        self.sent.text_once(&handle, &id, context)
    }

    /// Window `handle`'s picture as context, unless it is the one sent last.
    pub fn picture_once(&mut self, handle: u32, data: String) -> Vec<Context> {
        let id = self.window_id(handle);
        self.sent.picture_once(&handle, &id, data)
    }

    /// The session of window `handle`.
    pub fn chat_of(&self, handle: u32) -> Option<&chat::Chat> {
        self.chats.by_window(&self.window_id(handle))
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        // agentd ends when its stdin closes.
        if let Some(mut link) = self.link.take() {
            drop(link.stdin);
            let _ = link.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session agentd restored for window 1 of an earlier desktop finds
    /// that window only when the desktop was restored (its record's epoch);
    /// a fresh desktop's window 1 is another window and starts its own.
    /// Agents' window ids of another epoch, and bare ones, name nothing.
    #[test]
    fn a_window_session_comes_back_with_the_restored_window_not_with_a_fresh_ones() {
        let mut agent = Agent::new("epoch-test");
        let old = "1a2b3c4d";
        assert_ne!(agent.epoch(), old);
        agent.chats.apply(FromAgentd::Session { id: "s1".into(), window: Some(window_key(1, old)), title: "zsh".into(), harness: "claude".into(), state: wire::State::Idle });
        assert!(agent.chat_of(1).is_none(), "a fresh desktop's window 1 took an old session");
        assert_eq!(agent.window_handle(&window_key(1, old)), None);
        assert_eq!(agent.window_handle("w1"), None);
        assert_eq!(agent.window_handle(&agent.window_id(1)), Some(1));
        agent.set_epoch(old);
        assert_eq!(agent.chat_of(1).map(|chat| chat.id.as_str()), Some("s1"), "the restored window found its session");
        assert_eq!(agent.window_handle(&window_key(1, old)), Some(1));
        agent.set_epoch("../x");
        assert_eq!(agent.epoch(), old, "a record's epoch that is not one is ignored");
        assert!(valid_epoch(&new_epoch()));
    }

    #[test]
    fn send_keys_names_read_as_keys_with_their_modifiers() {
        use zydra_proto::input::mods;
        let ctrl_c = key_of("ctrl+c").unwrap();
        assert_eq!((ctrl_c.key.as_str(), ctrl_c.code.as_str(), ctrl_c.mods, ctrl_c.text.as_str()), ("c", "KeyC", mods::CTRL, ""));
        assert_eq!(key_of("Enter").unwrap().key, "Enter");
        assert_eq!(key_of("arrowup").unwrap().key, "ArrowUp");
        assert_eq!(key_of("a").unwrap().text, "a");
        assert_eq!(key_of("space").unwrap().text, " ");
        assert_eq!(key_of("alt+shift+Tab").unwrap().mods, mods::ALT | mods::SHIFT);
        assert_eq!(key_of("ctrl++").unwrap().key, "+");
        assert!(key_of("hyper+x").is_none() && key_of("Launch").is_none());
    }

    #[test]
    fn a_windows_picture_goes_as_a_png_no_longer_than_1568_pixels() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
        let (width, height) = (3200u32, 1000u32);
        let rgba = vec![200u8; (width * height * 4) as usize];
        let encoded = picture_png(width, height, &rgba).unwrap();
        assert!(encoded.starts_with("iVBORw0KGgo"), "a PNG");
        // The IHDR's width and height (bytes 16 to 24 of the PNG).
        let png: Vec<u8> = {
            let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut bits = 0u32;
            let mut count = 0;
            let mut out = Vec::new();
            for char in encoded.bytes().take(48) {
                bits = (bits << 6) | table.iter().position(|known| *known == char).unwrap() as u32;
                count += 6;
                if count >= 8 {
                    count -= 8;
                    out.push((bits >> count) as u8);
                }
            }
            out
        };
        let side = |at: usize| u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]);
        assert_eq!((side(16), side(20)), (1568, 490));
        assert!(picture_png(0, 10, &[]).is_none());
    }

    /// A client that granted `PICTURES` gets each chat picture as an image
    /// over its cells, a playing video asks for its next frame; one that
    /// didn't gets the panel's rows alone.
    #[test]
    fn chat_pictures_go_as_images_over_their_cells_only_to_a_client_that_takes_them() {
        use zydra_agent_ui::wire::{Media, MediaKind, MediaState};
        use zydra_proto::scene::Graphic;
        let dir = std::env::temp_dir().join(format!("zydra-chat-pictures-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("v.rgba");
        // Two 2x2 frames.
        std::fs::write(&file, [1u8; 32]).unwrap();
        let media = Media { state: MediaState::Ready, kind: MediaKind::Video, file: file.display().to_string(), width: 2, height: 2, frames: 2, gap_ms: 125, note: String::new() };
        let picture = zydra_agent_ui::Picture { rect: zydra_proto::Rect { left: 1, top: 3, width: 10, height: 4 }, rows: 4, skip: 0, media, playing: true };
        let drawn = || Drawn { id: 22, rect: zydra_proto::Rect { left: 0, top: 0, width: 40, height: 20 }, pictures: vec![picture.clone()], ..Drawn::default() };
        let mut pictures = ChatPictures::new(true);
        let shown = pictures.surface(drawn());
        assert_eq!(pictures.images.len(), 1);
        assert_eq!((pictures.images[0].width, pictures.images[0].height, pictures.images[0].rgba.len()), (2, 2, 16));
        let graphic = shown.detail.graphics.iter().find(|graphic| matches!(graphic.graphic, Graphic::Image { .. })).expect("an image over the picture's cells");
        assert_eq!((graphic.row, graphic.col, graphic.cols, graphic.rows), (3, 1, 10, 4));
        assert_eq!(graphic.graphic, Graphic::Image { image: pictures.images[0].id, round: false });
        assert_eq!(pictures.video, Some(std::time::Duration::from_millis(125)));
        let mut plain = ChatPictures::new(false);
        let shown = plain.surface(drawn());
        assert!(plain.images.is_empty() && plain.video.is_none());
        assert!(!shown.detail.graphics.iter().any(|graphic| matches!(graphic.graphic, Graphic::Image { .. })));
        let _ = std::fs::remove_dir_all(dir);
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The web app's protocol core: a JSON face on `zydra_proto`'s client
//! [`client::Session`], one per WebSocket connection. Each fed message gives
//! one JSON event batch that names what changed and carries clipboard
//! copies and host confirmations; the page then reads the parts it draws as
//! JSON (`scene_json`, `rich_json`, `cosmoja_json`, `models_json`, `pane_json`, `links_json`, `rows_json`)
//! and as bytes: the frames of finished tile commits (`tile_data`) and the
//! pixels of the rich scene's images (`image_data`).
//!
//! JSON is serde_json's form of the `zydra-proto` types; the event batch is
//! described in `frontend/src/app/proto/types.ts`. `wasm.rs` puts a C ABI
//! in front of it for the browser. `rules.rs` adds Cosmoja's rules (the
//! guest's snap, drag and size arithmetic from `zydra_proto::cosmoja`)
//! with a C ABI of their own, which keeps no session.

use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use zydra_proto::client::{self, CommitReady, ConfirmChange, Events, Framing};
use zydra_proto::control::Resync;
use zydra_proto::input::{Input, InputEvent, PasteData};
use zydra_proto::scene::{Camera, Image, Mode, Overview, PanelDetail, Strip};
use zydra_proto::{Control, Message};

pub mod rules;

#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

/// Rows one `rows_json` call returns at most: the most history a pane
/// caches.
pub const MAX_ROWS_READ: u32 = 16 << 10;

/// One connection's state.
pub struct Session {
    inner: client::Session,
    /// The finished tile commits of the latest batch, by ascending window:
    /// `tile_data` serves their frames until the next feed.
    tiles: Vec<CommitReady>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

/// The controls a client sends, in `Control`'s JSON form. A server's
/// control (`Welcome`, `HostConfirm`, `Recipes`, ...) never comes from the
/// page, and parsing one would put its decoder in the wasm, past the size
/// budget (`flake.nix`, protoWebFor).
#[derive(serde::Deserialize)]
enum ClientControl {
    Hello(zydra_proto::control::Hello),
    Ping(u64),
    Pong(u64),
    Credit(zydra_proto::control::Credit),
    Resync(Resync),
    Close(zydra_proto::control::Close),
    HostConfirmAnswer(zydra_proto::control::HostConfirmAnswer),
    HostEntryAnswer(zydra_proto::control::HostEntryAnswer),
}

impl From<ClientControl> for Control {
    fn from(control: ClientControl) -> Self {
        match control {
            ClientControl::Hello(hello) => Control::Hello(hello),
            ClientControl::Ping(value) => Control::Ping(value),
            ClientControl::Pong(value) => Control::Pong(value),
            ClientControl::Credit(credit) => Control::Credit(credit),
            ClientControl::Resync(resync) => Control::Resync(resync),
            ClientControl::Close(close) => Control::Close(close),
            ClientControl::HostConfirmAnswer(answer) => Control::HostConfirmAnswer(answer),
            ClientControl::HostEntryAnswer(answer) => Control::HostEntryAnswer(answer),
        }
    }
}

fn names(parts: u32, table: &[&'static str]) -> Vec<&'static str> {
    table.iter().enumerate().filter(|(bit, _)| parts & (1 << bit) != 0).map(|(_, name)| *name).collect()
}

/// `Rich` as the page reads it, written straight from the mirror: the
/// details are large and the page reads them after every scene change.
#[derive(Serialize)]
struct RichRead<'a> {
    details: &'a [PanelDetail],
    images: ImageSizes<'a>,
    camera: Camera,
    strip: &'a Option<Strip>,
    overview: Option<Overview>,
    reduced_motion: bool,
    /// `"Live"` or `{"Past": {"branch", "time", "playing"}}`. `time` is
    /// microseconds since the Unix epoch, about 1.8e15 now: below 2^53, so
    /// the JSON number is exact in JavaScript.
    mode: Mode,
    phone_windows: &'a [u32],
}

/// The images without their pixels.
struct ImageSizes<'a>(&'a [Image]);

#[derive(Serialize)]
struct ImageSize {
    id: u32,
    width: u16,
    height: u16,
}

impl Serialize for ImageSizes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let sizes = self.0.iter().map(|image| ImageSize { id: image.id, width: image.width, height: image.height });
        serializer.collect_seq(sizes)
    }
}

impl Session {
    pub fn new() -> Self {
        Self { inner: client::Session::new(Framing::Messages), tiles: Vec::new() }
    }

    /// Takes one binary WebSocket message from the server and answers the
    /// event batch as JSON. Fails only once the session has failed before.
    pub fn feed(&mut self, message: &[u8]) -> Result<String, String> {
        let mut events = self.inner.feed(message).map_err(|failed| failed.to_string())?;
        self.tiles = std::mem::take(&mut events.tiles);
        Ok(self.batch_json(events))
    }

    /// Encodes one client message from its JSON (a `Control` a client
    /// sends, `ClientControl`, or an `Input`) as a frame, checked against
    /// the handshake order and the server's validation, so the server never
    /// closes the connection for it. The module sends `Pong`, `Credit` and
    /// `Resync` itself.
    pub fn encode(&mut self, json: &[u8]) -> Result<Vec<u8>, String> {
        let value: Value = serde_json::from_slice(json).map_err(|error| error.to_string())?;
        let message = if value.get("event").is_some() {
            Message::Input(serde_json::from_value(value).map_err(|error| error.to_string())?)
        } else {
            Message::Control(serde_json::from_value::<ClientControl>(value).map_err(|error| error.to_string())?.into())
        };
        self.inner.encode(message).map_err(|error| error.to_string())
    }

    /// One piece of a data paste as an input frame that names scene
    /// revision `scene` and no pane, checked as `encode` checks. The piece
    /// does not come through `encode`: 32 KiB as JSON numbers cost the page
    /// 3 ms a piece, 1.7 s for a 16 MiB picture.
    pub fn encode_paste(&mut self, scene: u64, piece: PasteData) -> Result<Vec<u8>, String> {
        let input = Input { scene, pane: 0, event: InputEvent::PasteData(piece) };
        self.inner.encode(Message::Input(input)).map_err(|error| error.to_string())
    }

    /// The frames waiting to be sent, as `u32` little-endian length and
    /// bytes each; `None` when there are none.
    pub fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        let frames = self.inner.take_outgoing();
        if frames.is_empty() {
            return None;
        }
        let total = frames.iter().map(|frame| frame.len() + 4).sum();
        let mut out = Vec::with_capacity(total);
        for frame in frames {
            out.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            out.extend_from_slice(&frame);
        }
        Some(out)
    }

    /// Queues `Resync(target)` for the page, which asks for it when it
    /// cannot draw what it holds (a tile commit that failed to decode).
    /// False, and nothing queued, before the Welcome or once the stream
    /// ended (the server closed it or the session failed).
    pub fn resync(&mut self, target: Resync) -> bool {
        self.inner.resync(target)
    }

    /// The mirrored scene, `null` before the first snapshot.
    pub fn scene_json(&self) -> String {
        serde_json::to_string(&self.inner.mirror().scene()).expect("a scene serializes")
    }

    /// What the desktop paints over the scene, for a client that offered
    /// `RICH_SCENE` (`Rich` in types.ts): `null` without it or before its
    /// first snapshot. An image is its id and size only; `image_data` has
    /// its pixels.
    pub fn rich_json(&self) -> String {
        let rich = self.inner.mirror().rich().map(|rich| RichRead {
            details: &rich.details,
            images: ImageSizes(&rich.images),
            camera: rich.camera,
            strip: &rich.strip,
            overview: rich.overview,
            reduced_motion: rich.reduced_motion,
            mode: rich.mode,
            phone_windows: &rich.phone_windows,
        });
        serde_json::to_string(&rich).expect("a rich scene serializes")
    }

    /// The Cosmoja layout, for a client that offered `COSMOJA`
    /// (`Cosmoja` in `zydra_proto::cosmoja`): `null` without it or before
    /// its first snapshot.
    pub fn cosmoja_json(&self) -> String {
        serde_json::to_string(&self.inner.mirror().cosmoja()).expect("a Cosmoja layout serializes")
    }

    /// The panels' models (`SceneOp::Model`) as a JSON array, empty unless
    /// the Welcome granted `PANEL_MODEL` and a menu or dialog is open. A
    /// panel change in the event batch names a panel whose model changed.
    pub fn models_json(&self) -> String {
        serde_json::to_string(self.inner.mirror().models()).expect("panel models serialize")
    }

    /// The pixels of the rich scene's image `id`: `width * height * 4`
    /// bytes of RGBA.
    pub fn image_data(&self, id: u32) -> Option<&[u8]> {
        let images = &self.inner.mirror().rich()?.images;
        images.iter().find(|image| image.id == id).map(|image| image.rgba.as_slice())
    }

    /// The JPEG file of the user's wallpaper picture `id`, the one
    /// Cosmoja's `Wallpaper.image` names.
    pub fn picture_data(&self, id: u32) -> Option<&[u8]> {
        let picture = self.inner.mirror().cosmoja_picture()?;
        (picture.id == id).then_some(picture.data.as_slice())
    }

    /// A mirrored pane without its rows and links (`PaneState` in types.ts):
    /// the link table can hold thousands of URIs, so it has its own read.
    pub fn pane_json(&self, pane: u32) -> Option<String> {
        let held = self.inner.mirror().pane(pane)?;
        let state = json!({
            "pane": pane,
            "revision": held.revision(),
            "size": held.size(),
            "top": held.top(),
            "history": held.history(),
            "first_existing": held.first_existing(),
            "cursor": held.cursor(),
            "selection": held.selection(),
            "marks": held.marks(),
            "modes": held.modes(),
            "cwd": held.cwd(),
            // `{"echo", "canonical"}` once a `PaneOp::Line` came after the
            // snapshot (a client granted `PREDICT`), else null.
            "line": held.line(),
        });
        Some(state.to_string())
    }

    /// A mirrored pane's hyperlink table (`Hyperlink[]` in types.ts).
    pub fn links_json(&self, pane: u32) -> Option<String> {
        let held = self.inner.mirror().pane(pane)?;
        Some(serde_json::to_string(held.links()).expect("links serialize"))
    }

    /// `count` rows (at most [`MAX_ROWS_READ`]) from stable index `first`,
    /// `null` for each row the mirror does not hold.
    pub fn rows_json(&self, pane: u32, first: u64, count: u32) -> Option<String> {
        let held = self.inner.mirror().pane(pane)?;
        let rows: Vec<_> = (0..u64::from(count.min(MAX_ROWS_READ)))
            .map_while(|offset| first.checked_add(offset))
            .map(|index| held.row(index))
            .collect();
        Some(serde_json::to_string(&rows).expect("rows serialize"))
    }

    /// The data of frame `index` of the window's `tile` event in the
    /// latest batch; gone after the next feed.
    pub fn tile_data(&self, window: u32, index: u32) -> Option<&[u8]> {
        let at = self.tiles.binary_search_by_key(&window, |ready| ready.window).ok()?;
        self.tiles[at].rects.get(index as usize).map(|damage| damage.data.as_slice())
    }

    fn batch_json(&self, events: Events) -> String {
        let mut batch = Vec::new();
        if let Some(welcome) = &events.welcome {
            batch.push(json!({ "type": "welcome", "welcome": welcome }));
        }
        if let Some(change) = &events.scene {
            batch.push(json!({
                "type": "scene",
                "revision": change.revision,
                "snapshot": change.snapshot,
                "changed": names(change.parts.0, &client::SceneParts::NAMES),
                "windows": change.windows,
                "panels": change.panels,
                "motion": change.motion,
                "bounce": change.bounce,
            }));
        }
        for size in &events.tile_sizes {
            batch.push(json!({ "type": "tile_size", "window": size.window, "width": size.width, "height": size.height }));
        }
        for change in &events.panes {
            batch.push(json!({
                "type": "pane",
                "pane": change.pane,
                "revision": change.revision,
                "full": change.full,
                "rows": change.rows,
                "changed": names(change.parts.0.into(), &client::PaneParts::NAMES),
            }));
        }
        for page in &events.history {
            batch.push(json!({
                "type": "history",
                "pane": page.pane,
                "start": page.start,
                "count": page.count,
                "first_existing": page.first_existing,
                "applied": page.applied,
            }));
        }
        for ready in &self.tiles {
            let frames: Vec<Value> = ready
                .rects
                .iter()
                .map(|damage| json!({ "rect": damage.rect, "format": damage.format, "bytes": damage.data.len() }))
                .collect();
            batch.push(json!({
                "type": "tile",
                "window": ready.window,
                "commit": ready.commit,
                "keyframe": ready.keyframe,
                "width": ready.width,
                "height": ready.height,
                "frames": frames,
            }));
        }
        for value in &events.pongs {
            batch.push(json!({ "type": "pong", "value": value }));
        }
        for copy in &events.clipboard {
            batch.push(json!({ "type": "clipboard", "target": copy.target, "text": copy.text }));
        }
        for change in &events.confirms {
            batch.push(match change {
                ConfirmChange::Show(confirm) => json!({ "type": "confirm", "confirm": confirm }),
                // The page draws it as a confirmation with its field.
                ConfirmChange::Entry(entry) => {
                    let mut confirm = json!(entry.confirm);
                    confirm["entry"] = json!(entry.field);
                    json!({ "type": "confirm", "confirm": confirm })
                }
                ConfirmChange::Closed(id) => json!({ "type": "confirm_closed", "id": id }),
            });
        }
        for answer in &events.recipes {
            batch.push(json!({ "type": "recipes", "answer": answer }));
        }
        for answer in &events.work {
            batch.push(json!({ "type": "recipe_work", "answer": answer }));
        }
        for target in &events.resyncs {
            batch.push(json!({ "type": "resync", "target": target }));
        }
        if let Some(close) = &events.close {
            batch.push(json!({ "type": "close", "code": close.code, "reason": close.reason }));
        }
        // Last, so the page has taken every pane change of the batch when
        // it reads which inputs those panes reflect.
        if let Some(inputs) = events.ack {
            batch.push(json!({ "type": "ack", "inputs": inputs }));
        }
        let error = events.error.map(|fatal| json!({ "code": fatal.code, "message": fatal.message }));
        json!({ "events": batch, "outgoing": self.inner.outgoing(), "error": error }).to_string()
    }
}

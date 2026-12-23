// SPDX-License-Identifier: AGPL-3.0-only
//! A client's model of what the server sent: the scene, each pane and each
//! pixel window. It does no I/O. Feed it every server message with
//! [`Mirror::apply`]; the [`Outcome`] lists the resyncs to send and the tile
//! commit to draw. It never panics, whatever a hostile server sends.
//!
//! Scene:
//! - A snapshot replaces everything. Pane state stays only for panes a
//!   window's `Content::Cells` names, tile state only for windows whose
//!   content is `Pixels`.
//! - A delta applies only when its revision is the held revision plus one.
//!   Before the first snapshot, or after a gap, it is ignored and the outcome
//!   asks `Resync::Scene`. A delta at or below the held revision is stale and
//!   ignored without a resync.
//! - `Window` inserts at the front or replaces in place by handle; a
//!   replacement with other content drops the old pane or tile state, as does
//!   `RemoveWindow`. `ZOrder` puts the windows in the listed order and drops
//!   windows it does not list, with their state. `Panel` and `Notify` insert
//!   or replace by id; `PanelRows` extends the panel's rows past the end, up
//!   to the panel's height.
//!
//! Rich scene, held only next to a scene that came as a `RichSnapshot`
//! ([`Mirror::rich`]):
//! - A `RichSnapshot` replaces the scene and the rich state; a plain
//!   snapshot leaves no rich state. A snapshot's details keep one per panel
//!   the scene holds, the last sent.
//! - `PanelDetail` sets or replaces a panel's detail and is ignored for a
//!   panel the scene does not hold. A `Panel` op that replaces a panel drops
//!   its detail, as does `RemovePanel`. `Image` inserts or replaces by id.
//!   `Camera`, `Strip`, `Overview`, `ReducedMotion`, `Mode` and
//!   `PhoneWindows` replace their value; the phone's windows are kept as
//!   sent, also handles the scene does not hold. `Motion` and `Bounce`
//!   change nothing held.
//! - A rich op for a scene without rich state leaves no scene and asks
//!   `Resync::Scene`. So does an image whose bytes are not
//!   `width * height * 4`, or with a side of 0 or past `MAX_PICTURE_SIDE`,
//!   or that takes the images past `MAX_IMAGE_BYTES` together.
//!
//! Provider scene, the scene of a connection granted `WINDOW_PROVIDER`
//! (`Mirror::provider`, the `provider` module, with the `provider` feature):
//! - A provider snapshot replaces everything held, a scene and its rich
//!   state included, and keeps pane and tile state only for its windows'
//!   content; a scene snapshot drops the provider scene.
//! - Deltas apply as the scene's do. `Window` replaces in place by handle
//!   or appends; a replacement with other content and `RemoveWindow` drop
//!   the window's pane or tile state. One past the windows, notifications,
//!   cards or images cap, or with a card or image past its limits (the
//!   images' `MAX_IMAGE_BYTES` together among them), leaves no provider
//!   scene and asks `Resync::Scene`.
//!
//! Panes, stored by handle:
//! - A snapshot replaces the pane, cached history included. Its rows are
//!   clipped to the grid, padded to `size.rows` and normalized.
//! - A delta applies only at the held revision plus one, else the outcome
//!   asks `Resync::Pane`; a stale delta is ignored, and a delta for an unknown
//!   pane asks a resync. A scroll with `history` at the region top 0 caches
//!   the rows that leave the screen at their stable indices.
//! - Marks on rows before `first_existing` are dropped, as are the oldest
//!   past 256, so the marks equal those of a fresh snapshot.
//! - A history page applies only at the held revision. It caches its rows and
//!   drops cached rows before its `first_existing`.
//!
//! Tiles, stored by window handle:
//! - `Size` sets the size, forgets a partial commit and requires a keyframe.
//! - Damage is dropped before any `Size`, with another surface size, or when
//!   it fails [`Damage::is_consistent`]. Frames of one commit collect until
//!   `last`; a frame of another commit starts over.
//! - A keyframe always applies. Another commit applies only when it follows
//!   the last one directly and no keyframe is awaited; otherwise it is
//!   dropped and the outcome asks `Resync::Tile` once per gap.
//!
//! Caps, so a hostile server cannot make it hold unbounded memory (the
//! `MAX_*` constants below, each above what the guest sends):
//! - A scene delta that would go past the windows, panels or notifications
//!   cap, or a snapshot already past one, leaves no scene and asks
//!   `Resync::Scene`. So does a pane snapshot or `Size` for a new handle
//!   once the panes or tiles cap is reached.
//! - So does a panel detail, a strip, an image or the phone's windows past
//!   a cap of the rich scene, in a delta or in a snapshot.
//! - A pane snapshot or delta past the grid size or the links cap drops the
//!   pane and asks `Resync::Pane`.
//! - The history cache forgets its oldest rows past its row or byte cap.
//! - A commit past its frame cap, or past the bytes all unfinished commits
//!   may hold, is dropped with its later frames; the outcome asks
//!   `Resync::Tile` once per gap.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Message;
use crate::common::{GridSize, Row, Run, Style};
use crate::control::Resync;
use crate::pane::{Cursor, Hyperlink, Mark, Modes, Pane, PaneDelta, PaneOp, PaneSnapshot, Selection};
use crate::scene::{
    Content, Decoration, Graphic, Image, MAX_IMAGE_BYTES, MAX_IMAGES, MAX_PICTURE_SIDE, Panel, PanelDetail, PanelGraphic, PanelModel, Rich, Scene, SceneDelta,
    SceneOp, SceneSnapshot, Strip, Window,
};
use crate::cosmoja::{Cosmoja, CosmojaOp, Dock, Layout, MAX_PICTURE_DATA, Picture, TopBar};
use crate::tile::{Damage, Tile};
use crate::validate::{MAX_COLS, MAX_ROWS};
#[cfg(feature = "provider")]
use crate::provider::{self, ProvidedWindow, Provider, ProviderCard, ProviderDelta, ProviderOp, ProviderSnapshot};

// Caps on what a hostile or buggy server can make the mirror hold. A legit
// guest stays well below each. Past one, the mirror drops that state and
// asks a resync; the history cache forgets its oldest rows instead.

/// Windows in the scene. The guest's desktop shows a few dozen at most.
const MAX_WINDOWS: usize = 1024;
/// Panels in the scene. The guest sends the status bar, one overlay and the
/// timeline sheet.
const MAX_PANELS: usize = 256;
/// Notifications in the scene. The guest sends a viewer at most 16.
const MAX_NOTIFICATIONS: usize = 256;
/// Panes held: one per terminal window.
const MAX_PANES: usize = MAX_WINDOWS;
/// Pixel windows held: one per window.
const MAX_TILES: usize = MAX_WINDOWS;
/// Windows a phone viewer shows: each is a window of the scene.
const MAX_PHONE_WINDOWS: usize = MAX_WINDOWS;
/// A pane's grid fits on the desktop, which is never larger than the
/// largest viewer screen the server accepts.
const MAX_PANE_COLS: u16 = MAX_COLS;
const MAX_PANE_ROWS: u16 = MAX_ROWS;
/// A panel's rows past this are never on screen: the desktop is at most
/// this tall.
const MAX_PANEL_ROWS: u16 = MAX_ROWS;
/// Hit targets in one panel. The guest sends one per status bar item or
/// menu, launcher or dialog row: never more than the desktop has columns.
const MAX_PANEL_TARGETS: usize = 4 * MAX_COLS as usize;
/// Hyperlinks one pane holds. The guest sends a snapshot with a fresh table
/// once its table passes 4096, and one delta adds far fewer than 4096 more.
const MAX_PANE_LINKS: usize = 8192;
/// OSC 133 marks one pane holds, the newest. The guest keeps this many.
const MAX_MARKS: usize = 256;
/// History rows cached per pane. The guest keeps at most 10,000 history
/// rows, and one scroll caches at most a screen more.
const MAX_CACHED_ROWS: usize = 16 << 10;
/// Bytes of history rows cached per pane, as `row_bytes` counts them. The
/// cache is only a copy: the client can ask for evicted rows again.
const MAX_CACHED_BYTES: usize = 64 << 20;
/// Frames one tile commit spans. The guest cuts a commit into at most a
/// few dozen strips.
const MAX_COMMIT_FRAMES: usize = 1024;
/// Data bytes of unfinished tile commits, over all windows. A keyframe of
/// the guest's largest surface (16 Mpixels, 64 MiB raw) stays below it even
/// as PNG of noise.
const MAX_PENDING_BYTES: usize = 96 << 20;
/// Shapes one panel's detail holds. The guest sends a few per row (an
/// icon, a checkbox, the chips of a chord): far fewer than this.
const MAX_PANEL_GRAPHICS: usize = 4 * MAX_COLS as usize;
/// Decorations one panel's detail holds. The guest sends a fill, an
/// outline and a few lines per card or row.
const MAX_PANEL_DECORATIONS: usize = 4 * MAX_COLS as usize;
/// Roles one panel's detail holds: at most one per hit target.
const MAX_PANEL_ROLES: usize = MAX_PANEL_TARGETS;
/// Branches in one timeline tree. The guest draws those that fit in the
/// sheet, a few dozen.
const MAX_TREE_LIMBS: usize = 1024;
/// Recorded stretches, and snapshot dots, on the timeline's line or on one
/// branch. Positions are eighths of a column, so a line as wide as the
/// widest desktop has no more distinct ones.
const MAX_LINE_MARKS: usize = 8 * MAX_COLS as usize;
/// Swatches in one `Dots` decoration. The guest shows a theme's few
/// colours.
const MAX_DOT_COLORS: usize = 64;
/// Bytes of one QR code's modules. The largest code (version 40) with its
/// quiet zone is 185 modules a side, under 5 KiB of bits.
const MAX_QR_BYTES: usize = 8 << 10;
/// Items on the Cosmoja top bar. The guest sends about eight.
const MAX_TOP_BAR_ITEMS: usize = 64;
/// Items in the Cosmoja dock: pinned apps, the windows and the launcher.
const MAX_DOCK_ITEMS: usize = MAX_WINDOWS + 64;
/// Built-in wallpapers a Cosmoja layout lists. The guest has six.
const MAX_WALLPAPERS: usize = 64;
/// Entries in one panel model: a menu page's rows. The guest's longest page
/// has about twenty.
const MAX_MODEL_ENTRIES: usize = 256;
/// A dialog's paragraphs and buttons.
const MAX_MODEL_BODY: usize = 64;
const MAX_MODEL_BUTTONS: usize = 16;
/// Key chips on one entry.
const MAX_MODEL_KEYS: usize = 8;
/// Bytes of any one text in a model.
const MAX_MODEL_TEXT: usize = 4096;

/// Everything the client holds of the server's state.
#[derive(Clone, Debug, Default)]
pub struct Mirror {
    scene: Option<SceneSnapshot>,
    /// What the desktop paints over the scene, held only next to a scene
    /// that came as a `RichSnapshot`.
    rich: Option<Rich>,
    /// The Cosmoja layout, held only next to a scene that came as a
    /// `CosmojaSnapshot`.
    cosmoja: Option<Cosmoja>,
    /// The user's wallpaper picture, held only next to the Cosmoja layout.
    picture: Option<Picture>,
    /// The panels' models (`SceneOp::Model`), by panel, held only next to
    /// rich state. A snapshot drops them: the server sends them after it.
    models: Vec<PanelModel>,
    panes: BTreeMap<u32, PaneMirror>,
    tiles: BTreeMap<u32, TileMirror>,
    /// The client's guess of what a navigation chord does (`predict`),
    /// written over the scene, with the server's values it covers.
    #[cfg(feature = "view")]
    predicted: Option<(Prediction, Prediction)>,
    /// A provider connection's scene ([`crate::provider`]), in place of
    /// `scene`: a mirror holds one kind of scene at a time.
    #[cfg(feature = "provider")]
    provider: Option<ProviderSnapshot>,
}

/// A guessed focus, window places, camera and Cosmoja stacking, or the
/// server's values they cover.
#[cfg(feature = "view")]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Prediction {
    pub focus: Option<u32>,
    pub places: Vec<(u32, crate::scene::Place)>,
    pub camera: Option<crate::scene::Camera>,
    /// Cosmoja windows' stacking order (`CosmojaWindow::z`), by handle.
    pub stack: Vec<(u32, u32)>,
}

/// What applying one message asks of the client.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Outcome {
    /// Resync requests the client should send (deduplicated, in order).
    pub resync: Vec<Resync>,
    /// A tile commit that completed with this message: draw its rects now.
    pub commit: Option<Commit>,
}

impl Outcome {
    fn ask(&mut self, resync: Resync) {
        if !self.resync.contains(&resync) {
            self.resync.push(resync);
        }
    }
}

/// A whole tile commit, ready to draw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Commit {
    pub window: u32,
    pub commit: u64,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
    /// The commit's frames in arrival order.
    pub rects: Vec<Damage>,
}

impl Mirror {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one server message (scene, pane or tile family). Control,
    /// input and clipboard messages are ignored and return
    /// `Outcome::default()`.
    pub fn apply(&mut self, message: &Message) -> Outcome {
        // The server's scene changes under a guess: it lands on the
        // server's values, and the guess goes over them again.
        #[cfg(feature = "view")]
        if matches!(message, Message::Scene(_))
            && let Some((guess, server)) = self.predicted.take()
        {
            self.write(&server);
            let outcome = self.apply(message);
            self.predict(guess);
            return outcome;
        }
        let mut outcome = Outcome::default();
        match message {
            Message::Scene(Scene::Snapshot(snapshot)) => self.scene_snapshot(snapshot, None, None, &mut outcome),
            Message::Scene(Scene::RichSnapshot(snapshot)) => {
                self.scene_snapshot(&snapshot.scene, Some(&snapshot.rich), None, &mut outcome);
            }
            Message::Scene(Scene::CosmojaSnapshot(snapshot)) => {
                let cosmoja = (&snapshot.cosmoja, snapshot.picture.as_ref());
                self.scene_snapshot(&snapshot.scene, Some(&snapshot.rich), Some(cosmoja), &mut outcome);
            }
            Message::Scene(Scene::Delta(delta)) => self.scene_delta(delta, &mut outcome),
            Message::Pane(Pane::Snapshot(snapshot)) => self.pane_snapshot(snapshot, &mut outcome),
            Message::Pane(Pane::Delta(delta)) => self.pane_delta(delta, &mut outcome),
            Message::Pane(Pane::History(page)) => {
                if let Some(pane) = self.panes.get_mut(&page.pane)
                    && pane.revision == page.revision
                {
                    pane.apply_page(page);
                }
            }
            Message::Tile(Tile::Size { window, width, height }) => {
                if !self.tiles.contains_key(window) && self.tiles.len() >= MAX_TILES {
                    // A scene snapshot drops the tiles no window shows.
                    outcome.ask(Resync::Scene);
                    return outcome;
                }
                let tile = self.tiles.entry(*window).or_default();
                tile.width = *width;
                tile.height = *height;
                tile.sized = true;
                tile.pending = None;
                tile.skip = None;
                tile.awaiting_keyframe = true;
                tile.resync_asked = false;
            }
            Message::Tile(Tile::Damage(damage)) => {
                let others: usize = self
                    .tiles
                    .iter()
                    .filter(|(handle, _)| **handle != damage.window)
                    .filter_map(|(_, tile)| tile.pending.as_ref())
                    .map(|pending| pending.bytes)
                    .sum();
                if let Some(tile) = self.tiles.get_mut(&damage.window) {
                    tile.damage(damage, MAX_PENDING_BYTES.saturating_sub(others), &mut outcome);
                }
            }
            // A copy is for the client's clipboard; the mirror keeps none.
            Message::Control(_) | Message::Input(_) | Message::Clipboard(_) => {}
            // Views are the session's menus ([`crate::menus`]).
            #[cfg(feature = "view")]
            Message::View(_) => {}
            #[cfg(feature = "provider")]
            Message::Provider(Provider::Snapshot(snapshot)) => self.provider_snapshot(snapshot, &mut outcome),
            #[cfg(feature = "provider")]
            Message::Provider(Provider::Delta(delta)) => self.provider_delta(delta, &mut outcome),
            // A client's own messages.
            #[cfg(feature = "provider")]
            Message::Provider(_) => {}
        }
        outcome
    }
}

#[cfg(feature = "view")]
impl Mirror {
    /// Writes a guess over the scene (the client ran a navigation chord on
    /// its copy of the plane): `focus`, each listed window's place (those
    /// the scene holds) and the camera. The revision stays the server's,
    /// and later scene messages apply under the guess until
    /// [`Self::settle`]. A guess on a guess replaces it. True when it
    /// changed what the scene shows.
    pub fn predict(&mut self, guess: Prediction) -> bool {
        let shown = self.read(&guess);
        if let Some((_, server)) = self.predicted.take() {
            self.write(&server);
        }
        let server = self.read(&guess);
        self.write(&guess);
        let changed = self.read(&guess) != shown;
        self.predicted = Some((guess, server));
        changed
    }

    /// Drops the guess: the scene is the server's again. True when that
    /// changed it.
    pub fn settle(&mut self) -> bool {
        let Some((guess, server)) = self.predicted.take() else { return false };
        let shown = self.read(&guess);
        self.write(&server);
        self.read(&guess) != shown
    }

    /// Whether a guess is over the scene.
    pub fn predicting(&self) -> bool {
        self.predicted.is_some()
    }

    /// Whether the server's scene under the guess already shows what it
    /// guessed (the server caught up): settling then changes nothing.
    pub fn agrees(&self) -> bool {
        // The scene shows the guess; the server's values are kept aside.
        self.predicted.as_ref().is_some_and(|(guess, server)| self.read(guess) == *server)
    }

    /// The scene's values where `like` names them.
    fn read(&self, like: &Prediction) -> Prediction {
        let Some(scene) = &self.scene else { return Prediction::default() };
        Prediction {
            focus: scene.focus,
            places: like.places.iter().filter_map(|(handle, _)| scene.windows.iter().find(|window| window.handle == *handle).map(|window| (*handle, window.place.clone()))).collect(),
            camera: like.camera.and(self.rich.as_ref().map(|rich| rich.camera)),
            stack: like
                .stack
                .iter()
                .filter_map(|(handle, _)| self.cosmoja.as_ref()?.windows.iter().find(|window| window.handle == *handle).map(|window| (*handle, window.z)))
                .collect(),
        }
    }

    fn write(&mut self, values: &Prediction) {
        let Some(scene) = &mut self.scene else { return };
        scene.focus = values.focus;
        for (handle, place) in &values.places {
            if let Some(window) = scene.windows.iter_mut().find(|window| window.handle == *handle) {
                window.place = place.clone();
            }
        }
        if let (Some(camera), Some(rich)) = (values.camera, self.rich.as_mut()) {
            rich.camera = camera;
        }
        if let Some(cosmoja) = self.cosmoja.as_mut() {
            for (handle, z) in &values.stack {
                if let Some(window) = cosmoja.windows.iter_mut().find(|window| window.handle == *handle) {
                    window.z = *z;
                }
            }
        }
    }
}

impl Mirror {
    /// The current scene as a snapshot value (revision = last applied), None
    /// before the first scene snapshot.
    pub fn scene(&self) -> Option<&SceneSnapshot> {
        self.scene.as_ref()
    }

    /// What the desktop paints over the scene, None for a client without
    /// `RICH_SCENE`: before the first `RichSnapshot` and after a plain
    /// snapshot.
    pub fn rich(&self) -> Option<&Rich> {
        self.rich.as_ref()
    }

    /// The Cosmoja layout, None for a client without `COSMOJA`: before the
    /// first `CosmojaSnapshot` and after any other snapshot.
    pub fn cosmoja(&self) -> Option<&Cosmoja> {
        self.cosmoja.as_ref()
    }

    /// What the panels hold as items, for a client granted `PANEL_MODEL`.
    pub fn models(&self) -> &[PanelModel] {
        &self.models
    }

    /// Panel `panel`'s model, if the server sent one.
    pub fn model(&self, panel: u32) -> Option<&PanelModel> {
        self.models.iter().find(|model| model.panel == panel)
    }

    /// The user's wallpaper picture: what `Wallpaper.image` names, while it
    /// is this picture's id.
    pub fn cosmoja_picture(&self) -> Option<&Picture> {
        self.picture.as_ref()
    }

    pub fn pane(&self, pane: u32) -> Option<&PaneMirror> {
        self.panes.get(&pane)
    }

    pub fn tile(&self, window: u32) -> Option<&TileMirror> {
        self.tiles.get(&window)
    }

    pub fn panes(&self) -> impl Iterator<Item = (u32, &PaneMirror)> {
        self.panes.iter().map(|(handle, pane)| (*handle, pane))
    }

    /// A provider connection's scene, None before the first provider
    /// snapshot and after a scene snapshot.
    #[cfg(feature = "provider")]
    pub fn provider(&self) -> Option<&ProviderSnapshot> {
        self.provider.as_ref()
    }

    fn scene_snapshot(
        &mut self,
        snapshot: &SceneSnapshot,
        rich: Option<&Rich>,
        cosmoja: Option<(&Cosmoja, Option<&Picture>)>,
        outcome: &mut Outcome,
    ) {
        let over = snapshot.windows.len() > MAX_WINDOWS
            || snapshot.panels.len() > MAX_PANELS
            || snapshot.panels.iter().any(|panel| panel.targets.len() > MAX_PANEL_TARGETS)
            || snapshot.notifications.len() > MAX_NOTIFICATIONS
            || cosmoja.and_then(|(_, picture)| picture).is_some_and(|picture| check_picture(picture).is_err());
        let rich = if over { Err(Refused) } else { rich.map(|sent| held_rich(&snapshot.panels, sent)).transpose() };
        let held = cosmoja.map(|(sent, _)| held_cosmoja(&snapshot.windows, sent)).transpose();
        let (Ok(rich), Ok(held)) = (rich, held) else {
            self.scene = None;
            self.rich = None;
            self.cosmoja = None;
            self.picture = None;
            self.models.clear();
            outcome.ask(Resync::Scene);
            return;
        };
        #[cfg(feature = "provider")]
        {
            self.provider = None;
        }
        keep_shown(&snapshot.windows, &mut self.panes, &mut self.tiles);
        self.scene = Some(snapshot.clone());
        self.rich = rich;
        self.cosmoja = held;
        self.picture = cosmoja.and_then(|(_, picture)| picture).cloned();
        self.models.clear();
    }

    fn scene_delta(&mut self, delta: &SceneDelta, outcome: &mut Outcome) {
        let Some(scene) = self.scene.as_mut() else {
            outcome.ask(Resync::Scene);
            return;
        };
        if delta.revision <= scene.revision {
            return;
        }
        if scene.revision.checked_add(1) != Some(delta.revision) {
            outcome.ask(Resync::Scene);
            return;
        }
        let (rich, cosmoja, held_picture, models) = (&mut self.rich, &mut self.cosmoja, &mut self.picture, &mut self.models);
        let applied = delta.ops.iter().try_for_each(|op| {
            // The picture is held beside the layout, only next to one.
            if let SceneOp::Cosmoja(CosmojaOp::Picture(picture)) = op {
                cosmoja.as_ref().ok_or(Refused)?;
                check_picture(picture)?;
                *held_picture = Some(picture.clone());
                return Ok(());
            }
            if let SceneOp::Model(model) = op {
                rich.as_ref().ok_or(Refused)?;
                return set_model(&scene.panels, models, model);
            }
            if let SceneOp::Panel(Panel { id, .. }) | SceneOp::RemovePanel(id) = op {
                // The model was the old panel's: the server sends the new
                // one's after this op.
                models.retain(|model| model.panel != *id);
            }
            apply_scene_op(scene, rich.as_mut(), cosmoja.as_mut(), &mut self.panes, &mut self.tiles, op)?;
            // A window gone from the scene takes its Cosmoja place along.
            if let (Some(cosmoja), SceneOp::RemoveWindow(_) | SceneOp::ZOrder(_)) = (cosmoja.as_mut(), op) {
                cosmoja.windows.retain(|held| scene.windows.iter().any(|window| window.handle == held.handle));
            }
            Ok::<(), Refused>(())
        });
        if applied.is_err() {
            // Part of the delta applied: only a snapshot repairs the scene.
            self.scene = None;
            self.rich = None;
            self.cosmoja = None;
            self.picture = None;
            self.models.clear();
            outcome.ask(Resync::Scene);
            return;
        }
        scene.revision = delta.revision;
    }

    fn pane_snapshot(&mut self, snapshot: &PaneSnapshot, outcome: &mut Outcome) {
        if !self.panes.contains_key(&snapshot.pane) && self.panes.len() >= MAX_PANES {
            // A scene snapshot drops the panes no window shows.
            outcome.ask(Resync::Scene);
            return;
        }
        match PaneMirror::from_snapshot(snapshot) {
            Ok(pane) => {
                self.panes.insert(snapshot.pane, pane);
            }
            Err(OverCap) => {
                self.panes.remove(&snapshot.pane);
                outcome.ask(Resync::Pane(snapshot.pane));
            }
        }
    }

    fn pane_delta(&mut self, delta: &PaneDelta, outcome: &mut Outcome) {
        let Some(pane) = self.panes.get_mut(&delta.pane) else {
            outcome.ask(Resync::Pane(delta.pane));
            return;
        };
        if delta.revision <= pane.revision {
            return;
        }
        if pane.revision.checked_add(1) != Some(delta.revision) {
            outcome.ask(Resync::Pane(delta.pane));
            return;
        }
        if delta.ops.iter().try_for_each(|op| pane.apply_op(op)).is_err() {
            // Part of the delta applied: drop the pane until a snapshot.
            self.panes.remove(&delta.pane);
            outcome.ask(Resync::Pane(delta.pane));
            return;
        }
        pane.revision = delta.revision;
    }
}

#[cfg(feature = "provider")]
impl Mirror {
    /// Replaces everything held with the provider scene, the scene of
    /// another kind included. One past a cap leaves no scene and asks
    /// `Resync(Scene)`.
    fn provider_snapshot(&mut self, snapshot: &ProviderSnapshot, outcome: &mut Outcome) {
        self.scene = None;
        self.rich = None;
        self.cosmoja = None;
        self.picture = None;
        self.models.clear();
        #[cfg(feature = "view")]
        {
            self.predicted = None;
        }
        let fits = snapshot.windows.len() <= provider::MAX_WINDOWS
            && snapshot.notifications.len() <= provider::MAX_NOTIFICATIONS
            && snapshot.cards.len() <= provider::MAX_CARDS
            && snapshot.cards.iter().all(|card| card_fits(card))
            && snapshot.images.len() <= provider::MAX_IMAGES
            && snapshot.images.iter().all(image_fits)
            && snapshot.images.iter().map(|image| image.rgba.len()).sum::<usize>() <= provider::MAX_IMAGE_BYTES;
        if !fits {
            self.provider = None;
            outcome.ask(Resync::Scene);
            return;
        }
        keep_shown(&snapshot.windows, &mut self.panes, &mut self.tiles);
        self.provider = Some(snapshot.clone());
    }

    /// As a scene delta: only at the held revision plus one, a gap asks
    /// `Resync(Scene)`, and one that would go past a cap leaves no scene.
    fn provider_delta(&mut self, delta: &ProviderDelta, outcome: &mut Outcome) {
        let Some(held) = self.provider.as_mut() else {
            outcome.ask(Resync::Scene);
            return;
        };
        if delta.revision <= held.revision {
            return;
        }
        if held.revision.checked_add(1) != Some(delta.revision) {
            outcome.ask(Resync::Scene);
            return;
        }
        if delta.ops.iter().try_for_each(|op| apply_provider_op(held, &mut self.panes, &mut self.tiles, op)).is_err() {
            // Part of the delta applied: only a snapshot repairs it.
            self.provider = None;
            outcome.ask(Resync::Scene);
            return;
        }
        held.revision = delta.revision;
    }
}

/// Applies one provider op, or refuses it when it would take the scene past
/// a cap or carries a card or image that breaks its limits. Ops for a
/// window, notification or card the scene does not hold change nothing.
#[cfg(feature = "provider")]
fn apply_provider_op(
    scene: &mut ProviderSnapshot,
    panes: &mut BTreeMap<u32, PaneMirror>,
    tiles: &mut BTreeMap<u32, TileMirror>,
    op: &ProviderOp,
) -> Result<(), Refused> {
    match op {
        ProviderOp::Window(window) => match scene.windows.iter().position(|held| held.handle == window.handle) {
            Some(index) => {
                let old = core::mem::replace(&mut scene.windows[index], window.clone());
                if old.content != window.content {
                    forget(&scene.windows, panes, tiles, old.handle, old.content);
                }
            }
            None if scene.windows.len() >= provider::MAX_WINDOWS => return Err(Refused),
            None => scene.windows.push(window.clone()),
        },
        ProviderOp::RemoveWindow(handle) => {
            if let Some(index) = scene.windows.iter().position(|held| held.handle == *handle) {
                let old = scene.windows.remove(index);
                forget(&scene.windows, panes, tiles, old.handle, old.content);
            }
        }
        ProviderOp::Title { window: handle, title } => {
            if let Some(held) = scene.windows.iter_mut().find(|held| held.handle == *handle) {
                held.title = title.clone();
            }
        }
        ProviderOp::Size { window: handle, size } => {
            if let Some(held) = scene.windows.iter_mut().find(|held| held.handle == *handle) {
                held.size = *size;
            }
        }
        ProviderOp::Flags { window: handle, flags } => {
            if let Some(held) = scene.windows.iter_mut().find(|held| held.handle == *handle) {
                held.flags = *flags;
            }
        }
        ProviderOp::Focus(focus) => scene.focus = *focus,
        ProviderOp::Theme(theme) => scene.theme = theme.clone(),
        ProviderOp::Pointer(pointer) => scene.pointer = *pointer,
        ProviderOp::Notify(notification) => match scene.notifications.iter().position(|held| held.id == notification.id) {
            Some(index) => scene.notifications[index] = notification.clone(),
            None if scene.notifications.len() >= provider::MAX_NOTIFICATIONS => return Err(Refused),
            None => scene.notifications.push(notification.clone()),
        },
        ProviderOp::Dismiss(id) => scene.notifications.retain(|notification| notification.id != *id),
        ProviderOp::Card(card) if !card_fits(card) => return Err(Refused),
        ProviderOp::Card(card) => match scene.cards.iter().position(|held| held.window == card.window && held.model.panel == card.model.panel) {
            Some(index) => scene.cards[index] = card.clone(),
            None if scene.cards.len() >= provider::MAX_CARDS => return Err(Refused),
            None => scene.cards.push(card.clone()),
        },
        ProviderOp::RemoveCard { window, panel } => scene.cards.retain(|card| card.window != *window || card.model.panel != *panel),
        ProviderOp::Image(image) => set_image(&mut scene.images, image)?,
        ProviderOp::Dock(dock) if !panel_fits(&dock.panel) || !dock.detail.as_ref().is_none_or(detail_fits) => return Err(Refused),
        ProviderOp::Dock(dock) => match scene.docks.iter().position(|held| held.handle == dock.handle) {
            Some(index) => scene.docks[index] = (**dock).clone(),
            None if scene.docks.len() >= provider::MAX_DOCKS => return Err(Refused),
            None => scene.docks.push((**dock).clone()),
        },
        ProviderOp::RemoveDock(handle) => {
            scene.docks.retain(|dock| dock.handle != *handle);
            scene.chats.retain(|chat| chat.handle != *handle);
        }
        ProviderOp::Chat(chat) if !chat.fits() => return Err(Refused),
        ProviderOp::Chat(chat) => match scene.chats.iter().position(|held| held.handle == chat.handle) {
            Some(index) => scene.chats[index] = (**chat).clone(),
            None if scene.chats.len() >= provider::MAX_DOCKS => return Err(Refused),
            None => scene.chats.push((**chat).clone()),
        },
    }
    Ok(())
}

/// Applies one scene op, or refuses it when it would take the scene past a
/// cap or is a rich op for a scene without rich state.
fn apply_scene_op(
    scene: &mut SceneSnapshot,
    rich: Option<&mut Rich>,
    cosmoja: Option<&mut Cosmoja>,
    panes: &mut BTreeMap<u32, PaneMirror>,
    tiles: &mut BTreeMap<u32, TileMirror>,
    op: &SceneOp,
) -> Result<(), Refused> {
    match op {
        SceneOp::Screen(screen) => scene.screen = *screen,
        SceneOp::Theme(theme) => scene.theme = theme.clone(),
        SceneOp::Workspaces { workspaces, active } => {
            scene.workspaces = workspaces.clone();
            scene.active_workspace = *active;
        }
        SceneOp::Window(window) => {
            match scene.windows.iter().position(|held| held.handle == window.handle) {
                Some(index) => {
                    let old = core::mem::replace(&mut scene.windows[index], window.clone());
                    if old.content != window.content {
                        forget(&scene.windows, panes, tiles, old.handle, old.content);
                    }
                }
                None if scene.windows.len() >= MAX_WINDOWS => return Err(Refused),
                None => scene.windows.push(window.clone()),
            }
        }
        SceneOp::RemoveWindow(handle) => {
            let mut removed = Vec::new();
            scene.windows.retain(|window| {
                let keep = window.handle != *handle;
                if !keep {
                    removed.push(window.content);
                }
                keep
            });
            for content in removed {
                forget(&scene.windows, panes, tiles, *handle, content);
            }
        }
        SceneOp::Title { window, title } => {
            if let Some(held) = scene.windows.iter_mut().find(|held| held.handle == *window) {
                held.title = title.clone();
            }
        }
        SceneOp::Place { window, place } => {
            if let Some(held) = scene.windows.iter_mut().find(|held| held.handle == *window) {
                held.place = *place;
            }
        }
        SceneOp::ZOrder(order) => {
            let mut old = core::mem::take(&mut scene.windows);
            for handle in order {
                if let Some(index) = old.iter().position(|window| window.handle == *handle) {
                    scene.windows.push(old.remove(index));
                }
            }
            for window in old {
                forget(&scene.windows, panes, tiles, window.handle, window.content);
            }
        }
        SceneOp::Focus(focus) => scene.focus = *focus,
        SceneOp::Panel(panel) if panel.targets.len() > MAX_PANEL_TARGETS => return Err(Refused),
        SceneOp::Panel(panel) => match scene.panels.iter().position(|held| held.id == panel.id) {
            Some(index) => {
                scene.panels[index] = panel.clone();
                // The detail was the old panel's: the server sends the new
                // one's after this op.
                if let Some(rich) = rich {
                    rich.details.retain(|detail| detail.panel != panel.id);
                }
            }
            None if scene.panels.len() >= MAX_PANELS => return Err(Refused),
            None => scene.panels.push(panel.clone()),
        },
        SceneOp::RemovePanel(id) => {
            scene.panels.retain(|panel| panel.id != *id);
            if let Some(rich) = rich {
                rich.details.retain(|detail| detail.panel != *id);
            }
        }
        SceneOp::PanelRows { panel, first, rows } => {
            if let Some(held) = scene.panels.iter_mut().find(|held| held.id == *panel) {
                // Rows past the panel's height, or the desktop's, are never
                // drawn.
                let end = usize::from(held.rect.height.min(MAX_PANEL_ROWS));
                let first = usize::from(*first);
                if first >= end {
                    return Ok(());
                }
                if held.rows.len() < first {
                    held.rows.resize(first, Row::default());
                }
                for (offset, row) in rows.iter().take(end - first).enumerate() {
                    match held.rows.get_mut(first + offset) {
                        Some(slot) => *slot = row.clone(),
                        None => held.rows.push(row.clone()),
                    }
                }
            }
        }
        SceneOp::PanelSelect { panel, selected } => {
            if let Some(held) = scene.panels.iter_mut().find(|held| held.id == *panel) {
                held.selected = *selected;
            }
        }
        SceneOp::Pointer(pointer) => scene.pointer = *pointer,
        SceneOp::Notify(notification) => {
            match scene.notifications.iter().position(|held| held.id == notification.id) {
                Some(index) => scene.notifications[index] = notification.clone(),
                None if scene.notifications.len() >= MAX_NOTIFICATIONS => return Err(Refused),
                None => scene.notifications.push(notification.clone()),
            }
        }
        SceneOp::Dismiss(id) => scene.notifications.retain(|notification| notification.id != *id),
        SceneOp::PanelDetail(detail) => set_detail(&scene.panels, rich.ok_or(Refused)?, detail)?,
        SceneOp::Image(image) => set_image(&mut rich.ok_or(Refused)?.images, image)?,
        SceneOp::Camera(camera) => rich.ok_or(Refused)?.camera = *camera,
        SceneOp::Strip(strip) => set_strip(rich.ok_or(Refused)?, strip)?,
        SceneOp::Overview(overview) => rich.ok_or(Refused)?.overview = *overview,
        SceneOp::ReducedMotion(reduced) => rich.ok_or(Refused)?.reduced_motion = *reduced,
        SceneOp::Mode(mode) => rich.ok_or(Refused)?.mode = *mode,
        SceneOp::PhoneWindows(windows) => set_phone_windows(rich.ok_or(Refused)?, windows)?,
        SceneOp::Cosmoja(op) => apply_cosmoja_op(&scene.windows, cosmoja.ok_or(Refused)?, op)?,
        // How the delta comes on screen and the edge bounce are for the
        // client's drawing: the mirror holds nothing of them.
        SceneOp::Motion(_) | SceneOp::Bounce(_) => {
            rich.ok_or(Refused)?;
        }
        // Held beside the scene (`Mirror::scene_delta`).
        SceneOp::Model(_) => return Err(Refused),
    }
    Ok(())
}

/// Whether a model is within the caps on its entries, buttons and texts.
pub(crate) fn model_fits(model: &PanelModel) -> bool {
    let long = |text: &String| text.len() > MAX_MODEL_TEXT;
    !(model.entries.len() > MAX_MODEL_ENTRIES
        || model.body.len() > MAX_MODEL_BODY
        || model.buttons.len() > MAX_MODEL_BUTTONS
        || long(&model.title)
        || model.body.iter().any(long)
        || model.buttons.iter().any(|button| long(&button.label))
        || model.entries.iter().any(|entry| {
            long(&entry.label)
                || long(&entry.note)
                || long(&entry.value)
                || entry.shortcut.len() > MAX_MODEL_KEYS
                || entry.shortcut.iter().any(long)
        }))
}

/// Whether a panel is within the caps on its rows and targets.
#[cfg(any(feature = "view", feature = "provider"))]
pub(crate) fn panel_fits(panel: &Panel) -> bool {
    panel.targets.len() <= MAX_PANEL_TARGETS && panel.rows.len() <= usize::from(MAX_PANEL_ROWS)
}

/// Whether a provider's card is within the caps on its model and, drawn,
/// on its panel's size, rows and targets and its detail.
#[cfg(feature = "provider")]
fn card_fits(card: &ProviderCard) -> bool {
    model_fits(&card.model)
        && card.cells.as_ref().is_none_or(|cells| {
            cells.panel.rect.width <= MAX_COLS
                && cells.panel.rect.height <= MAX_ROWS
                && panel_fits(&cells.panel)
                && cells.detail.as_ref().is_none_or(detail_fits)
        })
}

/// Sets or replaces a panel's model; ignored for a panel the scene does not
/// hold, refused past a cap.
fn set_model(panels: &[Panel], models: &mut Vec<PanelModel>, model: &PanelModel) -> Result<(), Refused> {
    if !model_fits(model) {
        return Err(Refused);
    }
    if !panels.iter().any(|panel| panel.id == model.panel) {
        return Ok(());
    }
    match models.iter_mut().find(|held| held.panel == model.panel) {
        Some(held) => *held = model.clone(),
        None => models.push(model.clone()),
    }
    Ok(())
}

/// The Cosmoja state of a snapshot as the mirror holds it: one window
/// place per scene window, by handle.
fn held_cosmoja(windows: &[Window], sent: &Cosmoja) -> Result<Cosmoja, Refused> {
    if sent.windows.len() > MAX_WINDOWS {
        return Err(Refused);
    }
    let mut cosmoja = Cosmoja { windows: Vec::new(), ..sent.clone() };
    check_cosmoja_bars(&cosmoja.top_bar, &cosmoja.dock)?;
    check_layout(&cosmoja.layout)?;
    for window in &sent.windows {
        apply_cosmoja_op(windows, &mut cosmoja, &CosmojaOp::Window(*window))?;
    }
    Ok(cosmoja)
}

/// A wallpaper picture has a nonzero id and at most `MAX_PICTURE_DATA`
/// bytes; the client decodes it, so its pixels are not checked here.
fn check_picture(picture: &Picture) -> Result<(), Refused> {
    if picture.id == 0 || picture.data.is_empty() || picture.data.len() > MAX_PICTURE_DATA {
        return Err(Refused);
    }
    Ok(())
}

fn check_layout(layout: &Layout) -> Result<(), Refused> {
    if layout.wallpapers.len() > MAX_WALLPAPERS {
        return Err(Refused);
    }
    Ok(())
}

fn check_cosmoja_bars(top_bar: &TopBar, dock: &Dock) -> Result<(), Refused> {
    if top_bar.items.len() > MAX_TOP_BAR_ITEMS || dock.items.len() > MAX_DOCK_ITEMS {
        return Err(Refused);
    }
    Ok(())
}

fn apply_cosmoja_op(windows: &[Window], cosmoja: &mut Cosmoja, op: &CosmojaOp) -> Result<(), Refused> {
    match op {
        CosmojaOp::Layout(layout) => {
            check_layout(layout)?;
            cosmoja.layout = layout.clone();
        }
        CosmojaOp::Window(window) => {
            if !windows.iter().any(|held| held.handle == window.handle) {
                return Ok(());
            }
            match cosmoja.windows.iter_mut().find(|held| held.handle == window.handle) {
                Some(held) => *held = *window,
                None => cosmoja.windows.push(*window),
            }
        }
        CosmojaOp::RemoveWindow(handle) => cosmoja.windows.retain(|held| held.handle != *handle),
        CosmojaOp::TopBar(top_bar) => {
            check_cosmoja_bars(top_bar, &cosmoja.dock)?;
            cosmoja.top_bar = top_bar.clone();
        }
        CosmojaOp::Dock(dock) => {
            check_cosmoja_bars(&cosmoja.top_bar, dock)?;
            cosmoja.dock = dock.clone();
        }
        CosmojaOp::Snap(snap) => cosmoja.snap = *snap,
        // Held beside the layout (`Mirror::scene_delta`).
        CosmojaOp::Picture(_) => {}
    }
    Ok(())
}

/// The rich state of a snapshot as the mirror holds it: one detail per
/// panel of the scene, the last sent, and one image per id.
fn held_rich(panels: &[Panel], sent: &Rich) -> Result<Rich, Refused> {
    // A snapshot holds at most one detail per panel and one image per id.
    if sent.details.len() > MAX_PANELS || sent.images.len() > MAX_IMAGES {
        return Err(Refused);
    }
    let mut rich = Rich {
        camera: sent.camera,
        overview: sent.overview,
        reduced_motion: sent.reduced_motion,
        mode: sent.mode,
        ..Rich::default()
    };
    sent.details.iter().try_for_each(|detail| set_detail(panels, &mut rich, detail))?;
    sent.images.iter().try_for_each(|image| set_image(&mut rich.images, image))?;
    set_strip(&mut rich, &sent.strip)?;
    set_phone_windows(&mut rich, &sent.phone_windows)?;
    Ok(rich)
}

/// Whether a detail is within the caps on its graphics, decorations and
/// roles.
pub(crate) fn detail_fits(detail: &PanelDetail) -> bool {
    let marks_over = |pieces: &[(u16, u16)], dots: &[u16]| pieces.len() > MAX_LINE_MARKS || dots.len() > MAX_LINE_MARKS;
    let graphic_over = |held: &PanelGraphic| match &held.graphic {
        Graphic::Tree(tree) => {
            tree.limbs.len() > MAX_TREE_LIMBS || tree.limbs.iter().any(|limb| marks_over(&limb.pieces, &limb.dots))
        }
        Graphic::Keycap { .. }
        | Graphic::Icon { .. }
        | Graphic::Image { .. }
        | Graphic::Check { .. }
        | Graphic::Progress { .. }
        | Graphic::Signal { .. }
        | Graphic::Arrow { .. }
        | Graphic::Phone { .. }
        | Graphic::BranchMark { .. } => false,
    };
    let decoration_over = |decoration: &Decoration| match decoration {
        Decoration::Dots { colors, .. } => colors.len() > MAX_DOT_COLORS,
        Decoration::Qr { modules, .. } => modules.len() > MAX_QR_BYTES,
        Decoration::Fill { .. }
        | Decoration::Outline { .. }
        | Decoration::Edge { .. }
        | Decoration::Rule { .. }
        | Decoration::Divider { .. }
        | Decoration::Seam { .. }
        | Decoration::Caret { .. }
        | Decoration::Selection { .. } => false,
    };
    !(detail.graphics.len() > MAX_PANEL_GRAPHICS
        || detail.decorations.len() > MAX_PANEL_DECORATIONS
        || detail.roles.len() > MAX_PANEL_ROLES
        || detail.graphics.iter().any(graphic_over)
        || detail.decorations.iter().any(decoration_over))
}

/// Sets, or replaces, a panel's detail. A detail for a panel the scene
/// does not hold is ignored; one past a cap is refused.
fn set_detail(panels: &[Panel], rich: &mut Rich, detail: &PanelDetail) -> Result<(), Refused> {
    if !detail_fits(detail) {
        return Err(Refused);
    }
    if !panels.iter().any(|panel| panel.id == detail.panel) {
        return Ok(());
    }
    match rich.details.iter_mut().find(|held| held.panel == detail.panel) {
        Some(held) => *held = detail.clone(),
        None => rich.details.push(detail.clone()),
    }
    Ok(())
}

/// Whether an image's bytes are its `width * height * 4` and its sides
/// within 1 to `MAX_PICTURE_SIDE` (a server sends one past
/// `MAX_IMAGE_SIDE` only to a client that granted `Capability::PICTURES`).
pub(crate) fn image_fits(image: &Image) -> bool {
    let sides = 1..=MAX_PICTURE_SIDE;
    // The sides are checked first, so the product stays small.
    sides.contains(&image.width)
        && sides.contains(&image.height)
        && image.rgba.len() == usize::from(image.width) * usize::from(image.height) * 4
}

/// Adds an image to a scene's, or replaces the one with its id. Refused when its bytes
/// are not its `width * height * 4`, when a side is 0 or past
/// `MAX_PICTURE_SIDE`, when a new one would go past `MAX_IMAGES`, and when
/// the images' bytes together would go past `MAX_IMAGE_BYTES`.
fn set_image(images: &mut Vec<Image>, image: &Image) -> Result<(), Refused> {
    if !image_fits(image) {
        return Err(Refused);
    }
    let others: usize = images.iter().filter(|held| held.id != image.id).map(|held| held.rgba.len()).sum();
    if others + image.rgba.len() > MAX_IMAGE_BYTES {
        return Err(Refused);
    }
    match images.iter().position(|held| held.id == image.id) {
        Some(index) => images[index] = image.clone(),
        None if images.len() >= MAX_IMAGES => return Err(Refused),
        None => images.push(image.clone()),
    }
    Ok(())
}

/// Sets the timeline's line, refused past the cap on its stretches or dots.
fn set_strip(rich: &mut Rich, strip: &Option<Strip>) -> Result<(), Refused> {
    if strip.as_ref().is_some_and(|strip| strip.pieces.len() > MAX_LINE_MARKS || strip.dots.len() > MAX_LINE_MARKS) {
        return Err(Refused);
    }
    rich.strip = strip.clone();
    Ok(())
}

/// Sets the windows a phone viewer shows, refused past the windows cap.
/// The list is kept as sent: a handle the scene does not hold marks no
/// window.
fn set_phone_windows(rich: &mut Rich, windows: &[u32]) -> Result<(), Refused> {
    if windows.len() > MAX_PHONE_WINDOWS {
        return Err(Refused);
    }
    rich.phone_windows.clear();
    rich.phone_windows.extend_from_slice(windows);
    Ok(())
}

/// A scene op or a rich snapshot the mirror does not apply: it would take
/// the scene past a cap, it carries a malformed image, or it is a rich op
/// for a scene without rich state.
struct Refused;

/// A server message would take the mirror past one of its caps.
struct OverCap;

/// Drops the pane or tile state behind `content` of window `handle` once no
/// window in `windows` shows it any more.
fn forget<W: Shows>(
    windows: &[W],
    panes: &mut BTreeMap<u32, PaneMirror>,
    tiles: &mut BTreeMap<u32, TileMirror>,
    handle: u32,
    content: Content,
) {
    match content {
        Content::Cells { pane } => {
            if !windows.iter().any(|window| window.content() == content) {
                panes.remove(&pane);
            }
        }
        Content::Pixels => {
            if !windows.iter().any(|window| window.handle() == handle && window.content() == content) {
                tiles.remove(&handle);
            }
        }
        Content::Empty => {}
    }
}

/// Keeps pane state only for panes a window's `Content::Cells` names, and
/// tile state only for windows whose content is `Pixels`.
fn keep_shown<W: Shows>(windows: &[W], panes: &mut BTreeMap<u32, PaneMirror>, tiles: &mut BTreeMap<u32, TileMirror>) {
    panes.retain(|pane, _| windows.iter().any(|window| window.content() == Content::Cells { pane: *pane }));
    tiles.retain(|handle, _| windows.iter().any(|window| window.handle() == *handle && window.content() == Content::Pixels));
}

/// A window of either kind of scene, as far as the panes and tiles held
/// for it go.
trait Shows {
    fn handle(&self) -> u32;
    fn content(&self) -> Content;
}

impl Shows for Window {
    fn handle(&self) -> u32 {
        self.handle
    }

    fn content(&self) -> Content {
        self.content
    }
}

#[cfg(feature = "provider")]
impl Shows for ProvidedWindow {
    fn handle(&self) -> u32 {
        self.handle
    }

    fn content(&self) -> Content {
        self.content
    }
}

/// One terminal pane as the client holds it.
#[derive(Clone, Debug)]
pub struct PaneMirror {
    pane: u32,
    revision: u64,
    size: GridSize,
    top: u64,
    history: u32,
    /// Exactly `size.rows` screen rows, each normalized and clipped.
    rows: Vec<Row>,
    /// The cells each screen row covers, so a narrowing `Resize` clips only
    /// the rows it cuts.
    widths: Vec<u16>,
    /// History rows by stable index, below `top`.
    cached: BTreeMap<u64, Row>,
    /// What `cached` holds, as `row_bytes` counts it.
    cached_bytes: usize,
    cursor: Cursor,
    selection: Option<Selection>,
    links: Vec<Hyperlink>,
    marks: Vec<Mark>,
    modes: Modes,
    cwd: Option<String>,
    /// The PTY's echo and canonical bits (`PaneOp::Line`); a snapshot
    /// clears them until the next op.
    line: Option<crate::pane::LineMode>,
}

impl PaneMirror {
    fn from_snapshot(snapshot: &PaneSnapshot) -> Result<Self, OverCap> {
        let size = snapshot.size;
        if size.cols > MAX_PANE_COLS || size.rows > MAX_PANE_ROWS || snapshot.links.len() > MAX_PANE_LINKS {
            return Err(OverCap);
        }
        let rows = usize::from(size.rows);
        let mut pane = Self {
            pane: snapshot.pane,
            revision: snapshot.revision,
            size,
            top: snapshot.top,
            history: snapshot.history,
            rows: Vec::with_capacity(rows),
            widths: Vec::with_capacity(rows),
            cached: BTreeMap::new(),
            cached_bytes: 0,
            cursor: snapshot.cursor,
            selection: snapshot.selection,
            links: snapshot.links.clone(),
            marks: snapshot.marks.clone(),
            modes: snapshot.modes,
            cwd: snapshot.cwd.clone(),
            line: None,
        };
        for row in snapshot.rows.iter().take(rows) {
            let mut row = row.clone();
            pane.widths.push(fit(&mut row, size.cols));
            pane.rows.push(row);
        }
        pane.rows.resize(rows, Row::default());
        pane.widths.resize(rows, 0);
        pane.trim_marks();
        Ok(pane)
    }

    /// The pane's current state as a snapshot: each row normalized, trailing
    /// blank rows (`Row::default()` after normalize) trimmed.
    pub fn snapshot(&self) -> PaneSnapshot {
        let blank = Row::default();
        let used = self.rows.iter().rposition(|row| *row != blank).map_or(0, |last| last + 1);
        PaneSnapshot {
            pane: self.pane,
            revision: self.revision,
            size: self.size,
            top: self.top,
            history: self.history,
            rows: self.rows[..used].to_vec(),
            cursor: self.cursor,
            selection: self.selection,
            links: self.links.clone(),
            marks: self.marks.clone(),
            modes: self.modes,
            cwd: self.cwd.clone(),
        }
    }

    /// A screen or history row by stable index, if held (screen rows always;
    /// history rows only when cached from a page or a scroll).
    pub fn row(&self, index: u64) -> Option<&Row> {
        match index.checked_sub(self.top) {
            Some(offset) => usize::try_from(offset).ok().and_then(|offset| self.rows.get(offset)),
            None => self.cached.get(&index),
        }
    }

    /// Oldest stable index the pane's history still holds (top - history).
    pub fn first_existing(&self) -> u64 {
        self.top.saturating_sub(u64::from(self.history))
    }

    /// The pane revision the held state is at: the one an input aimed at
    /// this pane names.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn size(&self) -> GridSize {
        self.size
    }

    /// Stable index of the screen's first row.
    pub fn top(&self) -> u64 {
        self.top
    }

    /// History rows the server keeps above the screen.
    pub fn history(&self) -> u32 {
        self.history
    }

    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub fn links(&self) -> &[Hyperlink] {
        &self.links
    }

    /// OSC 133 marks, oldest first.
    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    pub fn modes(&self) -> &Modes {
        &self.modes
    }

    /// The shell's working directory (OSC 7).
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// The PTY's echo and canonical bits, once a `PaneOp::Line` came after
    /// the pane's snapshot.
    pub fn line(&self) -> Option<crate::pane::LineMode> {
        self.line
    }

    /// Applies one delta op, or refuses it when it would take the pane past
    /// a cap.
    fn apply_op(&mut self, op: &PaneOp) -> Result<(), OverCap> {
        match op {
            PaneOp::Resize(size) => {
                if size.cols > MAX_PANE_COLS || size.rows > MAX_PANE_ROWS {
                    return Err(OverCap);
                }
                self.size = *size;
                let rows = usize::from(size.rows);
                self.rows.resize(rows, Row::default());
                self.widths.resize(rows, 0);
                // Every row fits the old width: clip only those the new one cuts.
                for (row, width) in self.rows.iter_mut().zip(&mut self.widths) {
                    if *width > size.cols {
                        *width = fit(row, size.cols);
                    }
                }
            }
            PaneOp::Rows { first, rows } => {
                for (offset, row) in rows.iter().enumerate() {
                    let index = usize::from(*first) + offset;
                    if index >= self.rows.len() {
                        break;
                    }
                    let mut row = row.clone();
                    self.widths[index] = fit(&mut row, self.size.cols);
                    self.rows[index] = row;
                }
            }
            PaneOp::Cells { row, col, runs } => {
                let index = usize::from(*row);
                if let Some(held) = self.rows.get_mut(index) {
                    write_cells(held, *col, runs, self.size.cols);
                    // Clipped to the grid's width, so it fits.
                    self.widths[index] = held.cols() as u16;
                }
            }
            PaneOp::Scroll { top, bottom, lines, history } => self.scroll(*top, *bottom, *lines, *history),
            PaneOp::Cursor(cursor) => self.cursor = *cursor,
            PaneOp::Selection(selection) => self.selection = *selection,
            PaneOp::Link(link) => match self.links.iter().position(|held| held.id == link.id) {
                Some(index) => self.links[index] = link.clone(),
                None if self.links.len() >= MAX_PANE_LINKS => return Err(OverCap),
                None => self.links.push(link.clone()),
            },
            PaneOp::DropLink(id) => self.links.retain(|link| link.id != *id),
            PaneOp::Mark(mark) => {
                self.marks.push(mark.clone());
                self.trim_marks();
            }
            PaneOp::History(count) => {
                self.history = *count;
                self.trim_cache(self.first_existing());
                self.trim_marks();
            }
            PaneOp::Modes(modes) => self.modes = *modes,
            PaneOp::Cwd(cwd) => self.cwd = cwd.clone(),
            PaneOp::Line(line) => self.line = Some(*line),
        }
        Ok(())
    }

    fn scroll(&mut self, top: u16, bottom: u16, lines: i16, history: bool) {
        let start = usize::from(top);
        let end = usize::from(bottom).min(self.rows.len());
        if start >= end || lines == 0 {
            return;
        }
        let moved = usize::from(lines.unsigned_abs()).min(end - start);
        if lines > 0 && history && top == 0 {
            // The rows leaving the screen move into the cache; blanks
            // replace them below.
            for offset in 0..moved {
                let row = core::mem::take(&mut self.rows[offset]);
                if let Some(index) = self.top.checked_add(offset as u64) {
                    self.cache(index, row);
                }
            }
            self.top = self.top.saturating_add(lines.unsigned_abs().into());
            self.history = self.history.saturating_add(lines.unsigned_abs().into());
            self.trim_cache(self.first_existing());
            self.trim_marks();
        }
        let (rows, widths) = (&mut self.rows[start..end], &mut self.widths[start..end]);
        if lines > 0 {
            rows.rotate_left(moved);
            widths.rotate_left(moved);
            let kept = rows.len() - moved;
            rows[kept..].fill(Row::default());
            widths[kept..].fill(0);
        } else {
            rows.rotate_right(moved);
            widths.rotate_right(moved);
            rows[..moved].fill(Row::default());
            widths[..moved].fill(0);
        }
    }

    fn apply_page(&mut self, page: &crate::pane::HistoryPage) {
        for (offset, row) in page.rows.iter().enumerate() {
            let Some(index) = page.start.checked_add(offset as u64) else {
                break;
            };
            if index >= self.top {
                break;
            }
            if index < page.first_existing {
                continue;
            }
            let mut row = row.clone();
            normalize_row(&mut row);
            self.cache(index, row);
        }
        self.trim_cache(page.first_existing);
    }

    fn cache(&mut self, index: u64, row: Row) {
        self.cached_bytes = self.cached_bytes.saturating_add(row_bytes(&row));
        if let Some(old) = self.cached.insert(index, row) {
            self.cached_bytes = self.cached_bytes.saturating_sub(row_bytes(&old));
        }
    }

    /// Drops cached rows before `first`, then the oldest until the cache is
    /// within its caps.
    fn trim_cache(&mut self, first: u64) {
        let kept = self.cached.split_off(&first);
        let gone: usize = core::mem::replace(&mut self.cached, kept).values().map(row_bytes).sum();
        self.cached_bytes = self.cached_bytes.saturating_sub(gone);
        while self.cached.len() > MAX_CACHED_ROWS || self.cached_bytes > MAX_CACHED_BYTES {
            let Some((_, row)) = self.cached.pop_first() else {
                break;
            };
            self.cached_bytes = self.cached_bytes.saturating_sub(row_bytes(&row));
        }
    }

    /// Drops marks on rows the history no longer holds, then the oldest past
    /// `MAX_MARKS`, as the guest does.
    fn trim_marks(&mut self) {
        let first = self.first_existing();
        self.marks.retain(|mark| mark.row >= first);
        let extra = self.marks.len().saturating_sub(MAX_MARKS);
        self.marks.drain(..extra);
    }
}

/// Clips a row to `cols` cells and normalizes it. Returns the cells it
/// covers then.
fn fit(row: &mut Row, cols: u16) -> u16 {
    if row.cols() > u64::from(cols) {
        row.runs = slice_runs(&row.runs, 0, u64::from(cols));
    }
    normalize_row(row);
    // Clipped to `cols`, so it fits.
    row.cols() as u16
}

/// The bytes a cached row holds: its runs and their text.
fn row_bytes(row: &Row) -> usize {
    let runs: usize = row.runs.iter().map(|run| core::mem::size_of::<Run>() + run.text.len()).sum();
    core::mem::size_of::<Row>() + runs
}

/// One pixel window's surface as the client holds it.
#[derive(Clone, Debug, Default)]
pub struct TileMirror {
    width: u32,
    height: u32,
    sized: bool,
    last_commit: Option<u64>,
    awaiting_keyframe: bool,
    /// A resync was asked for the current gap.
    resync_asked: bool,
    pending: Option<Pending>,
    /// A commit dropped past a cap: its later frames are ignored too.
    skip: Option<u64>,
}

/// The frames of a commit that has not reached `last` yet.
#[derive(Clone, Debug)]
struct Pending {
    commit: u64,
    keyframe: bool,
    /// The frames' data bytes.
    bytes: usize,
    rects: Vec<Damage>,
}

impl TileMirror {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The last commit applied (shown), if any.
    pub fn last_commit(&self) -> Option<u64> {
        self.last_commit
    }

    /// True while the window waits for a keyframe after a gap or a Size.
    pub fn awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    /// Collects a frame of a commit. `budget` is the data bytes the commit
    /// may hold, what the other windows' unfinished commits leave over.
    fn damage(&mut self, damage: &Damage, budget: usize, outcome: &mut Outcome) {
        if !self.sized || (damage.width, damage.height) != (self.width, self.height) || !damage.is_consistent() {
            return;
        }
        if self.skip == Some(damage.commit) {
            return;
        }
        let (frames, bytes) = match &self.pending {
            Some(pending) if pending.commit == damage.commit => (pending.rects.len(), pending.bytes),
            _ => (0, 0),
        };
        let bytes = bytes.saturating_add(damage.data.len());
        if frames >= MAX_COMMIT_FRAMES || bytes > budget {
            // Dropped before the frame is copied. A keyframe repairs the gap.
            self.pending = None;
            self.skip = Some(damage.commit);
            self.awaiting_keyframe = true;
            if !self.resync_asked {
                self.resync_asked = true;
                outcome.ask(Resync::Tile(damage.window));
            }
            return;
        }
        match self.pending.as_mut() {
            Some(pending) if pending.commit == damage.commit => {
                pending.keyframe &= damage.keyframe;
                pending.bytes = bytes;
                pending.rects.push(damage.clone());
            }
            _ => {
                self.pending = Some(Pending {
                    commit: damage.commit,
                    keyframe: damage.keyframe,
                    bytes,
                    rects: alloc::vec![damage.clone()],
                });
            }
        }
        if !damage.last {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let follows = !self.awaiting_keyframe && self.last_commit.and_then(|last| last.checked_add(1)) == Some(pending.commit);
        if pending.keyframe || follows {
            self.last_commit = Some(pending.commit);
            self.awaiting_keyframe = false;
            self.resync_asked = false;
            outcome.commit = Some(Commit {
                window: damage.window,
                commit: pending.commit,
                keyframe: pending.keyframe,
                width: self.width,
                height: self.height,
                rects: pending.rects,
            });
        } else {
            self.awaiting_keyframe = true;
            if !self.resync_asked {
                self.resync_asked = true;
                outcome.ask(Resync::Tile(damage.window));
            }
        }
    }
}

/// The canonical form of a row: runs with cols 0 removed, adjacent runs with
/// equal style and link merged (texts concatenated, cols summed), and
/// trailing runs whose text is only spaces with the default style and link 0
/// removed (implied blanks). When the last run left has the default style,
/// link 0 and one char per cell, its trailing spaces go too. Servers call
/// this before sending so equal screens encode equally.
pub fn normalize_row(row: &mut Row) {
    let mut runs: Vec<Run> = Vec::with_capacity(row.runs.len());
    for run in row.runs.drain(..) {
        if run.cols == 0 {
            continue;
        }
        if let Some(last) = runs.last_mut()
            && last.style == run.style
            && last.link == run.link
            && let Some(cols) = last.cols.checked_add(run.cols)
        {
            last.text.push_str(&run.text);
            last.cols = cols;
            continue;
        }
        runs.push(run);
    }
    while let Some(last) = runs.last_mut() {
        if last.style != Style::default() || last.link != 0 {
            break;
        }
        if last.text.chars().all(|c| c == ' ') {
            runs.pop();
            continue;
        }
        if last.text.chars().count() == usize::from(last.cols) {
            let kept = last.text.trim_end_matches(' ').len();
            // Spaces are one byte and one cell each.
            let dropped = last.text.len() - kept;
            last.text.truncate(kept);
            last.cols = last.cols.saturating_sub(u16::try_from(dropped).unwrap_or(u16::MAX));
        }
        break;
    }
    row.runs = runs;
}

/// Replaces the cells of `row` from `col` with `runs`, keeping the cells
/// after them, then clips the row to `width` and normalizes it.
fn write_cells(row: &mut Row, col: u16, runs: &[Run], width: u16) {
    if col >= width {
        return;
    }
    let start = u64::from(col);
    let mut out = slice_runs(&row.runs, 0, start);
    let held = row.cols().min(start);
    if held < start {
        // The row ended before `col`: fill the gap with blanks.
        let gap = col - held as u16;
        out.push(Run { text: " ".repeat(usize::from(gap)), cols: gap, ..Run::default() });
    }
    let written: u64 = runs.iter().map(|run| u64::from(run.cols)).sum();
    out.extend(slice_runs(runs, 0, u64::from(width) - start));
    out.extend(slice_runs(&row.runs, start.saturating_add(written), u64::MAX));
    row.runs = slice_runs(&out, 0, u64::from(width));
    normalize_row(row);
}

/// The runs covering cells `from` to `to - 1` of a row, split at both ends.
fn slice_runs(runs: &[Run], from: u64, to: u64) -> Vec<Run> {
    let mut out = Vec::new();
    let mut start = 0u64;
    for run in runs {
        if start >= to {
            break;
        }
        let end = start.saturating_add(u64::from(run.cols));
        let (first, last) = (start.max(from), end.min(to));
        if first < last {
            // Both offsets lie within the run, so they fit its u16 cols.
            out.push(sub_run(run, (first - start) as u16, (last - start) as u16));
        }
        start = end;
    }
    out
}

/// Cells `first` to `last - 1` of a run. A run with one char per cell splits
/// per char; any other run that must split turns into spaces in its style.
fn sub_run(run: &Run, first: u16, last: u16) -> Run {
    if first == 0 && last == run.cols {
        return run.clone();
    }
    let cols = last - first;
    let text = if run.text.chars().count() == usize::from(run.cols) {
        run.text.chars().skip(usize::from(first)).take(usize::from(cols)).collect()
    } else {
        " ".repeat(usize::from(cols))
    };
    Run { style: run.style, text, cols, link: run.link }
}

#[cfg(test)]
mod tests {
    use alloc::string::{String, ToString};
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;
    use crate::common::{Color, PixelRect, Rect, Screen};
    use crate::control::Control;
    use crate::pane::{CellPos, HistoryPage, MarkKind};
    use crate::scene::{
        Camera, Edge, HitTarget, Limb, Mode, Motion, Notification, Overview, Past, Place, PointerShape, RichSnapshot,
        TargetRole, Theme, Tree, Workspace,
    };
    use crate::tile::TileFormat;

    const RED: Style = Style { fg: Color::Indexed(1), bg: Color::Default, attrs: 0 };

    fn run(text: &str, cols: u16) -> Run {
        Run { style: Style::default(), text: text.to_string(), cols, link: 0 }
    }

    fn red(text: &str, cols: u16) -> Run {
        Run { style: RED, ..run(text, cols) }
    }

    fn row(runs: Vec<Run>) -> Row {
        Row { runs, wrapped: false }
    }

    fn text(text: &str) -> Row {
        row(vec![run(text, text.chars().count() as u16)])
    }

    fn window(handle: u32, content: Content) -> Window {
        Window { handle, id: handle.to_string(), app: "terminal".to_string(), content, ..Window::default() }
    }

    fn scene_delta(revision: u64, ops: Vec<SceneOp>) -> Message {
        Message::Scene(Scene::Delta(SceneDelta { revision, ops }))
    }

    fn pane_snapshot(pane: u32, cols: u16, rows: u16, lines: &[&str]) -> PaneSnapshot {
        PaneSnapshot {
            pane,
            revision: 1,
            size: GridSize { cols, rows },
            top: 100,
            history: 10,
            rows: lines.iter().map(|line| text(line)).collect(),
            ..PaneSnapshot::default()
        }
    }

    fn pane_delta(pane: u32, revision: u64, ops: Vec<PaneOp>) -> Message {
        Message::Pane(Pane::Delta(PaneDelta { pane, revision, ops }))
    }

    fn screen_text(mirror: &Mirror, pane: u32) -> Vec<String> {
        let pane = mirror.pane(pane).unwrap();
        (0..u64::from(pane.size.rows))
            .map(|offset| pane.row(pane.top + offset).unwrap().runs.iter().map(|run| run.text.as_str()).collect())
            .collect()
    }

    fn damage(window: u32, commit: u64, keyframe: bool, last: bool) -> Message {
        Message::Tile(Tile::Damage(Damage {
            window,
            commit,
            keyframe,
            last,
            width: 8,
            height: 8,
            rect: PixelRect { x: 0, y: 0, width: 2, height: 2 },
            format: TileFormat::Rgba,
            data: vec![0; 16],
        }))
    }

    fn size(window: u32) -> Message {
        Message::Tile(Tile::Size { window, width: 8, height: 8 })
    }

    #[test]
    fn scene_snapshot_and_deltas_equal_the_direct_snapshot() {
        let rect = Rect { height: 3, ..Rect::default() };
        let panel = |id: u32, rows: Vec<Row>| Panel { id, rect, rows, ..Panel::default() };
        let note = |id: u64, title: &str| Notification { id, title: title.to_string(), ..Notification::default() };
        let place = Place { rect: Rect { left: 1, top: 2, width: 30, height: 10 }, ..Place::default() };
        let mut mirror = Mirror::new();
        let start = SceneSnapshot {
            revision: 7,
            windows: vec![window(1, Content::Cells { pane: 1 }), window(2, Content::Pixels)],
            panels: vec![panel(10, vec![text("menu")]), panel(11, vec![])],
            notifications: vec![note(1, "one"), note(2, "two")],
            ..SceneSnapshot::default()
        };
        assert_eq!(mirror.apply(&Message::Scene(Scene::Snapshot(start))), Outcome::default());
        let screen = Screen { cols: 120, rows: 40, cell_width: 9, cell_height: 18 };
        let theme = Theme { foreground: [1, 2, 3], ..Theme::default() };
        let workspaces = vec![Workspace { name: "main".to_string(), accent: 2 }];
        let ops = vec![
            SceneOp::Window(window(3, Content::Empty)),
            SceneOp::Title { window: 1, title: "shell".to_string() },
            SceneOp::Place { window: 2, place },
            SceneOp::ZOrder(vec![3, 1, 2]),
            SceneOp::Focus(Some(3)),
            SceneOp::Panel(panel(10, vec![text("new")])),
            SceneOp::Panel(panel(12, vec![])),
            SceneOp::PanelRows { panel: 10, first: 2, rows: vec![text("x")] },
            SceneOp::PanelSelect { panel: 10, selected: Some(4) },
            SceneOp::RemovePanel(11),
        ];
        assert_eq!(mirror.apply(&scene_delta(8, ops)), Outcome::default());
        let ops = vec![
            SceneOp::Pointer(PointerShape::HAND),
            SceneOp::Notify(note(1, "uno")),
            SceneOp::Notify(note(3, "three")),
            SceneOp::Dismiss(2),
            SceneOp::Screen(screen),
            SceneOp::Theme(theme.clone()),
            SceneOp::Workspaces { workspaces: workspaces.clone(), active: 0 },
        ];
        assert_eq!(mirror.apply(&scene_delta(9, ops)), Outcome::default());

        let mut shell = window(1, Content::Cells { pane: 1 });
        shell.title = "shell".to_string();
        let mut pixels = window(2, Content::Pixels);
        pixels.place = place;
        let mut menu = panel(10, vec![text("new"), Row::default(), text("x")]);
        menu.selected = Some(4);
        let expected = SceneSnapshot {
            revision: 9,
            screen,
            theme,
            workspaces,
            active_workspace: 0,
            windows: vec![window(3, Content::Empty), shell, pixels],
            focus: Some(3),
            panels: vec![menu, panel(12, vec![])],
            pointer: PointerShape::HAND,
            notifications: vec![note(1, "uno"), note(3, "three")],
        };
        assert_eq!(mirror.scene(), Some(&expected));
    }

    #[test]
    fn scene_delta_gap_asks_resync_and_is_ignored() {
        let mut mirror = Mirror::new();
        let focus = |handle| vec![SceneOp::Focus(Some(handle))];
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        assert_eq!(mirror.apply(&scene_delta(1, focus(1))), resync, "a delta before any snapshot");
        assert_eq!(mirror.scene(), None);

        let snapshot = SceneSnapshot { revision: 5, windows: vec![window(1, Content::Empty)], ..SceneSnapshot::default() };
        mirror.apply(&Message::Scene(Scene::Snapshot(snapshot.clone())));
        assert_eq!(mirror.apply(&scene_delta(7, focus(1))), resync);
        assert_eq!(mirror.scene(), Some(&snapshot), "a delta after a gap changes nothing");
        assert_eq!(mirror.apply(&scene_delta(5, focus(1))), Outcome::default(), "a stale delta asks nothing");
        assert_eq!(mirror.apply(&scene_delta(u64::MAX, focus(1))), resync);
        assert_eq!(mirror.scene(), Some(&snapshot));

        assert_eq!(mirror.apply(&scene_delta(6, focus(1))), Outcome::default());
        assert_eq!(mirror.scene().unwrap().focus, Some(1));
        assert_eq!(mirror.scene().unwrap().revision, 6);
    }

    #[test]
    fn removing_or_replacing_a_window_drops_its_pane_and_tile_state() {
        let mut mirror = Mirror::new();
        let windows = vec![
            window(1, Content::Cells { pane: 1 }),
            window(2, Content::Pixels),
            window(3, Content::Cells { pane: 3 }),
            window(4, Content::Pixels),
        ];
        mirror.apply(&Message::Scene(Scene::Snapshot(SceneSnapshot { revision: 1, windows, ..SceneSnapshot::default() })));
        for pane in [1, 3] {
            mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(pane, 10, 2, &["a"]))));
        }
        mirror.apply(&size(2));
        mirror.apply(&size(4));

        mirror.apply(&scene_delta(2, vec![SceneOp::RemoveWindow(1), SceneOp::RemoveWindow(2)]));
        assert!(mirror.pane(1).is_none());
        assert!(mirror.tile(2).is_none());
        assert!(mirror.pane(3).is_some());
        assert!(mirror.tile(4).is_some());

        mirror.apply(&scene_delta(3, vec![SceneOp::Window(window(4, Content::Empty))]));
        assert!(mirror.tile(4).is_none(), "content changed from Pixels");
        mirror.apply(&scene_delta(4, vec![SceneOp::Window(window(3, Content::Cells { pane: 3 }))]));
        assert!(mirror.pane(3).is_some(), "same content keeps the pane");

        mirror.apply(&scene_delta(5, vec![SceneOp::ZOrder(vec![4])]));
        assert!(mirror.pane(3).is_none(), "a window ZOrder leaves out is dropped");
        assert_eq!(mirror.scene().unwrap().windows, vec![window(4, Content::Empty)]);

        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(9, 10, 2, &["a"]))));
        mirror.apply(&size(9));
        let snapshot = SceneSnapshot { revision: 1, windows: vec![window(9, Content::Cells { pane: 9 })], ..SceneSnapshot::default() };
        mirror.apply(&Message::Scene(Scene::Snapshot(snapshot)));
        assert!(mirror.pane(9).is_some());
        assert!(mirror.tile(9).is_none(), "window 9 is no longer Pixels");
        assert_eq!(mirror.panes().map(|(handle, _)| handle).collect::<Vec<_>>(), vec![9]);
    }

    #[test]
    fn pane_snapshot_pads_rows_and_snapshot_trims_them() {
        let mut mirror = Mirror::new();
        let mut sent = pane_snapshot(1, 4, 3, &["abcdef", "  "]);
        sent.rows.push(text("more rows than the grid"));
        sent.rows.push(text("x"));
        mirror.apply(&Message::Pane(Pane::Snapshot(sent.clone())));
        let pane = mirror.pane(1).unwrap();
        assert_eq!(pane.row(100), Some(&text("abcd")), "clipped to the grid");
        assert_eq!(pane.row(101), Some(&Row::default()), "a blank row normalizes to the default");
        assert_eq!(pane.row(102), Some(&text("more")));
        assert_eq!(pane.row(103), None);
        assert_eq!(pane.row(99), None, "history rows are not held yet");
        assert_eq!(pane.first_existing(), 90);
        let mut expected = sent;
        expected.rows = vec![text("abcd"), Row::default(), text("more")];
        assert_eq!(pane.snapshot(), expected);

        mirror.apply(&pane_delta(1, 2, vec![PaneOp::Rows { first: 1, rows: vec![Row::default(), Row::default()] }]));
        assert_eq!(mirror.pane(1).unwrap().snapshot().rows, vec![text("abcd")], "trailing blank rows trimmed");
    }

    #[test]
    fn pane_delta_applies_rows_cursor_selection_links_and_more() {
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(1, 10, 3, &["one", "two", "three"]))));
        let cursor = Cursor { row: 2, col: 4, visible: true, ..Cursor::default() };
        let selection = Selection {
            start: CellPos { row: 100, col: 1 },
            end: CellPos { row: 101, col: 2 },
            rectangular: false,
        };
        let link = |id: u32, uri: &str| Hyperlink { id, uri: uri.to_string() };
        let mark = Mark { row: 101, kind: MarkKind::Prompt };
        let modes = Modes { mouse: true, alt_screen: false, bracketed_paste: true };
        let ops = vec![
            PaneOp::Rows { first: 1, rows: vec![text("TWO"), text("THREE"), text("past the grid")] },
            PaneOp::Cursor(cursor),
            PaneOp::Selection(Some(selection)),
            PaneOp::Link(link(1, "https://a")),
            PaneOp::Link(link(2, "https://b")),
            PaneOp::Link(link(1, "https://c")),
            PaneOp::Link(link(3, "https://d")),
            PaneOp::DropLink(2),
            PaneOp::Mark(mark.clone()),
            PaneOp::Modes(modes),
            PaneOp::Cwd(Some("/home".to_string())),
        ];
        assert_eq!(mirror.apply(&pane_delta(1, 2, ops)), Outcome::default());
        let expected = PaneSnapshot {
            pane: 1,
            revision: 2,
            size: GridSize { cols: 10, rows: 3 },
            top: 100,
            history: 10,
            rows: vec![text("one"), text("TWO"), text("THREE")],
            cursor,
            selection: Some(selection),
            links: vec![link(1, "https://c"), link(3, "https://d")],
            marks: vec![mark],
            modes,
            cwd: Some("/home".to_string()),
        };
        assert_eq!(mirror.pane(1).unwrap().snapshot(), expected);

        mirror.apply(&pane_delta(1, 3, vec![PaneOp::Selection(None), PaneOp::Cwd(None)]));
        let pane = mirror.pane(1).unwrap().snapshot();
        assert_eq!((pane.selection, pane.cwd), (None, None));
    }

    #[test]
    fn a_line_op_sets_the_line_mode_and_a_snapshot_clears_it() {
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(1, 10, 2, &["$ "]))));
        assert_eq!(mirror.pane(1).unwrap().line(), None);
        let password = crate::pane::LineMode { echo: false, canonical: true };
        assert_eq!(mirror.apply(&pane_delta(1, 2, vec![PaneOp::Line(password)])), Outcome::default());
        assert_eq!(mirror.pane(1).unwrap().line(), Some(password));
        let shell = crate::pane::LineMode { echo: false, canonical: false };
        mirror.apply(&pane_delta(1, 3, vec![PaneOp::Line(shell)]));
        assert_eq!(mirror.pane(1).unwrap().line(), Some(shell));
        let mut again = pane_snapshot(1, 10, 2, &["$ "]);
        again.revision = 9;
        mirror.apply(&Message::Pane(Pane::Snapshot(again)));
        assert_eq!(mirror.pane(1).unwrap().line(), None, "a snapshot clears it");
    }

    #[test]
    fn pane_delta_gap_stale_or_unknown_pane() {
        let mut mirror = Mirror::new();
        let ops = || vec![PaneOp::Rows { first: 0, rows: vec![text("new")] }];
        let resync = |pane| Outcome { resync: vec![Resync::Pane(pane)], commit: None };
        assert_eq!(mirror.apply(&pane_delta(4, 2, ops())), resync(4), "unknown pane");
        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(1, 10, 2, &["old"]))));
        assert_eq!(mirror.apply(&pane_delta(1, 3, ops())), resync(1), "a gap");
        assert_eq!(mirror.apply(&pane_delta(1, 1, ops())), Outcome::default(), "stale");
        assert_eq!(screen_text(&mirror, 1), vec!["old", ""]);
        assert_eq!(mirror.apply(&pane_delta(1, 2, ops())), Outcome::default());
        assert_eq!(screen_text(&mirror, 1), vec!["new", ""]);
    }

    #[test]
    fn pane_resize_truncates_extends_and_clips() {
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(1, 10, 3, &["abcdefgh", "xy", "gone"]))));
        mirror.apply(&pane_delta(1, 2, vec![PaneOp::Resize(GridSize { cols: 4, rows: 2 })]));
        assert_eq!(screen_text(&mirror, 1), vec!["abcd", "xy"]);
        mirror.apply(&pane_delta(1, 3, vec![PaneOp::Resize(GridSize { cols: 6, rows: 4 })]));
        assert_eq!(screen_text(&mirror, 1), vec!["abcd", "xy", "", ""]);
    }

    #[test]
    fn pane_scroll_with_history_caches_rows_and_history_trims_them() {
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(1, 10, 4, &["a", "b", "c", "d"]))));
        let scroll = PaneOp::Scroll { top: 0, bottom: 4, lines: 2, history: true };
        mirror.apply(&pane_delta(1, 2, vec![scroll]));
        let pane = mirror.pane(1).unwrap();
        assert_eq!((pane.top, pane.history, pane.first_existing()), (102, 12, 90));
        assert_eq!(pane.row(100), Some(&text("a")));
        assert_eq!(pane.row(101), Some(&text("b")));
        assert_eq!(pane.row(102), Some(&text("c")));
        assert_eq!(pane.row(99), None);
        assert_eq!(screen_text(&mirror, 1), vec!["c", "d", "", ""]);

        // A region scroll without history moves rows and caches nothing.
        let ops = vec![
            PaneOp::Rows { first: 2, rows: vec![text("e"), text("f")] },
            PaneOp::Scroll { top: 1, bottom: 4, lines: -1, history: false },
            PaneOp::Scroll { top: 0, bottom: 2, lines: 1, history: false },
        ];
        mirror.apply(&pane_delta(1, 3, ops));
        assert_eq!(screen_text(&mirror, 1), vec!["", "", "d", "e"]);
        assert_eq!(mirror.pane(1).unwrap().top, 102);

        // History(1) keeps only index 101.
        mirror.apply(&pane_delta(1, 4, vec![PaneOp::History(1)]));
        let pane = mirror.pane(1).unwrap();
        assert_eq!((pane.history, pane.first_existing()), (1, 101));
        assert_eq!(pane.row(100), None);
        assert_eq!(pane.row(101), Some(&text("b")));
        mirror.apply(&pane_delta(1, 5, vec![PaneOp::History(0)]));
        assert_eq!(mirror.pane(1).unwrap().row(101), None);
    }

    #[test]
    fn pane_cells_split_runs_at_boundaries() {
        let mut mirror = Mirror::new();
        let mut sent = pane_snapshot(1, 12, 2, &[]);
        // "界" is one wide char over two cells, so its run cannot split per char.
        sent.rows = vec![row(vec![run("abcdef", 6), red("界界", 4)])];
        mirror.apply(&Message::Pane(Pane::Snapshot(sent)));
        let ops = vec![PaneOp::Cells { row: 0, col: 2, runs: vec![red("XY", 2)] }];
        mirror.apply(&pane_delta(1, 2, ops));
        assert_eq!(mirror.pane(1).unwrap().row(100), Some(&row(vec![run("ab", 2), red("XY", 2), run("ef", 2), red("界界", 4)])));

        // Writing into the wide run's middle turns its straddled cells into spaces.
        let ops = vec![PaneOp::Cells { row: 0, col: 7, runs: vec![run("Z", 1)] }];
        mirror.apply(&pane_delta(1, 3, ops));
        let expected = row(vec![run("ab", 2), red("XY", 2), run("ef", 2), red(" ", 1), run("Z", 1), red("  ", 2)]);
        assert_eq!(mirror.pane(1).unwrap().row(100), Some(&expected));

        // Past the row's end the gap fills with blanks; runs past the grid are clipped.
        let ops = vec![PaneOp::Cells { row: 1, col: 3, runs: vec![red("q", 1)] }, PaneOp::Cells {
            row: 1,
            col: 10,
            runs: vec![red("1234", 4)],
        }];
        mirror.apply(&pane_delta(1, 4, ops));
        assert_eq!(mirror.pane(1).unwrap().row(101), Some(&row(vec![run("   ", 3), red("q", 1), run("      ", 6), red("12", 2)])));

        // A column past the grid, or a row past the screen, changes nothing.
        let before = mirror.pane(1).unwrap().snapshot();
        let ops = vec![PaneOp::Cells { row: 0, col: 12, runs: vec![red("!", 1)] }, PaneOp::Cells {
            row: 9,
            col: 0,
            runs: vec![red("!", 1)],
        }];
        mirror.apply(&pane_delta(1, 5, ops));
        let mut after = mirror.pane(1).unwrap().snapshot();
        after.revision = before.revision;
        assert_eq!(after, before);
    }

    #[test]
    fn history_page_caches_rows_at_its_revision_only() {
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Pane(Pane::Snapshot(pane_snapshot(1, 10, 2, &["s"]))));
        let page = |revision, start, first_existing, rows: &[&str]| {
            Message::Pane(Pane::History(HistoryPage {
                pane: 1,
                revision,
                start,
                first_existing,
                rows: rows.iter().map(|line| text(line)).collect(),
            }))
        };
        assert_eq!(mirror.apply(&page(2, 95, 90, &["x"])), Outcome::default());
        assert_eq!(mirror.pane(1).unwrap().row(95), None, "another revision is ignored");

        mirror.apply(&page(1, 96, 90, &["h96", "h97 ", "h98", "h99", "screen"]));
        let pane = mirror.pane(1).unwrap();
        assert_eq!(pane.row(96), Some(&text("h96")));
        assert_eq!(pane.row(97), Some(&text("h97")), "normalized");
        assert_eq!(pane.row(99), Some(&text("h99")));
        assert_eq!(pane.row(100), Some(&text("s")), "the page never overwrites the screen");
        assert_eq!(pane.history, 10, "the history count does not change");

        mirror.apply(&page(1, 92, 97, &["h92", "h93", "h94", "h95", "h96", "h97"]));
        let pane = mirror.pane(1).unwrap();
        assert_eq!(pane.row(95), None, "rows before first_existing are not cached");
        assert_eq!(pane.row(96), None, "cached rows before first_existing are dropped");
        assert_eq!(pane.row(97), Some(&text("h97")));
        assert_eq!(pane.row(98), Some(&text("h98")));
    }

    #[test]
    fn tile_commit_split_over_frames_applies_on_last() {
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&size(5)), Outcome::default());
        assert!(mirror.tile(5).unwrap().awaiting_keyframe());
        assert_eq!(mirror.tile(5).unwrap().size(), (8, 8));
        assert_eq!(mirror.apply(&damage(5, 1, true, false)), Outcome::default());
        assert_eq!(mirror.apply(&damage(5, 1, true, false)), Outcome::default());
        assert_eq!(mirror.tile(5).unwrap().last_commit(), None);
        let outcome = mirror.apply(&damage(5, 1, true, true));
        let commit = outcome.commit.unwrap();
        assert_eq!((commit.window, commit.commit, commit.keyframe, commit.width, commit.height), (5, 1, true, 8, 8));
        assert_eq!(commit.rects.len(), 3);
        assert!(outcome.resync.is_empty());
        let tile = mirror.tile(5).unwrap();
        assert_eq!((tile.last_commit(), tile.awaiting_keyframe()), (Some(1), false));

        // A frame of a new commit drops the unfinished one.
        mirror.apply(&damage(5, 2, false, false));
        let outcome = mirror.apply(&damage(5, 3, true, true));
        assert_eq!(outcome.commit.unwrap().rects.len(), 1);
        let outcome = mirror.apply(&damage(5, 4, false, true));
        assert_eq!(outcome.commit.map(|commit| (commit.commit, commit.keyframe)), Some((4, false)));
    }

    #[test]
    fn tile_gap_asks_resync_once_and_recovers_on_keyframe() {
        let mut mirror = Mirror::new();
        mirror.apply(&size(5));
        mirror.apply(&damage(5, 1, true, true));
        let resync = Outcome { resync: vec![Resync::Tile(5)], commit: None };
        assert_eq!(mirror.apply(&damage(5, 3, false, true)), resync, "commit 2 is missing");
        assert!(mirror.tile(5).unwrap().awaiting_keyframe());
        assert_eq!(mirror.apply(&damage(5, 4, false, true)), Outcome::default(), "asked once per gap");
        assert_eq!(mirror.tile(5).unwrap().last_commit(), Some(1));
        let outcome = mirror.apply(&damage(5, 5, true, true));
        assert_eq!(outcome.commit.map(|commit| commit.commit), Some(5));
        assert!(!mirror.tile(5).unwrap().awaiting_keyframe());
        assert!(mirror.apply(&damage(5, 6, false, true)).commit.is_some());
        assert_eq!(mirror.apply(&damage(5, 8, false, true)), resync, "a new gap asks again");
    }

    #[test]
    fn tile_damage_before_size_or_with_a_stale_size_is_dropped() {
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&damage(5, 1, true, true)), Outcome::default());
        assert!(mirror.tile(5).is_none());
        mirror.apply(&Message::Tile(Tile::Size { window: 5, width: 16, height: 8 }));
        assert_eq!(mirror.apply(&damage(5, 1, true, true)), Outcome::default(), "8x8 damage for a 16x8 surface");
        let Message::Tile(Tile::Damage(mut outside)) = damage(5, 1, true, true) else { unreachable!() };
        outside.width = 16;
        outside.rect.x = 15;
        assert_eq!(mirror.apply(&Message::Tile(Tile::Damage(outside))), Outcome::default(), "inconsistent");
        assert_eq!(mirror.tile(5).unwrap().last_commit(), None);
    }

    #[test]
    fn tile_size_forgets_partial_commit_and_requires_keyframe() {
        let mut mirror = Mirror::new();
        mirror.apply(&size(5));
        mirror.apply(&damage(5, 1, true, true));
        mirror.apply(&damage(5, 2, true, false));
        mirror.apply(&size(5));
        assert!(mirror.tile(5).unwrap().awaiting_keyframe());
        let outcome = mirror.apply(&damage(5, 2, false, true));
        assert_eq!(outcome, Outcome { resync: vec![Resync::Tile(5)], commit: None }, "no keyframe after Size");
        let outcome = mirror.apply(&damage(5, 3, true, true));
        assert_eq!(outcome.commit.map(|commit| commit.rects.len()), Some(1), "the partial frame before Size is gone");
    }

    #[test]
    fn control_messages_are_ignored() {
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&Message::Control(Control::Ping(1))), Outcome::default());
        assert!(mirror.scene().is_none());
    }

    #[test]
    fn hostile_values_do_not_panic() {
        let mut mirror = Mirror::new();
        let mut sent = pane_snapshot(1, 3, 2, &["abc"]);
        sent.top = u64::MAX;
        sent.history = u32::MAX;
        mirror.apply(&Message::Pane(Pane::Snapshot(sent)));
        let ops = vec![
            PaneOp::Scroll { top: 5, bottom: 1, lines: 3, history: true },
            PaneOp::Scroll { top: 0, bottom: u16::MAX, lines: i16::MIN, history: true },
            PaneOp::Scroll { top: 0, bottom: u16::MAX, lines: i16::MAX, history: true },
            PaneOp::Cells { row: 0, col: u16::MAX, runs: vec![run("x", u16::MAX)] },
            PaneOp::Cells { row: 0, col: 1, runs: vec![run("x", u16::MAX), run("y", u16::MAX)] },
            PaneOp::Rows { first: u16::MAX, rows: vec![text("x")] },
            PaneOp::History(u32::MAX),
        ];
        mirror.apply(&pane_delta(1, 2, ops));
        mirror.apply(&pane_delta(1, u64::MAX, vec![]));
        mirror.apply(&Message::Pane(Pane::History(HistoryPage {
            pane: 1,
            revision: 2,
            start: u64::MAX,
            first_existing: u64::MAX,
            rows: vec![text("a"), text("b")],
        })));
        let snapshot = SceneSnapshot { revision: u64::MAX, panels: vec![Panel::default()], ..SceneSnapshot::default() };
        mirror.apply(&Message::Scene(Scene::Snapshot(snapshot)));
        mirror.apply(&scene_delta(0, vec![]));
        mirror.apply(&size(5));
        mirror.apply(&damage(5, u64::MAX, true, true));
        mirror.apply(&damage(5, 0, false, true));
        let mut row = row(vec![run("a", u16::MAX), run("b", u16::MAX), run("  ", 1)]);
        normalize_row(&mut row);
        assert_eq!(row.runs.len(), 2, "a merge that would overflow cols keeps the runs apart");
    }

    #[test]
    fn marks_trim_with_the_history_and_keep_the_newest() {
        let mut mirror = Mirror::new();
        let mark = |row| Mark { row, kind: MarkKind::Prompt };
        let mut sent = pane_snapshot(1, 10, 4, &[]);
        sent.marks = vec![mark(92), mark(96)];
        mirror.apply(&Message::Pane(Pane::Snapshot(sent)));
        let rows = |mirror: &Mirror| mirror.pane(1).unwrap().snapshot().marks.iter().map(|mark| mark.row).collect::<Vec<_>>();

        mirror.apply(&pane_delta(1, 2, vec![PaneOp::Mark(mark(101)), PaneOp::History(5)]));
        assert_eq!(rows(&mirror), vec![96, 101], "History(5) keeps rows from 95");
        let ops = vec![PaneOp::Scroll { top: 0, bottom: 4, lines: 2, history: true }, PaneOp::History(4)];
        mirror.apply(&pane_delta(1, 3, ops));
        assert_eq!(rows(&mirror), vec![101], "after the scroll the history starts at 98");
        mirror.apply(&pane_delta(1, 4, vec![PaneOp::Mark(mark(50))]));
        assert_eq!(rows(&mirror), vec![101], "a mark before the history is dropped");

        let ops = (0..300).map(|offset| PaneOp::Mark(mark(102 + offset))).collect();
        mirror.apply(&pane_delta(1, 5, ops));
        let held = rows(&mirror);
        assert_eq!(held.len(), MAX_MARKS);
        assert_eq!((held[0], held[MAX_MARKS - 1]), (146, 401), "the newest marks stay");
    }

    #[test]
    fn hostile_scrolls_and_pages_keep_the_history_cache_bounded() {
        let mut mirror = Mirror::new();
        let mut sent = pane_snapshot(1, 4, MAX_PANE_ROWS, &[]);
        sent.history = u32::MAX;
        mirror.apply(&Message::Pane(Pane::Snapshot(sent)));
        // Each scroll caches a whole screen and claims that much more history.
        let scroll = PaneOp::Scroll { top: 0, bottom: u16::MAX, lines: MAX_PANE_ROWS as i16, history: true };
        assert_eq!(mirror.apply(&pane_delta(1, 2, vec![scroll; 100])), Outcome::default());
        let pane = mirror.pane(1).unwrap();
        assert_eq!(pane.cached.len(), MAX_CACHED_ROWS);
        assert_eq!(pane.cached.last_key_value().map(|(index, _)| *index), Some(pane.top - 1), "the newest rows stay");

        let page = |pane, start, rows| Message::Pane(Pane::History(HistoryPage { pane, revision: 1, start, first_existing: 0, rows }));
        let long = |pane| {
            let mut sent = pane_snapshot(pane, 4, 2, &[]);
            (sent.top, sent.history) = (100_000, 100_000);
            Message::Pane(Pane::Snapshot(sent))
        };
        mirror.apply(&long(2));
        mirror.apply(&page(2, 0, vec![text("a"); 20_000]));
        let pane = mirror.pane(2).unwrap();
        assert_eq!(pane.cached.len(), MAX_CACHED_ROWS);
        assert_eq!(pane.cached.last_key_value().map(|(index, _)| *index), Some(19_999));

        // Rows of 1 MiB each, one page at a time: the cache keeps the newest
        // that fit its byte cap.
        let big = row(vec![run(&"x".repeat(1 << 20), 1)]);
        mirror.apply(&long(3));
        for index in 0..70 {
            mirror.apply(&page(3, 50_000 + index, vec![big.clone()]));
        }
        let pane = mirror.pane(3).unwrap();
        let text: usize = pane.cached.values().flat_map(|row| &row.runs).map(|run| run.text.len()).sum();
        assert!(text <= MAX_CACHED_BYTES, "{text} bytes cached");
        assert!(pane.cached.len() < 70);
        assert_eq!(pane.cached.last_key_value().map(|(index, _)| *index), Some(50_069));
    }

    #[test]
    fn panel_rows_past_the_panel_are_ignored() {
        let mut mirror = Mirror::new();
        let panel = |id, height| Panel { id, rect: Rect { height, ..Rect::default() }, rows: vec![text("a")], ..Panel::default() };
        let snapshot = SceneSnapshot { revision: 1, panels: vec![panel(1, 3), panel(2, u16::MAX)], ..SceneSnapshot::default() };
        mirror.apply(&Message::Scene(Scene::Snapshot(snapshot)));
        let ops = vec![
            SceneOp::PanelRows { panel: 1, first: u16::MAX, rows: vec![text("x")] },
            SceneOp::PanelRows { panel: 1, first: 2, rows: vec![text("b"), text("c")] },
            SceneOp::PanelRows { panel: 2, first: u16::MAX - 1, rows: vec![text("x")] },
            SceneOp::PanelRows { panel: 2, first: MAX_PANEL_ROWS - 1, rows: vec![text("y"), text("z")] },
        ];
        assert_eq!(mirror.apply(&scene_delta(2, ops)), Outcome::default());
        let panels = &mirror.scene().unwrap().panels;
        assert_eq!(panels[0].rows, vec![text("a"), Row::default(), text("b")]);
        assert_eq!(panels[1].rows.len(), usize::from(MAX_PANEL_ROWS), "a panel never holds more rows than the desktop has");
        assert_eq!(panels[1].rows.last(), Some(&text("y")));
    }

    #[test]
    fn a_commit_past_its_frame_cap_is_dropped_and_asks_resync_once() {
        let mut mirror = Mirror::new();
        mirror.apply(&size(5));
        for _ in 0..MAX_COMMIT_FRAMES {
            assert_eq!(mirror.apply(&damage(5, 1, true, false)), Outcome::default());
        }
        let resync = Outcome { resync: vec![Resync::Tile(5)], commit: None };
        assert_eq!(mirror.apply(&damage(5, 1, true, false)), resync);
        assert!(mirror.tile(5).unwrap().pending.is_none());
        assert_eq!(mirror.apply(&damage(5, 1, true, false)), Outcome::default(), "asked once");
        assert_eq!(mirror.apply(&damage(5, 1, true, true)), Outcome::default(), "the rest of the dropped commit is ignored");
        assert!(mirror.tile(5).unwrap().pending.is_none());
        let outcome = mirror.apply(&damage(5, 2, true, true));
        assert_eq!(outcome.commit.map(|commit| (commit.commit, commit.rects.len())), Some((2, 1)));
    }

    #[test]
    fn unfinished_commits_past_the_byte_cap_are_dropped() {
        let mut mirror = Mirror::new();
        let big = |window, len| {
            Message::Tile(Tile::Damage(Damage {
                window,
                commit: 1,
                keyframe: true,
                last: false,
                width: 8,
                height: 8,
                rect: PixelRect { x: 0, y: 0, width: 8, height: 8 },
                format: TileFormat::Png,
                data: vec![0; len],
            }))
        };
        mirror.apply(&size(5));
        mirror.apply(&size(6));
        assert_eq!(mirror.apply(&big(5, MAX_PENDING_BYTES / 2)), Outcome::default());
        // The cap counts every window's unfinished commit.
        let resync = Outcome { resync: vec![Resync::Tile(6)], commit: None };
        assert_eq!(mirror.apply(&big(6, MAX_PENDING_BYTES / 2 + 1)), resync);
        assert!(mirror.tile(6).unwrap().pending.is_none());
        assert!(mirror.tile(5).unwrap().pending.is_some());
        assert_eq!(mirror.apply(&big(6, 1)), Outcome::default(), "the dropped commit stays dropped");
        assert!(mirror.tile(6).unwrap().pending.is_none());
    }

    #[test]
    fn oversized_pane_grids_are_refused_and_ask_resync() {
        let mut mirror = Mirror::new();
        let resync = Outcome { resync: vec![Resync::Pane(1)], commit: None };
        let snapshot = |cols, rows| Message::Pane(Pane::Snapshot(pane_snapshot(1, cols, rows, &["abc"])));
        assert_eq!(mirror.apply(&snapshot(u16::MAX, u16::MAX)), resync);
        assert!(mirror.pane(1).is_none());
        assert_eq!(mirror.apply(&snapshot(MAX_PANE_COLS, MAX_PANE_ROWS)), Outcome::default(), "the largest grid fits");
        let resize = |cols, rows| vec![PaneOp::Resize(GridSize { cols, rows })];
        assert_eq!(mirror.apply(&pane_delta(1, 2, resize(1, MAX_PANE_ROWS + 1))), resync);
        assert!(mirror.pane(1).is_none(), "a delta past the cap drops the pane");
        mirror.apply(&snapshot(4, 2));
        assert_eq!(mirror.apply(&pane_delta(1, 2, resize(MAX_PANE_COLS + 1, 1))), resync);
        assert!(mirror.pane(1).is_none());

        // Many resizes in one delta still clip each row right.
        let mut sent = pane_snapshot(1, MAX_PANE_COLS, 3, &[]);
        sent.rows = vec![text(&"w".repeat(usize::from(MAX_PANE_COLS))), text("short"), text("wide row")];
        mirror.apply(&Message::Pane(Pane::Snapshot(sent)));
        let mut ops: Vec<PaneOp> = (0..2000).flat_map(|_| resize(MAX_PANE_COLS, 3).into_iter().chain(resize(7, 3))).collect();
        ops.extend(resize(6, 3));
        ops.push(PaneOp::Cells { row: 1, col: 4, runs: vec![run("XY", 2)] });
        ops.extend(resize(5, 3));
        assert_eq!(mirror.apply(&pane_delta(1, 2, ops)), Outcome::default());
        assert_eq!(screen_text(&mirror, 1), vec!["wwwww", "shorX", "wide"]);
        let pane = mirror.pane(1).unwrap();
        for (row, width) in pane.rows.iter().zip(&pane.widths) {
            assert_eq!(row.cols(), u64::from(*width));
        }
    }

    #[test]
    fn too_many_windows_panels_or_notifications_drop_the_scene_and_ask_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        let start = || Message::Scene(Scene::Snapshot(SceneSnapshot { revision: 1, ..SceneSnapshot::default() }));
        let windows = |count: usize| (0..count as u32).map(|handle| SceneOp::Window(window(handle, Content::Empty))).collect();
        let panels = |count: usize| (0..count as u32).map(|id| SceneOp::Panel(Panel { id, ..Panel::default() })).collect();
        let notes = |count: usize| (0..count as u64).map(|id| SceneOp::Notify(Notification { id, ..Notification::default() })).collect();
        let cases: [(Vec<SceneOp>, Vec<SceneOp>); 3] = [
            (windows(MAX_WINDOWS), windows(MAX_WINDOWS + 1)),
            (panels(MAX_PANELS), panels(MAX_PANELS + 1)),
            (notes(MAX_NOTIFICATIONS), notes(MAX_NOTIFICATIONS + 1)),
        ];
        for (fits, over) in cases {
            let mut mirror = Mirror::new();
            mirror.apply(&start());
            assert_eq!(mirror.apply(&scene_delta(2, fits)), Outcome::default());
            mirror.apply(&start());
            assert_eq!(mirror.apply(&scene_delta(2, over)), resync);
            assert!(mirror.scene().is_none());
            assert_eq!(mirror.apply(&scene_delta(3, vec![])), resync, "later deltas wait for a snapshot");
        }
        let mut mirror = Mirror::new();
        let over = (0..=MAX_WINDOWS as u32).map(|handle| window(handle, Content::Empty)).collect();
        let snapshot = SceneSnapshot { revision: 1, windows: over, ..SceneSnapshot::default() };
        assert_eq!(mirror.apply(&Message::Scene(Scene::Snapshot(snapshot))), resync);
        assert!(mirror.scene().is_none());
    }

    #[test]
    fn a_panel_past_its_target_cap_drops_the_scene_and_asks_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        let panel = |count: usize| Panel { id: 1, targets: (0..count as u32).map(|action| HitTarget { action, ..HitTarget::default() }).collect(), ..Panel::default() };
        let start = || Message::Scene(Scene::Snapshot(SceneSnapshot { revision: 1, ..SceneSnapshot::default() }));
        let mut mirror = Mirror::new();
        mirror.apply(&start());
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Panel(panel(MAX_PANEL_TARGETS))])), Outcome::default());
        assert_eq!(mirror.scene().unwrap().panels[0].targets.len(), MAX_PANEL_TARGETS);
        assert_eq!(mirror.apply(&scene_delta(3, vec![SceneOp::Panel(panel(MAX_PANEL_TARGETS + 1))])), resync, "a held panel may not grow past it");
        assert!(mirror.scene().is_none());
        mirror.apply(&start());
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Panel(Panel { id: 7, ..panel(MAX_PANEL_TARGETS + 1) })])), resync, "nor a new one");
        assert!(mirror.scene().is_none());
        let snapshot = SceneSnapshot { revision: 1, panels: vec![panel(MAX_PANEL_TARGETS + 1)], ..SceneSnapshot::default() };
        assert_eq!(mirror.apply(&Message::Scene(Scene::Snapshot(snapshot))), resync);
        assert!(mirror.scene().is_none());
    }

    /// A guess (`predict`) shows over the scene at once; the server's
    /// later messages apply under it, and settling shows the server's
    /// values: nothing moves when they agree with the guess.
    #[cfg(feature = "view")]
    #[test]
    fn a_guess_shows_over_the_scene_until_it_settles() {
        let at = |left: i32| Place { rect: Rect { left, top: 1, width: 20, height: 10 }, ..Place::default() };
        let start = |mirror: &mut Mirror| {
            let windows = vec![Window { place: at(0), ..window(1, Content::Pixels) }, Window { place: at(40), ..window(2, Content::Pixels) }];
            let scene = SceneSnapshot { revision: 1, windows, focus: Some(1), ..SceneSnapshot::default() };
            mirror.apply(&Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() })));
        };
        let guess = Prediction { focus: Some(2), places: vec![(1, at(-30)), (2, at(10)), (9, at(0))], camera: Some(Camera { x: 30, y: 0 }), stack: Vec::new() };
        let shown = |mirror: &Mirror| {
            let scene = mirror.scene().unwrap();
            (scene.focus, scene.windows.iter().map(|window| window.place.rect.left).collect::<Vec<_>>(), mirror.rich().unwrap().camera.x)
        };
        let mut mirror = Mirror::new();
        start(&mut mirror);
        assert!(mirror.predict(guess.clone()));
        assert_eq!(shown(&mirror), (Some(2), vec![-30, 10], 30), "a window the scene lacks is ignored");
        assert_eq!(mirror.scene().unwrap().revision, 1);
        // Something else changes on the server: it applies, the guess stays.
        mirror.apply(&scene_delta(2, vec![SceneOp::Pointer(PointerShape::HAND)]));
        assert_eq!(shown(&mirror), (Some(2), vec![-30, 10], 30));
        assert_eq!(mirror.scene().unwrap().pointer, PointerShape::HAND);
        // The server ran the chord as guessed.
        let ran = vec![SceneOp::Focus(Some(2)), SceneOp::Place { window: 1, place: at(-30) }, SceneOp::Place { window: 2, place: at(10) }, SceneOp::Camera(Camera { x: 30, y: 0 })];
        assert!(!mirror.agrees(), "not before the server ran it");
        assert_eq!(mirror.apply(&scene_delta(3, ran)), Outcome::default());
        assert!(mirror.agrees(), "the server caught up");
        assert!(!mirror.settle(), "the same places: nothing to redraw");
        assert_eq!(shown(&mirror), (Some(2), vec![-30, 10], 30));
        assert!(!mirror.predicting());

        // A guess the server did not follow goes back to the server's.
        let mut mirror = Mirror::new();
        start(&mut mirror);
        mirror.predict(guess);
        mirror.apply(&scene_delta(2, vec![SceneOp::Pointer(PointerShape::HAND)]));
        assert!(mirror.settle());
        assert_eq!(shown(&mirror), (Some(1), vec![0, 40], 0));
    }

    fn rich_snapshot(revision: u64, panels: &[u32], rich: Rich) -> Message {
        let panels = panels.iter().map(|id| Panel { id: *id, ..Panel::default() }).collect();
        let scene = SceneSnapshot { revision, panels, ..SceneSnapshot::default() };
        Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich }))
    }

    fn graphic(graphic: Graphic) -> PanelGraphic {
        PanelGraphic { row: 0, col: 1, cols: 3, rows: 1, graphic }
    }

    /// A detail of one key chip.
    fn detail(panel: u32, legend: &str) -> PanelDetail {
        PanelDetail { panel, graphics: vec![graphic(Graphic::Keycap { legend: legend.to_string() })], ..PanelDetail::default() }
    }

    fn image(id: u32, side: u16, shade: u8) -> Image {
        Image { id, width: side, height: side, rgba: vec![shade; usize::from(side) * usize::from(side) * 4] }
    }

    fn detail_panels(mirror: &Mirror) -> Vec<u32> {
        mirror.rich().unwrap().details.iter().map(|detail| detail.panel).collect()
    }

    /// A panel's model is held beside the rich scene: set and replaced by
    /// `Model`, dropped when its panel is replaced or removed and by any
    /// snapshot, ignored for a panel the scene lacks, refused past a cap and
    /// without rich state.
    #[test]
    fn panel_models_follow_their_panels() {
        use crate::scene::{EntryKind, ModelEntry};
        let model = |panel: u32, label: &str| PanelModel {
            panel,
            entries: vec![ModelEntry { kind: EntryKind::ITEM, action: 1, label: label.into(), enabled: true, ..ModelEntry::default() }],
            ..PanelModel::default()
        };
        let panel = |id: u32| Panel { id, ..Panel::default() };
        let mut mirror = Mirror::new();
        mirror.apply(&rich_snapshot(1, &[10, 11], Rich::default()));
        let ops = vec![SceneOp::Model(model(10, "a")), SceneOp::Model(model(11, "b")), SceneOp::Model(model(99, "x"))];
        assert_eq!(mirror.apply(&scene_delta(2, ops)), Outcome::default());
        assert_eq!(mirror.models(), [model(10, "a"), model(11, "b")], "a model for a panel the scene lacks");
        mirror.apply(&scene_delta(3, vec![SceneOp::Model(model(10, "c")), SceneOp::Panel(panel(11))]));
        assert_eq!(mirror.models(), [model(10, "c")], "replaced, and a replaced panel's dropped");
        mirror.apply(&scene_delta(4, vec![SceneOp::RemovePanel(10)]));
        assert_eq!(mirror.models(), [], "a removed panel's");
        mirror.apply(&scene_delta(5, vec![SceneOp::Model(model(11, "d"))]));
        mirror.apply(&rich_snapshot(6, &[11], Rich::default()));
        assert_eq!(mirror.models(), [], "a snapshot drops them");
        let mut long = model(11, "e");
        long.entries = vec![ModelEntry::default(); MAX_MODEL_ENTRIES + 1];
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        assert_eq!(mirror.apply(&scene_delta(7, vec![SceneOp::Model(long)])), resync);
        let plain = SceneSnapshot { revision: 1, panels: vec![panel(11)], ..SceneSnapshot::default() };
        mirror.apply(&Message::Scene(Scene::Snapshot(plain)));
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Model(model(11, "f"))])), resync, "without rich state");
    }

    #[test]
    fn rich_snapshot_and_deltas_equal_the_direct_rich_state() {
        let mut mirror = Mirror::new();
        assert_eq!(mirror.rich(), None);
        let past = Mode::Past(Past { branch: 2, time: 1_800_000_000_000_000, playing: true });
        let start = Rich {
            details: vec![detail(10, "Esc")],
            images: vec![image(1, 2, 9)],
            camera: Camera { x: 5, y: -40 },
            mode: past,
            phone_windows: vec![3, 4],
            ..Rich::default()
        };
        assert_eq!(mirror.apply(&rich_snapshot(1, &[10, 11], start.clone())), Outcome::default());
        assert_eq!(mirror.rich(), Some(&start));
        let strip = Strip {
            left: 2,
            columns: 100,
            pieces: vec![(0, 300), (340, 800)],
            played: 800,
            dots: vec![16, 320],
            live: true,
            ..Strip::default()
        };
        let ops = vec![
            SceneOp::Motion(Motion::Snap),
            SceneOp::PanelDetail(detail(11, "Tab")),
            SceneOp::PanelDetail(detail(10, "Enter")),
            SceneOp::Image(image(2, 1, 7)),
            SceneOp::Image(image(1, 3, 8)),
            SceneOp::Camera(Camera { x: -3, y: 80 }),
            SceneOp::Strip(Some(strip.clone())),
            SceneOp::Overview(Some(Overview { selected: Some(4) })),
            SceneOp::ReducedMotion(true),
            SceneOp::Bounce(Edge::Left),
            SceneOp::Mode(Mode::Live),
            SceneOp::PhoneWindows(vec![4, 99]),
        ];
        assert_eq!(mirror.apply(&scene_delta(2, ops)), Outcome::default());
        let expected = Rich {
            details: vec![detail(10, "Enter"), detail(11, "Tab")],
            images: vec![image(1, 3, 8), image(2, 1, 7)],
            camera: Camera { x: -3, y: 80 },
            strip: Some(strip),
            overview: Some(Overview { selected: Some(4) }),
            reduced_motion: true,
            mode: Mode::Live,
            // The list stays as sent: the scene holds neither window, and
            // the client marks only those it holds.
            phone_windows: vec![4, 99],
        };
        assert_eq!(mirror.rich(), Some(&expected));
        assert_eq!(mirror.scene().unwrap().revision, 2);

        let ops = vec![
            SceneOp::Strip(None),
            SceneOp::Overview(None),
            SceneOp::ReducedMotion(false),
            SceneOp::Mode(past),
            SceneOp::PhoneWindows(Vec::new()),
        ];
        assert_eq!(mirror.apply(&scene_delta(3, ops)), Outcome::default());
        let expected =
            Rich { strip: None, overview: None, reduced_motion: false, mode: past, phone_windows: Vec::new(), ..expected };
        assert_eq!(mirror.rich(), Some(&expected));
    }

    #[test]
    fn a_panels_detail_goes_when_the_panel_is_replaced_or_removed() {
        let mut mirror = Mirror::new();
        let start = Rich { details: vec![detail(10, "a"), detail(11, "b"), detail(12, "c")], ..Rich::default() };
        mirror.apply(&rich_snapshot(1, &[10, 11, 12], start));
        let panel = |id| Panel { id, ..Panel::default() };
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Panel(panel(10))])), Outcome::default());
        assert_eq!(detail_panels(&mirror), [11, 12], "a replaced panel loses its detail");
        mirror.apply(&scene_delta(3, vec![SceneOp::RemovePanel(11), SceneOp::Panel(panel(13))]));
        assert_eq!(detail_panels(&mirror), [12], "a removed panel loses its detail, a new panel takes no other's");
        let ops = vec![
            SceneOp::PanelRows { panel: 12, first: 0, rows: vec![text("row")] },
            SceneOp::PanelSelect { panel: 12, selected: Some(1) },
        ];
        mirror.apply(&scene_delta(4, ops));
        assert_eq!(mirror.rich().unwrap().details, [detail(12, "c")], "new rows or a new selection keep the detail");
        mirror.apply(&scene_delta(5, vec![SceneOp::Panel(panel(12)), SceneOp::PanelDetail(detail(12, "d"))]));
        assert_eq!(mirror.rich().unwrap().details, [detail(12, "d")], "the detail sent after the panel stays");
        assert_eq!(mirror.scene().unwrap().revision, 5);
    }

    #[test]
    fn a_detail_for_a_panel_the_scene_does_not_hold_is_ignored() {
        let mut mirror = Mirror::new();
        let start = Rich { details: vec![detail(10, "a"), detail(99, "x"), detail(10, "b")], ..Rich::default() };
        assert_eq!(mirror.apply(&rich_snapshot(1, &[10], start)), Outcome::default());
        assert_eq!(mirror.rich().unwrap().details, [detail(10, "b")], "one detail per held panel, the last sent");
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::PanelDetail(detail(98, "y"))])), Outcome::default());
        assert_eq!(mirror.rich().unwrap().details, [detail(10, "b")]);
        mirror.apply(&scene_delta(3, vec![SceneOp::RemovePanel(10), SceneOp::PanelDetail(detail(10, "z"))]));
        assert_eq!(detail_panels(&mirror), [0u32; 0], "a detail after its panel left");
        assert_eq!(mirror.scene().unwrap().revision, 3);
    }

    #[test]
    fn a_plain_snapshot_clears_the_rich_state() {
        let mut mirror = Mirror::new();
        mirror.apply(&rich_snapshot(1, &[10], Rich { details: vec![detail(10, "a")], ..Rich::default() }));
        assert!(mirror.rich().is_some());
        let plain = SceneSnapshot { revision: 2, ..SceneSnapshot::default() };
        assert_eq!(mirror.apply(&Message::Scene(Scene::Snapshot(plain.clone()))), Outcome::default());
        assert_eq!(mirror.rich(), None);
        assert_eq!(mirror.scene(), Some(&plain));
    }

    fn cosmoja_snapshot(revision: u64, cosmoja: Cosmoja, picture: Option<Picture>) -> Message {
        let scene = SceneSnapshot { revision, ..SceneSnapshot::default() };
        Message::Scene(Scene::CosmojaSnapshot(crate::cosmoja::CosmojaSnapshot { scene, rich: Rich::default(), cosmoja, picture }))
    }

    fn picture(id: u32, len: usize) -> Picture {
        Picture { id, data: vec![7; len] }
    }

    #[test]
    fn the_wallpaper_picture_is_held_beside_the_cosmoja_layout() {
        let mut mirror = Mirror::new();
        mirror.apply(&cosmoja_snapshot(1, Cosmoja::default(), Some(picture(5, 10))));
        assert_eq!(mirror.cosmoja_picture(), Some(&picture(5, 10)));
        // A newer one replaces it, before the layout that names it.
        let mut layout = Layout::default();
        layout.wallpaper.image = 6;
        let ops = vec![SceneOp::Cosmoja(CosmojaOp::Picture(picture(6, 20))), SceneOp::Cosmoja(CosmojaOp::Layout(layout.clone()))];
        assert_eq!(mirror.apply(&scene_delta(2, ops)), Outcome::default());
        assert_eq!(mirror.cosmoja_picture(), Some(&picture(6, 20)));
        assert_eq!(mirror.cosmoja().unwrap().layout, layout);
        // Any other snapshot drops it with the layout.
        mirror.apply(&rich_snapshot(3, &[], Rich::default()));
        assert_eq!((mirror.cosmoja(), mirror.cosmoja_picture()), (None, None));
    }

    #[test]
    fn a_bad_picture_or_too_many_wallpapers_drop_the_scene_and_ask_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        for bad in [picture(0, 10), picture(1, 0), picture(1, MAX_PICTURE_DATA + 1)] {
            let mut mirror = Mirror::new();
            assert_eq!(mirror.apply(&cosmoja_snapshot(1, Cosmoja::default(), Some(bad.clone()))), resync);
            assert_eq!((mirror.scene(), mirror.cosmoja_picture()), (None, None));
            mirror.apply(&cosmoja_snapshot(1, Cosmoja::default(), None));
            assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Cosmoja(CosmojaOp::Picture(bad))])), resync);
        }
        // Without a Cosmoja layout there is nothing to hold it beside.
        let mut mirror = Mirror::new();
        mirror.apply(&rich_snapshot(1, &[], Rich::default()));
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Cosmoja(CosmojaOp::Picture(picture(1, 1)))])), resync);
        let mut layout = Layout::default();
        layout.wallpapers = vec![crate::cosmoja::WallpaperChoice::default(); MAX_WALLPAPERS + 1];
        let mut mirror = Mirror::new();
        let cosmoja = Cosmoja { layout: layout.clone(), ..Cosmoja::default() };
        assert_eq!(mirror.apply(&cosmoja_snapshot(1, cosmoja, None)), resync);
        mirror.apply(&cosmoja_snapshot(1, Cosmoja::default(), None));
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Cosmoja(CosmojaOp::Layout(layout))])), resync);
    }

    #[test]
    fn a_rich_op_without_rich_state_drops_the_scene_and_asks_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        let ops = [
            SceneOp::PanelDetail(detail(10, "a")),
            SceneOp::Image(image(1, 1, 0)),
            SceneOp::Camera(Camera::default()),
            SceneOp::Strip(None),
            SceneOp::Overview(None),
            SceneOp::ReducedMotion(false),
            SceneOp::Motion(Motion::Animate),
            SceneOp::Bounce(Edge::Top),
            SceneOp::Mode(Mode::Live),
            SceneOp::PhoneWindows(Vec::new()),
        ];
        for op in ops {
            let mut mirror = Mirror::new();
            let plain = SceneSnapshot { revision: 1, panels: vec![Panel { id: 10, ..Panel::default() }], ..SceneSnapshot::default() };
            mirror.apply(&Message::Scene(Scene::Snapshot(plain)));
            assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Focus(Some(1)), op.clone()])), resync, "{op:?}");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{op:?}");
        }
    }

    #[test]
    fn a_malformed_image_or_one_past_the_cap_drops_the_scene_and_asks_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        let fresh = || {
            let mut mirror = Mirror::new();
            mirror.apply(&rich_snapshot(1, &[], Rich::default()));
            mirror
        };
        let bad = [
            Image { rgba: vec![0; 15], ..image(1, 2, 0) },
            Image { rgba: vec![0; 17], ..image(1, 2, 0) },
            Image { id: 1, width: 0, height: 2, rgba: Vec::new() },
            Image { id: 1, width: 2, height: 0, rgba: Vec::new() },
            image(1, MAX_PICTURE_SIDE + 1, 0),
            Image { id: 1, width: u16::MAX, height: u16::MAX, rgba: Vec::new() },
        ];
        for image in bad {
            let what = alloc::format!("{} by {} with {} bytes", image.width, image.height, image.rgba.len());
            let mut mirror = fresh();
            assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Image(image.clone())])), resync, "{what}");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{what}");
            let mut mirror = fresh();
            assert_eq!(mirror.apply(&rich_snapshot(2, &[], Rich { images: vec![image], ..Rich::default() })), resync, "{what} in a snapshot");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{what} in a snapshot");
        }

        let mut mirror = fresh();
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Image(image(1, MAX_PICTURE_SIDE, 3))])), Outcome::default());
        let fill = (2..=MAX_IMAGES as u32).map(|id| SceneOp::Image(image(id, 1, 0))).collect();
        assert_eq!(mirror.apply(&scene_delta(3, fill)), Outcome::default());
        assert_eq!(mirror.rich().unwrap().images.len(), MAX_IMAGES);
        assert_eq!(mirror.apply(&scene_delta(4, vec![SceneOp::Image(image(7, 1, 5))])), Outcome::default());
        assert_eq!(mirror.rich().unwrap().images[6], image(7, 1, 5), "a held image may still be replaced");
        assert_eq!(mirror.apply(&scene_delta(5, vec![SceneOp::Image(image(9999, 1, 0))])), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None));

        let images = |count: u32| Rich { images: (0..count).map(|id| image(id, 1, 0)).collect(), ..Rich::default() };
        assert_eq!(mirror.apply(&rich_snapshot(1, &[], images(MAX_IMAGES as u32))), Outcome::default());
        assert_eq!(mirror.apply(&rich_snapshot(2, &[], images(MAX_IMAGES as u32 + 1))), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None));
    }

    fn limb(pieces: usize, dots: usize) -> Limb {
        Limb { pieces: vec![(0, 1); pieces], dots: vec![0; dots], ..Limb::default() }
    }

    fn tree(limbs: Vec<Limb>) -> PanelDetail {
        PanelDetail { panel: 10, graphics: vec![graphic(Graphic::Tree(Tree { limbs, ..Tree::default() }))], ..PanelDetail::default() }
    }

    fn decorated(decorations: Vec<Decoration>) -> PanelDetail {
        PanelDetail { panel: 10, decorations, ..PanelDetail::default() }
    }

    #[test]
    fn rich_state_past_a_cap_drops_the_scene_and_asks_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        // Per cap: a detail holding this many of the capped thing.
        let details: [(&str, usize, fn(usize) -> PanelDetail); 8] = [
            ("graphics", MAX_PANEL_GRAPHICS, |count| PanelDetail {
                panel: 10,
                graphics: vec![graphic(Graphic::Check { checked: true }); count],
                ..PanelDetail::default()
            }),
            ("decorations", MAX_PANEL_DECORATIONS, |count| decorated(vec![Decoration::Caret { row: 0, col: 0, color: [0; 4] }; count])),
            ("roles", MAX_PANEL_ROLES, |count| PanelDetail { panel: 10, roles: vec![TargetRole::default(); count], ..PanelDetail::default() }),
            ("limbs", MAX_TREE_LIMBS, |count| tree(vec![Limb::default(); count])),
            ("limb pieces", MAX_LINE_MARKS, |count| tree(vec![limb(count, 0)])),
            ("limb dots", MAX_LINE_MARKS, |count| tree(vec![limb(0, count)])),
            ("dot colours", MAX_DOT_COLORS, |count| {
                decorated(vec![Decoration::Dots { row: 0, right: 9, colors: vec![[0; 3]; count], edge: [0; 4] }])
            }),
            ("QR bytes", MAX_QR_BYTES, |count| {
                decorated(vec![Decoration::Qr { rect: Rect::default(), span: 21, modules: vec![0; count] }])
            }),
        ];
        for (name, cap, detail) in details {
            let rich = |count| Rich { details: vec![detail(count)], ..Rich::default() };
            let mut mirror = Mirror::new();
            assert_eq!(mirror.apply(&rich_snapshot(1, &[10], rich(cap))), Outcome::default(), "{name} at the cap in a snapshot");
            assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::PanelDetail(detail(cap))])), Outcome::default(), "{name} at the cap");
            assert_eq!(mirror.apply(&scene_delta(3, vec![SceneOp::PanelDetail(detail(cap + 1))])), resync, "{name} past the cap");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{name}");
            assert_eq!(mirror.apply(&rich_snapshot(4, &[10], rich(cap + 1))), resync, "{name} past the cap in a snapshot");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{name} in a snapshot");
        }

        let strips: [(&str, fn(usize) -> Strip); 2] = [
            ("strip pieces", |count| Strip { pieces: vec![(0, 1); count], ..Strip::default() }),
            ("strip dots", |count| Strip { dots: vec![0; count], ..Strip::default() }),
        ];
        for (name, strip) in strips {
            let rich = |count| Rich { strip: Some(strip(count)), ..Rich::default() };
            let mut mirror = Mirror::new();
            assert_eq!(mirror.apply(&rich_snapshot(1, &[], rich(MAX_LINE_MARKS))), Outcome::default(), "{name} at the cap in a snapshot");
            assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::Strip(Some(strip(MAX_LINE_MARKS)))])), Outcome::default(), "{name}");
            assert_eq!(mirror.apply(&scene_delta(3, vec![SceneOp::Strip(Some(strip(MAX_LINE_MARKS + 1)))])), resync, "{name} past the cap");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{name}");
            assert_eq!(mirror.apply(&rich_snapshot(4, &[], rich(MAX_LINE_MARKS + 1))), resync, "{name} past the cap in a snapshot");
            assert_eq!((mirror.scene(), mirror.rich()), (None, None), "{name} in a snapshot");
        }

        // A snapshot holds at most one detail per panel, so never more
        // than the panels cap.
        let panels: Vec<u32> = (0..MAX_PANELS as u32).collect();
        let details = |count: u32| Rich { details: (0..count).map(|panel| detail(panel, "a")).collect(), ..Rich::default() };
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&rich_snapshot(1, &panels, details(MAX_PANELS as u32))), Outcome::default());
        assert_eq!(mirror.rich().unwrap().details.len(), MAX_PANELS);
        assert_eq!(mirror.apply(&rich_snapshot(2, &panels, details(MAX_PANELS as u32 + 1))), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None));

        // A rich scene past a cap of the plain scene goes whole.
        let mut mirror = Mirror::new();
        mirror.apply(&rich_snapshot(1, &[10], Rich::default()));
        let over = (0..=MAX_WINDOWS as u32).map(|handle| SceneOp::Window(window(handle, Content::Empty))).collect();
        assert_eq!(mirror.apply(&scene_delta(2, over)), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None));
    }

    #[test]
    fn phone_windows_past_the_windows_cap_drop_the_scene_and_ask_resync() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        let phone = |count: usize| (0..count as u32).collect::<Vec<u32>>();
        let rich = |count| Rich { phone_windows: phone(count), ..Rich::default() };
        let mut mirror = Mirror::new();
        assert_eq!(mirror.apply(&rich_snapshot(1, &[], rich(MAX_PHONE_WINDOWS))), Outcome::default());
        assert_eq!(mirror.rich().unwrap().phone_windows.len(), MAX_PHONE_WINDOWS, "at the cap in a snapshot");
        assert_eq!(mirror.apply(&scene_delta(2, vec![SceneOp::PhoneWindows(phone(3))])), Outcome::default());
        assert_eq!(mirror.apply(&scene_delta(3, vec![SceneOp::PhoneWindows(phone(MAX_PHONE_WINDOWS))])), Outcome::default());
        assert_eq!(mirror.rich().unwrap().phone_windows.len(), MAX_PHONE_WINDOWS, "at the cap in a delta");
        assert_eq!(mirror.apply(&scene_delta(4, vec![SceneOp::PhoneWindows(phone(MAX_PHONE_WINDOWS + 1))])), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None), "past the cap in a delta");
        assert_eq!(mirror.apply(&rich_snapshot(5, &[], rich(MAX_PHONE_WINDOWS + 1))), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None), "past the cap in a snapshot");
    }

    #[test]
    fn too_many_panes_tiles_or_links_stay_bounded_and_ask_resync() {
        let mut mirror = Mirror::new();
        let scene = Outcome { resync: vec![Resync::Scene], commit: None };
        let pane = |pane| Message::Pane(Pane::Snapshot(pane_snapshot(pane, 1, 1, &[])));
        for handle in 0..MAX_PANES as u32 {
            assert_eq!(mirror.apply(&pane(handle)), Outcome::default());
        }
        assert_eq!(mirror.apply(&pane(MAX_PANES as u32)), scene, "a scene snapshot drops panes no window shows");
        assert_eq!(mirror.panes.len(), MAX_PANES);
        assert_eq!(mirror.apply(&pane(0)), Outcome::default(), "a held pane may still be replaced");
        for handle in 0..MAX_TILES as u32 {
            assert_eq!(mirror.apply(&size(handle)), Outcome::default());
        }
        assert_eq!(mirror.apply(&size(MAX_TILES as u32)), scene);
        assert_eq!(mirror.tiles.len(), MAX_TILES);
        assert_eq!(mirror.apply(&size(0)), Outcome::default());

        let link = |id| PaneOp::Link(Hyperlink { id, uri: String::new() });
        let links = |count: u32| (0..count).map(link).collect();
        assert_eq!(mirror.apply(&pane_delta(0, 2, links(MAX_PANE_LINKS as u32))), Outcome::default());
        assert_eq!(mirror.apply(&pane_delta(0, 3, vec![link(0), link(MAX_PANE_LINKS as u32)])), Outcome {
            resync: vec![Resync::Pane(0)],
            commit: None
        });
        assert!(mirror.pane(0).is_none());
        let mut sent = pane_snapshot(0, 1, 1, &[]);
        sent.links = (0..=MAX_PANE_LINKS as u32).map(|id| Hyperlink { id, uri: String::new() }).collect();
        assert_eq!(mirror.apply(&Message::Pane(Pane::Snapshot(sent))).resync, vec![Resync::Pane(0)]);
        assert!(mirror.pane(0).is_none());
    }

    #[test]
    fn normalize_row_merges_and_trims() {
        let mut row = row(vec![
            run("", 0),
            red("a", 1),
            red("b", 1),
            Run { link: 3, ..red("c", 1) },
            run("de", 2),
            run("", 0),
            run("f  ", 3),
            Run { link: 1, ..run("  ", 2) },
            run("   ", 3),
            run("", 4),
        ]);
        row.wrapped = true;
        normalize_row(&mut row);
        let expected = Row {
            runs: vec![red("ab", 2), Run { link: 3, ..red("c", 1) }, run("def  ", 5), Run { link: 1, ..run("  ", 2) }],
            wrapped: true,
        };
        assert_eq!(row, expected, "spaces with a link are not blanks");

        let mut row = Row { runs: vec![red("x", 1), run("ab  ", 4), run("    ", 4)], wrapped: false };
        normalize_row(&mut row);
        assert_eq!(row.runs, vec![red("x", 1), run("ab", 2)], "trailing blanks go, inside the last run too");

        let mut row = Row { runs: vec![run("界 ", 4)], wrapped: false };
        normalize_row(&mut row);
        assert_eq!(row.runs, vec![run("界 ", 4)], "without one char per cell the spaces stay");
        let mut row = Row { runs: vec![run("   ", 3)], wrapped: false };
        normalize_row(&mut row);
        assert_eq!(row, Row::default());
    }

    #[test]
    fn pictures_past_the_icon_side_are_held_until_their_bytes_pass_the_cap() {
        let resync = Outcome { resync: vec![Resync::Scene], commit: None };
        let mut mirror = Mirror::new();
        mirror.apply(&rich_snapshot(1, &[], Rich::default()));
        // A chat picture 1024 px a side is 4 MiB: twelve fit in 48 MiB.
        let pictures = MAX_IMAGE_BYTES / (usize::from(MAX_PICTURE_SIDE) * usize::from(MAX_PICTURE_SIDE) * 4);
        let ops = (1..=pictures as u32).map(|id| SceneOp::Image(image(id, MAX_PICTURE_SIDE, 1))).collect();
        assert_eq!(mirror.apply(&scene_delta(2, ops)), Outcome::default());
        // Replacing one (a video's next frame) keeps the total.
        assert_eq!(mirror.apply(&scene_delta(3, vec![SceneOp::Image(image(1, MAX_PICTURE_SIDE, 2))])), Outcome::default());
        assert_eq!(mirror.apply(&scene_delta(4, vec![SceneOp::Image(image(99, MAX_PICTURE_SIDE, 1))])), resync);
        assert_eq!((mirror.scene(), mirror.rich()), (None, None));
    }
}

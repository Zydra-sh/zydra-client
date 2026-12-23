// SPDX-License-Identifier: AGPL-3.0-only
//! The agent chat's side of rich output (DESIGN-rich): what each picture
//! of an answer came to (agentd's [`Media`]), as `zydra_ui::rich` draws it;
//! the pictures a painted panel shows, with the media the desktop draws
//! there; a click on one (Load, open, pause); the full-size viewer; and
//! the frames, read from agentd's decoded file with no decoder here.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use zydra_desktop_paint::cells::{CellRow, CellStyle};
use zydra_proto::Rect;
use zydra_ui::markdown::{Block, parse};
use zydra_ui::rich::{CELL, MediaRef, PictureAt, Shown, cells_of};
use zydra_ui::UiState;

use crate::chat::{Chat, Entry};
use crate::wire::{Media, MediaKind, MediaState};
use crate::{Colors, Drawn, Picture};

pub use zydra_ui::rich::INSTRUCTIONS;

/// The viewer's panel id: a picture opened full size over the windows.
pub const VIEWER_PANEL: u32 = 23;

/// The state key of video `src` paused.
pub fn paused_key(src: &str) -> u64 {
    zydra_ui::key(&["paused", src])
}

/// What `zydra_ui::rich` draws for `src`, from what agentd said of it.
pub fn shown(ui: &UiState, src: &str, media: Option<&Media>) -> Shown {
    match media {
        Some(media) if media.state == MediaState::Ready && media.width > 0 && media.height > 0 => {
            let moving = media.frames > 1;
            Shown::Ready { width: media.width, height: media.height, moving, playing: moving && !ui.is_open(paused_key(src)) }
        }
        Some(media) if media.state == MediaState::Remote && media.note.is_empty() => Shown::Dropped,
        Some(media) if media.state == MediaState::Remote => Shown::Remote { host: media.note.clone() },
        Some(media) if matches!(media.state, MediaState::Refused | MediaState::Failed) => Shown::Failed { note: media.note.clone() },
        _ => Shown::Pending,
    }
}

/// A revision of what a session's pictures show: an answer is measured
/// again when one resolves or a video pauses.
pub fn revision(ui: &UiState, media: &HashMap<String, Media>) -> u64 {
    let mut sources: Vec<(&String, &Media)> = media.iter().collect();
    sources.sort_by(|a, b| a.0.cmp(b.0));
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for (src, media) in sources {
        (src, media.state as u8, media.width, media.height, media.frames, ui.is_open(paused_key(src))).hash(&mut hash);
    }
    hash.finish()
}

/// The media an answer references, in order, each `src` once: what agentd
/// resolves. Only whole lines count, so pass text up to its last newline
/// while it streams.
pub fn media_refs(markdown: &str) -> Vec<MediaRef> {
    let mut found: Vec<MediaRef> = Vec::new();
    for block in parse(markdown) {
        if let Block::Media(media) = block
            && !found.iter().any(|seen| seen.src == media.src)
        {
            found.push(media);
        }
    }
    found
}

/// The kind agentd decodes `media` as.
pub fn kind_of(media: &MediaRef) -> MediaKind {
    if media.video { MediaKind::Video } else { MediaKind::Image }
}

/// Picture `n` of entry `entry` of `chat`, an answer.
pub fn nth(chat: &Chat, entry: usize, n: usize) -> Option<MediaRef> {
    let Some(Entry::Agent { text }) = chat.entries.get(entry) else { return None };
    parse(text)
        .into_iter()
        .filter_map(|block| match block {
            Block::Media(media) => Some(media),
            _ => None,
        })
        .nth(n)
}

/// The pictures a painted panel shows, with what the desktop draws there:
/// `painted` as `zydra_ui` recorded them, keyed by `transcript::media_id`.
pub fn pictures(painted: &[PictureAt], chat: Option<&Chat>, ui: &UiState) -> Vec<Picture> {
    let Some(chat) = chat else { return Vec::new() };
    painted
        .iter()
        .filter_map(|at| {
            let Some(crate::transcript::Act::Media(entry, n)) = crate::transcript::clicked(at.key) else { return None };
            let found = nth(chat, entry, n)?;
            let media = chat.media.get(&found.src).filter(|media| media.state == MediaState::Ready)?;
            let rect = Rect { left: at.rect.x, top: at.rect.y, width: at.rect.w, height: u16::try_from(at.rect.h).unwrap_or(u16::MAX) };
            Some(Picture { rect, rows: at.rows, skip: at.skip, media: media.clone(), playing: media.frames > 1 && !ui.is_open(paused_key(&found.src)) })
        })
        .collect()
}

/// What a click on picture `n` of entry `entry` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clicked {
    /// Fetch this remote picture (`ToAgentd::LoadMedia`).
    Load { session: String, src: String },
    /// Open this picture full size.
    Open { session: String, src: String },
    /// Pause or play this video.
    Toggle { src: String },
}

pub fn clicked(chat: &Chat, entry: usize, n: usize) -> Option<Clicked> {
    let found = nth(chat, entry, n)?;
    let media = chat.media.get(&found.src)?;
    let (session, src) = (chat.id.clone(), found.src);
    match media.state {
        MediaState::Remote => Some(Clicked::Load { session, src }),
        MediaState::Ready if media.frames > 1 => Some(Clicked::Toggle { src }),
        MediaState::Ready => Some(Clicked::Open { session, src }),
        _ => None,
    }
}

/// Picture `src` of `session` full size over `area` (the windows): the
/// picture fitted, its caption and `esc close` under it.
pub fn viewer(colors: &Colors, area: Rect, media: &Media, caption: &str) -> Drawn {
    let cell = CELL;
    let plain = colors.plain(colors.text);
    let muted = colors.plain(colors.muted);
    let width = area.width.max(4);
    let height = area.height.max(4);
    let inner = width.saturating_sub(4);
    let room = height.saturating_sub(4);
    let (cols, picture_rows) = {
        // As large as the windows' room, a small picture at most twice its
        // own pixels.
        cells_of(media.width, media.height, inner, room.max(1), cell)
    };
    let left = width.saturating_sub(cols) / 2;
    let top = 1 + room.saturating_sub(picture_rows) / 2;
    let mut rows = Vec::new();
    for row in 0..height {
        let mut cells = CellRow::default();
        cells.spaces(width, plain);
        if row == top {
            let mut first = CellRow::default();
            first.spaces(left, plain);
            first.text_elided(&format!("\u{25A3} {caption}"), muted, cols);
            first.spaces(width.saturating_sub(first.width()), plain);
            cells = first;
        }
        if row == top + picture_rows + 1 {
            let mut line = CellRow::default();
            line.spaces(left, plain);
            line.text_elided(caption, CellStyle { italic: true, ..muted }, cols.max(20).min(width.saturating_sub(left)));
            let hint = "  esc close";
            line.text(hint, muted, width.saturating_sub(line.width()));
            line.spaces(width.saturating_sub(line.width()), plain);
            cells = line;
        }
        rows.push(cells);
    }
    let picture = Picture { rect: Rect { left: i32::from(left), top: i32::from(top), width: cols, height: picture_rows }, rows: picture_rows, skip: 0, media: media.clone(), playing: media.frames > 1 };
    Drawn { id: VIEWER_PANEL, rect: Rect { width, height, ..area }, rows, targets: Vec::new(), roles: Vec::new(), decorations: Vec::new(), caret: None, tint: [colors.base[0], colors.base[1], colors.base[2], 255], base: colors.base, pictures: vec![picture], ..Drawn::default() }
}

/// The largest decoded media the desktop reads: agentd's caps are lower.
const MAX_SIDE: u32 = 4096;
const MAX_FRAMES: u32 = 240;

/// The clock every picture's video frames count on.
static START: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);

/// The frame a video shows now; a paused video shows its first.
pub fn frame_now(media: &Media, playing: bool) -> u32 {
    if !playing || media.frames < 2 || media.gap_ms == 0 {
        return 0;
    }
    let elapsed = START.elapsed().as_millis();
    ((elapsed / u128::from(media.gap_ms)) % u128::from(media.frames)) as u32
}

/// Frame `frame` of `media`'s decoded file, its rows `source` shows,
/// resized to `width` by `height`, its transparent parts on `ground` (the
/// panel's), or on a light ground on a dark panel (a dark one on a light
/// panel) when what it shows would not read on the panel: a black logo on
/// a dark chat. `None` when the file isn't what agentd said it is.
pub fn pixels(media: &Media, frame: u32, source: (u32, u32, u32, u32), width: u32, height: u32, ground: [u8; 3]) -> Option<zydra_desktop_paint::frame::PixelFrame> {
    use std::io::{Read, Seek, SeekFrom};
    use zydra_desktop_paint::frame::{PixelFrame, resample};
    if media.state != MediaState::Ready || media.width == 0 || media.height == 0 || media.width > MAX_SIDE || media.height > MAX_SIDE || media.frames == 0 || media.frames > MAX_FRAMES || frame >= media.frames {
        return None;
    }
    let mut file = std::fs::File::open(&media.file).ok()?;
    if file.metadata().ok()?.len() != media.bytes()? {
        return None;
    }
    let stride = u64::from(media.width) * 4;
    let (_, top, _, rows) = source;
    let rows = rows.min(media.height.saturating_sub(top)).max(1);
    let start = u64::from(frame) * stride * u64::from(media.height) + u64::from(top) * stride;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut rgba = vec![0u8; (stride * u64::from(rows)) as usize];
    file.read_exact(&mut rgba).ok()?;
    on_ground(&mut rgba, ground);
    let cropped = PixelFrame::new(media.width, rows, rgba.into()).ok()?;
    Some(if (cropped.width(), cropped.height()) == (width, height) { cropped } else { resample(&cropped, width, height) })
}

/// `rgba` made opaque over `ground`, or over the opposite ground when its
/// visible pixels are too close to `ground` to read (contrast under 2:1).
fn on_ground(rgba: &mut [u8], ground: [u8; 3]) {
    use zydra_desktop_paint::palette::{contrast, luminance};
    if rgba.chunks_exact(4).all(|pixel| pixel[3] == 255) {
        return;
    }
    let (mut sum, mut weight) = ([0u64; 3], 0u64);
    for pixel in rgba.chunks_exact(4).filter(|pixel| pixel[3] >= 128) {
        for (total, value) in sum.iter_mut().zip(pixel) {
            *total += u64::from(*value);
        }
        weight += 1;
    }
    let shown = sum.map(|total| (total / weight.max(1)) as u8);
    let ground = if weight > 0 && contrast(shown, ground) < 2.0 {
        if luminance(ground) < 0.4 { [236, 236, 236] } else { [32, 32, 32] }
    } else {
        ground
    };
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        for (value, under) in pixel.iter_mut().zip(ground) {
            *value = ((u32::from(*value) * alpha + u32::from(under) * (255 - alpha) + 127) / 255) as u8;
        }
        pixel[3] = 255;
    }
}

#[cfg(test)]
mod tests;

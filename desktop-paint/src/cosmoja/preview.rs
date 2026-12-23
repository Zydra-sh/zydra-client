// SPDX-License-Identifier: AGPL-3.0-only
//! A Cosmoja desktop composed into one picture the way Kitty stacks what
//! the compositor sends: the terminal's background, the images under the
//! cells that set a background (the wallpaper, then each window's image
//! from the bottom up), those cells' backgrounds, the images below the
//! text (window pictures, the top bar's glass and the dock, then the
//! chips), the text, and the images above it (the snap preview). Kitty
//! blends translucent images in linear light, so this does too.
//!
//! Tests and the evidence renders draw desktops with it; the timeline
//! player can use it for Cosmoja recordings later.
use super::{Look, Metrics, chrome::WindowImage, visible_parts};
use crate::{
    canvas::{Canvas, GlyphCache, LINEAR_TO_SRGB, PixelRect, SRGB_TO_LINEAR, cell_font},
    cells::{Cell, CellRow},
    chrome::{SourceRect, rounded_coverage},
    frame::PixelFrame,
    layout::CornerMask,
};
use anyhow::Result;

/// What a window shows below its title bar.
#[derive(Clone, Copy, Debug)]
pub enum Content<'a> {
    /// A terminal's rows, from the first row under the title bar. A cell
    /// whose background is the look's canvas has the default background.
    Cells(&'a [CellRow]),
    /// A graphical app's picture, the size of the area under the title
    /// bar.
    Picture(&'a PixelFrame),
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewWindow<'a> {
    /// The window's outer rectangle, whole cells.
    pub rect: PixelRect,
    pub image: &'a WindowImage,
    pub content: Content<'a>,
    /// Under Frosted glass, the window's title strip over its image.
    pub strip: Option<&'a PixelFrame>,
}

/// A whole desktop to compose.
#[derive(Clone, Copy, Debug)]
pub struct Preview<'a> {
    pub metrics: Metrics,
    pub look: &'a Look,
    /// The covered wallpaper, the screen's size.
    pub wallpaper: &'a PixelFrame,
    pub top_bar_glass: &'a PixelFrame,
    pub top_bar: &'a CellRow,
    pub dock: (&'a PixelFrame, PixelRect),
    /// From the bottom of the stack up.
    pub windows: &'a [PreviewWindow<'a>],
    /// The timeline's sheet over the dock, its rows drawn in.
    pub sheet: Option<(&'a PixelFrame, PixelRect)>,
    pub snap: Option<(&'a PixelFrame, PixelRect)>,
}

#[derive(Clone, Copy)]
struct Shown<'a> {
    cell: Option<&'a Cell>,
    /// A set background; None shows what lies under the cells.
    background: Option<[u8; 3]>,
}

/// Straight RGBA `pixel` over opaque `under`, in linear light.
#[inline]
pub(crate) fn blend_linear(under: &mut [u8], pixel: &[u8]) {
    let alpha = u32::from(pixel[3]);
    if alpha == 0 {
        return;
    }
    if alpha == 255 {
        under[..3].copy_from_slice(&pixel[..3]);
        return;
    }
    for channel in 0..3 {
        let below = u32::from(SRGB_TO_LINEAR[usize::from(under[channel])]);
        let above = u32::from(SRGB_TO_LINEAR[usize::from(pixel[channel])]);
        let linear = (below * (255 - alpha) + above * alpha + 127) / 255;
        under[channel] = LINEAR_TO_SRGB[(linear as usize + 8) / 16];
    }
}

/// Draws `source`'s part `from` at `to` (same size) over `target`.
fn draw(target: &mut [u8], width: u32, source: &PixelFrame, from: PixelRect, to: PixelRect) {
    let stride = source.width() as usize * 4;
    for row in 0..to.height {
        let source_start = (from.y + row) as usize * stride + from.x as usize * 4;
        let target_start = ((to.y + row) as usize * width as usize + to.x as usize) * 4;
        let source_row = &source.rgba()[source_start..source_start + to.width as usize * 4];
        let target_row = &mut target[target_start..target_start + to.width as usize * 4];
        for (under, pixel) in target_row.chunks_exact_mut(4).zip(source_row.chunks_exact(4)) {
            blend_linear(under, pixel);
        }
    }
}

/// Writes `cells` into the text plane (a `cols` x `rows` grid) from
/// `column` of `row`, up to column `limit`: a line wider than its window
/// stops at the window's edge. A cell keeps its set background unless
/// `bare` or the background is the terminal's default (`canvas`).
fn put_row<'a>(plane: &mut [Shown<'a>], (cols, rows, canvas): (usize, usize, [u8; 3]), (row, column, limit): (usize, usize, usize), cells: &'a CellRow, bare: bool) {
    if row >= rows {
        return;
    }
    let limit = limit.min(cols);
    for (offset, cell) in cells.positioned() {
        let at = column + usize::from(offset);
        if at + usize::from(cell.columns()) > limit {
            break;
        }
        let background = cell.style().bg;
        let background = (!bare && background != canvas).then_some(background);
        plane[row * cols + at] = Shown { cell: Some(cell), background };
        for extra in 1..usize::from(cell.columns()) {
            plane[row * cols + at + extra] = Shown { cell: None, background };
        }
    }
}

/// Clips `rect` at `(x, y)` to a `screen` sized target.
fn clip(rect: PixelRect, screen: (u32, u32)) -> Option<PixelRect> {
    let right = (rect.x + rect.width).min(screen.0);
    let bottom = (rect.y + rect.height).min(screen.1);
    (rect.x < right && rect.y < bottom).then(|| PixelRect::new(rect.x, rect.y, right - rect.x, bottom - rect.y))
}

/// The desktop composed (see the module), opaque RGBA.
pub fn compose(preview: &Preview<'_>) -> Result<PixelFrame> {
    let Metrics { screen, cell } = preview.metrics;
    let (cols, rows) = (preview.metrics.cols() as usize, preview.metrics.rows() as usize);
    let look = preview.look;
    let mut pixels = vec![0_u8; screen.0 as usize * screen.1 as usize * 4];
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.copy_from_slice(&[look.canvas[0], look.canvas[1], look.canvas[2], 255]);
    }
    // The text plane.
    let mut plane: Vec<Shown<'_>> = vec![Shown { cell: None, background: None }; cols * rows];
    let grid = (cols, rows, look.canvas);
    put_row(&mut plane, grid, (0, 0, cols), preview.top_bar, true);
    let title_rows = (preview.metrics.title_height() / cell.1) as usize;
    for window in preview.windows {
        let (left, top) = ((window.rect.x / cell.0) as usize, (window.rect.y / cell.1) as usize);
        let (width, height) = ((window.rect.width / cell.0) as usize, (window.rect.height / cell.1) as usize);
        for row in top..(top + height).min(rows) {
            for column in left..(left + width).min(cols) {
                plane[row * cols + column] = Shown { cell: None, background: None };
            }
        }
        if let Content::Cells(lines) = window.content {
            for (index, line) in lines.iter().enumerate().take(height.saturating_sub(title_rows)) {
                put_row(&mut plane, grid, (top + title_rows + index, left, left + width), line, false);
            }
        }
    }
    // Images under the cells.
    pixels.copy_from_slice(preview.wallpaper.rgba());
    for window in preview.windows {
        if let Some((to, from)) = window.image.placement(window.rect, screen) {
            draw(&mut pixels, screen.0, &window.image.frame, from, to);
        }
        if let Some(strip) = window.strip
            && let Some(to) = clip(PixelRect::new(window.rect.x, window.rect.y, strip.width(), strip.height()), screen)
        {
            draw(&mut pixels, screen.0, strip, PixelRect::new(0, 0, to.width, to.height), to);
        }
    }
    // Set backgrounds.
    for (index, shown) in plane.iter().enumerate() {
        if let Some([r, g, b]) = shown.background {
            let (column, row) = ((index % cols) as u32, (index / cols) as u32);
            for y in row * cell.1..(row + 1) * cell.1 {
                let start = (y as usize * screen.0 as usize + (column * cell.0) as usize) * 4;
                for pixel in pixels[start..start + cell.0 as usize * 4].chunks_exact_mut(4) {
                    pixel[..3].copy_from_slice(&[r, g, b]);
                }
            }
        }
    }
    // Pictures, each where no higher window covers it, under its window's
    // rounded bottom corners.
    for (index, window) in preview.windows.iter().enumerate() {
        let Content::Picture(picture) = window.content else { continue };
        let title = preview.metrics.title_height();
        let area = PixelRect::new(window.rect.x, window.rect.y + title, window.rect.width, window.rect.height.saturating_sub(title));
        let above: Vec<PixelRect> = preview.windows[index + 1..].iter().map(|window| window.rect).collect();
        let shape = SourceRect { x: window.rect.x, y: window.rect.y, width: window.rect.width, height: window.rect.height };
        let corners = CornerMask { top_left: false, top_right: false, bottom_right: true, bottom_left: true, edges: Default::default() };
        for part in visible_parts(area, &above) {
            let Some(part) = clip(part, screen) else { continue };
            for y in part.y..part.y + part.height {
                for x in part.x..part.x + part.width {
                    let (sx, sy) = (x - area.x, y - area.y);
                    if sx >= picture.width() || sy >= picture.height() {
                        continue;
                    }
                    let at = ((sy * picture.width() + sx) * 4) as usize;
                    let mut pixel: [u8; 4] = picture.rgba()[at..at + 4].try_into().expect("four bytes");
                    pixel[3] = (u32::from(pixel[3]) * u32::from(rounded_coverage(shape, super::chrome::RADIUS, corners, x, y)) / 255) as u8;
                    let target = ((y * screen.0 + x) * 4) as usize;
                    blend_linear(&mut pixels[target..target + 4], &pixel);
                }
            }
        }
    }
    // Glass.
    let bar = preview.metrics.top_bar();
    draw(&mut pixels, screen.0, preview.top_bar_glass, PixelRect::new(0, 0, bar.width, bar.height), bar);
    let (dock, dock_rect) = preview.dock;
    if let Some(to) = clip(dock_rect, screen) {
        draw(&mut pixels, screen.0, dock, PixelRect::new(0, 0, to.width, to.height), to);
    }
    if let Some((sheet, rect)) = preview.sheet
        && let Some(to) = clip(rect, screen)
    {
        draw(&mut pixels, screen.0, sheet, PixelRect::new(0, 0, to.width, to.height), to);
    }
    // Chips: the graphics cells' pictures.
    for (index, shown) in plane.iter().enumerate() {
        let Some(Cell::Graphic(graphic)) = shown.cell else { continue };
        let Ok(raster) = graphic.raster(cell) else { continue };
        let (column, row) = ((index % cols) as u32, (index / cols) as u32);
        let Some(to) = clip(PixelRect::new(column * cell.0, row * cell.1, raster.width(), raster.height()), screen) else { continue };
        draw(&mut pixels, screen.0, &raster, PixelRect::new(0, 0, to.width, to.height), to);
    }
    // Text.
    let mut canvas = Canvas::from_rgba(screen.0, screen.1, pixels)?;
    let (size, text_top) = cell_font(cell.0, cell.1);
    let mut glyphs = GlyphCache::default();
    for (index, shown) in plane.iter().enumerate() {
        let Some(Cell::Text { grapheme, style, .. }) = shown.cell else { continue };
        if grapheme.trim().is_empty() {
            continue;
        }
        let (column, row) = ((index % cols) as u32, (index / cols) as u32);
        let [r, g, b] = style.fg;
        canvas.text_cached((column * cell.0) as i32, (row * cell.1 + text_top) as i32, grapheme, size, [r, g, b, 255], &mut glyphs);
    }
    let mut frame = canvas.into_frame();
    // Above the text.
    if let Some((snap, rect)) = preview.snap {
        if let Some(to) = clip(rect, screen) {
            draw(frame.pixels_mut(), screen.0, snap, PixelRect::new(0, 0, to.width, to.height), to);
        }
    }
    Ok(frame)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        canvas::IconFrame,
        cells::{CellStyle, GraphicCell, Limb, StripColors, TimelineStrip, TimelineTree, draw_sheet_line, level_height, over, sheet_knob_margin},
        cosmoja::{
            DOCK_ROWS, Glass,
            bar::{TopBarInput, colors as bar_colors, top_bar, top_bar_glass},
            chrome::{WindowChrome, snap_preview, title_strip, window_image},
            dock::{DockItem, DockKind, DockState, dock_image, dock_layout, letter_icon},
            glass::{Part, dock_sheet_glass, finish_sheet, sheet_glass},
            rounded_fill,
            wallpaper::{builtin, cover},
        },
        palette::Colors,
        status::{AgentState, AgentView, ConnectionView, PublishedView, TimelineIndicator},
    };
    use std::time::Instant;

    fn pixel(frame: &PixelFrame, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * frame.width() + x) * 4) as usize;
        frame.rgba()[at..at + 4].try_into().unwrap()
    }

    /// A light theme: what a terminal with a white background reports.
    pub(crate) fn light_colors() -> Colors {
        let mut palette = Colors::DEFAULT.palette;
        palette[1] = [192, 28, 40];
        palette[3] = [176, 120, 0];
        palette[4] = [30, 100, 200];
        palette[8] = [140, 140, 140];
        Colors::from_terminal([30, 30, 34], [250, 250, 250], palette)
    }

    /// A dark theme with the terminal's own palette.
    pub(crate) fn dark_colors() -> Colors {
        let mut palette = Colors::DEFAULT.palette;
        palette[1] = [237, 106, 94];
        palette[3] = [245, 191, 79];
        palette[4] = [90, 160, 255];
        palette[8] = [90, 90, 98];
        Colors::from_terminal([228, 228, 232], [24, 24, 28], palette)
    }

    /// A terminal's rows: a prompt, a command and some output, with one
    /// highlighted line on a set background.
    fn terminal_lines(lines: &[(&str, [u8; 3])], look: &Look, highlight: Option<usize>) -> Vec<CellRow> {
        lines
            .iter()
            .enumerate()
            .map(|(index, (text, fg))| {
                let mut row = CellRow::default();
                let bg = if highlight == Some(index) { crate::cells::over([look.accent[0], look.accent[1], look.accent[2], 60], look.canvas) } else { look.canvas };
                row.spaces(1, CellStyle::plain(*fg, look.canvas));
                row.text(text, CellStyle::plain(*fg, bg), 200);
                row
            })
            .collect()
    }

    /// A browser page: a header band, a title block and paragraphs.
    fn page(width: u32, height: u32, dark: bool) -> PixelFrame {
        let mut canvas = Canvas::new(width.max(1), height.max(1)).unwrap();
        let (bg, band, ink, accent) = if dark {
            ([30, 32, 38, 255], [44, 47, 56, 255], [150, 154, 166, 255], [120, 150, 255, 255])
        } else {
            ([255, 255, 255, 255], [243, 244, 247, 255], [170, 174, 184, 255], [60, 100, 220, 255])
        };
        canvas.fill(PixelRect::new(0, 0, width, height), bg);
        canvas.fill(PixelRect::new(0, 0, width, height / 9), band);
        canvas.fill(PixelRect::new(width / 12, height / 5, width / 2, height / 16), accent);
        let mut y = height / 5 + height / 10;
        while y + 8 < height * 9 / 10 {
            let line = if (y / 8) % 5 == 4 { width / 3 } else { width * 3 / 4 };
            canvas.fill(PixelRect::new(width / 12, y, line, (height / 120).max(3)), ink);
            y += (height / 40).max(8);
        }
        canvas.into_frame()
    }

    pub(crate) struct Sample {
        pub frame: PixelFrame,
        pub costs: Vec<(&'static str, f64)>,
    }

    /// What a sample shows besides its windows.
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct Options {
        pub glass: Glass,
        /// The pointer on the dock: the dock raised and the timeline's
        /// sheet up over it, instead of a window being dragged.
        pub sheet: bool,
        /// A branch surface over the desktop instead of the snap zone.
        pub branch: BranchSurface,
    }

    /// The branch surfaces a sample can show, as the guest draws them on
    /// SSH under Cosmoja.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(crate) enum BranchSurface {
        #[default]
        None,
        /// "Go back to 14:02?", the native dialog centred on the screen.
        Confirm,
        /// "Branching…", the notice pill under the top bar.
        Notice,
    }

    /// The Cosmoja strip palette as the guest computes it (CONTRACT item
    /// 3): line the text at 38 % over the dock's paper, branches at 45 %,
    /// the watched stretch the accent, snapshots the text, the playhead
    /// white on dark and the text on light, gaps the text at 22 %.
    pub(crate) fn cosmoja_strip_colors(look: &Look) -> StripColors {
        let paper = look.paper_for(Part::Dock);
        let [r, g, b] = look.text;
        let at = |alpha: u8| over([r, g, b, alpha], paper);
        StripColors { line: at(97), branch: at(115), played: look.accent, snapshot: look.text, playhead: if look.dark { [255; 3] } else { look.text }, gap: at(56) }
    }

    /// The timeline's line for a sample `columns` wide: two recordings
    /// with a gap, two snapshots, watched to the end, or while `watching`
    /// to the playhead at 62 %.
    pub(crate) fn sample_strip(colors: StripColors, columns: u16, watching: bool) -> TimelineStrip {
        let at = |share: u32| (u32::from(columns) * 8 * share / 100) as u16;
        let (played, head) = if watching { (at(62), Some(at(62))) } else { (at(100), None) };
        TimelineStrip { pieces: vec![(0, at(38)), (at(44), at(100))], played, dots: vec![at(18), at(71)], head, colors }
    }

    /// A sample desktop: three windows (hermes chat focused, Claude Code
    /// beside it and a browser below), the top bar, the dock with the
    /// timeline's line, and a snap zone on the right half or the timeline's
    /// sheet over the raised dock.
    pub(crate) fn sample(colors: &Colors, screen: (u32, u32), cell: (u32, u32), picture: Option<&PixelFrame>, options: Options) -> Sample {
        let metrics = Metrics::new(screen, cell);
        let look = Look::new(colors).with_glass(options.glass);
        let mut costs = Vec::new();
        let mut timed = |name: &'static str, start: Instant| costs.push((name, start.elapsed().as_secs_f64() * 1000.0));
        let start = Instant::now();
        let builtin_picture = builtin(look.dark);
        let wallpaper = cover(picture.unwrap_or(&builtin_picture), screen.0, screen.1).unwrap();
        timed("wallpaper cover", start);
        let start = Instant::now();
        let glass = top_bar_glass(&wallpaper, &metrics, &look).unwrap();
        timed("top bar glass", start);
        let bar_colors = bar_colors(colors);
        let bar = top_bar(
            &TopBarInput {
                cols: metrics.cols() as u16,
                menu: "Zydra",
                app: Some("Hermes Agent"),
                agent: Some(AgentView { tile: None, state: AgentState::Working, text: "reading the repo", progress: None }),
                published: Some(PublishedView { count: 2, public: 0, side_vms: 0 }),
                timeline: Some(TimelineIndicator::Recording),
                connection: Some(ConnectionView { rtt_ms: 38, bars: 4, slow: false }),
                update_waiting: false,
                notice: None,
                clock: "21:40",
            },
            &bar_colors,
        );
        // The web's marks in the ink, rasterised at the dock's icon size
        // (`COSMOJA_ICON_DIR/<mark>-<dark|light>-<side>.rgba`), as the
        // compositor draws them; coloured letters without them.
        let side = |raised| dock_layout(&metrics, 7, raised).icons[0].width;
        let icon_side = side(options.sheet);
        let scheme = if look.dark { "dark" } else { "light" };
        let marks: Vec<IconFrame> = ["terminal", "files", "firefox", "claude", "agent", "settings", "launcher"]
            .iter()
            .zip(["Terminal", "Files", "Firefox", "Claude Code", "Hermes Agent", "Settings", "Applications"])
            .map(|(mark, label)| {
                std::env::var("COSMOJA_ICON_DIR")
                    .ok()
                    .and_then(|dir| std::fs::read(std::path::Path::new(&dir).join(format!("{mark}-{scheme}-{icon_side}.rgba"))).ok())
                    .and_then(|rgba| IconFrame::new(icon_side, icon_side, rgba).ok())
                    .unwrap_or_else(|| letter_icon(label, icon_side).unwrap())
            })
            .collect();
        let icons = &marks;
        let item = |kind, label, icon, running, focused| DockItem { kind, label, icon: Some(icon), running, focused, minimised: false };
        // A group (Claude Code's two windows), the focused window, a
        // minimised one and the "+n more" slot, as the 1.4.1 dock has them.
        let dock_items = [
            item(DockKind::Pinned, "Terminal", &icons[0], false, false),
            item(DockKind::Pinned, "Files", &icons[1], false, false),
            item(DockKind::Window, "Firefox", &icons[2], true, false),
            item(DockKind::Group, "Claude Code", &icons[3], true, false),
            item(DockKind::Window, "Hermes Agent", &icons[4], true, true),
            DockItem { minimised: true, ..item(DockKind::Window, "Settings", &icons[5], true, false) },
            DockItem { kind: DockKind::More, label: "+4 more", icon: None, running: false, focused: false, minimised: false },
            item(DockKind::Launcher, "Applications", &icons[6], false, false),
        ];
        let start = Instant::now();
        let resting = dock_layout(&metrics, dock_items.len(), false);
        let columns = (resting.shelf.width / cell.0) as u16;
        // With the sheet up the sample is watching: the playhead's knob.
        let strip = sample_strip(cosmoja_strip_colors(&look), columns, options.sheet);
        let state = DockState { hover: (!options.sheet).then_some(1), raised: options.sheet, timeline: Some((&strip, columns)) };
        let (dock, layout) = dock_image(&wallpaper, &metrics, &dock_items, &state, &look).unwrap();
        timed("dock", start);
        let area = metrics.work_area();
        let gap = cell.0;
        let snap_cols = |px: u32| px / cell.0 * cell.0;
        let snap_rows = |px: u32| px / cell.1 * cell.1;
        let half = snap_cols(area.width / 2);
        let hermes = PixelRect::new(gap, area.y + cell.1, snap_cols(half - gap * 2), snap_rows(area.height * 5 / 8));
        let claude = PixelRect::new(half + gap, area.y + cell.1 * 2, snap_cols(half - gap * 2), snap_rows(area.height * 3 / 8));
        let browser = PixelRect::new(snap_cols(area.width / 5), snap_rows(area.y + area.height / 2), snap_cols(area.width * 11 / 20), snap_rows(area.height * 9 / 20));
        // No title icon: the guest sends none over SSH yet. No hover: the
        // buttons show as plain lights.
        let chrome = |size: (u32, u32), title, focused| WindowChrome { size, title_height: cell.1, cell_width: cell.0, title, icon: None, focused, hovered: None, shadow: true, ask: false };
        let start = Instant::now();
        let images = [
            window_image(&chrome((browser.width, browser.height), "Zydra · Run your agent", false), &look).unwrap(),
            window_image(&chrome((claude.width, claude.height), "claude", false), &look).unwrap(),
            window_image(&chrome((hermes.width, hermes.height), "hermes chat", true), &look).unwrap(),
        ];
        timed("three window images", start);
        let fg = look.text;
        let green = [110, 200, 120];
        let hermes_lines = terminal_lines(
            &[
                ("~ $ hermes chat", fg),
                ("", fg),
                ("Hermes Agent 0.9  ·  model: claude-sonnet", look.muted),
                ("", fg),
                ("> Summarise what changed in the repo today", look.accent),
                ("", fg),
                ("Reading 14 files...", look.muted),
                ("✓ backend/src/compositor: 3 files changed", green),
                ("✓ frontend/src/app: 2 files changed", green),
                ("", fg),
                ("The compositor now draws Cosmoja's title bars,", fg),
                ("dock and top bar; the web app follows next.", fg),
            ],
            &look,
            Some(4),
        );
        let claude_lines = terminal_lines(
            &[("~/project $ claude", fg), ("", fg), ("╭───────────────────────────────╮", look.muted), ("│ ✻ Welcome to Claude Code!     │", fg), ("╰───────────────────────────────╯", look.muted), ("", fg), ("> fix the failing test", fg)],
            &look,
            None,
        );
        let picture = page(browser.width, browser.height - cell.1, look.dark);
        // Frosted title strips, drawn from the wallpaper where each window
        // stands.
        let start = Instant::now();
        let strips: Vec<Option<PixelFrame>> = [(browser, "Zydra · Run your agent", false), (claude, "claude", false), (hermes, "hermes chat", true)]
            .into_iter()
            .map(|(rect, title, focused)| {
                (look.glass == Glass::Frosted)
                    .then(|| title_strip(&wallpaper, rect, &chrome((rect.width, rect.height), title, focused), &look).unwrap())
                    .flatten()
            })
            .collect();
        timed("three frosted title strips", start);
        let windows = [
            PreviewWindow { rect: browser, image: &images[0], content: Content::Picture(&picture), strip: strips[0].as_ref() },
            PreviewWindow { rect: claude, image: &images[1], content: Content::Cells(&claude_lines), strip: strips[1].as_ref() },
            PreviewWindow { rect: hermes, image: &images[2], content: Content::Cells(&hermes_lines), strip: strips[2].as_ref() },
        ];
        let snap_rect = PixelRect::new(half + cell.0, area.y + area.height / 2 + cell.1, half - cell.0 * 2, area.height / 2 - cell.1 * 2);
        let start = Instant::now();
        let snap = snap_preview(snap_rect.width, snap_rect.height, None, &look).unwrap();
        timed("snap preview", start);
        let start = Instant::now();
        // The sheet's place takes the native dialog, which is drawn on the
        // same surface.
        let sheet = match options.branch {
            BranchSurface::Confirm => Some(sample_confirm(&wallpaper, &metrics, &look)),
            _ => options.sheet.then(|| sample_sheet(&wallpaper, &metrics, &look)),
        };
        timed("timeline sheet glass", start);
        let start = Instant::now();
        let frame = compose(&Preview {
            metrics,
            look: &look,
            wallpaper: &wallpaper,
            top_bar_glass: &glass,
            top_bar: &bar.row,
            dock: (&dock, layout.image),
            windows: &windows,
            sheet: sheet.as_ref().map(|(frame, rect)| (frame, *rect)),
            snap: (!options.sheet && options.branch == BranchSurface::None).then_some((&snap, snap_rect)),
        })
        .unwrap();
        let frame = if options.branch == BranchSurface::Notice { with_notice_pill(frame, &metrics, &look, "Branching\u{2026}") } else { frame };
        timed("whole-picture composition (tests only)", start);
        assert_eq!(metrics.dock_band().height, DOCK_ROWS * cell.1);
        Sample { frame, costs }
    }

    /// The guest's symbols (backend ui/panel.rs `Symbol::distance`, on its
    /// 48-unit grid, stroked 4.5 units), for drawing them as the guest's
    /// pixel icons do.
    #[derive(Clone, Copy)]
    enum Mark {
        Play,
        Previous,
        Next,
        Branch,
    }

    impl Mark {
        fn distance(self, p: (f32, f32)) -> f32 {
            let length = |a: (f32, f32), b: (f32, f32)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
            let segment = |a: (f32, f32), b: (f32, f32)| {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy).max(f32::EPSILON)).clamp(0.0, 1.0);
                length(p, (a.0 + t * dx, a.1 + t * dy))
            };
            let segments = |list: &[((f32, f32), (f32, f32))]| list.iter().map(|&(a, b)| segment(a, b)).fold(f32::MAX, f32::min);
            let ring = |centre: (f32, f32), radius: f32| (length(p, centre) - radius).abs();
            match self {
                Self::Play => {
                    let [a, b, c] = [(17.0, 13.0), (17.0, 35.0), (35.0, 24.0)];
                    let side = |a: (f32, f32), b: (f32, f32)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
                    let signs = [side(a, b), side(b, c), side(c, a)];
                    if signs.iter().all(|s| *s >= 0.0) || signs.iter().all(|s| *s <= 0.0) { 0.0 } else { segments(&[(a, b), (b, c), (c, a)]) }
                }
                Self::Previous => segments(&[((13.0, 13.0), (13.0, 35.0)), ((33.0, 13.0), (22.0, 24.0)), ((22.0, 24.0), (33.0, 35.0))]),
                Self::Next => segments(&[((35.0, 13.0), (35.0, 35.0)), ((15.0, 13.0), (26.0, 24.0)), ((26.0, 24.0), (15.0, 35.0))]),
                Self::Branch => {
                    let at = |t: f32| {
                        let (a, c, b) = ((33.0, 18.0), (33.0, 31.0), (16.0, 31.0));
                        let u = 1.0 - t;
                        (u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1)
                    };
                    let curve = (0..8).map(|step| segment(at(step as f32 / 8.0), at((step + 1) as f32 / 8.0))).fold(f32::MAX, f32::min);
                    ring((16.0, 11.0), 4.0).min(ring((16.0, 37.0), 4.0)).min(ring((33.0, 13.0), 4.0)).min(segment((16.0, 15.0), (16.0, 33.0))).min(curve)
                }
            }
        }

        /// The icon over two cells from column `col` of row `row`: a square
        /// as tall as the row, centred in the two columns.
        fn draw(self, canvas: &mut Canvas, (cw, ch): (u32, u32), col: u32, row: u32, color: [u8; 3]) {
            let side = ch.min(cw * 2) as f32;
            let (x, y) = ((col * cw) as f32 + (cw as f32 * 2.0 - side) / 2.0, (row * ch) as f32 + (ch as f32 - side) / 2.0);
            let scale = side / 48.0;
            crate::cells::shade(canvas, (x, y, x + side, y + side), |px, py| (self.distance(((px - x) / scale, (py - y) / scale)) <= 2.25).then_some(color));
        }
    }

    /// The timeline's sheet as the guest lays it out over the dock
    /// (`Geometry::compact` in backend ui/timeline_panel.rs, five rows
    /// without the mouse-first footer as in production), watching the
    /// branch from 14:02 after a go-back: the clock and " · from 14:02", the
    /// transport on quiet pills with the guest's icons, "Go back here" on
    /// the accent and Live (the way back has no room at 72 columns while
    /// watching), two rows of branches with the knob, and the line along
    /// row 4's top edge with dots for snapshots, in the dock's paper and
    /// finished as the native menus' surface.
    fn sample_sheet(wallpaper: &PixelFrame, metrics: &Metrics, look: &Look) -> (PixelFrame, PixelRect) {
        let (cols, rows) = (metrics.cols(), metrics.rows());
        let width = 72.min(cols - 2);
        let height = 5;
        let rect = metrics.cells(((cols - width) / 2) as i32, (rows - DOCK_ROWS - 1 - height) as i32, width, height);
        let (spec, base) = dock_sheet_glass(wallpaper, rect, look, metrics.cell.1).unwrap();
        let cell = metrics.cell;
        let (cw, ch) = cell;
        let colors = cosmoja_strip_colors(look);
        let frame = finish_sheet(base, &spec, wallpaper, look, cell, |canvas| {
            let (size, top) = cell_font(cw, ch);
            let [r, g, b] = look.text;
            let text = |canvas: &mut Canvas, col: u32, row: u32, words: &str, color: [u8; 3]| {
                canvas.text_sized((col * cw) as i32, (row * ch + top) as i32, words, size, [color[0], color[1], color[2], 255]);
            };
            // A full pill over the span's cells, as the guest's fills are.
            let pill = |canvas: &mut Canvas, from: u32, to: u32, color: [u8; 4]| {
                rounded_fill(canvas, PixelRect::new(from * cw, ch, (to - from) * cw, ch), u32::MAX, color);
            };
            let ink = |alpha: u8| [r, g, b, alpha];
            let [ar, ag, ab] = look.accent;
            // Row 1, the toolbar.
            text(canvas, 3, 1, "14:03:12", look.text);
            text(canvas, 11, 1, " \u{B7} from 14:02", look.muted);
            let mid = width / 2;
            let (previous, play, next) = ((mid - 6, mid - 3), (mid - 2, mid + 3), (mid + 4, mid + 7));
            for span in [previous, play, next] {
                pill(canvas, span.0, span.1, ink(18));
            }
            let centred = |(from, to): (u32, u32)| from + (to - from - 2) / 2;
            Mark::Previous.draw(canvas, cell, centred(previous), 1, look.text);
            Mark::Play.draw(canvas, cell, centred(play), 1, look.text);
            Mark::Next.draw(canvas, cell, centred(next), 1, look.text);
            let live = (width - 11, width - 3);
            pill(canvas, live.0, live.1, ink(18));
            text(canvas, live.0 + 1, 1, "\u{25CF}", look.muted);
            text(canvas, live.0 + 3, 1, "Live", look.text);
            let go_back = (live.0 - 2 - 14, live.0 - 2);
            pill(canvas, go_back.0, go_back.1, [ar, ag, ab, 255]);
            text(canvas, go_back.0 + 1, 1, "Go back here", crate::palette::text_on(look.accent, look.text));
            // Rows 2 and 3, the branches; the line along row 4's top edge.
            let line_cols = (width - 2) as u16;
            let at = |share: u32| (u32::from(line_cols) * 8 * share / 100) as u16;
            let limb = |x: u32, to: u16, bend: u32, end: u32, dots: Vec<u16>| Limb { x: at(x), from: 0, to, bend: at(bend), end: at(end), pieces: vec![(at(x), at(end))], dots, played: at(x), head: None, lit: false };
            let watched = Limb { played: at(70), head: Some(at(70)), ..limb(57, 8, 61, 76, Vec::new()) };
            let tree = std::sync::Arc::new(TimelineTree { columns: line_cols, rows: 2, level: 0, limbs: vec![limb(22, 24, 26, 43, vec![at(36)]), limb(50, 24, 54, 65, vec![at(58)]), watched], colors });
            for (tree_row, sheet_row) in [(1_u16, 2_u32), (0, 3)] {
                let drawn = GraphicCell::timeline_tree(tree.clone(), tree_row, CellStyle::plain(look.text, look.paper())).raster(cell).unwrap();
                blit(canvas, &drawn, cw, sheet_row * ch);
            }
            let strip = TimelineStrip { played: at(57), ..sample_strip(colors, line_cols, false) };
            let thick = level_height(0, ch);
            let margin = sheet_knob_margin(ch, thick);
            let mut line = Canvas::new(u32::from(line_cols) * cw, thick + 2 * margin).unwrap();
            draw_sheet_line(&mut line, cell, margin, &strip);
            blit(canvas, &line.into_frame(), cw, 4 * ch - thick - margin);
        })
        .unwrap();
        (frame, rect)
    }

    /// "Go back to 14:02?" as the guest lays out its native dialog under
    /// Cosmoja (backend ui/widgets.rs `Dialog::layout_in`), on the native
    /// menus' surface as SSH draws it (`OverlayCacheKind::Native`): the
    /// title, the body, and Keep watching and the focused Go back as pills
    /// ending four columns in from the right, with no keycaps. The backdrop
    /// is the wallpaper (the compositor's is the desktop under the dialog).
    fn sample_confirm(wallpaper: &PixelFrame, metrics: &Metrics, look: &Look) -> (PixelFrame, PixelRect) {
        const TITLE: &str = "Go back to 14:02?";
        const BODY: &str = "The VM restarts at 14:02:40 on a new branch. Nothing is lost.";
        let (cols, rows) = (metrics.cols(), metrics.rows());
        let width = (BODY.chars().count() as u32 + 8).max(44).min(cols / 2);
        let height = 8;
        let rect = metrics.cells(((cols - width) / 2) as i32, ((rows - height) / 2) as i32, width, height);
        let (spec, base) = sheet_glass(wallpaper, rect, look, metrics.cell.1).unwrap();
        let (cw, ch) = metrics.cell;
        let frame = finish_sheet(base, &spec, wallpaper, look, metrics.cell, |canvas| {
            let (size, top) = cell_font(cw, ch);
            let text = |canvas: &mut Canvas, col: u32, row: u32, words: &str, color: [u8; 3]| {
                canvas.text_sized((col * cw) as i32, (row * ch + top) as i32, words, size, [color[0], color[1], color[2], 255]);
            };
            text(canvas, 4, 1, TITLE, look.text);
            text(canvas, 4, 3, BODY, look.text);
            let (keep, go) = (" Keep watching ", " Go back ");
            let go_at = width - 4 - go.len() as u32;
            let keep_at = go_at - 1 - keep.len() as u32;
            let [r, g, b] = look.text;
            rounded_fill(canvas, PixelRect::new(keep_at * cw, 6 * ch, keep.len() as u32 * cw, ch), u32::MAX, [r, g, b, 18]);
            text(canvas, keep_at, 6, keep, look.text);
            let [ar, ag, ab] = look.accent;
            rounded_fill(canvas, PixelRect::new(go_at * cw, 6 * ch, go.len() as u32 * cw, ch), u32::MAX, [ar, ag, ab, 255]);
            text(canvas, go_at, 6, go, crate::palette::text_on(look.accent, look.text));
        })
        .unwrap();
        (frame, rect)
    }

    /// `frame` with the notice pill of a branch on its way as the
    /// compositor draws it under Cosmoja (backend compositor/playback.rs
    /// `notice_pill`): centred on row 1 under the top bar, the native
    /// menus' surface as a full pill, the branch icon in the accent, then
    /// `words`.
    fn with_notice_pill(frame: PixelFrame, metrics: &Metrics, look: &Look, words: &str) -> PixelFrame {
        let (cw, ch) = metrics.cell;
        let columns = 1 + 2 + 1 + words.chars().count() as u32 + 2;
        let left = (metrics.cols() - columns) / 2;
        let mut canvas = crate::cosmoja::glass::crop(&frame, PixelRect::new(0, 0, frame.width(), frame.height())).unwrap();
        let mut pill = Canvas::new(columns * cw, ch).unwrap();
        crate::cosmoja::glass::menu_pill(&mut pill, PixelRect::new(0, 0, columns * cw, ch), look);
        Mark::Branch.draw(&mut pill, metrics.cell, 1, 0, look.accent);
        let (size, top) = cell_font(cw, ch);
        pill.text_sized((4 * cw) as i32, top as i32, words, size, [look.text[0], look.text[1], look.text[2], 255]);
        blit(&mut canvas, &pill.into_frame(), left * cw, ch);
        canvas.into_frame()
    }

    /// `frame` blended onto `canvas` at `(x, y)`.
    fn blit(canvas: &mut Canvas, frame: &PixelFrame, x: u32, y: u32) {
        for (index, pixel) in frame.rgba().chunks_exact(4).enumerate() {
            let (dx, dy) = ((index as u32) % frame.width(), (index as u32) / frame.width());
            canvas.blend((x + dx) as i32, (y + dy) as i32, [pixel[0], pixel[1], pixel[2], pixel[3]]);
        }
    }

    #[test]
    fn sample_desktop_stacks_like_kitty() {
        let colors = dark_colors();
        let look = Look::new(&colors);
        let cell = (9, 20);
        let frame = sample(&colors, (1440, 900), cell, None, Options::default()).frame;
        assert_eq!((frame.width(), frame.height()), (1440, 900));
        assert!(frame.rgba().chunks_exact(4).all(|pixel| pixel[3] == 255));
        // Inside the focused terminal, away from text: the body colour.
        let area = Metrics::new((1440, 900), cell).work_area();
        let body = pixel(&frame, 9 * 2 + 400, area.y + 20 + 20 * 14 + 10);
        assert_eq!(&body[..3], &look.canvas);
        // The highlighted line's set background shows over the body.
        let line_y = area.y + 20 + 20 + 20 * 4 + 10;
        let highlighted = pixel(&frame, 9 * 2 + 9 * 40, line_y);
        assert_ne!(&highlighted[..3], &look.canvas, "a set background is not hidden by the window image");
        // The wallpaper shows between windows at the left edge, down low.
        let wall = pixel(&frame, 4, area.y + area.height - 4);
        assert_ne!(&wall[..3], &look.canvas);
    }

    /// A frame's size as a PNG: about what Kitty's wire carries for it.
    fn png_bytes(frame: &PixelFrame) -> usize {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, frame.width(), frame.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(frame.rgba()).unwrap();
        bytes.len()
    }

    /// What drawing costs at 3840 x 2160 with 19 x 40 px cells, Cosmoja
    /// against today's tiler chrome for the same three windows:
    /// `cargo test -p zydra-desktop-paint --release frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints timings"]
    fn frame_cost_4k() {
        use crate::{
            chrome::{ChromeLook, Emphasis, chrome_border, chrome_geometry, chrome_image},
            frame::AppSize,
            layout::Rect,
            status::status_strip,
        };
        let (screen, cell) = ((3840, 2160), (19, 40));
        let colors = dark_colors();
        let metrics = Metrics::new(screen, cell);
        let ms = |start: Instant| start.elapsed().as_secs_f64() * 1000.0;
        let rects = [(2, 2, 96, 30), (100, 3, 98, 20), (40, 26, 110, 22)];
        // Today: each tile's chrome image and the status bar's strip.
        let base = Look::new(&colors);
        let area = AppSize { cols: metrics.cols() as u16, rows: metrics.rows() as u16, pixel_width: screen.0 as u16, pixel_height: screen.1 as u16 };
        let start = Instant::now();
        let mut today_bytes = 0;
        for (index, &(left, top, width, height)) in rects.iter().enumerate() {
            let geometry = chrome_geometry(Rect::new(left, top, width, height), area);
            let emphasis = if index == 2 { Emphasis::Focused } else { Emphasis::Plain };
            let chrome_look = ChromeLook { border: chrome_border(&colors, emphasis), separator: None, canvas: base.canvas, accent: base.accent };
            let (frame, _) = chrome_image(&geometry, chrome_look, CornerMask::ALL, "hermes chat", None).unwrap();
            today_bytes += png_bytes(&frame);
        }
        let strip = status_strip(base.canvas, screen.0, cell.1, &[]).unwrap();
        let today_ms = ms(start);
        today_bytes += png_bytes(&strip);
        println!("4K frame cost, 3840x2160, cells 19x40, three windows:");
        println!("  today's tiler chrome (3 tile images + status strip): {today_ms:.1} ms, {} KiB as PNG", today_bytes / 1024);
        // Cosmoja: the static parts, drawn once per wallpaper, size, theme,
        // glass and items; each window's image, drawn once per size, title,
        // focus and hover; under Frosted each title strip once per place.
        let picture = builtin(true);
        let start = Instant::now();
        let wallpaper = cover(&picture, screen.0, screen.1).unwrap();
        println!("  cosmoja wallpaper cover (once per picture and size): {:.1} ms, {} KiB as PNG", ms(start), png_bytes(&wallpaper) / 1024);
        let icons: Vec<IconFrame> = ["Terminal", "Firefox", "Hermes", "Claude"].iter().map(|label| letter_icon(label, cell.1 * 2)).collect::<Result<_>>().unwrap();
        let items: Vec<DockItem<'_>> = icons.iter().map(|icon| DockItem { kind: DockKind::Pinned, label: "app", icon: Some(icon), running: true, focused: false, minimised: false }).collect();
        let columns = (dock_layout(&metrics, items.len(), false).shelf.width / cell.0) as u16;
        let line = sample_strip(cosmoja_strip_colors(&base), columns, false);
        for glass in [Glass::Clear, Glass::Frosted, Glass::Solid] {
            let look = base.with_glass(glass);
            let start = Instant::now();
            let bar = top_bar_glass(&wallpaper, &metrics, &look).unwrap();
            let bar_ms = ms(start);
            let start = Instant::now();
            let (dock, _) = dock_image(&wallpaper, &metrics, &items, &DockState { hover: None, raised: false, timeline: Some((&line, columns)) }, &look).unwrap();
            let dock_ms = ms(start);
            let start = Instant::now();
            let (raised, _) = dock_image(&wallpaper, &metrics, &items, &DockState { hover: Some(1), raised: true, timeline: Some((&line, columns)) }, &look).unwrap();
            let raised_ms = ms(start);
            let start = Instant::now();
            let mut window_bytes = 0;
            let mut strip_bytes = 0;
            let mut strip_ms = 0.0;
            for (index, &(left, top, width, height)) in rects.iter().enumerate() {
                let chrome = WindowChrome { size: (u32::from(width) * cell.0, u32::from(height) * cell.1), title_height: cell.1, cell_width: cell.0, title: "hermes chat", icon: Some(&icons[2]), focused: index == 2, hovered: None, shadow: true, ask: false };
                window_bytes += png_bytes(&window_image(&chrome, &look).unwrap().frame);
                if glass == Glass::Frosted {
                    let strip_start = Instant::now();
                    let strip = title_strip(&wallpaper, metrics.cells(left as i32, top as i32, u32::from(width), u32::from(height)), &chrome, &look).unwrap().unwrap();
                    strip_ms += ms(strip_start);
                    strip_bytes += png_bytes(&strip);
                }
            }
            let windows_ms = ms(start) - strip_ms;
            println!("  {glass:?}:");
            println!("    top bar glass (once per wallpaper, size, theme, glass): {bar_ms:.1} ms, {} KiB", png_bytes(&bar) / 1024);
            println!("    dock (per item, hover or line change): {dock_ms:.1} ms, {} KiB; raised with the sheet up: {raised_ms:.1} ms, {} KiB", png_bytes(&dock) / 1024, png_bytes(&raised) / 1024);
            println!("    3 window images (per size, title, focus, hover): {windows_ms:.1} ms, {} KiB", window_bytes / 1024);
            if glass == Glass::Frosted {
                println!("    3 frosted title strips (per place, sent at drag end): {strip_ms:.1} ms, {} KiB", strip_bytes / 1024);
            }
        }
        // A move: the moved window's placement, nothing redrawn.
        let chrome = WindowChrome { size: (110 * cell.0, 22 * cell.1), title_height: cell.1, cell_width: cell.0, title: "hermes chat", icon: Some(&icons[2]), focused: true, hovered: None, shadow: true, ask: false };
        let image = window_image(&chrome, &base).unwrap();
        let start = Instant::now();
        let placement = image.placement(metrics.cells(41, 26, 110, 22), screen);
        println!("  window move (any glass): {:.3} ms, 0 bytes of pixels (one placement; Frosted resends its strip once at drag end)", ms(start));
        assert!(placement.is_some());
    }

    fn write_png(path: &std::path::Path, frame: &PixelFrame) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), frame.width(), frame.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(frame.rgba()).unwrap();
    }

    /// Writes the evidence renders to `COSMOJA_RENDER_DIR`, each look dark
    /// and light with a window being dragged, and the dock raised with the
    /// timeline's sheet, and prints the contrast numbers over the picture:
    /// `cargo test -p zydra-desktop-paint render_samples -- --ignored --nocapture`.
    #[test]
    #[ignore = "writes PNG renders for review"]
    fn render_samples() {
        use crate::cosmoja::{
            dock::shelf_glass,
            glass::{ANY_BACKDROP, Part, TEXT_CONTRAST, extremes, legible_over, readable_tint, tint_over, worst_contrast},
        };
        let dir = std::path::PathBuf::from(std::env::var("COSMOJA_RENDER_DIR").expect("COSMOJA_RENDER_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, colors) in [("dark", dark_colors()), ("light", light_colors())] {
            // The jacaranda picture as raw RGBA
            // (`magick jacaranda-dark.jpg -depth 8 rgba:jacaranda-dark.rgba`),
            // its size in COSMOJA_WALLPAPER_SIZE as `WIDTHxHEIGHT`.
            let picture = std::env::var("COSMOJA_WALLPAPER_DIR").ok().map(|dir| {
                let size = std::env::var("COSMOJA_WALLPAPER_SIZE").expect("COSMOJA_WALLPAPER_SIZE, e.g. 3000x1687");
                let (width, height) = size.split_once('x').expect("WIDTHxHEIGHT");
                let (width, height) = (width.parse().expect("a width"), height.parse().expect("a height"));
                let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("jacaranda-{name}.rgba"))).unwrap();
                PixelFrame::new(width, height, bytes.into()).unwrap()
            });
            for glass in [Glass::Clear, Glass::Frosted, Glass::Solid] {
                let look_name = format!("{glass:?}").to_lowercase();
                for (screen, cell) in [((1440, 900), (9, 20)), ((2560, 1440), (16, 36))] {
                    for (state, sheet, branch) in [("drag", false, BranchSurface::None), ("dock-hover-sheet", true, BranchSurface::None), ("confirm", false, BranchSurface::Confirm), ("notice", false, BranchSurface::Notice)] {
                        let sample = sample(&colors, screen, cell, picture.as_ref(), Options { glass, sheet, branch });
                        let path = dir.join(format!("cosmoja-{look_name}-{name}-{state}-{}x{}.png", screen.0, screen.1));
                        write_png(&path, &sample.frame);
                        println!("{}", path.display());
                        for (part, ms) in &sample.costs {
                            println!("  {part}: {ms:.1} ms");
                        }
                    }
                }
                // Contrast over the whole picture: the top bar's and the
                // dock's glass laid over every band of it, the title bars
                // over black and white (they may stand on any window).
                let metrics = Metrics::new((1440, 900), (9, 20));
                let look = Look::new(&colors).with_glass(glass);
                let builtin_picture = builtin(look.dark);
                let wallpaper = cover(picture.as_ref().unwrap_or(&builtin_picture), 1440, 900).unwrap();
                let (mut bar_worst, mut dock_worst) = (f32::MAX, f32::MAX);
                for y in (0..900 - 40).step_by(20) {
                    for x in (0..1440 - 480).step_by(160) {
                        let shelf = shelf_glass(&wallpaper, PixelRect::new(x, y, 480, 40), &metrics, &look).unwrap();
                        dock_worst = dock_worst.min(worst_contrast(look.text, extremes(&shelf.to_straight())));
                    }
                    // The top bar's glass as if the picture's row `y` were
                    // the screen's top.
                    let shifted = crate::cosmoja::glass::crop(&wallpaper, PixelRect::new(0, y, 1440, 900 - y)).unwrap().into_frame();
                    let frame = top_bar_glass(&shifted, &Metrics::new((1440, 900 - y), (9, 20)), &look).unwrap();
                    bar_worst = bar_worst.min(worst_contrast(look.text, extremes(&frame.rgba()[..1440 * 19 * 4])));
                }
                let alpha = readable_tint(look.paper(), glass.tint(Part::Title), ANY_BACKDROP, look.ink());
                let range = tint_over(look.paper(), alpha, ANY_BACKDROP);
                let title = legible_over(look.text, look.ink(), range);
                let title_worst = if glass == Glass::Solid { worst_contrast(look.text, (look.title_focused, look.title_focused)) } else { worst_contrast(title, range) };
                println!("  {look_name} {name}: see-through title bars at {:.0} %", f32::from(alpha) * 100.0 / 255.0);
                println!("contrast {look_name} {name}: top bar text {bar_worst:.2}, title text {title_worst:.2}, dock text {dock_worst:.2} (need {TEXT_CONTRAST})");
            }
        }
    }
}

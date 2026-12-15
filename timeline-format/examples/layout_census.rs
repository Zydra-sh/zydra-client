// SPDX-License-Identifier: AGPL-3.0-only
//! Throwaway: prints layout metadata (no titles, labels or content) of
//! segment files, one line per change.
use zydra_timeline_format::chunk::{ChunkIter, FILE_HEADER_LEN, FileHeader};
use zydra_timeline_format::{DesktopState, StreamContent};

fn main() {
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).unwrap();
        let header = FileHeader::parse(&bytes).unwrap();
        println!("== {path} format {}.{}", header.major, header.minor);
        let mut state = DesktopState::default();
        let mut last = String::new();
        let mut count = 0usize;
        for chunk in ChunkIter::new(&bytes, FILE_HEADER_LEN, 0) {
            let time = chunk.header.time;
            if state.apply(&chunk).is_err() {
                continue;
            }
            let layout = &state.layout;
            let s = layout.screen;
            let mut line = format!(
                "screen {}x{} cell {}x{} attached {} recomposable {} scene {:?} overlays {:?}",
                s.cols,
                s.rows,
                s.cell_width,
                s.cell_height,
                layout.attached,
                layout.recomposable(),
                layout.scene.as_ref().map(|scene| scene.placeholder.is_some()),
                layout.overlays.iter().map(|o| (o.kind.clone(), o.rect.left, o.rect.top, o.rect.width, o.rect.height)).collect::<Vec<_>>(),
            );
            for w in &layout.windows {
                line.push_str(&format!(
                    "\n   win {} rect {},{} {}x{} flags {} row {} chrome {:?}",
                    w.app,
                    w.rect.left,
                    w.rect.top,
                    w.rect.width,
                    w.rect.height,
                    w.flags,
                    w.row,
                    w.chrome.map(|c| (c.tile.left, c.tile.top, c.tile.width, c.tile.height, c.corners, c.separator))
                ));
            }
            for (id, stream) in &state.streams {
                let what = match &stream.content {
                    StreamContent::Layout => continue,
                    StreamContent::Cells(grid) => format!("cells {:?}", grid.as_ref().map(|g| (g.cols, g.rows))),
                    other => format!("{:?}", std::mem::discriminant(other)),
                };
                line.push_str(&format!("\n   stream {id} {:?} {what}", stream.info.kind));
            }
            if line != last {
                count += 1;
                let secs = time / 1_000_000;
                println!("[{:02}:{:02}:{:02}Z] {line}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60);
                last = line;
            }
        }
        println!("== {count} distinct states");
    }
}

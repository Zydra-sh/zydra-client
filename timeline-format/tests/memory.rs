// SPDX-License-Identifier: AGPL-3.0-only
//! Peak heap of what the keeper does with guest-authored recording data:
//! indexing relayed chunks, decoding a footer and deleting a range. A
//! counting allocator measures every allocation the
//! code under test makes; the tests run one at a time.

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use zydra_timeline_format::cells;
use zydra_timeline_format::chunk::{ChunkIter, FILE_HEADER_LEN, MAX_PAYLOAD, encode_chunk, flags, kind, parse_chunk};
use zydra_timeline_format::index::{MAX_INDEX_BYTES, parse_footer_chunk};
use zydra_timeline_format::model::{MAX_CELL_TEXT, MAX_LAYOUT_TEXT, decode_layout_ops, encode_layout_ops};
use zydra_timeline_format::replay::MAX_DESKTOP_CELLS;
use zydra_timeline_format::rewrite::{self, Rewritten};
use zydra_timeline_format::store::{Store, StoreConfig};
use zydra_timeline_format::tree::segment_path;
use zydra_timeline_format::{
    Cell, DesktopState, Grid, Layout, LayoutOp, Marker, MarkerKind, Overlay, PaneId, Rect, Scene, SealInfo,
    SegmentBuilder, SegmentMeta, Sink, StreamContent, StreamInfo, StreamKind, Window, open_segment,
};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Serialises the tests: the counters are process-wide. A failed test
/// leaves the lock poisoned; the next one runs anyway.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

fn grew(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: AllocLayout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: AllocLayout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    // Counted as a new block next to the old one, as a moving realloc is.
    unsafe fn realloc(&self, pointer: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            grew(new_size);
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `f` and returns its result and the most bytes it held at once.
fn peak<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let out = f();
    (out, PEAK.load(Ordering::Relaxed) - base)
}

const MIB: usize = 1 << 20;
const SECOND: u64 = 1_000_000;
const T0: u64 = 1_800_000_000 * SECOND;

/// What indexing or decoding one segment's index may hold: the entries,
/// their vector's growth, and one inflated payload.
const INDEX_PEAK: usize = 3 * MAX_INDEX_BYTES + MIB;
/// What a range deletion may hold: every terminal grid of the desktop at
/// its limits, one payload inflating (its vector briefly holds twice the
/// limit while it grows), and a chunk read from the file.
const DELETE_PEAK: usize =
    MAX_DESKTOP_CELLS * (size_of::<Cell>() + MAX_CELL_TEXT) + 2 * MAX_PAYLOAD as usize + 16 * MIB;

/// A sink that keeps only the last append: the footer and trailer, after a seal.
#[derive(Default)]
struct LastAppend(Vec<u8>);

impl Sink for LastAppend {
    fn append(&mut self, bytes: &[u8]) -> Result<(), zydra_timeline_format::Error> {
        self.0.clear();
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

fn marker_chunk(kind_of: MarkerKind) -> Vec<u8> {
    let marker = Marker { time: T0, pane: None, kind: kind_of };
    let mut bytes = Vec::new();
    encode_chunk(&mut bytes, kind::MARKER, 0, 0, T0, &marker.encode_body(), true);
    bytes
}

#[test]
fn markers_with_long_strings_stay_within_the_index_budget() {
    let _one = one_at_a_time();
    // 3 MiB of text that DEFLATE packs into a few KiB: a guest can send
    // thousands of these inside one 64 MiB segment.
    let big = "a".repeat(MIB);
    let bytes = marker_chunk(MarkerKind::Notification { app: big.clone(), summary: big.clone(), body: big });
    let chunk = parse_chunk(&bytes, 0, 0).unwrap().unwrap();
    assert!(bytes.len() < 64 << 10, "the flood is cheap to send: {} bytes a marker", bytes.len());
    let mut builder = SegmentBuilder::create(LastAppend::default(), SegmentMeta::default(), T0).unwrap();
    let (accepted, held) = peak(|| (0..85).take_while(|_| builder.push_raw(&chunk, None).is_ok()).count());
    eprintln!("long markers: {accepted} accepted, peak {} KiB", held >> 10);
    assert!(held <= INDEX_PEAK, "indexing long markers held {held} bytes");
    assert!(accepted < 85, "the index refuses markers past its budget");
}

#[test]
fn a_marker_flood_stays_within_the_index_budget_and_its_footer_decodes_within_it() {
    let _one = one_at_a_time();
    let bytes = marker_chunk(MarkerKind::Pin { label: String::new() });
    let chunk = parse_chunk(&bytes, 0, 0).unwrap().unwrap();
    let mut builder = SegmentBuilder::create(LastAppend::default(), SegmentMeta::default(), T0).unwrap();
    // A million markers fit in 32 MiB of chunks, half of the segment cap.
    let (accepted, held) = peak(|| (0..1 << 20).take_while(|_| builder.push_raw(&chunk, None).is_ok()).count());
    eprintln!("tiny markers: {accepted} accepted, peak {} KiB", held >> 10);
    assert!(held <= INDEX_PEAK, "indexing a marker flood held {held} bytes");

    let footer_offset = builder.size();
    let (sink, _) = builder.seal(T0).unwrap();
    let (index, held) = peak(|| parse_footer_chunk(&sink.0, 0, footer_offset).unwrap());
    eprintln!("footer of {} markers: peak {} KiB", index.markers.len(), held >> 10);
    assert_eq!(index.markers.len(), accepted);
    assert!(held <= INDEX_PEAK, "decoding the footer held {held} bytes");
}

/// Three 1024 x 1024 terminals of 40-byte cells, keyed before a marker the
/// owner deletes: past the desktop's cell limit.
fn record_oversized_desktop(store: &mut Store) -> u64 {
    let mut grid = Grid::blank(1024, 1024);
    let text = "x".repeat(40);
    for cell in &mut grid.cells {
        *cell = Cell { text: text.clone(), ..Cell::default() };
    }
    let mut key = Vec::new();
    encode_chunk(&mut key, kind::CELLS_KEY, flags::KEY | flags::MUST_UNDERSTAND, 0, T0, &zydra_timeline_format::cells::encode_key(&grid), true);
    drop(grid);
    let key = parse_chunk(&key, 0, 0).unwrap().unwrap();

    let branch = store.create_branch(T0, None, "main").unwrap();
    store.begin_relayed(branch, T0).unwrap();
    let builder = store.relayed().unwrap();
    let layout = StreamInfo { pane: None, kind: StreamKind::Layout }.encode();
    builder.push(kind::STREAM_START, flags::MUST_UNDERSTAND, 1, T0, &layout, false).unwrap();
    builder.push(kind::LAYOUT_KEY, flags::KEY | flags::MUST_UNDERSTAND, 1, T0, &Layout::default().encode(), true).unwrap();
    for id in 2..5u32 {
        let info = StreamInfo { pane: Some(PaneId([id as u8; 16])), kind: StreamKind::Cells }.encode();
        builder.push(kind::STREAM_START, flags::MUST_UNDERSTAND, id, T0, &info, false).unwrap();
        builder.push_raw(&key, Some(id)).unwrap();
    }
    let marker = Marker { time: T0 + 2 * SECOND, pane: None, kind: MarkerKind::Pin { label: "inside".into() } };
    builder.push(kind::MARKER, 0, 0, marker.time, &marker.encode_body(), true).unwrap();
    builder.push(kind::LAYOUT_KEY, flags::KEY | flags::MUST_UNDERSTAND, 1, T0 + 10 * SECOND, &Layout::default().encode(), true).unwrap();
    store.seal(T0 + 20 * SECOND).unwrap();
    branch
}

#[test]
fn deleting_a_range_of_an_oversized_desktop_stays_within_the_delete_budget() {
    let _one = one_at_a_time();
    let dir = tempfile::Builder::new().prefix("zydra-memory-").tempdir_in("/dev/shm").or_else(|_| tempfile::tempdir()).unwrap();
    let mut store = Store::open(dir.path(), StoreConfig::default()).unwrap();
    let branch = record_oversized_desktop(&mut store);
    let (deletion, held) = peak(|| store.delete_range(branch, T0 + SECOND, T0 + 5 * SECOND, T0 + 30 * SECOND));
    eprintln!("delete: {deletion:?}, peak {} MiB", held >> 20);
    assert!(held <= DELETE_PEAK, "deleting a range held {held} bytes");
    // Past the desktop's limit the segment cannot be replayed, so it goes
    // whole: the range never stays.
    assert_eq!(deletion.unwrap().removed_whole, 1);
    let node = &store.tree().branches[&branch];
    assert!(node.segments.is_empty(), "{:?}", node.segments);
    assert_eq!(fs::read_dir(dir.path().join(format!("b{branch}"))).unwrap().count(), 0);
}

/// What a replayed desktop keeps of a window's, an overlay's or the scene's
/// text and of a cell's, however long the recording made it.
#[test]
fn replayed_text_is_cut_to_its_limits() {
    let _one = one_at_a_time();
    // Two-byte characters, so a cut at the limit lands inside one.
    let long = "é".repeat(MIB / 2);
    let pane = PaneId([1; 16]);
    let window = Window { pane, title: long.clone(), app: long.clone(), ..Window::default() };
    let overlay = Overlay { id: 1, kind: long.clone(), rect: Rect::default(), label: long.clone() };
    let cosmoja = zydra_timeline_format::SceneCosmoja { wallpaper: long.clone(), glass: 1 };
    let scene = Scene { label: long.clone(), placeholder: None, cosmoja: Some(cosmoja) };
    let ops = [LayoutOp::Window(window), LayoutOp::Title(pane, long.clone()), LayoutOp::Overlay(overlay), LayoutOp::Scene(scene)];
    let mut layout = Layout::default();
    decode_layout_ops(&encode_layout_ops(&ops)).unwrap().iter().for_each(|op| layout.apply(op));
    let (window, overlay) = (&layout.windows[0], &layout.overlays[0]);
    let scene = layout.scene.as_ref().unwrap();
    let wallpaper = &scene.cosmoja.as_ref().unwrap().wallpaper;
    for text in [&window.title, &window.app, &overlay.kind, &overlay.label, &scene.label, wallpaper] {
        assert_eq!(text.len(), MAX_LAYOUT_TEXT, "the longest whole-character prefix");
        assert!(long.starts_with(text.as_str()));
    }
    let mut grid = Grid::blank(2, 1);
    grid.cells[0].text = long.clone();
    let grid = cells::decode_key(&cells::encode_key(&grid)).unwrap();
    assert_eq!(grid.cells[0].text.len(), MAX_CELL_TEXT);
    assert!(long.starts_with(grid.cells[0].text.as_str()));
    assert_eq!(grid.cells[1].text, " ");
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("zydra-memory-").tempdir_in("/dev/shm").or_else(|_| tempfile::tempdir()).unwrap()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

/// The committed recordings (the site's takes, recorded on a real desktop,
/// and the web player's smoke-test recording) sit far inside every limit,
/// lose no text to the cuts, and a range deleted through the store's
/// streaming rewrite comes out byte for byte as the in-memory rewrite has it.
/// The recordings are the site's files, so outside the repository that has
/// the site (the public client repository) there is nothing to check.
#[test]
fn committed_recordings_stay_far_inside_the_limits_and_delete_as_before() {
    let _one = one_at_a_time();
    let frontend = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend");
    if !frontend.is_dir() {
        eprintln!("no ../../frontend beside this crate: the site's recordings are not in this checkout");
        return;
    }
    let roots = [
        "public/demo/timeline",
        "public/demo/phone/timeline",
        "public/demo-light/timeline",
        "public/demo-light/phone/timeline",
        "tests/landing-demo/timeline",
        "tests/landing-demo/phone/timeline",
    ];
    let mut checked = 0;
    for root in roots {
        let dir = scratch();
        copy_dir(&frontend.join(root), dir.path());
        let mut store = Store::open(dir.path(), StoreConfig::default()).unwrap();
        let sealed: Vec<(u64, u32, u32, SealInfo)> = store
            .tree()
            .branches
            .values()
            .flat_map(|branch| branch.segments.values().filter_map(|segment| Some((branch.id, segment.seq, segment.generation, segment.sealed()?))))
            .collect();
        for (branch, seq, generation, seal) in sealed {
            let path = dir.path().join(segment_path(branch, seq, generation));
            let bytes = fs::read(&path).unwrap();
            let opened = open_segment(&bytes).unwrap();
            assert!(opened.sealed);
            let heap = opened.index.heap_bytes();
            let state = DesktopState::replay_linear(&bytes, u64::MAX).unwrap();
            let grids = state.streams.values().filter_map(|stream| match &stream.content {
                StreamContent::Cells(Some(grid)) => Some(grid),
                _ => None,
            });
            let (cells, longest_cell) = grids.fold((0, 0), |(cells, longest), grid| {
                (cells + grid.cells.len(), grid.cells.iter().map(|cell| cell.text.len()).fold(longest, usize::max))
            });
            let longest_label = state.layout.windows.iter().map(|window| window.title.len().max(window.app.len())).max().unwrap_or(0);
            eprintln!("{root} b{branch}/s{seq}: {} KiB, index {} KiB, {cells} cells", bytes.len() >> 10, heap >> 10);
            assert!(heap * 32 <= MAX_INDEX_BYTES, "{root}: index of {heap} bytes");
            assert!(cells * 8 <= MAX_DESKTOP_CELLS, "{root}: {cells} cells");
            // A cut text is within 3 bytes of its limit: nothing came near.
            assert!(longest_cell + 3 < MAX_CELL_TEXT && longest_label + 3 < MAX_LAYOUT_TEXT);

            // From the middle chunk on, for a third of the segment: always a
            // chunk inside, so the store rewrites.
            let times: Vec<u64> = ChunkIter::new(&bytes, FILE_HEADER_LEN, 0)
                .filter(|chunk| !matches!(chunk.header.kind, kind::SEGMENT_START | kind::FOOTER))
                .map(|chunk| chunk.header.time)
                .collect();
            let start = times[times.len() / 2];
            let end = start + ((seal.end_time - seal.start_time) / 3).max(1);
            let expected = rewrite::delete_range(&bytes, start, end).unwrap();
            let (deletion, held) = peak(|| store.delete_range(branch, start, end, seal.end_time + SECOND).unwrap());
            eprintln!("  deleting its middle third held {} KiB", held >> 10);
            assert_eq!(deletion.removed_whole, 0);
            match expected {
                Rewritten::Segment { bytes: want, .. } => {
                    assert_eq!(fs::read(dir.path().join(segment_path(branch, seq, generation + 1))).unwrap(), want, "{root}");
                }
                Rewritten::Empty => assert!(!store.tree().branches[&branch].segments.contains_key(&seq)),
            }
            checked += 1;
        }
    }
    assert!(checked >= roots.len(), "every recording has a segment");
}

// SPDX-License-Identifier: AGPL-3.0-only
//! Crafted input: what a reader refuses instead of panicking or allocating
//! without bound.

use zydra_timeline_format::chunk::{FILE_HEADER_LEN, FileHeader, FileKind, encode_chunk, encode_trailer, flags, kind, parse_chunk};
use zydra_timeline_format::index::{MAX_LIVE_STREAMS, SegmentIndex};
use zydra_timeline_format::model::{MAX_DESCRIPTION, MAX_LAYOUT_OPS, MAX_WINDOWS, decode_layout_ops, encode_layout_ops};
use zydra_timeline_format::{
    ByteSource, Cell, DesktopState, FetchedRanges, Grid, Layout, LayoutOp, Marker, MarkerKind, PaneId, SegmentBuilder,
    SegmentMeta, SegmentWriter, StreamInfo, StreamKind, VideoConfig, Window, WriterConfig, open_segment,
};

const T0: u64 = 1_800_000_000_000_000;
const META: SegmentMeta = SegmentMeta { branch: 1, seq: 0, generation: 0 };

fn cells_info() -> Vec<u8> {
    StreamInfo { pane: None, kind: StreamKind::Cells }.encode()
}

/// A file header and SegmentStart, then `chunks` as `(kind, stream, time, payload)`.
fn raw_segment(chunks: &[(u16, u32, u64, Vec<u8>)]) -> (Vec<u8>, Vec<u64>) {
    let mut bytes = FileHeader::new(FileKind::Segment).encode().to_vec();
    encode_chunk(&mut bytes, kind::SEGMENT_START, 0, 0, T0, &META.encode(), false);
    let mut ends = Vec::new();
    for (chunk_kind, stream, time, payload) in chunks {
        encode_chunk(&mut bytes, *chunk_kind, flags::MUST_UNDERSTAND, *stream, *time, payload, false);
        ends.push(bytes.len() as u64);
    }
    (bytes, ends)
}

#[test]
fn a_scan_stops_at_the_first_stream_past_the_live_limit() {
    let starts: Vec<_> =
        (0..=MAX_LIVE_STREAMS as u32).map(|id| (kind::STREAM_START, id + 1, T0, cells_info())).collect();
    let (bytes, ends) = raw_segment(&starts);
    let opened = open_segment(&bytes).unwrap();
    assert_eq!(opened.index.streams.len(), MAX_LIVE_STREAMS);
    assert_eq!(opened.valid_end, ends[MAX_LIVE_STREAMS - 1]);
    assert_eq!(opened.index.data_end, opened.valid_end);
    // The writer refuses the same chunk and stays where it was.
    let mut builder = SegmentBuilder::create(Vec::new(), META, T0).unwrap();
    for id in 1..=MAX_LIVE_STREAMS as u32 {
        builder.push(kind::STREAM_START, flags::MUST_UNDERSTAND, id, T0, &cells_info(), false).unwrap();
    }
    let size = builder.size();
    assert!(builder.push(kind::STREAM_START, flags::MUST_UNDERSTAND, 0, T0, &cells_info(), false).is_err());
    assert_eq!(builder.size(), size);
}

#[test]
fn a_scan_stops_where_chunk_time_goes_backwards() {
    let (bytes, ends) = raw_segment(&[
        (kind::STREAM_START, 1, T0 + 5, cells_info()),
        (kind::STREAM_START, 2, T0 + 4, cells_info()),
    ]);
    let opened = open_segment(&bytes).unwrap();
    assert_eq!(opened.valid_end, ends[0]);
    assert_eq!(opened.index.end_time, T0 + 5);
}

fn sealed() -> (Vec<u8>, SegmentIndex) {
    let mut writer = SegmentWriter::create(Vec::new(), META, T0, Layout::default(), WriterConfig::default()).unwrap();
    let id = writer.start_stream(T0, StreamInfo { pane: None, kind: StreamKind::Cells }).unwrap();
    let mut grid = Grid::blank(4, 1);
    grid.cells[0] = Cell { text: "a".into(), ..Cell::default() };
    writer.cells(T0 + 1, id, &grid).unwrap();
    writer.marker(&Marker { time: T0 + 2, pane: None, kind: MarkerKind::Pin { label: "pin".into() } }).unwrap();
    writer.layout_ops(T0 + 6_000_000, &[LayoutOp::Attached(true)]).unwrap();
    writer.cells(T0 + 12_000_000, id, &Grid::blank(4, 1)).unwrap();
    let (bytes, _) = writer.seal(T0 + 13_000_000).unwrap();
    let index = open_segment(&bytes).unwrap().index;
    assert!(index.syncs.len() >= 2 && index.syncs.iter().any(|sync| !sync.streams.is_empty()));
    (bytes, index)
}

#[test]
fn footers_that_do_not_fit_their_data_area_are_refused() {
    let (bytes, index) = sealed();
    assert_eq!(SegmentIndex::decode(&index.encode()).unwrap(), index);
    let sync = index.syncs.iter().position(|sync| !sync.streams.is_empty()).unwrap();
    let mut past_sync = index.clone();
    past_sync.syncs[sync].streams[0].tail_end = past_sync.syncs[sync].offset + 1;
    let mut past_end = index.clone();
    past_end.markers[0].offset = index.data_end;
    let mut unordered = index.clone();
    unordered.syncs.swap(0, index.syncs.len() - 1);
    for broken in [past_sync, past_end, unordered] {
        assert_ne!(broken, index);
        assert!(SegmentIndex::decode(&broken.encode()).is_err());
    }
    // A stream count of u64::MAX fails on the count: meta, start, end and
    // data_end, then the count as a 10-byte varint.
    let mut huge = vec![3, 1, 0, 0, 0, 0, 16];
    huge.extend([0xff; 9]);
    huge.push(0x01);
    assert!(SegmentIndex::decode(&huge).is_err());

    // A footer that claims more data than precedes it is not trusted: the
    // segment is scanned instead.
    let mut moved = index.clone();
    moved.data_end += 1000;
    let mut resealed = bytes[..index.data_end as usize].to_vec();
    encode_chunk(&mut resealed, kind::FOOTER, 0, 0, index.end_time, &moved.encode(), true);
    resealed.extend_from_slice(&encode_trailer(index.data_end));
    let opened = open_segment(&resealed).unwrap();
    assert!(!opened.sealed);
    assert_eq!(opened.index.data_end, index.data_end);
}

#[test]
fn input_shorter_than_its_header_is_an_error() {
    assert!(DesktopState::replay_linear(b"\x89ZTL", T0).is_err());
    assert!(parse_chunk(b"short", 9, 0).unwrap().is_none());
    // A chunk whose end offset would pass u64::MAX.
    let (bytes, _) = raw_segment(&[]);
    assert!(parse_chunk(&bytes, FILE_HEADER_LEN, u64::MAX - 8).is_err());
}

#[test]
fn layout_and_stream_records_past_their_limits_are_refused() {
    let ops = encode_layout_ops(&vec![LayoutOp::RemoveOverlay(7); MAX_LAYOUT_OPS]);
    assert_eq!(decode_layout_ops(&ops).unwrap().len(), MAX_LAYOUT_OPS);
    let one_more = [ops, encode_layout_ops(&[LayoutOp::RemoveOverlay(7)])].concat();
    assert!(decode_layout_ops(&one_more).is_err());

    let mut layout = Layout::default();
    for index in 0..=MAX_WINDOWS {
        let mut pane = [0u8; 16];
        pane[..8].copy_from_slice(&(index as u64).to_le_bytes());
        layout.apply(&LayoutOp::Window(Window { pane: PaneId(pane), ..Window::default() }));
    }
    assert_eq!(layout.windows.len(), MAX_WINDOWS);

    let video = |len| StreamInfo {
        pane: None,
        kind: StreamKind::Video(VideoConfig { codec: "vp09.00.40.08".into(), description: vec![1; len], ..VideoConfig::default() }),
    };
    assert_eq!(StreamInfo::decode(&video(MAX_DESCRIPTION).encode()).unwrap(), video(MAX_DESCRIPTION));
    assert!(StreamInfo::decode(&video(MAX_DESCRIPTION + 1).encode()).is_err());
}

#[test]
fn an_inverted_range_is_not_available() {
    let mut fetched = FetchedRanges::default();
    fetched.insert(10, vec![0; 10]);
    assert_eq!(fetched.get(12..14), Some(&[0u8, 0][..]));
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 15..5;
    assert_eq!(fetched.get(inverted), None);
}

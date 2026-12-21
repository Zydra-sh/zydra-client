// SPDX-License-Identifier: AGPL-3.0-only
//! Rebuilding a segment from another writer's bytes.
//!
//! The guest encodes and the host stores: the guest's [`SegmentWriter`]
//! writes into a spool, and the host feeds the spooled bytes, in any split,
//! to a [`Relay`]. The relay parses whole chunks out of them, checks each
//! CRC, drops the guest's file header and SegmentStart (the host writes its
//! own, naming its branch, number and generation) and copies every other
//! chunk verbatim into the host's [`SegmentBuilder`], which indexes it as
//! if it had been written there. The host seals with its own footer, so
//! nothing the guest claims about the segment is trusted.
//!
//! [`SegmentWriter`]: crate::SegmentWriter

use alloc::vec::Vec;

use crate::chunk::{FILE_HEADER_LEN, FileHeader, FileKind, kind, parse_chunk};
use crate::segment::{SegmentBuilder, Sink};
use crate::Error;

pub struct Relay {
    /// Bytes of the source stream accepted so far, including `pending`.
    received: u64,
    /// Bytes of relayed chunks that record a change; see [`Relay::changed`].
    changed: u64,
    /// The tail that does not form a whole chunk yet.
    pending: Vec<u8>,
    /// Source file header and SegmentStart chunk consumed.
    started: bool,
    max_chunk: usize,
}

impl Relay {
    /// `max_chunk` bounds one chunk (header included), and with it the
    /// bytes held while a chunk is incomplete.
    pub fn new(max_chunk: usize) -> Self {
        Self { received: 0, changed: 0, pending: Vec::new(), started: false, max_chunk }
    }

    /// Source bytes accepted so far: a resend may start anywhere up to here.
    pub fn received(&self) -> u64 {
        self.received
    }

    /// Bytes of whole chunks relayed so far that record a change: deltas,
    /// non-key video frames and markers. Key chunks and stream starts and
    /// ends restate what is already on screen; every new segment opens with
    /// them, so an unchanged screen still relays about 1.4 KB per segment.
    pub fn changed(&self) -> u64 {
        self.changed
    }

    /// Source bytes not yet written out (part of a chunk).
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Feeds `bytes`, which start at `offset` of the source stream. Bytes
    /// before [`Relay::received`] are resends and are skipped; a start past
    /// it is a hole and fails.
    pub fn feed<S: Sink>(&mut self, offset: u64, bytes: &[u8], out: &mut SegmentBuilder<S>) -> Result<(), Error> {
        if offset > self.received {
            return Err(Error::State("relayed bytes skip a range"));
        }
        let skip = self.received - offset;
        if skip >= bytes.len() as u64 {
            return Ok(());
        }
        let fresh = &bytes[skip as usize..];
        self.pending.extend_from_slice(fresh);
        self.received += fresh.len() as u64;
        let mut pos = 0;
        if !self.started {
            if self.pending.len() < FILE_HEADER_LEN {
                return self.check_pending();
            }
            if FileHeader::parse(&self.pending)?.kind != FileKind::Segment {
                return Err(Error::Malformed("relayed file is not a segment"));
            }
            pos = FILE_HEADER_LEN;
        }
        while let Some(chunk) = parse_chunk(&self.pending, pos, 0)? {
            let end = chunk.end() as usize;
            match chunk.header.kind {
                kind::SEGMENT_START if !self.started => self.started = true,
                _ if !self.started => return Err(Error::Malformed("relayed segment does not start with SegmentStart")),
                kind::SEGMENT_START | kind::FOOTER => return Err(Error::Malformed("relayed chunk only a store may write")),
                _ => {
                    out.push_raw(&chunk, None)?;
                    if !chunk.header.is_key() && !matches!(chunk.header.kind, kind::STREAM_START | kind::STREAM_END) {
                        self.changed += chunk.end() - chunk.offset;
                    }
                }
            }
            pos = end;
        }
        if !self.started && pos == FILE_HEADER_LEN {
            // Header checked; keep it until the SegmentStart chunk is whole.
            pos = 0;
        }
        self.pending.drain(..pos);
        self.check_pending()
    }

    fn check_pending(&self) -> Result<(), Error> {
        if self.pending.len() > self.max_chunk + if self.started { 0 } else { FILE_HEADER_LEN } {
            return Err(Error::Malformed("relayed chunk exceeds the relay limit"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::encode_chunk;
    use crate::index::{SegmentMeta, open_segment};
    use crate::model::{Cell, Grid, Layout, Marker, MarkerKind, PaneId, StreamInfo, StreamKind};
    use crate::segment::{SegmentWriter, WriterConfig};

    const T0: u64 = 1_800_000_000_000_000;

    fn grid(text: &str) -> Grid {
        let mut grid = Grid::blank(8, 1);
        for (cell, ch) in grid.cells.iter_mut().zip(text.chars()) {
            *cell = Cell { text: ch.into(), ..Cell::default() };
        }
        grid
    }

    /// A guest-written segment, unsealed, as it reaches the host.
    fn guest_bytes() -> Vec<u8> {
        let meta = SegmentMeta { branch: 0, seq: 0, generation: 0 };
        let mut writer = SegmentWriter::create(Vec::new(), meta, T0, Layout::default(), WriterConfig::default()).unwrap();
        let id = writer.start_stream(T0 + 1, StreamInfo { pane: Some(PaneId([3; 16])), kind: StreamKind::Cells }).unwrap();
        for (i, text) in ["one", "two", "three"].iter().enumerate() {
            writer.cells(T0 + 10 + i as u64 * 1000, id, &grid(text)).unwrap();
        }
        writer.marker(&Marker { time: T0 + 5000, pane: None, kind: MarkerKind::Pin { label: "here".into() } }).unwrap();
        core::mem::take(writer.sink_mut())
    }

    fn host_segment(feeds: &[(u64, &[u8])]) -> Result<Vec<u8>, Error> {
        let meta = SegmentMeta { branch: 4, seq: 7, generation: 0 };
        let mut out = SegmentBuilder::create(Vec::new(), meta, T0).unwrap();
        let mut relay = Relay::new(1 << 20);
        for (offset, bytes) in feeds {
            relay.feed(*offset, bytes, &mut out)?;
        }
        assert_eq!(relay.pending(), 0);
        Ok(out.seal(T0 + 6000).unwrap().0)
    }

    #[test]
    fn any_split_and_resends_rebuild_the_same_segment_under_the_host_meta() {
        let guest = guest_bytes();
        let whole = host_segment(&[(0, &guest)]).unwrap();
        let opened = open_segment(&whole).unwrap();
        assert!(opened.sealed);
        assert_eq!(opened.index.meta, SegmentMeta { branch: 4, seq: 7, generation: 0 });
        assert_eq!(opened.index.end_time, T0 + 6000);
        assert_eq!(opened.index.markers.len(), 1);
        for split in [1, 7, 16, 17, 40, guest.len() - 1] {
            let (a, b) = guest.split_at(split);
            // The second piece is resent from a little earlier, as after a reconnect.
            let back = split.min(5);
            let resend = &guest[split - back..];
            assert_eq!(host_segment(&[(0, a), ((split - back) as u64, resend)]).unwrap(), whole, "split at {split}");
            assert_eq!(host_segment(&[(0, a), (0, a), (split as u64, b)]).unwrap(), whole, "duplicate at {split}");
        }
    }

    /// The keeper's snapshot scheduler reads `changed` as input: a new
    /// segment of an unchanged screen (stream starts and keys only) is none.
    #[test]
    fn only_deltas_and_markers_count_as_change() {
        let meta = SegmentMeta { branch: 0, seq: 0, generation: 0 };
        let mut writer = SegmentWriter::create(Vec::new(), meta, T0, Layout::default(), WriterConfig::default()).unwrap();
        let id = writer.start_stream(T0, StreamInfo { pane: Some(PaneId([3; 16])), kind: StreamKind::Cells }).unwrap();
        writer.cells(T0, id, &grid("same")).unwrap();
        let keys_only = core::mem::take(writer.sink_mut());
        let mut out = SegmentBuilder::create(Vec::new(), meta, T0).unwrap();
        let mut relay = Relay::new(1 << 20);
        relay.feed(0, &keys_only, &mut out).unwrap();
        assert_eq!(relay.changed(), 0, "a re-keyed unchanged screen");

        let guest = guest_bytes();
        let mut out = SegmentBuilder::create(Vec::new(), meta, T0).unwrap();
        let mut relay = Relay::new(1 << 20);
        // Split mid-chunk and resent: each chunk counts once, when whole.
        relay.feed(0, &guest[..60], &mut out).unwrap();
        relay.feed(40, &guest[40..], &mut out).unwrap();
        let deltas_and_marker = guest.len() as u64 - keyed_bytes(&guest);
        assert!(deltas_and_marker > 0);
        assert_eq!(relay.changed(), deltas_and_marker);
    }

    /// Bytes of the file header, SegmentStart, stream starts and key chunks.
    fn keyed_bytes(bytes: &[u8]) -> u64 {
        let mut pos = FILE_HEADER_LEN;
        let mut keyed = FILE_HEADER_LEN as u64;
        while let Some(chunk) = crate::chunk::parse_chunk(bytes, pos, 0).unwrap() {
            if chunk.header.is_key() || matches!(chunk.header.kind, kind::SEGMENT_START | kind::STREAM_START | kind::STREAM_END) {
                keyed += chunk.end() - chunk.offset;
            }
            pos = chunk.end() as usize;
        }
        keyed
    }

    #[test]
    fn holes_foreign_files_and_store_chunks_are_refused() {
        let guest = guest_bytes();
        assert!(host_segment(&[(0, &guest[..40]), (41, &guest[41..])]).is_err(), "a hole");
        let mut tree = guest.clone();
        tree[12] = FileKind::Tree as u8;
        assert!(host_segment(&[(0, &tree)]).is_err(), "not a segment");
        let mut footer = guest.clone();
        encode_chunk(&mut footer, kind::FOOTER, 0, 0, T0 + 7000, &[], false);
        assert!(host_segment(&[(0, &footer)]).is_err(), "a footer in the data");
        let mut corrupt = guest.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 1;
        assert!(host_segment(&[(0, &corrupt)]).is_err(), "a CRC mismatch");
        let mut out = SegmentBuilder::create(Vec::new(), SegmentMeta::default(), T0).unwrap();
        let mut small = Relay::new(64);
        let mut big = guest[..FILE_HEADER_LEN].to_vec();
        encode_chunk(&mut big, kind::SEGMENT_START, 0, 0, T0, &[0; 200], false);
        assert!(small.feed(0, &big[..150], &mut out).is_err(), "a chunk past the limit");
    }
}

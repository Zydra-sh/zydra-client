// SPDX-License-Identifier: AGPL-3.0-only
//! Deterministic fuzzing: random bodies, mutated valid frames and random
//! byte streams never panic, and decoding allocates in proportion to the
//! frame, never to lengths the bytes claim.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::*;
use zydra_proto::frame::{FrameReader, encode_frame, put_varint};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{MAX_IMAGES, MAX_PICTURE_SIDE};
use zydra_proto::{Frame, Message};

/// Counts this thread's live and peak heap bytes.
struct Counting;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

fn grow(bytes: usize) {
    let _ = LIVE.try_with(|live| {
        live.set(live.get() + bytes);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

fn shrink(bytes: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get().saturating_sub(bytes)));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grow(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        shrink(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            // A moving realloc briefly holds both blocks.
            grow(size);
            shrink(layout.size());
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Heap bytes that decoding may hold per body byte. The worst case is a
/// list of the smallest encodings of the largest in-memory items: a scene
/// delta of 2-byte `Focus(None)` ops, 128 bytes each in memory, measured
/// 64 bytes per body byte. The bound doubles that twice for vector growth.
const PER_BYTE: usize = 256;
/// Client-to-server families (control and input) and the clipboard family
/// hold strings and short lists only.
const CLIENT_PER_BYTE: usize = 8;
const SLACK: usize = 512;

/// Decodes `frame` and returns the peak extra heap bytes it took.
fn decode_peak(frame: &Frame<'_>) -> usize {
    let start = LIVE.with(Cell::get);
    PEAK.with(|peak| peak.set(start));
    let result = Message::decode(frame);
    let peak = PEAK.with(Cell::get) - start;
    if let Ok(Some(message)) = &result {
        // Validation never panics on anything that decodes.
        let _ = message.validate_from_client();
    }
    let _ = Message::decode_from_client(frame);
    drop(result);
    peak
}

fn check(frame: &Frame<'_>) {
    let peak = decode_peak(frame);
    let per_byte = if matches!(frame.family, 0 | 4 | 5) { CLIENT_PER_BYTE } else { PER_BYTE };
    let bound = per_byte * frame.body.len() + SLACK;
    assert!(peak <= bound, "family {} body {} bytes took {peak} heap bytes, over {bound}", frame.family, frame.body.len());
}

fn sample_frames() -> Vec<Vec<u8>> {
    all().iter().map(|message| message.to_frame().unwrap()).collect()
}

/// Splits an encoded frame into its family, version and body.
fn parts(frame: &[u8]) -> (u8, u8, &[u8]) {
    let mut reader = FrameReader::new();
    let mut input = frame;
    let parsed = reader.read(&mut input).unwrap().unwrap();
    let header = frame.len() - parsed.body.len();
    (parsed.family, parsed.version, &frame[header..])
}

/// Changes `body` in one to four places: a flipped bit, a random byte, a
/// cut, an insert, a huge varint or a repeated stretch.
fn mutate(rng: &mut Rng, body: &mut Vec<u8>) {
    for _ in 0..1 + rng.below(4) {
        let at = if body.is_empty() { 0 } else { rng.below(body.len() as u64) as usize };
        match rng.below(6) {
            0 if !body.is_empty() => body[at] ^= 1 << rng.below(8),
            1 if !body.is_empty() => body[at] = rng.next() as u8,
            2 => body.truncate(at),
            3 => body.insert(at, rng.next() as u8),
            // A huge varint where a length or tag may sit.
            4 => {
                let mut varint = Vec::new();
                put_varint(&mut varint, rng.next() as u32 | 0x8000_0000);
                body.splice(at..at, varint);
            }
            _ => {
                let end = (at + 1 + rng.below(8) as usize).min(body.len());
                let copy = body[at..end].to_vec();
                body.splice(at..at, copy);
            }
        }
    }
}

#[test]
fn random_bodies_never_panic_and_stay_bounded() {
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    for _ in 0..30_000 {
        let family = rng.below(7) as u8;
        let version = rng.below(3) as u8;
        let len = rng.below(300) as usize;
        let body: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        check(&Frame { family, version, body: &body });
    }
}

#[test]
fn mutated_valid_frames_never_panic_and_stay_bounded() {
    let samples = sample_frames();
    let mut rng = Rng(0x0dd_ba11_cafe_f00d);
    for _ in 0..40_000 {
        let sample = &samples[rng.below(samples.len() as u64) as usize];
        let (family, version, body) = parts(sample);
        let mut body = body.to_vec();
        mutate(&mut rng, &mut body);
        check(&Frame { family, version, body: &body });
    }
}

/// What the mirror promises of the rich state it holds, whatever the
/// server sent: it is next to a scene, every image has its `width * height
/// * 4` bytes, every detail is of a panel the scene holds, one each, and
/// the phone's windows are no more than the 1024 windows a scene may hold.
fn check_rich(mirror: &Mirror) {
    let Some(rich) = mirror.rich() else { return };
    let scene = mirror.scene().expect("rich state only next to a scene");
    assert!(rich.images.len() <= MAX_IMAGES);
    assert!(rich.phone_windows.len() <= 1024);
    for image in &rich.images {
        assert!((1..=MAX_PICTURE_SIDE).contains(&image.width) && (1..=MAX_PICTURE_SIDE).contains(&image.height));
        assert_eq!(image.rgba.len(), usize::from(image.width) * usize::from(image.height) * 4);
    }
    for (index, detail) in rich.details.iter().enumerate() {
        assert!(scene.panels.iter().any(|panel| panel.id == detail.panel));
        assert!(rich.details[..index].iter().all(|earlier| earlier.panel != detail.panel));
    }
}

/// Applies `message` to a mirror that holds `start`. True when a delta
/// applied.
fn apply_after(start: &Message, message: &Message) -> bool {
    let mut mirror = Mirror::new();
    mirror.apply(start);
    let before = mirror.scene().map(|scene| scene.revision);
    mirror.apply(message);
    check_rich(&mirror);
    matches!(message, Message::Scene(zydra_proto::Scene::Delta(_))) && mirror.scene().map(|scene| scene.revision) > before
}

#[test]
fn truncated_mutated_and_random_rich_messages_never_panic_the_decoder_or_the_mirror() {
    let rich = rich_scene();
    let plain = &scene()[0];
    let samples: Vec<Vec<u8>> = rich.iter().map(|message| message.to_frame().unwrap()).collect();
    for sample in &samples {
        let (family, version, body) = parts(sample);
        for cut in 0..body.len() {
            let frame = Frame { family, version, body: &body[..cut] };
            assert!(Message::decode(&frame).is_err(), "cut at {cut}");
            check(&frame);
        }
    }

    // Each mutated message that still decodes goes to a mirror holding the
    // rich sample scene, where a delta of the next revision applies, and to
    // one holding a plain scene, where rich ops do not belong.
    let mut rng = Rng(0x00a1_1ce5_cafe_0009);
    let mut applied = 0;
    for _ in 0..40_000 {
        let (family, version, body) = parts(&samples[rng.below(samples.len() as u64) as usize]);
        let mut body = body.to_vec();
        mutate(&mut rng, &mut body);
        let frame = Frame { family, version, body: &body };
        check(&frame);
        if let Ok(Some(message)) = Message::decode(&frame) {
            applied += usize::from(apply_after(&rich[0], &message));
            apply_after(plain, &message);
        }
    }
    assert!(applied > 1_000, "only {applied} mutated deltas applied to the rich scene");

    // Random ops in a delta of the next revision (301).
    let mut decoded = 0;
    for _ in 0..200_000 {
        let len = rng.below(24) as usize;
        let mut body = vec![1, 0xad, 0x02, 1 + rng.below(2) as u8, 16 + rng.below(10) as u8];
        body.extend((0..len).map(|_| if rng.below(2) == 0 { rng.below(4) as u8 } else { rng.next() as u8 }));
        let frame = Frame { family: 1, version: 1, body: &body };
        check(&frame);
        if let Ok(Some(message)) = Message::decode(&frame) {
            decoded += 1;
            apply_after(&rich[0], &message);
            apply_after(plain, &message);
        }
    }
    assert!(decoded > 1_000, "only {decoded} random deltas decoded");
}

#[test]
fn claimed_lengths_do_not_drive_allocation() {
    // Each body claims about four billion items or bytes up front and then
    // ends. A decoder that trusted the count would reserve gigabytes.
    let huge = |prefix: &[u8]| {
        let mut body = prefix.to_vec();
        put_varint(&mut body, u32::MAX);
        body.extend_from_slice(&[0; 16]);
        body
    };
    let cases = [
        (1, huge(&[1, 1])),          // scene delta: revision, then the op count
        (2, huge(&[1, 1, 1])),       // pane delta: handle, revision, op count
        (3, huge(&[1, 1, 1, 1, 1, 1, 1, 0, 0, 1, 1, 0])), // tile damage: data length
        (4, huge(&[1, 1, 1])),       // text input: text length
        (0, huge(&[0, 1, 0, 0, 0, 1, 1, 1, 1])), // hello: capability count
        (5, huge(&[0, 0])),          // clipboard copy: text length
    ];
    for (family, body) in cases {
        let frame = Frame { family, version: 1, body: &body };
        assert!(Message::decode(&frame).is_err());
        let peak = decode_peak(&frame);
        assert!(peak <= 4096, "family {family} took {peak} heap bytes for a {}-byte body", body.len());
    }
}

#[test]
fn worst_case_amplification_stays_under_the_bound() {
    // Many smallest-encoded items of the largest in-memory types.
    let repeat = |prefix: &[u8], item: &[u8], count: u32| {
        let mut body = prefix.to_vec();
        put_varint(&mut body, count);
        for _ in 0..count {
            body.extend_from_slice(item);
        }
        body
    };
    let scene_ops = repeat(&[1, 1], &[8, 0], 4000); // Focus(None)
    let pane_ops = repeat(&[1, 1, 1], &[5, 0], 4000); // Selection(None)
    let empty_rows = repeat(&[2, 1, 1, 1, 1], &[0, 0], 4000); // HistoryPage rows
    for (family, body) in [(1, scene_ops), (2, pane_ops), (2, empty_rows)] {
        let frame = Frame { family, version: 1, body: &body };
        assert!(matches!(Message::decode(&frame), Ok(Some(_))), "family {family} fixture must decode");
        check(&frame);
    }
}

#[test]
fn reader_releases_the_buffer_of_a_large_frame() {
    let mut big = Vec::new();
    encode_frame(3, 1, &vec![7; 1 << 20], &mut big).unwrap();
    let mut small = Vec::new();
    encode_frame(0, 1, &[2, 5], &mut small).unwrap();
    let start = LIVE.with(Cell::get);
    let mut reader = FrameReader::new();
    // Split, so the reader has to buffer the frame.
    let (head, tail) = big.split_at(100);
    let mut input = head;
    assert!(reader.read(&mut input).unwrap().is_none());
    let mut input = tail;
    assert_eq!(reader.read(&mut input).unwrap().unwrap().body.len(), 1 << 20);
    assert!(LIVE.with(Cell::get) - start >= 1 << 20);
    let mut input = &small[..];
    assert_eq!(reader.read(&mut input).unwrap().unwrap().body, &[2, 5]);
    let held = LIVE.with(Cell::get) - start;
    assert!(held < 1 << 10, "the reader still holds {held} bytes");
}

#[test]
fn random_streams_never_panic_the_reader() {
    let mut rng = Rng(0xfeed_beef_1357_9bdf);
    for _ in 0..2_000 {
        let len = rng.below(2_000) as usize;
        let stream: Vec<u8> = (0..len)
            .map(|_| if rng.below(4) == 0 { (rng.below(8)) as u8 } else { rng.next() as u8 })
            .collect();
        let mut reader = FrameReader::with_max(1 << 10);
        let mut at = 0;
        'stream: while at < stream.len() {
            let end = (at + 1 + rng.below(64) as usize).min(stream.len());
            let mut input = &stream[at..end];
            loop {
                match reader.read(&mut input) {
                    Ok(Some(frame)) => {
                        assert!(frame.body.len() + 2 <= 1 << 10);
                        let _ = Message::decode(&frame);
                    }
                    Ok(None) => break,
                    Err(_) => break 'stream,
                }
            }
            at = end;
        }
    }
}

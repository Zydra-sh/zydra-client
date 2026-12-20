// SPDX-License-Identifier: AGPL-3.0-only
//! The per-connection deflate stream: each frame decodes as soon as its
//! flushed bytes arrive, whatever the packet boundaries.
#![cfg(feature = "deflate")]

mod common;

use common::*;
use zydra_proto::deflate::{Compressor, DeflateError, Decompressor};
use zydra_proto::frame::FrameReader;
use zydra_proto::Message;

/// Decompresses `chunk` completely and returns every message it completes.
fn receive(decompressor: &mut Decompressor, reader: &mut FrameReader, chunk: &[u8]) -> Vec<Option<Message>> {
    let mut input = chunk;
    let mut plain = Vec::new();
    while decompressor.decompress(&mut input, &mut plain, 1 << 20).unwrap() {}
    assert!(input.is_empty());
    let mut messages = Vec::new();
    let mut plain = &plain[..];
    while let Some(frame) = reader.read(&mut plain).unwrap() {
        messages.push(Message::decode(&frame).unwrap());
    }
    messages
}

#[test]
fn every_flushed_frame_decodes_on_arrival() {
    let mut compressor = Compressor::new();
    let mut decompressor = Decompressor::new();
    let mut reader = FrameReader::new();
    for message in all() {
        let mut chunk = Vec::new();
        compressor.compress(&message.to_frame().unwrap(), &mut chunk);
        assert!(chunk.ends_with(&[0, 0, 0xff, 0xff]), "sync flush marker");
        assert_eq!(receive(&mut decompressor, &mut reader, &chunk), vec![Some(message)]);
        assert_eq!(reader.buffered(), 0);
    }
}

#[test]
fn the_stream_remembers_earlier_frames() {
    let snapshot = scene().remove(0).to_frame().unwrap();
    let mut compressor = Compressor::new();
    let mut first = Vec::new();
    compressor.compress(&snapshot, &mut first);
    let mut second = Vec::new();
    compressor.compress(&snapshot, &mut second);
    // The repeat refers back to the first copy instead of compressing anew.
    assert!(second.len() * 4 < first.len(), "first {} second {}", first.len(), second.len());
}

#[test]
fn compressed_stream_split_at_every_offset_decodes_the_same() {
    let messages = [control(), input()].concat();
    let mut compressor = Compressor::new();
    let mut stream = Vec::new();
    for message in &messages {
        compressor.compress(&message.to_frame().unwrap(), &mut stream);
    }
    let expected: Vec<Option<Message>> = messages.into_iter().map(Some).collect();
    for split in 0..=stream.len() {
        let mut decompressor = Decompressor::new();
        let mut reader = FrameReader::new();
        let (a, b) = stream.split_at(split);
        let mut got = receive(&mut decompressor, &mut reader, a);
        got.extend(receive(&mut decompressor, &mut reader, b));
        assert_eq!(got, expected, "split at {split}");
    }
}

#[test]
fn decompression_output_is_bounded_per_call_and_pending_output_is_reported() {
    let big = vec![0u8; 1 << 20];
    let mut compressor = Compressor::new();
    let mut compressed = Vec::new();
    compressor.compress(&big, &mut compressed);
    assert!(compressed.len() < 8 << 10);
    let mut decompressor = Decompressor::new();
    let mut input = &compressed[..];
    let mut out = Vec::new();
    let mut calls = 0;
    let mut pending_without_input = false;
    loop {
        let before = out.len();
        let more = decompressor.decompress(&mut input, &mut out, 4096).unwrap();
        assert!(out.len() - before <= 4096);
        calls += 1;
        pending_without_input |= more && input.is_empty();
        if !more {
            break;
        }
    }
    assert_eq!(out, big);
    assert!(calls >= 256);
    // The input runs out while output is still pending, and the return
    // value is what tells the caller to keep going.
    assert!(pending_without_input);
}

#[test]
fn corrupt_and_ended_streams_fail() {
    let mut decompressor = Decompressor::new();
    let mut input = &[0xff, 0xff, 0xff, 0xff][..];
    assert_eq!(decompressor.decompress(&mut input, &mut Vec::new(), 1 << 20), Err(DeflateError::Corrupt));
    // A final empty stored block: the peer ended its stream.
    let mut decompressor = Decompressor::new();
    let mut input = &[0x01, 0x00, 0x00, 0xff, 0xff][..];
    assert_eq!(decompressor.decompress(&mut input, &mut Vec::new(), 1 << 20), Err(DeflateError::Ended));
}

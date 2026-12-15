// SPDX-License-Identifier: AGPL-3.0-only
//! Byte-level primitives: LEB128 varints, length-prefixed records, CRC-32C.
//!
//! Forward-compatibility rule used by every body in the format: a record is
//! `varint length` + fields in a fixed order. Readers decode the fields they
//! know and skip the rest of the record, so a newer writer may append fields.
//! Missing trailing fields decode as their default.

use alloc::string::String;
use alloc::vec::Vec;

use crate::Error;

pub(crate) fn put_u64(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(crate) fn put_i64(out: &mut Vec<u8>, value: i64) {
    put_u64(out, ((value << 1) ^ (value >> 63)) as u64);
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

pub(crate) fn put_str(out: &mut Vec<u8>, text: &str) {
    put_bytes(out, text.as_bytes());
}

/// Writes `varint length` + whatever `body` appends.
pub(crate) fn put_record(out: &mut Vec<u8>, body: impl FnOnce(&mut Vec<u8>)) {
    let mut inner = Vec::new();
    body(&mut inner);
    put_bytes(out, &inner);
}

/// A forward-only reader over one record body.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len()
    }

    pub(crate) fn u64(&mut self) -> Result<u64, Error> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.bytes.split_first().ok_or(Error::Truncated)?;
            self.bytes = rest;
            if shift == 63 && byte > 1 {
                return Err(Error::Malformed("varint overflows u64"));
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(Error::Malformed("varint longer than 10 bytes"))
    }

    pub(crate) fn i64(&mut self) -> Result<i64, Error> {
        let raw = self.u64()?;
        Ok(((raw >> 1) as i64) ^ -((raw & 1) as i64))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Error> {
        u32::try_from(self.u64()?).map_err(|_| Error::Malformed("value exceeds u32"))
    }

    pub(crate) fn u16(&mut self) -> Result<u16, Error> {
        u16::try_from(self.u64()?).map_err(|_| Error::Malformed("value exceeds u16"))
    }

    pub(crate) fn i32(&mut self) -> Result<i32, Error> {
        i32::try_from(self.i64()?).map_err(|_| Error::Malformed("value exceeds i32"))
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Error> {
        let (&byte, rest) = self.bytes.split_first().ok_or(Error::Truncated)?;
        self.bytes = rest;
        Ok(byte)
    }

    pub(crate) fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        if len > self.bytes.len() {
            return Err(Error::Truncated);
        }
        let (head, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(head)
    }

    pub(crate) fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let len = usize::try_from(self.u64()?).map_err(|_| Error::Truncated)?;
        self.take(len)
    }

    pub(crate) fn string(&mut self) -> Result<String, Error> {
        let bytes = self.bytes()?;
        core::str::from_utf8(bytes)
            .map(String::from)
            .map_err(|_| Error::Malformed("string is not UTF-8"))
    }

    /// A string kept to its first `limit` bytes, cut on a character
    /// boundary: text a reader holds in a long-lived state, which a crafted
    /// recording could make as long as a payload.
    pub(crate) fn text(&mut self, limit: usize) -> Result<String, Error> {
        let text = core::str::from_utf8(self.bytes()?).map_err(|_| Error::Malformed("string is not UTF-8"))?;
        let mut end = text.len().min(limit);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(String::from(&text[..end]))
    }

    /// The next length-prefixed record as its own cursor.
    pub(crate) fn record(&mut self) -> Result<Cursor<'a>, Error> {
        Ok(Cursor::new(self.bytes()?))
    }

    /// Trailing optional field: absent (older writer) decodes as `default`.
    pub(crate) fn u64_or(&mut self, default: u64) -> Result<u64, Error> {
        if self.is_empty() { Ok(default) } else { self.u64() }
    }
}

const fn crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

static CRC32C: [u32; 256] = crc32c_table();

/// Incremental CRC-32C (Castagnoli), as used by iSCSI and ext4 metadata.
#[derive(Clone, Copy)]
pub(crate) struct Crc32c(u32);

impl Crc32c {
    pub(crate) fn new() -> Self {
        Self(!0)
    }

    pub(crate) fn update(mut self, bytes: &[u8]) -> Self {
        for &byte in bytes {
            self.0 = CRC32C[((self.0 ^ u32::from(byte)) & 0xff) as usize] ^ (self.0 >> 8);
        }
        self
    }

    pub(crate) fn finish(self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_matches_the_rfc3720_check_value() {
        assert_eq!(Crc32c::new().update(b"123456789").finish(), 0xE306_9283);
    }

    #[test]
    fn varints_round_trip_at_the_edges() {
        for value in [0u64, 1, 127, 128, 16_383, 16_384, u64::from(u32::MAX), u64::MAX] {
            let mut out = Vec::new();
            put_u64(&mut out, value);
            assert_eq!(Cursor::new(&out).u64().unwrap(), value);
        }
        for value in [0i64, -1, 1, i64::MIN, i64::MAX] {
            let mut out = Vec::new();
            put_i64(&mut out, value);
            assert_eq!(Cursor::new(&out).i64().unwrap(), value);
        }
        assert!(Cursor::new(&[0xff; 11]).u64().is_err());
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! An adapter's messages, one line each, with a limit: a line without an
//! end would otherwise grow in memory until the machine has none.

use std::io::{BufRead, ErrorKind};

/// A line, at most. The largest honest one is an image block (8 MiB, a
/// third more as base64) or a tool call's whole content.
pub const MAX_LINE: usize = 32 * 1024 * 1024;

/// The lines of `reader`, without the ones past the limit, until it ends or
/// sends what isn't text.
pub struct Lines<R> {
    reader: R,
    /// Whose lines they are, for the log.
    name: String,
    most: usize,
}

impl<R: BufRead> Lines<R> {
    pub fn new(reader: R, name: &str) -> Self {
        Self { reader, name: name.to_owned(), most: MAX_LINE }
    }
}

impl<R: BufRead> Iterator for Lines<R> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        loop {
            let mut line = Vec::new();
            // Bytes of the line so far, kept or not.
            let mut size = 0usize;
            loop {
                let read = match self.reader.fill_buf() {
                    Ok(read) => read,
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                };
                let end = read.iter().position(|byte| *byte == b'\n');
                let taken = end.map_or(read.len(), |end| end + 1);
                size = size.saturating_add(taken);
                if size <= self.most {
                    line.extend_from_slice(&read[..taken]);
                } else {
                    line = Vec::new();
                }
                self.reader.consume(taken);
                if end.is_some() || taken == 0 {
                    break;
                }
            }
            match size {
                0 => return None,
                size if size <= self.most => return String::from_utf8(line).ok(),
                size => eprintln!("zydra agentd: {} sent a line of {size} bytes; dropped", self.name),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::*;

    /// A line past the limit is dropped whole, however it arrives, and the
    /// ones around it come as they were; so does a last one without an end.
    #[test]
    fn a_line_past_the_limit_is_dropped_and_the_next_one_is_read() {
        let text = format!("one\n{}\n12345678\n{}\nlast", "x".repeat(9), "y".repeat(100_000));
        for buffer in [1, 7, 4096] {
            let lines = Lines { most: 9, ..Lines::new(BufReader::with_capacity(buffer, text.as_bytes()), "test") };
            assert_eq!(lines.collect::<Vec<_>>(), ["one\n", "12345678\n", "last"], "read {buffer} bytes at a time");
        }
        // One that never ends holds no more than the limit.
        let endless = Lines { most: 9, ..Lines::new(BufReader::new(std::io::Read::take(std::io::repeat(b'z'), 50_000_000)), "test") };
        assert_eq!(endless.count(), 0);
    }
}

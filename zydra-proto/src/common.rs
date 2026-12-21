// SPDX-License-Identifier: AGPL-3.0-only
//! Types several families share: sizes, rectangles, colours and rows of
//! styled text.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// An sRGB colour.
pub type Rgb = [u8; 3];

/// An sRGB colour with straight alpha.
pub type Rgba = [u8; 4];

/// A viewer's or the desktop's size: cells across and down, and the pixel
/// size of one cell. A cell size of 0 means the client does not know it
/// (a plain text terminal).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

/// A terminal grid's size in cells.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
}

/// A rectangle in cells. Left and top may be negative (partly off screen).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u16,
    pub height: u16,
}

/// A rectangle in pixels of a window's surface.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// A cell inside a panel or a grid, from its top-left corner.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CellPoint {
    pub row: u16,
    pub col: u16,
}

/// A text colour. `Indexed` picks from the theme's 256-colour palette
/// (0 to 15 are the theme's own colours).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(Rgb),
}

/// SGR attribute bits of a [`Style`]. The values match the timeline
/// format's cell attributes.
pub mod attrs {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const UNDERLINE: u16 = 4;
    pub const REVERSE: u16 = 8;
    pub const DIM: u16 = 16;
    pub const STRIKE: u16 = 32;
}

/// How a run of cells looks. Colours are as shown: reverse video and
/// concealed text are already applied, so `REVERSE` only records the SGR.
/// Selection is not applied; the client draws it from the pane's selection.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    /// [`attrs`] bits.
    pub attrs: u16,
}

/// Consecutive cells with one style.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub style: Style,
    /// The cells' graphemes in order. A wide grapheme covers two cells and
    /// appears once.
    pub text: String,
    /// Cells the run covers. A client whose width table disagrees with the
    /// text pads or clips the run to this width, so later runs stay in place.
    pub cols: u16,
    /// Hyperlink id from the pane's link table, 0 for none. Panels send 0.
    pub link: u32,
}

/// One row of cells. Cells past the last run are blank in the default
/// style.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub runs: Vec<Run>,
    /// The row continues on the next one (a soft wrap), so copying joins
    /// them without a line break.
    pub wrapped: bool,
}

impl Row {
    /// Cells the row's runs cover; the rest of the row is blank. Summed in
    /// `u64`, so a hostile row cannot overflow it.
    pub fn cols(&self) -> u64 {
        self.runs.iter().map(|run| u64::from(run.cols)).sum()
    }
}

/// Byte buffers as postcard byte strings: a varint length and the raw
/// bytes, the same wire form as a sequence of `u8`, decoded in one copy.
pub(crate) mod bytes {
    use alloc::vec::Vec;
    use core::fmt;
    use serde::de::{Deserializer, Error, SeqAccess, Visitor};
    use serde::Serializer;

    pub fn serialize<S: Serializer>(bytes: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        deserializer.deserialize_byte_buf(BytesVisitor)
    }

    struct BytesVisitor;

    impl<'de> Visitor<'de> for BytesVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("bytes")
        }

        fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Vec<u8>, E> {
            Ok(bytes.to_vec())
        }

        fn visit_byte_buf<E: Error>(self, bytes: Vec<u8>) -> Result<Vec<u8>, E> {
            Ok(bytes)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
            let mut bytes = Vec::new();
            while let Some(byte) = seq.next_element()? {
                bytes.push(byte);
            }
            Ok(bytes)
        }
    }
}

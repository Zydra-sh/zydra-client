// SPDX-License-Identifier: AGPL-3.0-only
//! QR codes for the Zydra menu's "Continue from your phone"
//! (`Decoration::Qr`). The desktop sends the code's modules when it has a
//! code of its own; with `span` 0 and no modules the code is the client's
//! own address, which the desktop does not know: the web app, `/view` on
//! the host this client reached. It holds no secret (the phone signs in
//! after it). Encoded as the guest encodes its codes (`ui/panel.rs`
//! `QrPattern`: error correction level L, a quiet zone of two modules).

/// Light modules around the code, on each side.
const QUIET: u16 = 2;
/// The largest code a decoration may carry: a side of 256 modules.
const MAX_SPAN: u16 = 256;

/// A QR code with its quiet zone: `span` modules a side.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Code {
    span: u16,
    /// Row by row, true for a dark module.
    dark: Vec<bool>,
}

impl Code {
    /// The code for `text`; `None` when it does not fit a QR code.
    pub fn encode(text: &str) -> Option<Self> {
        let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L).ok()?;
        let width = u16::try_from(code.width()).ok()?;
        let span = width + 2 * QUIET;
        let colors = code.to_colors();
        let dark = (0..span)
            .flat_map(|y| (0..span).map(move |x| (x, y)))
            .map(|(x, y)| match (x.checked_sub(QUIET), y.checked_sub(QUIET)) {
                (Some(x), Some(y)) if x < width && y < width => colors[usize::from(y) * usize::from(width) + usize::from(x)] == qrcode::Color::Dark,
                _ => false,
            })
            .collect();
        Some(Self { span, dark })
    }

    /// The code a decoration carries: `span` modules a side, one bit each
    /// from the high bit of each byte, a set bit dark. `None` for none or a
    /// malformed one.
    pub fn from_wire(span: u16, modules: &[u8]) -> Option<Self> {
        let count = usize::from(span) * usize::from(span);
        if span == 0 || span > MAX_SPAN || modules.len() * 8 < count {
            return None;
        }
        let dark = (0..count).map(|index| modules[index / 8] & (0x80 >> (index % 8)) != 0).collect();
        Some(Self { span, dark })
    }

    /// The code of this client's own address: the web app on `host`.
    pub fn own(host: &str) -> Option<Self> {
        Self::encode(&format!("https://{host}/view"))
    }

    /// Whether the module at `x`, `y` is dark.
    pub fn dark(&self, x: u16, y: u16) -> bool {
        x < self.span && y < self.span && self.dark[usize::from(y) * usize::from(self.span) + usize::from(x)]
    }

    /// The cells the code takes as text: a column per module, two modules
    /// a row (half blocks).
    pub fn text_size(&self) -> (u16, u16) {
        (self.span, self.span.div_ceil(2))
    }

    /// Row `row` of the code as text ([`Code::text_size`]): an upper half
    /// block per module pair, drawn dark (the foreground) on light.
    pub fn text_row(&self, row: u16) -> impl Iterator<Item = &'static str> + '_ {
        (0..self.span).map(move |x| match (self.dark(x, row * 2), self.dark(x, row * 2 + 1)) {
            (true, true) => "\u{2588}",
            (true, false) => "\u{2580}",
            (false, true) => "\u{2584}",
            (false, false) => " ",
        })
    }

    /// The code as RGBA, `width` by `height` pixels: whole pixels per
    /// module, black on its white square centred, `ground` around it.
    pub fn rgba(&self, width: u32, height: u32, ground: [u8; 4]) -> Vec<u8> {
        let span = u32::from(self.span);
        let module = (width.min(height) / span).max(1);
        let side = module * span;
        let (left, top) = (width.saturating_sub(side) / 2, height.saturating_sub(side) / 2);
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let inside = (left..left + side).contains(&x) && (top..top + side).contains(&y);
                let pixel = if !inside {
                    ground
                } else if self.dark(((x - left) / module) as u16, ((y - top) / module) as u16) {
                    [0, 0, 0, 255]
                } else {
                    [255; 4]
                };
                rgba.extend_from_slice(&pixel);
            }
        }
        rgba
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_code_is_the_web_app_on_the_host_with_a_quiet_zone() {
        let code = Code::own("zydra.sh").unwrap();
        assert_eq!(code, Code::encode("https://zydra.sh/view").unwrap());
        let width = qrcode::QrCode::with_error_correction_level("https://zydra.sh/view", qrcode::EcLevel::L).unwrap().width() as u16;
        assert_eq!(code.span, width + 4);
        assert!((0..code.span).all(|i| !code.dark(i, 0) && !code.dark(0, i) && !code.dark(i, 1)), "the quiet zone is light");
        assert!(code.dark(2, 2), "a finder pattern's corner");
    }

    #[test]
    fn a_wire_code_reads_its_bits_from_the_high_bit_and_refuses_short_data() {
        let code = Code::from_wire(3, &[0b1000_0000, 0b1000_0000]).unwrap();
        assert!(code.dark(0, 0) && code.dark(2, 2) && !code.dark(1, 0));
        assert!(Code::from_wire(3, &[0]).is_none());
        assert!(Code::from_wire(0, &[]).is_none());
    }

    #[test]
    fn text_rows_pair_the_modules_and_pixels_square_them() {
        let code = Code::from_wire(2, &[0b1001_0000]).unwrap();
        assert_eq!(code.text_size(), (2, 1));
        assert_eq!(code.text_row(0).collect::<String>(), "\u{2580}\u{2584}");
        let rgba = code.rgba(6, 4, [9, 9, 9, 255]);
        // Modules of 2 px in a 4 px square, a pixel of ground either side.
        assert_eq!(&rgba[..4], &[9, 9, 9, 255]);
        assert_eq!(&rgba[4..8], &[0, 0, 0, 255]);
        assert_eq!(&rgba[(2 * 6 + 1) * 4..][..4], &[255; 4]);
    }
}

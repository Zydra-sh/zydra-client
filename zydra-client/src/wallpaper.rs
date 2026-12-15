// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's wallpaper picture, chosen as the SSH compositor chooses it
//! (`compositor/cosmoja.rs`: `choose`, `load_wallpaper`): a built-in one by
//! its id in the theme's cut (the guest's wallpaper package installs
//! `<id>-dark.jpg` and `<id>-light.jpg`), the user's own picture (`user`:
//! the JPEG the guest sends once, `cosmoja::Picture`), and `desktop-paint`'s
//! built-in gradient for an empty or unknown id or a picture that does not
//! decode. While the user's picture has not come yet the wallpaper on
//! screen stays.
//!
//! The built-in pictures are the guest's own (nix/wallpapers; sources and
//! licences in `assets/wallpapers/CREDITS`), cut to 1920x1080 for the
//! binary's size, 2.7 MB for the twelve: `magick <id>-<cut>.jpg -resize
//! 1920x1080 -quality 85 -sampling-factor 4:2:0 -strip`. A wallpaper is
//! scaled to cover the screen, so a larger screen shows them a little soft.

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use zydra_desktop_paint::cosmoja::wallpaper::builtin;
use zydra_desktop_paint::frame::PixelFrame;
use zydra_proto::cosmoja::{PICTURE_LONG_SIDE, Picture, Wallpaper};

/// The id the user's own picture goes by (`Wallpaper.id`).
pub const USER: &str = "user";

/// The built-in wallpapers by id: the dark cut, then the light one.
const BUILT_IN: [(&str, &[u8], &[u8]); 6] = [
    ("jacaranda", include_bytes!("../assets/wallpapers/jacaranda-dark.jpg"), include_bytes!("../assets/wallpapers/jacaranda-light.jpg")),
    ("lavender", include_bytes!("../assets/wallpapers/lavender-dark.jpg"), include_bytes!("../assets/wallpapers/lavender-light.jpg")),
    ("contours", include_bytes!("../assets/wallpapers/contours-dark.jpg"), include_bytes!("../assets/wallpapers/contours-light.jpg")),
    ("dunes", include_bytes!("../assets/wallpapers/dunes-dark.jpg"), include_bytes!("../assets/wallpapers/dunes-light.jpg")),
    ("dusk", include_bytes!("../assets/wallpapers/dusk-dark.jpg"), include_bytes!("../assets/wallpapers/dusk-light.jpg")),
    ("grid", include_bytes!("../assets/wallpapers/grid-dark.jpg"), include_bytes!("../assets/wallpapers/grid-light.jpg")),
];

/// The largest side a picture may have to be decoded: the guest's own
/// pictures are 1920 wide here, the user's at most [`PICTURE_LONG_SIDE`].
const MAX_SIDE: usize = 1 << 12;

/// A wallpaper to show: the name its covered pixels are kept by, and where
/// they come from.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice<'a> {
    /// Kept by the painter with the screen's size; a new name draws anew.
    pub name: String,
    dark: bool,
    source: Source<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source<'a> {
    Builtin(&'static [u8]),
    User(&'a [u8]),
    Gradient,
    /// The user's picture has not come yet: what is on screen stays.
    Shown,
}

/// The wallpaper `wallpaper` names, with the user's `picture` the mirror
/// holds. `shown` is the name of the one on screen.
pub fn choose<'a>(wallpaper: &Wallpaper, picture: Option<&'a Picture>, shown: Option<&str>) -> Choice<'a> {
    let dark = wallpaper.dark;
    let gradient = || Choice { name: format!("-{dark}"), dark, source: Source::Gradient };
    if wallpaper.id == USER {
        return match picture.filter(|picture| picture.id == wallpaper.image && picture.id != 0) {
            Some(picture) => Choice { name: format!("{USER}#{}", picture.id), dark, source: Source::User(&picture.data) },
            None => match shown {
                Some(shown) => Choice { name: shown.to_owned(), dark, source: Source::Shown },
                None => gradient(),
            },
        };
    }
    match BUILT_IN.iter().find(|(id, ..)| *id == wallpaper.id) {
        Some((id, dark_cut, light_cut)) => Choice { name: format!("{id}-{dark}"), dark, source: Source::Builtin(if dark { dark_cut } else { light_cut }) },
        None => gradient(),
    }
}

impl Choice<'_> {
    /// Its pixels: the picture decoded, else the built-in gradient (as the
    /// guest shows one that does not load). For one that keeps the
    /// wallpaper on screen the painter asks this only when it holds
    /// nothing at this size: the gradient then.
    pub fn picture(&self) -> PixelFrame {
        match self.source {
            Source::Builtin(data) | Source::User(data) => decode(data).unwrap_or_else(|| builtin(self.dark)),
            Source::Gradient | Source::Shown => builtin(self.dark),
        }
    }
}

/// A JPEG's pixels as an opaque frame, `None` when it does not decode or
/// is larger than [`MAX_SIDE`] a side.
pub fn decode(data: &[u8]) -> Option<PixelFrame> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(MAX_SIDE).set_max_height(MAX_SIDE);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    let rgba = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    if rgba.len() != width * height * 4 {
        return None;
    }
    PixelFrame::new(u32::try_from(width).ok()?, u32::try_from(height).ok()?, rgba.into()).ok()
}

const _: () = assert!(PICTURE_LONG_SIDE as usize <= MAX_SIDE);

#[cfg(test)]
mod tests {
    use super::*;

    fn wallpaper(id: &str, dark: bool, image: u32) -> Wallpaper {
        Wallpaper { id: id.into(), dark, image }
    }

    /// Every built-in decodes to the size it was cut to.
    #[test]
    fn every_built_in_cut_decodes() {
        for (id, dark, light) in BUILT_IN {
            for data in [dark, light] {
                let frame = decode(data).unwrap_or_else(|| panic!("{id}"));
                assert_eq!((frame.width(), frame.height()), (1920, 1080), "{id}");
                assert!(frame.rgba().chunks_exact(4).all(|pixel| pixel[3] == 255), "{id}: opaque");
            }
        }
    }

    /// The guest's names: `<id>-<dark>` for a built-in in the theme's cut,
    /// the gradient for an empty or unknown id.
    #[test]
    fn a_built_in_is_chosen_by_its_id_in_the_themes_cut() {
        let dark = choose(&wallpaper("dunes", true, 0), None, None);
        let light = choose(&wallpaper("dunes", false, 0), None, None);
        assert_eq!((dark.name.as_str(), light.name.as_str()), ("dunes-true", "dunes-false"));
        assert_ne!(dark.picture().rgba(), light.picture().rgba());
        // The dark cut of dunes is darker.
        let mean = |frame: &PixelFrame| frame.rgba().iter().map(|byte| u64::from(*byte)).sum::<u64>() / frame.rgba().len() as u64;
        assert!(mean(&dark.picture()) < mean(&light.picture()));
        for id in ["", "nope", "../jacaranda"] {
            let chosen = choose(&wallpaper(id, true, 0), None, None);
            assert_eq!(chosen.picture().rgba(), builtin(true).rgba(), "{id:?}: the gradient");
        }
    }

    /// The user's picture once the mirror holds the one the layout names;
    /// until then the wallpaper on screen; a picture that does not decode
    /// shows the gradient.
    #[test]
    fn the_users_picture_shows_once_it_came() {
        let jpeg = BUILT_IN[4].1;
        let picture = Picture { id: 7, data: jpeg.to_vec() };
        let chosen = choose(&wallpaper(USER, true, 7), Some(&picture), Some("dunes-true"));
        assert_eq!(chosen.name, "user#7");
        assert_eq!(chosen.picture().rgba(), decode(jpeg).unwrap().rgba());
        let waiting = choose(&wallpaper(USER, true, 8), Some(&picture), Some("dunes-true"));
        assert_eq!(waiting.name, "dunes-true", "the one on screen stays");
        assert_eq!(choose(&wallpaper(USER, true, 8), Some(&picture), None).name, "-true", "nothing held: the gradient");
        let broken = Picture { id: 9, data: b"\xff\xd8 not a jpeg".to_vec() };
        let chosen = choose(&wallpaper(USER, false, 9), Some(&broken), None);
        assert_eq!(chosen.picture().rgba(), builtin(false).rgba());
    }
}

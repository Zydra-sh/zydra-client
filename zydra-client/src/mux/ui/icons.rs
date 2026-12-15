// SPDX-License-Identifier: AGPL-3.0-only
//! The Apps rows' icons: a desktop entry's `Icon` (a name in the icon
//! theme, or a file) found as the freedesktop icon theme rules say (the
//! user's theme, then hicolor, the size nearest the row's first, then
//! `pixmaps`), as the guest's launcher finds them (`picker/icons.rs`), and
//! drawn at the launcher's icon size: a PNG scaled with area averaging, an
//! SVG rendered (resvg). Each lookup is kept for the server's life.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_SIDE: u32 = 1024;

/// An icon's pixels, `side` x `side` RGBA (straight alpha).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon {
    pub side: u32,
    pub rgba: Vec<u8>,
}

/// Each name and size looked up, found or not.
type Found = HashMap<(String, u32), Option<Icon>>;

static CACHE: Mutex<Option<Found>> = Mutex::new(None);
/// Where icons are and the themes to look in, read once.
static PLACES: std::sync::LazyLock<(Vec<PathBuf>, Vec<PathBuf>, Vec<String>)> =
    std::sync::LazyLock::new(|| (icon_dirs(), super::cloud::data_dirs().into_iter().map(|dir| dir.join("pixmaps")).collect(), themes()));

/// The icon `name` (`Icon=`) at `side` pixels, None when none is found or
/// it does not decode. Kept once looked up.
pub fn icon(name: &str, side: u32) -> Option<Icon> {
    if name.is_empty() || side == 0 {
        return None;
    }
    let key = (name.to_owned(), side);
    if let Some(found) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).get(&key) {
        return found.clone();
    }
    let (icon_dirs, pixmap_dirs, themes) = &*PLACES;
    let found = find(name, side, icon_dirs, pixmap_dirs, themes);
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).insert(key, found.clone());
    found
}

/// `$HOME/.icons`, then each data directory's `icons`.
fn icon_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    home.map(|home| home.join(".icons")).into_iter().chain(super::cloud::data_dirs().into_iter().map(|dir| dir.join("icons"))).collect()
}

/// The user's icon theme (GNOME's setting) and what it inherits, then
/// hicolor, the theme every app installs into.
fn themes() -> Vec<String> {
    let mut themes = Vec::new();
    let user = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().trim_matches('\'').to_owned())
        .filter(|theme| !theme.is_empty());
    let mut queue: Vec<String> = user.into_iter().collect();
    while let Some(theme) = queue.pop() {
        if themes.contains(&theme) || themes.len() >= 8 {
            continue;
        }
        let inherits = icon_dirs().iter().find_map(|dir| fs::read_to_string(dir.join(&theme).join("index.theme")).ok()).and_then(|index| {
            index.lines().find_map(|line| line.trim().strip_prefix("Inherits=").map(|list| list.split(',').map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()).collect::<Vec<_>>()))
        });
        themes.push(theme);
        queue.extend(inherits.unwrap_or_default().into_iter().rev());
    }
    themes.retain(|theme| theme != "hicolor");
    themes.push("hicolor".into());
    themes
}

/// The size directories to try for `side`: that size and larger first
/// (scaled down stays sharp), the scalable art, then smaller.
fn sizes(side: u32) -> Vec<String> {
    const SIZES: [u32; 13] = [16, 22, 24, 32, 36, 48, 64, 72, 96, 128, 192, 256, 512];
    let mut out: Vec<String> = SIZES.iter().filter(|size| **size >= side).map(|size| format!("{size}x{size}")).collect();
    out.push("scalable".into());
    out.extend(SIZES.iter().rev().filter(|size| **size < side).map(|size| format!("{size}x{size}")));
    out
}

fn find(name: &str, side: u32, icon_dirs: &[PathBuf], pixmap_dirs: &[PathBuf], themes: &[String]) -> Option<Icon> {
    let path = Path::new(name);
    if path.is_absolute() {
        return load(path, side);
    }
    let name = ["png", "svg", "xpm"].iter().find_map(|extension| name.strip_suffix(extension).and_then(|stem| stem.strip_suffix('.'))).unwrap_or(name);
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return None;
    }
    let sizes = sizes(side);
    for theme in themes {
        for size in &sizes {
            for base in icon_dirs {
                for extension in ["png", "svg"] {
                    // `48x48/apps/NAME` (hicolor, Adwaita, Papirus) and
                    // `apps/48/NAME` (Breeze).
                    let number = size.split('x').next().unwrap_or(size);
                    for candidate in [base.join(theme).join(size).join("apps"), base.join(theme).join("apps").join(number)] {
                        let file = candidate.join(format!("{name}.{extension}"));
                        if file.is_file()
                            && let Some(icon) = load(&file, side)
                        {
                            return Some(icon);
                        }
                    }
                }
            }
        }
    }
    pixmap_dirs.iter().chain(icon_dirs).flat_map(|dir| ["png", "svg"].map(|extension| dir.join(format!("{name}.{extension}")))).find_map(|file| load(&file, side))
}

fn load(path: &Path, side: u32) -> Option<Icon> {
    // Non-blocking: a FIFO named like an icon does not stall the server.
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes).ok()?;
    let icon = if path.extension().is_some_and(|extension| extension == "svg") { svg(&bytes, side)? } else { png(&bytes, side)? };
    icon.rgba.chunks_exact(4).any(|pixel| pixel[3] != 0).then_some(icon)
}

/// An SVG rendered `side` pixels square, fitted and centred; it reads no
/// other file.
fn svg(bytes: &[u8], side: u32) -> Option<Icon> {
    use resvg::{tiny_skia, usvg};
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let tree = usvg::Tree::from_data(bytes, &options).ok()?;
    let size = tree.size();
    let edge = side as f32;
    let scale = (edge / size.width()).min(edge / size.height());
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate((edge - size.width() * scale) / 2.0, (edge - size.height() * scale) / 2.0);
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect();
    Some(Icon { side, rgba })
}

/// A PNG at `side` pixels square: fitted and centred, area-averaged when
/// it shrinks (in premultiplied alpha, so clear pixels add no colour),
/// nearest when it grows.
fn png(bytes: &[u8], side: u32) -> Option<Icon> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return None;
    }
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(info.buffer_size());
    let pixels = (width * height) as usize;
    let source: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer.chunks_exact(3).take(pixels).flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buffer.chunks_exact(2).take(pixels).flat_map(|pair| [pair[0], pair[0], pair[0], pair[1]]).collect(),
        png::ColorType::Grayscale => buffer.iter().take(pixels).flat_map(|grey| [*grey, *grey, *grey, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some(Icon { side, rgba: fit(&source, width, height, side) })
}

/// `source` (`width` x `height` RGBA) fitted into `side` x `side`.
fn fit(source: &[u8], width: u32, height: u32, side: u32) -> Vec<u8> {
    let scale = (f64::from(side) / f64::from(width)).min(f64::from(side) / f64::from(height));
    let (w, h) = (((f64::from(width) * scale).round() as u32).clamp(1, side), ((f64::from(height) * scale).round() as u32).clamp(1, side));
    let (left, top) = ((side - w) / 2, (side - h) / 2);
    let mut out = vec![0u8; (side * side * 4) as usize];
    for y in 0..h {
        let (y0, y1) = ((y * height / h), ((y + 1) * height / h).max(y * height / h + 1));
        for x in 0..w {
            let (x0, x1) = ((x * width / w), ((x + 1) * width / w).max(x * width / w + 1));
            let mut sum = [0u64; 4];
            for sy in y0..y1.min(height) {
                for sx in x0..x1.min(width) {
                    let pixel = &source[((sy * width + sx) * 4) as usize..][..4];
                    let alpha = u64::from(pixel[3]);
                    sum[0] += u64::from(pixel[0]) * alpha;
                    sum[1] += u64::from(pixel[1]) * alpha;
                    sum[2] += u64::from(pixel[2]) * alpha;
                    sum[3] += alpha;
                }
            }
            let count = u64::from((y1.min(height) - y0) * (x1.min(width) - x0)).max(1);
            let at = (((top + y) * side + left + x) * 4) as usize;
            if let (Some(red), Some(green), Some(blue)) = (sum[0].checked_div(sum[3]), sum[1].checked_div(sum[3]), sum[2].checked_div(sum[3])) {
                out[at..at + 3].copy_from_slice(&[red as u8, green as u8, blue as u8]);
            }
            out[at + 3] = (sum[3] / count) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_file(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(rgba).unwrap();
        bytes
    }

    #[test]
    fn a_theme_icon_is_found_by_name_at_the_nearest_larger_size_and_scaled_to_the_row() {
        let dir = std::env::temp_dir().join(format!("zydra-icons-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let apps = dir.join("hicolor/64x64/apps");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("thing.png"), png_file(64, 64, &[200u8; 64 * 64 * 4])).unwrap();
        let small = dir.join("hicolor/16x16/apps");
        fs::create_dir_all(&small).unwrap();
        fs::write(small.join("thing.png"), png_file(16, 16, &[10u8; 16 * 16 * 4])).unwrap();
        let icon = find("thing", 26, std::slice::from_ref(&dir), &[], &["hicolor".into()]).unwrap();
        assert_eq!((icon.side, icon.rgba.len()), (26, 26 * 26 * 4));
        assert_eq!(&icon.rgba[..4], &[200, 200, 200, 200], "the 64 px picture, averaged down");
        assert!(find("missing", 26, std::slice::from_ref(&dir), &[], &["hicolor".into()]).is_none());
        let svg_dir = dir.join("hicolor/scalable/apps");
        fs::create_dir_all(&svg_dir).unwrap();
        fs::write(svg_dir.join("round.svg"), br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##).unwrap();
        let round = find("round", 20, std::slice::from_ref(&dir), &[], &["hicolor".into()]).unwrap();
        assert_eq!(&round.rgba[..4], &[255, 0, 0, 255]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_go_larger_first_then_scalable_then_smaller() {
        assert_eq!(sizes(30)[..3], ["32x32".to_owned(), "36x36".to_owned(), "48x48".to_owned()]);
        let all = sizes(30);
        let scalable = all.iter().position(|size| size == "scalable").unwrap();
        assert_eq!(all[scalable + 1], "24x24");
    }
}

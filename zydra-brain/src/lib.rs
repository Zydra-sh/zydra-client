// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra brain`: ZPKM's Brain in 3D. The notes in `~/notes` (Denote files)
//! are points in space, linked notes are joined, keyword clouds take the
//! desktop palette's colours and the notes the agent touched lately glow in
//! its accent. The graph turns slowly; drag turns it, the wheel zooms,
//! hovering names a note, clicking focuses one and a second click opens it
//! in Notes.
//!
//! Everything is drawn on the CPU (no GPU on the smaller plans) and shown as
//! a Kitty graphics image in the terminal window it runs in, which works in
//! the local desktop's windows, the guest desktop's terminals and Kitty
//! itself.
//!
//! `zydra brain --json` prints the graph; `--shot FILE` draws one picture;
//! `--bench N` times N frames.

mod open;
mod render;
mod scene;
mod term;
mod text;
mod view;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use zydra_agentd::notes::Notes;

pub use open::Opener;
use scene::{Palette, Scene};
use view::View;

const USAGE: &str = "zydra brain [--dir DIR]: your notes and their links as a turning 3D graph, in this terminal (Kitty graphics)
  --json             print the graph (notes, links, missing targets) and exit
  --shot FILE.png    draw one picture to FILE.png (--size WxH, --yaw R, --focus ID, --hover ID)
  --bench N          draw N frames turning and print the times (--size WxH)";

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0))
}

#[derive(Default)]
struct Options {
    dir: Option<PathBuf>,
    json: bool,
    shot: Option<PathBuf>,
    bench: Option<usize>,
    size: Option<(usize, usize)>,
    yaw: Option<f32>,
    focus: Option<String>,
    hover: Option<String>,
}

fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.iter().map(|arg| arg.to_str().ok_or("arguments must be UTF-8"));
    while let Some(arg) = args.next() {
        let arg = arg?;
        let mut value = |name: &str| args.next().unwrap_or(Err("")).map_err(|_| format!("{name} needs a value"));
        match arg {
            "--dir" => options.dir = Some(PathBuf::from(value("--dir")?)),
            "--json" => options.json = true,
            "--shot" => options.shot = Some(PathBuf::from(value("--shot")?)),
            "--bench" => options.bench = Some(value("--bench")?.parse().map_err(|_| "--bench N: a number of frames")?),
            "--size" => {
                let size = value("--size")?;
                let (w, h) = size.split_once('x').ok_or("--size WxH")?;
                options.size = Some((w.parse().map_err(|_| "--size WxH")?, h.parse().map_err(|_| "--size WxH")?));
            }
            "--yaw" => options.yaw = Some(value("--yaw")?.parse().map_err(|_| "--yaw: radians")?),
            "--focus" => options.focus = Some(value("--focus")?.to_owned()),
            "--hover" => options.hover = Some(value("--hover")?.to_owned()),
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(options)
}

/// `zydra brain ARGS`. `font` is the desktop's JetBrains Mono; `opener` how
/// this desktop opens a note's window.
pub fn main(args: &[OsString], font: &[u8], opener: Opener) -> ExitCode {
    let options = match parse(args) {
        Ok(options) => options,
        Err(error) => {
            if !error.is_empty() {
                eprintln!("zydra brain: {error}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(if error.is_empty() { 0 } else { 2 });
        }
    };
    let dir = options.dir.clone().unwrap_or_else(view::notes_dir);
    let notes = Notes::plain(dir.clone());
    let started = Instant::now();
    let graph = notes.graph();
    let read = started.elapsed();
    if options.json {
        println!("{}", serde_json::to_string(&graph).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    let text = match text::Text::new(font) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("zydra brain: {error}");
            return ExitCode::FAILURE;
        }
    };
    if options.shot.is_some() || options.bench.is_some() {
        let (width, height) = options.size.unwrap_or((1911, 1073));
        let palette = Palette::DARK;
        let mut scene = Scene::new(graph, &palette, now());
        let laid = Instant::now();
        scene.settle();
        let layout = laid.elapsed();
        let index = |id: &Option<String>| id.as_ref().and_then(|id| scene.graph.notes.iter().position(|note| &note.id == id)).map(|index| index as u32);
        let (focus, hover) = (index(&options.focus), index(&options.hover));
        let mut view = View::new(scene, notes, opener, text, palette, width, height);
        if let Some(path) = &options.shot {
            view.pose(options.yaw.unwrap_or(0.5), focus, hover);
            view.draw(Instant::now());
            let (rgb, w, h) = view.rgb();
            if let Err(error) = std::fs::write(path, term::png(rgb, w, h)) {
                eprintln!("zydra brain: {}: {error}", path.display());
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        let frames = options.bench.unwrap_or(0).max(1);
        let scene = view.scene();
        println!("{} notes, {} links: read {:.1} ms, layout {:.1} ms to rest", scene.nodes.len(), scene.graph.links.len(), read.as_secs_f64() * 1e3, layout.as_secs_f64() * 1e3);
        let (mut draw, mut encode, mut bytes) = (Vec::new(), Vec::new(), 0usize);
        for frame in 0..frames {
            view.pose(0.5 + frame as f32 * 0.008, None, None);
            let t = Instant::now();
            view.draw(Instant::now());
            draw.push(t.elapsed().as_secs_f64() * 1e3);
            let (rgb, w, h) = view.rgb();
            let t = Instant::now();
            let png = term::png(rgb, w, h);
            let encoded = term::base64(&png);
            encode.push(t.elapsed().as_secs_f64() * 1e3);
            bytes += encoded.len();
        }
        let stats = |times: &mut Vec<f64>| {
            times.sort_by(f64::total_cmp);
            (times.iter().sum::<f64>() / times.len() as f64, times[(times.len() * 95 / 100).min(times.len() - 1)])
        };
        let (d, e) = (stats(&mut draw), stats(&mut encode));
        println!("{width}x{height}, {frames} frames: draw {:.1} ms (p95 {:.1}), PNG+base64 {:.1} ms (p95 {:.1}), {} KiB a frame direct, {} KiB raw (shared memory)", d.0, d.1, e.0, e.1, bytes / frames / 1024, width * height * 3 / 1024);
        return ExitCode::SUCCESS;
    }
    let mut term = match term::Term::open() {
        Ok(term) => term,
        Err(error) => {
            eprintln!("zydra brain: {error}");
            return ExitCode::FAILURE;
        }
    };
    let palette = term.answers.palette();
    let scene = Scene::new(graph, &palette, now());
    let size = term.size();
    let mut view = View::new(scene, notes, opener, text, palette, size.width as usize, size.height as usize);
    let result = view.run(&mut term);
    drop(term);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof || error.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zydra brain: {error}");
            ExitCode::FAILURE
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! Pictures and videos an answer references (`![caption](src)`,
//! [`zydra_agent_ui::rich`]): where `src` may point, how it is decoded,
//! and agentd's cache of decoded copies.
//!
//! - A local `src` is allowed only inside the session's cwd, the home
//!   (through a hidden directory only inside the cwd) or the temp dir,
//!   after symlinks, and only a regular file under the size caps.
//! - A remote one is fetched only after the user clicks its row.
//! - Decoding runs in a child process (`agentd decode`) with memory, CPU
//!   and wall-clock limits. It writes raw RGBA frames back to back, which
//!   the desktop reads with no decoder of its own.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

mod fetch;

use fetch::{Address, Net, fetch};
use sha2::{Digest, Sha256};
use zydra_agent_ui::wire::{FromAgentd, Item, Media, MediaKind, MediaState};

/// What a machine may decode. A small machine (a 1 GiB demo) gets lower
/// caps: decoding there could push the VM out of memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// A picture file, at most.
    pub image_file: u64,
    /// A picture's pixels, at most, before it is decoded.
    pub image_pixels: u64,
    /// The decoded copy's long side, at most.
    pub image_side: u32,
    /// A video file, at most; 0: no videos.
    pub video_file: u64,
    pub video_seconds: u32,
    pub video_fps: u32,
    pub video_side: u32,
    pub video_frames: u32,
    /// Pixels of a video's frames, at most, before it is decoded.
    pub video_pixels: u64,
    /// ffmpeg's decoder threads: each holds frames of its own.
    pub video_threads: u32,
    /// A picture decoder's address space.
    pub memory: u64,
    /// A video decoder's data (its private writable memory), and its address
    /// space: ffmpeg's libraries alone map over 200 MiB.
    pub video_data: u64,
    pub video_space: u64,
    /// The decoder's wall clock (its CPU limit is the same in seconds).
    pub time: Duration,
}

const MIB: u64 = 1024 * 1024;

impl Caps {
    pub const NORMAL: Self = Self {
        image_file: 8 * MIB,
        image_pixels: 40_000_000,
        image_side: 1600,
        video_file: 50 * MIB,
        video_seconds: 10,
        video_fps: 8,
        video_side: 480,
        video_frames: 80,
        video_pixels: 8192 * 4320,
        video_threads: 2,
        memory: 1024 * MIB,
        video_data: 1024 * MIB,
        video_space: 4096 * MIB,
        time: Duration::from_secs(30),
    };

    /// Under 1.5 GiB of memory (the demo's 1 GiB shape). With one thread a
    /// 4K clip (H.264, HEVC, VP9, AV1) needs at most 176 MiB of data and
    /// peaks at 165 MiB resident (ffmpeg 9.0, 2026-12-22); a larger one is
    /// refused by its size.
    pub const SMALL: Self = Self {
        image_file: 8 * MIB,
        image_pixels: 16_000_000,
        image_side: 1024,
        video_file: 20 * MIB,
        video_seconds: 6,
        video_fps: 4,
        video_side: 320,
        video_frames: 24,
        video_pixels: 4096 * 2160,
        video_threads: 1,
        memory: 256 * MIB,
        video_data: 256 * MIB,
        video_space: 1024 * MIB,
        time: Duration::from_secs(20),
    };

    /// This machine's caps, from its memory.
    pub fn here() -> Self {
        let total = std::fs::read_to_string("/proc/meminfo").ok().and_then(|info| {
            let line = info.lines().find(|line| line.starts_with("MemTotal:"))?;
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        });
        match total {
            Some(kib) if kib * 1024 < 1536 * MIB => Self::SMALL,
            _ => Self::NORMAL,
        }
    }

    fn args(&self) -> Vec<String> {
        [self.image_pixels, u64::from(self.image_side), u64::from(self.video_seconds), u64::from(self.video_fps), u64::from(self.video_side), u64::from(self.video_frames), self.memory, self.video_pixels, u64::from(self.video_threads)].iter().map(u64::to_string).collect()
    }

    /// The resource limits a decoder of `kind` runs under besides its CPU
    /// time. None on macOS: it refuses an address space below what is mapped
    /// already (hundreds of GB on Apple silicon), so no decoder would start;
    /// there the caps, the CPU time and the wall clock hold.
    fn limits(&self, kind: MediaKind) -> Vec<(i32, u64)> {
        if cfg!(target_os = "macos") {
            return Vec::new();
        }
        match kind {
            MediaKind::Image => vec![(libc::RLIMIT_AS as i32, self.memory)],
            MediaKind::Video => vec![(libc::RLIMIT_DATA as i32, self.video_data), (libc::RLIMIT_AS as i32, self.video_space)],
        }
    }

    fn from_args(args: &[String]) -> Option<Self> {
        let number = |index: usize| args.get(index)?.parse::<u64>().ok();
        let small = |index: usize| number(index).and_then(|value| u32::try_from(value).ok());
        Some(Self { image_pixels: number(0)?, image_side: small(1)?, video_seconds: small(2)?, video_fps: small(3)?, video_side: small(4)?, video_frames: small(5)?, memory: number(6)?, video_pixels: number(7)?, video_threads: small(8)?, ..Self::NORMAL })
    }
}

/// Where a session's pictures may come from.
#[derive(Clone, Debug)]
pub struct Roots {
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub temp: Vec<PathBuf>,
}

impl Roots {
    pub fn new(cwd: &str, home: &str) -> Self {
        let mut temp = vec![PathBuf::from("/tmp")];
        if let Some(dir) = std::env::var_os("TMPDIR").filter(|dir| !dir.is_empty()) {
            temp.push(PathBuf::from(dir));
        }
        Self { cwd: PathBuf::from(cwd), home: PathBuf::from(home), temp }
    }
}

/// `src` as a local path, before it is checked: `~/`, absolute, `file://`
/// or relative to the cwd.
fn local_path(src: &str, roots: &Roots) -> Option<PathBuf> {
    let src = src.strip_prefix("file://").unwrap_or(src);
    if src.contains("://") || src.starts_with("data:") || src.starts_with("media:") {
        return None;
    }
    Some(if let Some(rest) = src.strip_prefix("~/") {
        roots.home.join(rest)
    } else if src.starts_with('/') {
        PathBuf::from(src)
    } else {
        roots.cwd.join(src)
    })
}

fn hidden_below(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|rest| rest.components().any(|part| matches!(part, Component::Normal(name) if name.to_string_lossy().starts_with('.'))))
}

/// The file `src` names, if the session may show it: why not otherwise.
pub fn resolve(src: &str, kind: MediaKind, roots: &Roots, caps: &Caps) -> Result<PathBuf, String> {
    let path = local_path(src, roots).ok_or("not a file path")?;
    let real = path.canonicalize().map_err(|_| "no such file".to_owned())?;
    let canonical = |dir: &Path| dir.canonicalize().ok();
    let cwd = canonical(&roots.cwd);
    let home = canonical(&roots.home);
    let in_cwd = cwd.as_deref().is_some_and(|cwd| real.starts_with(cwd));
    let in_home = home.as_deref().is_some_and(|home| real.starts_with(home) && !hidden_below(&real, home));
    let in_temp = roots.temp.iter().filter_map(|dir| canonical(dir)).any(|temp| real.starts_with(&temp));
    if !(in_cwd || in_home || in_temp) {
        return Err("outside the folders the chat shows files from".into());
    }
    let meta = std::fs::metadata(&real).map_err(|_| "unreadable".to_owned())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let cap = match kind {
        MediaKind::Image => caps.image_file,
        MediaKind::Video => caps.video_file,
    };
    if cap == 0 {
        return Err("videos are off on this machine".into());
    }
    if meta.len() > cap {
        return Err(format!("larger than {} MiB", cap / MIB));
    }
    Ok(real)
}

/// A decoded copy: its size and frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub gap_ms: u32,
}

impl Decoded {
    pub fn media(self, kind: MediaKind, file: &Path) -> Media {
        Media { state: MediaState::Ready, kind, file: file.to_string_lossy().into_owned(), width: self.width, height: self.height, frames: self.frames, gap_ms: self.gap_ms, note: String::new() }
    }
}

/// A size at most `side` on its long side, never larger than it was.
fn fitted(width: u32, height: u32, side: u32) -> (u32, u32) {
    let long = width.max(height).max(1);
    if long <= side {
        return (width.max(1), height.max(1));
    }
    let scale = |value: u32| ((u64::from(value) * u64::from(side) / u64::from(long)) as u32).max(1);
    (scale(width), scale(height))
}

/// Decodes the picture in `bytes` into `out`: a still, or an animated
/// GIF's frames at most `caps.video_fps` a second.
pub fn decode_image(bytes: &[u8], caps: &Caps, out: &mut impl Write) -> Result<Decoded, String> {
    use image::{AnimationDecoder, ImageDecoder, ImageFormat, ImageReader};
    let format = image::guess_format(bytes).map_err(|_| "not a picture".to_owned())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(caps.memory / 2);
    let side = |pixels: u64| u32::try_from(pixels.isqrt().saturating_mul(4)).unwrap_or(u32::MAX);
    limits.max_image_width = Some(side(caps.image_pixels));
    limits.max_image_height = Some(side(caps.image_pixels));
    if format == ImageFormat::Gif {
        let mut decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).map_err(|error| error.to_string())?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > caps.image_pixels {
            return Err("too many pixels".into());
        }
        decoder.set_limits(limits).map_err(|error| error.to_string())?;
        let (out_width, out_height) = fitted(width, height, caps.video_side.max(1));
        let gap = 1000 / caps.video_fps.max(1);
        let mut written = 0u32;
        let mut clock = 0u64;
        let mut next = 0u64;
        for frame in decoder.into_frames() {
            let frame = frame.map_err(|error| error.to_string())?;
            let (numerator, denominator) = frame.delay().numer_denom_ms();
            let delay = u64::from(numerator) / u64::from(denominator.max(1));
            // Frames closer than the gap are dropped; a still GIF is one frame.
            if clock >= next {
                let picture = image::imageops::resize(frame.buffer(), out_width, out_height, image::imageops::FilterType::Triangle);
                out.write_all(picture.as_raw()).map_err(|error| error.to_string())?;
                written += 1;
                next = clock + u64::from(gap);
            }
            clock += delay.max(20);
            if written >= caps.video_frames || clock > u64::from(caps.video_seconds) * 1000 {
                break;
            }
        }
        if written == 0 {
            return Err("an empty GIF".into());
        }
        // The time each kept frame stood for, never faster than the cap.
        let shown = u32::try_from(clock / u64::from(written)).unwrap_or(u32::MAX).max(gap);
        return Ok(Decoded { width: out_width, height: out_height, frames: written, gap_ms: if written > 1 { shown } else { 0 } });
    }
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|error| error.to_string())?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > caps.image_pixels {
        return Err("too many pixels".into());
    }
    let picture = image::DynamicImage::from_decoder(decoder).map_err(|error| error.to_string())?.into_rgba8();
    let (out_width, out_height) = fitted(width, height, caps.image_side);
    let picture = if (out_width, out_height) == (width, height) { picture } else { image::imageops::resize(&picture, out_width, out_height, image::imageops::FilterType::Triangle) };
    out.write_all(picture.as_raw()).map_err(|error| error.to_string())?;
    Ok(Decoded { width: out_width, height: out_height, frames: 1, gap_ms: 0 })
}

/// ffmpeg: `ZYDRA_FFMPEG`, else the guest image's (its recipe store,
/// `/etc/zydra/recipe-store.json`, attr `ffmpeg`), else PATH.
pub fn ffmpeg() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ZYDRA_FFMPEG").map(PathBuf::from).filter(|path| path.is_file()) {
        return Some(path);
    }
    let store = std::fs::read_to_string("/etc/zydra/recipe-store.json").ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let from_store = store.as_ref().and_then(|store| store["ffmpeg"].as_array()).into_iter().flatten().filter_map(|path| path.as_str()).map(|out| Path::new(out).join("bin/ffmpeg")).find(|path| path.is_file());
    from_store.or_else(|| {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).map(|dir| dir.join("ffmpeg")).find(|candidate| candidate.is_file())
    })
}

/// ffmpeg reads the file it is given and nothing else, as the two containers
/// the chat's extensions name: by its content alone a `.mp4` could be a
/// playlist of other files.
const ONLY_THE_FILE: [&str; 4] = ["-protocol_whitelist", "file,pipe", "-format_whitelist", "mov,matroska"];

const TOO_LARGE: &str = "This video is too large to play here";

/// The first video stream's size, as ffprobe (beside ffmpeg) reads it. It
/// decodes a little of every stream to know them: none past
/// `caps.video_pixels`.
fn video_size(ffmpeg: &Path, input: &Path, caps: &Caps) -> Result<(u32, u32), String> {
    let probe = ffmpeg.with_file_name("ffprobe");
    let output = Command::new(&probe)
        .args(["-v", "error", "-max_pixels", &caps.video_pixels.to_string()])
        .args(ONLY_THE_FILE)
        .args(["-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0:s=x"])
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "ffprobe not found".to_owned())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let Some((width, height)) = text.trim().lines().next().and_then(|line| line.split_once('x')) else {
        // A stream past the limit has no size to say.
        let refused = String::from_utf8_lossy(&output.stderr).contains("exceeds specified max pixel count");
        return Err(if refused { TOO_LARGE } else { "no video stream" }.into());
    };
    Ok((width.trim().parse().map_err(|_| "no video stream")?, height.trim().parse().map_err(|_| "no video stream")?))
}

/// Decodes the start of the video at `input` into `out` with ffmpeg:
/// muted, at most `caps.video_seconds`, `video_fps`, `video_side` and
/// `video_frames`. The stream measured is the one decoded (ffmpeg's own
/// choice is the largest), and no frame past `caps.video_pixels` is, also
/// where the size changes on the way.
pub fn decode_video(ffmpeg: &Path, input: &Path, caps: &Caps, out: &mut impl Write) -> Result<Decoded, String> {
    let (width, height) = video_size(ffmpeg, input, caps)?;
    if u64::from(width) * u64::from(height) > caps.video_pixels {
        return Err(TOO_LARGE.into());
    }
    let threads = caps.video_threads.max(1).to_string();
    let (out_width, out_height) = fitted(width, height, caps.video_side);
    // Even sides: yuv sources scale cleanly to them.
    let (out_width, out_height) = ((out_width & !1).max(2), (out_height & !1).max(2));
    let fps = caps.video_fps.max(1);
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-v", "error", "-threads", &threads, "-filter_threads", &threads])
        .args(ONLY_THE_FILE)
        .args(["-t", &caps.video_seconds.to_string(), "-max_pixels", &caps.video_pixels.to_string(), "-i"])
        .arg(input)
        .args(["-map", "0:v:0", "-an", "-sn", "-vf", &format!("fps={fps},scale={out_width}:{out_height}:flags=bilinear"), "-frames:v", &caps.video_frames.to_string(), "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "ffmpeg not found".to_owned())?;
    let frame = (out_width * out_height * 4) as usize;
    let mut stdout = child.stdout.take().expect("piped");
    let mut buffer = vec![0u8; frame];
    let mut frames = 0u32;
    loop {
        match stdout.read_exact(&mut buffer) {
            Ok(()) => {
                out.write_all(&buffer).map_err(|error| error.to_string())?;
                frames += 1;
                if frames >= caps.video_frames {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    drop(stdout);
    let _ = child.kill();
    let _ = child.wait();
    if frames == 0 {
        return Err("ffmpeg decoded no frames".into());
    }
    Ok(Decoded { width: out_width, height: out_height, frames, gap_ms: 1000 / fps })
}

/// `agentd decode KIND IN OUT CAPS…`: the worker. Writes the frames to
/// OUT and one line `width height frames gap_ms` on stdout, or why not on
/// stderr with status 1.
pub fn worker_main(args: &[std::ffi::OsString]) -> ExitCode {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let (Some(kind), Some(input), Some(output), Some(caps)) = (args.first(), args.get(1), args.get(2), Caps::from_args(args.get(3..).unwrap_or_default())) else {
        eprintln!("zydra agentd decode image|video IN OUT CAPS");
        return ExitCode::from(2);
    };
    let result = (|| {
        let mut out = std::io::BufWriter::new(std::fs::File::create(output).map_err(|error| error.to_string())?);
        let decoded = match kind.as_str() {
            "image" => {
                let mut bytes = Vec::new();
                std::fs::File::open(input).and_then(|file| file.take(caps.image_file.max(Caps::NORMAL.image_file) + 1).read_to_end(&mut bytes)).map_err(|error| error.to_string())?;
                decode_image(&bytes, &caps, &mut out)?
            }
            "video" => decode_video(&ffmpeg().ok_or("ffmpeg not found")?, Path::new(input), &caps, &mut out)?,
            _ => return Err("unknown kind".to_owned()),
        };
        out.flush().map_err(|error| error.to_string())?;
        Ok(decoded)
    })();
    match result {
        Ok(decoded) => {
            println!("{} {} {} {}", decoded.width, decoded.height, decoded.frames, decoded.gap_ms);
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::from(1)
        }
    }
}

/// How a picture gets decoded: in a child process ([`Worker`]), or in this
/// one (tests).
pub trait Decode: Send {
    fn decode(&self, kind: MediaKind, input: &Path, output: &Path, caps: &Caps) -> Result<Decoded, String>;
}

/// Waits for `child`, the leader of a process group of its own, at most
/// `limit`: past it the whole group is killed. Whether it ended by itself.
fn ends_within(child: &mut std::process::Child, limit: Duration) -> Result<bool, String> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(true),
            Ok(None) if started.elapsed() > limit => {
                // SAFETY: a plain kill(2) of the child's own group.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return Ok(false);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Runs `exe agentd decode` with the caps' memory and CPU limits, nice 10,
/// and kills it past the caps' wall clock.
pub struct Worker {
    pub exe: PathBuf,
}

impl Decode for Worker {
    fn decode(&self, kind: MediaKind, input: &Path, output: &Path, caps: &Caps) -> Result<Decoded, String> {
        let kind_arg = match kind {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
        };
        let mut limits = caps.limits(kind);
        limits.push((libc::RLIMIT_CPU as i32, caps.time.as_secs()));
        let mut command = Command::new(&self.exe);
        command.args(["agentd", "decode", kind_arg]).arg(input).arg(output).args(caps.args()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // Its own process group: a kill past the wall clock takes ffmpeg
        // and ffprobe with it.
        command.process_group(0);
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                for (resource, value) in &limits {
                    // rlim_t is u64 on Linux and macOS, i64 on FreeBSD: a
                    // value past it is held at its maximum, never wrapped
                    // (a wrapped one would be no limit or a zero one).
                    let value = libc::rlim_t::try_from(*value).unwrap_or(libc::rlim_t::MAX);
                    let limit = libc::rlimit { rlim_cur: value, rlim_max: value };
                    if libc::setrlimit(*resource as _, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|error| format!("the decoder didn't start: {error}"))?;
        if !ends_within(&mut child, caps.time)? {
            return Err("took too long to decode".into());
        }
        let output = child.wait_with_output().map_err(|error| error.to_string())?;
        if !output.status.success() {
            let why = String::from_utf8_lossy(&output.stderr).lines().next().unwrap_or("the decoder failed").chars().take(120).collect::<String>();
            return Err(why);
        }
        parse_decoded(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| "the decoder said nothing".to_owned())
    }
}

fn parse_decoded(line: &str) -> Option<Decoded> {
    let mut numbers = line.split_whitespace().map(|number| number.parse::<u32>().ok());
    Some(Decoded { width: numbers.next()??, height: numbers.next()??, frames: numbers.next()??, gap_ms: numbers.next()?? })
}

/// Decoded copies, `<sha256>.rgba` in one folder, at most `max_bytes`
/// together: the oldest go first.
pub struct Cache {
    pub dir: PathBuf,
    pub max_bytes: u64,
}

impl Cache {
    /// The copy's path for the file at `path` as it is now (its size and
    /// time are part of the name, so an edited file decodes again).
    pub fn path_for_file(&self, path: &Path, caps: &Caps) -> PathBuf {
        let meta = std::fs::metadata(path).ok();
        let stamp = meta.as_ref().map(|meta| (meta.len(), meta.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |time| time.as_nanos())));
        self.path_for(format!("{}\n{stamp:?}\n{caps:?}", path.display()).as_bytes())
    }

    pub fn path_for(&self, key: &[u8]) -> PathBuf {
        let digest = Sha256::digest(key);
        let name: String = digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
        self.dir.join(format!("{name}.rgba"))
    }

    /// Drops the oldest copies until the rest fit `max_bytes`, never `keep`;
    /// an image block's own bytes (`.src`, what a dropped copy is made from
    /// again) only once no older copy is left to drop.
    pub fn trim(&self, keep: &Path) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        let mut files: Vec<(bool, std::time::SystemTime, u64, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                let path = entry.path();
                // A copy's size note goes with it.
                (meta.is_file() && path.extension().is_none_or(|end| end != "txt")).then(|| (path.extension().is_some_and(|end| end == "src"), meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len(), path))
            })
            .collect();
        let mut total: u64 = files.iter().map(|(_, _, size, _)| size).sum();
        files.sort();
        for (_, _, size, path) in files {
            if total <= self.max_bytes {
                break;
            }
            if path.with_extension("rgba") != keep && std::fs::remove_file(&path).is_ok() {
                let _ = std::fs::remove_file(path.with_extension("txt"));
                total -= size;
            }
        }
    }
}

/// The decoded copy at `out`, if the cache holds it whole; it counts as new
/// again, so what the chat uses goes last.
pub fn cached(out: &Path, kind: MediaKind) -> Option<Media> {
    let decoded = parse_decoded(&std::fs::read_to_string(out.with_extension("txt")).ok()?)?;
    let media = decoded.media(kind, out);
    let file = std::fs::File::options().write(true).open(out).ok()?;
    if Some(file.metadata().ok()?.len()) != media.bytes() {
        return None;
    }
    let _ = file.set_modified(std::time::SystemTime::now());
    Some(media)
}

/// What one reference came to: decodes `input` into the cache's `out`
/// (`Cache::path_for_file`, `Cache::path_for`) unless a copy is there.
pub fn prepare(decoder: &dyn Decode, cache: &Cache, kind: MediaKind, input: &Path, out: &Path, caps: &Caps) -> Media {
    if let Some(media) = cached(out, kind) {
        return media;
    }
    let (path, out) = (input, out.to_owned());
    let meta_path = out.with_extension("txt");
    if std::fs::create_dir_all(&cache.dir).is_err() {
        return failed("no room for the decoded copy");
    }
    match decoder.decode(kind, path, &out, caps) {
        Ok(decoded) if std::fs::metadata(&out).is_ok_and(|meta| Some(meta.len()) == decoded.media(kind, &out).bytes()) => {
            let _ = std::fs::write(&meta_path, format!("{} {} {} {}", decoded.width, decoded.height, decoded.frames, decoded.gap_ms));
            cache.trim(&out);
            decoded.media(kind, &out)
        }
        Ok(_) => {
            let _ = std::fs::remove_file(&out);
            failed("the decoder wrote the wrong size")
        }
        Err(why) => {
            let _ = std::fs::remove_file(&out);
            failed(&why)
        }
    }
}

pub fn failed(why: &str) -> Media {
    Media { state: MediaState::Failed, note: why.to_owned(), ..Media::default() }
}

pub fn refused(why: &str) -> Media {
    Media { state: MediaState::Refused, note: why.to_owned(), ..Media::default() }
}

/// Where a picture comes from, first and each time its copy was dropped.
#[derive(Clone)]
enum Source {
    /// A path an answer wrote, checked against the session's folders.
    Local(Roots),
    /// A URL, after a click.
    Remote,
    /// An ACP image content block's bytes, kept beside its copy.
    Kept,
}

struct Job {
    session: String,
    /// As the answer wrote it.
    src: String,
    kind: MediaKind,
    source: Source,
    /// An image block's bytes, not on disk yet.
    bytes: Option<Vec<u8>>,
}

/// What a session's reference came to, and where it comes from.
struct Known {
    media: Media,
    src: String,
    source: Source,
}

/// Bytes of image blocks waiting to be decoded, at most: more at once are
/// refused, so an agent can't fill the memory with them.
const MAX_WAITING: usize = 24 * 1024 * 1024;

/// How the chat names a reference: its text is made visible there.
fn named(src: &str) -> String {
    zydra_agent_ui::text::visible(src)
}

/// Tells agentd's loop what a job came to: session, src, media.
pub type Done = Box<dyn Fn(String, String, Media) + Send>;

/// The media of every session's answers: it reads the text agentd sends,
/// resolves each new reference once, on one worker thread, and keeps what
/// each came to.
pub struct Watcher {
    caps: Caps,
    cache: std::sync::Arc<Cache>,
    decoder: std::sync::Arc<dyn Decode + Sync>,
    done: Option<Done>,
    jobs: Option<std::sync::mpsc::Sender<Job>>,
    /// Each session's answer so far: its text since its last other item.
    answers: std::collections::HashMap<String, String>,
    /// What each session's `src` came to, by its name in the chat ([`named`]).
    known: std::collections::HashMap<(String, String), Known>,
    /// Bytes of image blocks in `jobs`.
    waiting: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// Base64 of an ACP image block, at most (8 MiB decoded).
const MAX_BLOCK: usize = 8 * 1024 * 1024 * 4 / 3 + 4;

impl Watcher {
    pub fn new(dir: PathBuf, decoder: std::sync::Arc<dyn Decode + Sync>, caps: Caps, done: Done) -> Self {
        let cache = Cache { dir, max_bytes: 256 * MIB };
        Self { caps, cache: std::sync::Arc::new(cache), decoder, done: Some(done), jobs: None, answers: Default::default(), known: Default::default(), waiting: Default::default() }
    }

    fn queue(&mut self, job: Job) {
        if self.jobs.is_none() {
            let (jobs, inbox) = std::sync::mpsc::channel::<Job>();
            let (cache, decoder, caps) = (self.cache.clone(), self.decoder.clone(), self.caps);
            let done = self.done.take().expect("one worker");
            let waiting = self.waiting.clone();
            std::thread::spawn(move || {
                for job in inbox {
                    let media = run(&job, &*decoder, &cache, &caps);
                    waiting.fetch_sub(job.bytes.as_ref().map_or(0, Vec::len), std::sync::atomic::Ordering::Relaxed);
                    done(job.session, named(&job.src), media);
                }
            });
            self.jobs = Some(jobs);
        }
        let _ = self.jobs.as_ref().expect("started").send(job);
    }

    /// Notes what `src`, from `source`, came to and the message that tells the
    /// desktop.
    fn tell(&mut self, session: &str, src: &str, source: Source, media: Media) -> FromAgentd {
        let name = named(src);
        self.known.insert((session.to_owned(), name.clone()), Known { media: media.clone(), src: src.to_owned(), source });
        FromAgentd::Media { session: session.to_owned(), src: name, media }
    }

    /// The references in `text` not seen in this session yet.
    fn scan(&mut self, session: &str, roots: &Roots, text: &str) -> Vec<FromAgentd> {
        let mut messages = Vec::new();
        for found in zydra_agent_ui::rich_view::media_refs(text) {
            let kind = zydra_agent_ui::rich_view::kind_of(&found);
            if self.known.contains_key(&(session.to_owned(), named(&found.src))) {
                continue;
            }
            if found.remote() {
                let media = match Address::parse(&found.src) {
                    Some(address) => Media { state: MediaState::Remote, kind, note: address.shown(), ..Media::default() },
                    None => refused("not a plain web address"),
                };
                messages.push(self.tell(session, &found.src, Source::Remote, media));
            } else if found.src.starts_with("media:") {
                // An image block of an earlier run: its copy, if kept.
                let out = self.cache.path_for(found.src.as_bytes());
                let media = cached(&out, MediaKind::Image).unwrap_or_else(|| dropped(&Source::Kept, &found.src, kind, &out));
                messages.push(self.tell(session, &found.src, Source::Kept, media));
            } else {
                let source = Source::Local(roots.clone());
                messages.push(self.tell(session, &found.src, source.clone(), Media { kind, ..Media::default() }));
                self.queue(Job { session: session.to_owned(), src: found.src, kind, source, bytes: None });
            }
        }
        messages
    }

    /// A transcript item of `session` was sent: text adds to its answer,
    /// and the answer's whole lines are read for references.
    pub fn item(&mut self, session: &str, roots: &Roots, item: &Item) -> Vec<FromAgentd> {
        match item {
            Item::Text { text } => {
                let answer = self.answers.entry(session.to_owned()).or_default();
                answer.push_str(text);
                if !text.contains('\n') {
                    return Vec::new();
                }
                let whole = answer[..answer.rfind('\n').map_or(0, |end| end + 1)].to_owned();
                self.scan(session, roots, &whole)
            }
            Item::Thought { .. } => Vec::new(),
            // Your next message: a picture that failed (a slow disk, a
            // fetch that timed out) is tried again when an answer names it.
            Item::User { .. } => {
                self.known.retain(|(of, _), known| of != session || known.media.state != MediaState::Failed);
                self.answers.remove(session).map_or_else(Vec::new, |answer| self.scan(session, roots, &answer))
            }
            _ => match self.answers.remove(session) {
                Some(answer) => self.scan(session, roots, &answer),
                None => Vec::new(),
            },
        }
    }

    /// The user clicked `src`'s row: fetch it now, or decode it again.
    pub fn load(&mut self, session: &str, src: &str) -> Vec<FromAgentd> {
        let Some(known) = self.known.get(&(session.to_owned(), named(src))).filter(|known| known.media.state == MediaState::Remote) else { return Vec::new() };
        let (src, source, kind, note) = (known.src.clone(), known.source.clone(), known.media.kind, known.media.note.clone());
        let message = self.tell(session, &src, source.clone(), Media { kind, note, ..Media::default() });
        self.queue(Job { session: session.to_owned(), src, kind, source, bytes: None });
        vec![message]
    }

    /// An ACP image content block of `session`'s answer: the reference the
    /// transcript gets for it (`![image](media:…)` on its own line), and
    /// the message that it is being decoded; `None` for no image block.
    pub fn image_block(&mut self, session: &str, content: &serde_json::Value) -> Option<(String, Vec<FromAgentd>)> {
        use base64::Engine as _;
        if content["type"] != "image" {
            return None;
        }
        let data = content["data"].as_str().filter(|data| data.len() <= MAX_BLOCK)?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        let digest = Sha256::digest(&bytes);
        let src = format!("media:{}", digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect::<String>());
        use std::sync::atomic::Ordering;
        let media = if self.waiting.load(Ordering::Relaxed) + bytes.len() > MAX_WAITING { failed("too many pictures at once") } else { Media::default() };
        let fits = media.state == MediaState::Loading;
        let message = self.tell(session, &src, Source::Kept, media);
        if fits {
            self.waiting.fetch_add(bytes.len(), Ordering::Relaxed);
            self.queue(Job { session: session.to_owned(), src: src.clone(), kind: MediaKind::Image, source: Source::Kept, bytes: Some(bytes) });
        }
        Some((format!("\n![image]({src})\n"), vec![message]))
    }

    /// A job ended: what it came to, and every picture whose copy was dropped
    /// to make room for it. Those show a button that brings them back, not
    /// an empty place.
    pub fn done(&mut self, session: &str, src: &str, media: Media) -> Vec<FromAgentd> {
        let mut messages = Vec::new();
        let key = (session.to_owned(), named(src));
        // A session closed meanwhile is not told.
        if let Some(known) = self.known.get_mut(&key) {
            known.media = media.clone();
            messages.push(FromAgentd::Media { session: key.0, src: key.1, media });
        }
        for ((session, name), known) in &mut self.known {
            let file = Path::new(&known.media.file);
            if known.media.state == MediaState::Ready && !file.exists() {
                known.media = dropped(&known.source, &known.src, known.media.kind, file);
                messages.push(FromAgentd::Media { session: session.clone(), src: name.clone(), media: known.media.clone() });
            }
        }
        messages
    }

    /// Session `session` closed.
    pub fn forget(&mut self, session: &str) {
        self.answers.remove(session);
        self.known.retain(|(of, _), _| of != session);
    }
}

/// What a picture whose copy at `out` is gone shows as: a click fetches a
/// remote one or decodes a local one again (`note` empty); an image block's
/// bytes may be gone too.
fn dropped(source: &Source, src: &str, kind: MediaKind, out: &Path) -> Media {
    let note = match source {
        Source::Remote => Address::parse(src).map(|address| address.shown()).unwrap_or_default(),
        Source::Kept if !out.with_extension("src").is_file() => return failed("no longer kept"),
        Source::Local(_) | Source::Kept => String::new(),
    };
    Media { state: MediaState::Remote, kind, note, ..Media::default() }
}

/// One job, on the worker thread.
fn run(job: &Job, decoder: &dyn Decode, cache: &Cache, caps: &Caps) -> Media {
    let keyed = cache.path_for(job.src.as_bytes());
    let source = keyed.with_extension("src");
    // Its bytes come to `source`, are decoded, and stay there only when
    // nothing else has them.
    let downloaded = |got: Result<(), String>, keep: bool| -> Media {
        let media = match got {
            Ok(()) => prepare(decoder, cache, job.kind, &source, &keyed, caps),
            Err(why) => failed(&why),
        };
        if !keep || media.state != MediaState::Ready {
            let _ = std::fs::remove_file(&source);
        }
        media
    };
    if std::fs::create_dir_all(&cache.dir).is_err() {
        return failed("no room for it");
    }
    match &job.source {
        Source::Local(roots) => match resolve(&job.src, job.kind, roots, caps) {
            Ok(path) => prepare(decoder, cache, job.kind, &path, &cache.path_for_file(&path, caps), caps),
            Err(why) => refused(&why),
        },
        Source::Remote if job.kind == MediaKind::Video && caps.video_file == 0 => refused("videos are off on this machine"),
        Source::Remote => cached(&keyed, job.kind).unwrap_or_else(|| {
            let most = if job.kind == MediaKind::Video { caps.video_file } else { caps.image_file };
            downloaded(fetch(&job.src, &source, most, &Net::default()), false)
        }),
        Source::Kept => cached(&keyed, job.kind).unwrap_or_else(|| {
            let got = match &job.bytes {
                Some(bytes) => std::fs::write(&source, bytes).map_err(|error| error.to_string()),
                None => Ok(()),
            };
            downloaded(got, true)
        }),
    }
}

#[cfg(test)]
mod tests;

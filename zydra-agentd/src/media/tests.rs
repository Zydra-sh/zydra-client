use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zydra-media-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let picture = image::RgbaImage::from_fn(width, height, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 7, 255]));
    let mut bytes = Vec::new();
    picture.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
    bytes
}

/// A home with a project folder (the cwd), a hidden folder and a file
/// outside both.
struct Tree {
    root: PathBuf,
    roots: Roots,
}

fn tree(name: &str) -> Tree {
    let root = temp(name);
    let home = root.join("home");
    let cwd = home.join("project");
    for dir in [&cwd, &home.join(".ssh"), &root.join("elsewhere"), &cwd.join(".cache")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(cwd.join("plot.png"), png(4, 4)).unwrap();
    std::fs::write(home.join("photo.png"), png(4, 4)).unwrap();
    std::fs::write(home.join(".ssh/id.png"), png(4, 4)).unwrap();
    std::fs::write(cwd.join(".cache/shot.png"), png(4, 4)).unwrap();
    std::fs::write(root.join("elsewhere/x.png"), png(4, 4)).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere/x.png"), cwd.join("link.png")).unwrap();
    let roots = Roots { cwd, home, temp: vec![root.join("tmp")] };
    std::fs::create_dir_all(&roots.temp[0]).unwrap();
    std::fs::write(roots.temp[0].join("t.png"), png(4, 4)).unwrap();
    Tree { root, roots }
}

#[test]
fn a_picture_resolves_inside_the_cwd_the_home_and_the_temp_dir() {
    let tree = tree("inside");
    let caps = Caps::NORMAL;
    let ok = |src: &str| resolve(src, MediaKind::Image, &tree.roots, &caps);
    assert_eq!(ok("plot.png").unwrap(), tree.roots.cwd.join("plot.png"));
    assert_eq!(ok("./plot.png").unwrap(), tree.roots.cwd.join("plot.png"));
    assert_eq!(ok(&format!("file://{}", tree.roots.cwd.join("plot.png").display())).unwrap(), tree.roots.cwd.join("plot.png"));
    assert_eq!(ok("../photo.png").unwrap(), tree.roots.home.join("photo.png"));
    assert_eq!(ok(&tree.roots.temp[0].join("t.png").display().to_string()).unwrap(), tree.roots.temp[0].join("t.png"));
    // A hidden folder inside the cwd is the project's own.
    assert!(ok(".cache/shot.png").is_ok());
    let _ = std::fs::remove_dir_all(&tree.root);
}

#[test]
fn a_picture_outside_the_allowed_folders_or_through_a_hidden_one_is_refused() {
    let tree = tree("outside");
    let caps = Caps::NORMAL;
    let refused = |src: &str| resolve(src, MediaKind::Image, &tree.roots, &caps).unwrap_err();
    assert_eq!(refused("../.ssh/id.png"), "outside the folders the chat shows files from");
    assert_eq!(refused(&tree.root.join("elsewhere/x.png").display().to_string()), "outside the folders the chat shows files from");
    // A symlink is followed before the check.
    assert_eq!(refused("link.png"), "outside the folders the chat shows files from");
    assert_eq!(refused("missing.png"), "no such file");
    assert_eq!(refused("."), "not a regular file");
    assert_eq!(refused("data:image/png;base64,AAAA"), "not a file path");
    assert_eq!(refused("media:00ff"), "not a file path");
    let _ = std::fs::remove_dir_all(&tree.root);
}

#[test]
fn a_file_past_its_kind_s_cap_is_refused() {
    let tree = tree("cap");
    let caps = Caps { image_file: 10, ..Caps::NORMAL };
    assert_eq!(resolve("plot.png", MediaKind::Image, &tree.roots, &caps).unwrap_err(), "larger than 0 MiB");
    let no_video = Caps { video_file: 0, ..Caps::NORMAL };
    std::fs::write(tree.roots.cwd.join("clip.mp4"), b"x").unwrap();
    assert_eq!(resolve("clip.mp4", MediaKind::Video, &tree.roots, &no_video).unwrap_err(), "videos are off on this machine");
    let _ = std::fs::remove_dir_all(&tree.root);
}

#[test]
fn a_large_picture_decodes_to_raw_rgba_within_its_long_side() {
    let mut out = Vec::new();
    let decoded = decode_image(&png(3200, 100), &Caps::NORMAL, &mut out).unwrap();
    assert_eq!(decoded, Decoded { width: 1600, height: 50, frames: 1, gap_ms: 0 });
    assert_eq!(out.len(), 1600 * 50 * 4);
    let mut out = Vec::new();
    assert_eq!(decode_image(&png(30, 20), &Caps::NORMAL, &mut out).unwrap(), Decoded { width: 30, height: 20, frames: 1, gap_ms: 0 });
    // The first pixel survives as drawn.
    assert_eq!(&out[..4], &[0, 0, 7, 255]);
}

#[test]
fn a_picture_with_too_many_pixels_or_no_picture_at_all_is_an_error() {
    let caps = Caps { image_pixels: 100, ..Caps::NORMAL };
    assert_eq!(decode_image(&png(20, 20), &caps, &mut Vec::new()).unwrap_err(), "too many pixels");
    assert_eq!(decode_image(b"hello, not a picture", &Caps::NORMAL, &mut Vec::new()).unwrap_err(), "not a picture");
}

fn gif(frames: usize, delay_ms: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for index in 0..frames {
            let picture = image::RgbaImage::from_pixel(8, 6, image::Rgba([(index * 25) as u8, 0, 0, 255]));
            encoder.encode_frame(image::Frame::from_parts(picture, 0, 0, image::Delay::from_numer_denom_ms(delay_ms, 1))).unwrap();
        }
    }
    bytes
}

#[test]
fn an_animated_gif_keeps_its_timing_but_never_more_than_the_fps_cap() {
    let mut out = Vec::new();
    let slow = decode_image(&gif(4, 200), &Caps::NORMAL, &mut out).unwrap();
    assert_eq!(slow, Decoded { width: 8, height: 6, frames: 4, gap_ms: 200 });
    assert_eq!(out.len(), 8 * 6 * 4 * 4);
    // 10 frames 50 ms apart at 8 fps: every third is kept, 125 ms or more apart.
    let fast = decode_image(&gif(10, 50), &Caps::NORMAL, &mut Vec::new()).unwrap();
    assert_eq!(fast.frames, 4);
    assert_eq!(fast.gap_ms, 125);
}

/// A stand-in ffmpeg and ffprobe: a 64x36 video, three frames.
fn fake_ffmpeg(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let ffprobe = dir.join("ffprobe");
    std::fs::write(&ffprobe, "#!/bin/sh\necho 64x36\n").unwrap();
    let ffmpeg = dir.join("ffmpeg");
    // Its arguments go to a file, then three frames of the asked size.
    std::fs::write(&ffmpeg, format!("#!/bin/sh\necho \"$@\" > {}/args\nhead -c $((3 * 32 * 18 * 4)) /dev/zero\n", dir.display())).unwrap();
    for file in [&ffprobe, &ffmpeg] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    ffmpeg
}

#[test]
fn a_video_decodes_through_ffmpeg_muted_capped_and_scaled() {
    let dir = temp("video");
    let ffmpeg = fake_ffmpeg(&dir);
    let caps = Caps { video_side: 32, ..Caps::NORMAL };
    let mut out = Vec::new();
    let decoded = decode_video(&ffmpeg, &dir.join("clip.mp4"), &caps, &mut out).unwrap();
    assert_eq!(decoded, Decoded { width: 32, height: 18, frames: 3, gap_ms: 125 });
    assert_eq!(out.len(), 3 * 32 * 18 * 4);
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    for wanted in ["-threads 2", "-protocol_whitelist file,pipe -format_whitelist mov,matroska", "-t 10", "-an", "-max_pixels 35389440", "-map 0:v:0", "fps=8,scale=32:18", "-frames:v 80", "-pix_fmt rgba"] {
        assert!(args.contains(wanted), "{wanted} in {args}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Decodes in this process and counts its calls.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Decode for Counting {
    fn decode(&self, kind: MediaKind, input: &Path, output: &Path, caps: &Caps) -> Result<Decoded, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(kind, MediaKind::Image);
        let mut out = std::fs::File::create(output).map_err(|error| error.to_string())?;
        decode_image(&std::fs::read(input).map_err(|error| error.to_string())?, caps, &mut out)
    }
}

#[test]
fn a_decoded_copy_is_kept_and_used_again_until_the_file_changes() {
    let tree = tree("cache");
    let cache = Cache { dir: tree.root.join("cache"), max_bytes: MIB };
    let decoder = Counting::default();
    let caps = Caps::NORMAL;
    let file = tree.roots.cwd.join("plot.png");
    let first = prepare(&decoder, &cache, MediaKind::Image, &file, &cache.path_for_file(&file, &caps), &caps);
    assert_eq!((first.state, first.width, first.height, first.frames), (MediaState::Ready, 4, 4, 1));
    assert_eq!(std::fs::read(&first.file).unwrap().len(), 64);
    let again = prepare(&decoder, &cache, MediaKind::Image, &file, &cache.path_for_file(&file, &caps), &caps);
    assert_eq!(again, first);
    assert_eq!(decoder.0.load(Ordering::SeqCst), 1);
    std::fs::write(&file, png(6, 2)).unwrap();
    let changed = prepare(&decoder, &cache, MediaKind::Image, &file, &cache.path_for_file(&file, &caps), &caps);
    assert_eq!((changed.width, changed.height), (6, 2));
    assert_eq!(decoder.0.load(Ordering::SeqCst), 2);
    let _ = std::fs::remove_dir_all(&tree.root);
}

#[test]
fn the_cache_drops_its_oldest_copies_past_its_size() {
    let dir = temp("trim");
    let cache = Cache { dir: dir.clone(), max_bytes: 250 };
    for (index, name) in ["a.rgba", "b.rgba", "c.rgba"].iter().enumerate() {
        std::fs::write(dir.join(name), [0u8; 100]).unwrap();
        let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + index as u64);
        std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(time).unwrap();
    }
    cache.trim(&dir.join("c.rgba"));
    let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["b.rgba", "c.rgba"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// A watcher whose jobs report to a list, decoding in this process.
fn watcher(dir: &Path) -> (Watcher, std::sync::mpsc::Receiver<(String, String, Media)>) {
    let (done, results) = std::sync::mpsc::channel();
    let done = Mutex::new(done);
    let watcher = Watcher::new(dir.join("cache"), std::sync::Arc::new(Counting::default()), Caps::NORMAL, Box::new(move |session, src, media| {
        let _ = done.lock().unwrap().send((session, src, media));
    }));
    (watcher, results)
}

#[test]
fn the_watcher_resolves_a_reference_once_its_line_is_whole() {
    let tree = tree("watch");
    let (mut watcher, results) = watcher(&tree.root);
    let text = |text: &str| Item::Text { text: text.into() };
    assert!(watcher.item("s1", &tree.roots, &text("Here:\n![plot](plo")).is_empty());
    let told = watcher.item("s1", &tree.roots, &text("t.png)\nand more"));
    assert!(matches!(&told[..], [FromAgentd::Media { src, media, .. }] if src == "plot.png" && media.state == MediaState::Loading), "{told:?}");
    let (session, src, media) = results.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((session.as_str(), src.as_str(), media.state, media.width), ("s1", "plot.png", MediaState::Ready, 4));
    // Seen once: more text doesn't resolve it again.
    assert!(watcher.item("s1", &tree.roots, &text("\n![plot](plot.png)\n")).is_empty());
    let _ = std::fs::remove_dir_all(&tree.root);
}

#[test]
fn a_remote_reference_waits_for_a_click_and_a_refused_one_says_why() {
    let tree = tree("remote");
    let (mut watcher, results) = watcher(&tree.root);
    let told = watcher.item("s1", &tree.roots, &Item::Text { text: "![cat](https://cats.example/cat.png)\n![key](../.ssh/id.png)\n".into() });
    let states: Vec<_> = told.iter().map(|message| match message {
        FromAgentd::Media { src, media, .. } => (src.clone(), media.state, media.note.clone()),
        other => panic!("{other:?}"),
    }).collect();
    assert_eq!(states, [("https://cats.example/cat.png".into(), MediaState::Remote, "cats.example".into()), ("../.ssh/id.png".into(), MediaState::Loading, String::new())]);
    let (_, src, media) = results.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((src.as_str(), media.state, media.note.as_str()), ("../.ssh/id.png", MediaState::Refused, "outside the folders the chat shows files from"));
    // Nothing was fetched: the only job was the local one.
    assert!(results.recv_timeout(Duration::from_millis(200)).is_err());
    // A click on something that isn't a remote reference does nothing.
    assert!(watcher.load("s1", "../.ssh/id.png").is_empty());
    let loading = watcher.load("s1", "https://cats.example/cat.png");
    assert!(matches!(&loading[..], [FromAgentd::Media { media, .. }] if media.state == MediaState::Loading));
    let _ = std::fs::remove_dir_all(&tree.root);
}

#[test]
fn an_acp_image_block_becomes_a_reference_line_and_a_decoded_copy() {
    use base64::Engine as _;
    let tree = tree("block");
    let (mut watcher, results) = watcher(&tree.root);
    let data = base64::engine::general_purpose::STANDARD.encode(png(5, 3));
    let (line, told) = watcher.image_block("s1", &serde_json::json!({"type": "image", "mimeType": "image/png", "data": data})).unwrap();
    let src = line.trim().strip_prefix("![image](").and_then(|rest| rest.strip_suffix(')')).unwrap().to_owned();
    assert!(src.starts_with("media:"), "{line}");
    assert!(matches!(&told[..], [FromAgentd::Media { src: of, .. }] if *of == src));
    let (_, done_src, media) = results.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((done_src, media.state, media.width, media.height), (src.clone(), MediaState::Ready, 5, 3));
    assert!(watcher.image_block("s1", &serde_json::json!({"type": "text", "text": "hi"})).is_none());
    // After a restart the transcript's line finds the kept copy.
    let (mut fresh, _) = self::watcher(&tree.root);
    let told = fresh.item("s1", &tree.roots, &Item::Text { text: line });
    assert!(matches!(&told[..], [FromAgentd::Media { media, .. }] if media.state == MediaState::Ready && media.width == 5), "{told:?}");
    let _ = std::fs::remove_dir_all(&tree.root);
}

/// Fails its first decode, then decodes as `Counting`.
#[derive(Default)]
struct FailsOnce(AtomicUsize);

impl Decode for FailsOnce {
    fn decode(&self, kind: MediaKind, input: &Path, output: &Path, caps: &Caps) -> Result<Decoded, String> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err("took too long to decode".into());
        }
        Counting::default().decode(kind, input, output, caps)
    }
}

#[test]
fn a_picture_that_failed_is_tried_again_once_you_write_again() {
    let tree = tree("retry");
    let (done, results) = std::sync::mpsc::channel();
    let done = Mutex::new(done);
    let mut watcher = Watcher::new(tree.root.join("cache"), std::sync::Arc::new(FailsOnce::default()), Caps::NORMAL, Box::new(move |session, src, media| {
        let _ = done.lock().unwrap().send((session, src, media));
    }));
    let answer = Item::Text { text: "![plot](plot.png)\n".into() };
    assert_eq!(watcher.item("s1", &tree.roots, &answer).len(), 1);
    let (_, _, failed) = results.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(failed.state, MediaState::Failed);
    let told = watcher.done("s1", "plot.png", failed);
    assert!(matches!(&told[..], [FromAgentd::Media { .. }]), "{told:?}");
    // The same answer goes on, or ends: no second try yet.
    assert!(watcher.item("s1", &tree.roots, &answer).is_empty());
    assert!(watcher.item("s1", &tree.roots, &Item::TurnEnd { stop: "end_turn".into() }).is_empty());
    // You write again, and the next answer names it: it is tried again.
    watcher.item("s1", &tree.roots, &Item::User { text: "again".into(), attached: Vec::new() });
    assert_eq!(watcher.item("s1", &tree.roots, &answer).len(), 1);
    let (_, _, ready) = results.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(ready.state, MediaState::Ready);
    let _ = std::fs::remove_dir_all(&tree.root);
}

/// A picture and a video get limits of their own: ffmpeg's libraries map
/// more than a picture may, so a video's memory is held by its data. macOS
/// takes neither.
#[test]
fn a_video_is_held_by_its_data_and_a_picture_by_its_address_space() {
    let (image, video) = (Caps::SMALL.limits(MediaKind::Image), Caps::SMALL.limits(MediaKind::Video));
    if cfg!(target_os = "macos") {
        assert!(image.is_empty() && video.is_empty());
        return;
    }
    assert_eq!(image, [(libc::RLIMIT_AS as i32, 256 * MIB)]);
    assert_eq!(video, [(libc::RLIMIT_DATA as i32, 256 * MIB), (libc::RLIMIT_AS as i32, 1024 * MIB)]);
    let args: Vec<String> = Caps::SMALL.args();
    let read = Caps::from_args(&args).unwrap();
    assert_eq!((read.video_pixels, read.video_threads, read.video_frames), (4096 * 2160, 1, 24));
}

/// The real ffmpeg beside `ZYDRA_FFMPEG`, or on PATH; without one these
/// tests say so and pass.
fn real_ffmpeg() -> Option<PathBuf> {
    let found = ffmpeg();
    if found.is_none() {
        println!("no ffmpeg here: not tested");
    }
    found
}

/// Every codec's 4K clip a small machine may be shown decodes under its
/// limits, and a larger frame is refused with words.
#[test]
fn a_small_machine_plays_a_4k_clip_within_its_limits_and_refuses_a_larger_one() {
    let Some(ffmpeg) = real_ffmpeg() else { return };
    let dir = temp("4k");
    let clip = |name: &str, size: &str| {
        let file = dir.join(name);
        let made = Command::new(&ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("testsrc2=s={size}:r=30:d=1"), "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"]).arg(&file).status().unwrap();
        made.success().then_some(file)
    };
    let Some(big) = clip("4k.mp4", "3840x2160") else { return println!("this ffmpeg makes no H.264: not tested") };
    // As the worker does it: the limits on a process, ffmpeg its child.
    let limited = dir.join("ffmpeg");
    let limits = Caps::SMALL.limits(MediaKind::Video);
    let kib = |index: usize| limits[index].1 / 1024;
    std::fs::write(&limited, format!("#!/bin/sh\nulimit -d {} && ulimit -v {} && exec {} \"$@\"\n", kib(0), kib(1), ffmpeg.display())).unwrap();
    std::fs::set_permissions(&limited, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(ffmpeg.with_file_name("ffprobe"), dir.join("ffprobe")).unwrap();
    let mut out = Vec::new();
    let decoded = decode_video(&limited, &big, &Caps::SMALL, &mut out).unwrap();
    assert_eq!((decoded.width, decoded.height, decoded.frames), (320, 180, 4));
    let huge = clip("5k.mp4", "5120x2880").unwrap();
    assert_eq!(decode_video(&limited, &huge, &Caps::SMALL, &mut Vec::new()).unwrap_err(), "This video is too large to play here");
    assert!(decode_video(&ffmpeg, &huge, &Caps::NORMAL, &mut Vec::new()).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

/// The stream that is measured is the one that is decoded: left to choose,
/// ffmpeg takes the largest, which nobody measured (one past the first by
/// five megapixels, its bonus for the default stream).
#[test]
fn a_second_larger_stream_is_never_decoded() {
    let Some(ffmpeg) = real_ffmpeg() else { return };
    let dir = temp("streams");
    let file = dir.join("two.mp4");
    // The first is red, the second, larger, is blue.
    let made = Command::new(&ffmpeg)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=64x36:r=8:d=0.5", "-f", "lavfi", "-i", "color=blue:s=3200x1800:r=8:d=0.5", "-map", "0", "-map", "1", "-c:v", "mpeg4"])
        .arg(&file)
        .status()
        .unwrap();
    assert!(made.success());
    let mut out = Vec::new();
    let decoded = decode_video(&ffmpeg, &file, &Caps::NORMAL, &mut out).unwrap();
    assert_eq!((decoded.width, decoded.height), (64, 36));
    assert!(out[0] > 200 && out[2] < 50, "the first stream's red: {:?}", &out[..4]);
    // With the second past the limit too: its frames are refused.
    let caps = Caps { video_pixels: 1_000_000, ..Caps::NORMAL };
    let mut out = Vec::new();
    assert!(decode_video(&ffmpeg, &file, &caps, &mut out).is_err() || out[0] > 200 && out[2] < 50);
    let _ = std::fs::remove_dir_all(dir);
}

/// A `.mp4` that is a playlist naming another file is no video: ffmpeg
/// would read whatever it names.
#[test]
fn a_playlist_named_mp4_reads_no_other_file() {
    let Some(ffmpeg) = real_ffmpeg() else { return };
    let dir = temp("playlist");
    let secret = dir.join("secret.mp4");
    let made = Command::new(&ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=64x36:r=8:d=1", "-c:v", "mpeg4"]).arg(&secret).status().unwrap();
    assert!(made.success());
    assert!(decode_video(&ffmpeg, &secret, &Caps::NORMAL, &mut Vec::new()).is_ok());
    for (name, text) in [("concat.mp4", format!("ffconcat version 1.0\nfile '{}'\n", secret.display())), ("hls.mp4", format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{}\n#EXT-X-ENDLIST\n", secret.display()))] {
        let file = dir.join(name);
        std::fs::write(&file, text).unwrap();
        assert_eq!(decode_video(&ffmpeg, &file, &Caps::NORMAL, &mut Vec::new()).unwrap_err(), "no video stream", "{name}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A copy the cache dropped shows as a button, not an empty place, and a
/// click decodes it again: a local file, and an image block from its kept
/// bytes.
#[test]
fn a_picture_whose_copy_was_dropped_comes_back_on_a_click() {
    use base64::Engine as _;
    let tree = tree("dropped");
    std::fs::write(tree.roots.cwd.join("big.png"), png(100, 100)).unwrap();
    let (mut watcher, results) = watcher(&tree.root);
    // Room for the copy of `big.png` and the block's own bytes, no other.
    watcher.cache = std::sync::Arc::new(Cache { dir: tree.root.join("cache"), max_bytes: 40_000 + png(5, 3).len() as u64 + 30 });
    let next = |watcher: &mut Watcher| {
        let (session, src, media) = results.recv_timeout(Duration::from_secs(10)).unwrap();
        watcher.done(&session, &src, media)
    };
    let state = |message: &FromAgentd| match message {
        FromAgentd::Media { src, media, .. } => (src.clone(), media.state, media.note.clone()),
        other => panic!("{other:?}"),
    };
    let text = |text: &str| Item::Text { text: text.into() };
    watcher.item("s1", &tree.roots, &text("![plot](plot.png)\n"));
    assert_eq!(next(&mut watcher).iter().map(state).collect::<Vec<_>>(), [("plot.png".into(), MediaState::Ready, String::new())]);
    let data = base64::engine::general_purpose::STANDARD.encode(png(5, 3));
    let (line, _) = watcher.image_block("s1", &serde_json::json!({"type": "image", "data": data})).unwrap();
    let block = line.trim().trim_start_matches("![image](").trim_end_matches(')').to_owned();
    next(&mut watcher);
    // Another session's picture needs the room of both.
    watcher.item("s2", &tree.roots, &text("![big](big.png)\n"));
    let mut told: Vec<_> = next(&mut watcher).iter().map(state).collect();
    told[1..].sort_by(|a, b| a.0.cmp(&b.0));
    let gone = |src: &str| (src.to_owned(), MediaState::Remote, String::new());
    assert_eq!(told, [("big.png".into(), MediaState::Ready, String::new()), gone(&block), gone("plot.png")]);
    for src in ["plot.png", block.as_str()] {
        assert_eq!(watcher.load("s1", src).iter().map(state).collect::<Vec<_>>(), [(src.to_owned(), MediaState::Loading, String::new())]);
        assert_eq!(state(&next(&mut watcher)[0]), (src.to_owned(), MediaState::Ready, String::new()));
        assert!(watcher.load("s1", src).is_empty(), "nothing to do for a ready one");
    }
    let _ = std::fs::remove_dir_all(&tree.root);
}

/// Image blocks wait in memory only up to a limit: past it one says so.
#[test]
fn many_image_blocks_at_once_are_bounded() {
    use base64::Engine as _;
    /// Never done while the test runs.
    struct Slow;
    impl Decode for Slow {
        fn decode(&self, _: MediaKind, _: &Path, _: &Path, _: &Caps) -> Result<Decoded, String> {
            std::thread::sleep(Duration::from_secs(600));
            Err(String::new())
        }
    }
    let dir = temp("waiting");
    let mut watcher = Watcher::new(dir.join("cache"), std::sync::Arc::new(Slow), Caps::NORMAL, Box::new(|_, _, _| {}));
    let states: Vec<MediaState> = (0..6u8)
        .map(|n| {
            let data = base64::engine::general_purpose::STANDARD.encode(vec![n; 6 << 20]);
            let (_, told) = watcher.image_block("s1", &serde_json::json!({"type": "image", "data": data})).unwrap();
            let [FromAgentd::Media { media, .. }] = &told[..] else { panic!("{told:?}") };
            media.state
        })
        .collect();
    assert_eq!(states.iter().filter(|state| **state == MediaState::Loading).count(), 4, "{states:?}");
    assert_eq!(states[5], MediaState::Failed);
    let _ = std::fs::remove_dir_all(dir);
}

/// The chat shows a file name's joiner by name; the picture is found by
/// that name and read by its own.
#[test]
fn a_picture_with_an_emoji_name_is_told_by_the_name_the_chat_has() {
    let tree = tree("emoji");
    let name = "\u{1F469}\u{200D}\u{1F4BB}.png";
    std::fs::write(tree.roots.cwd.join(name), png(4, 4)).unwrap();
    let (mut watcher, results) = watcher(&tree.root);
    let told = watcher.item("s1", &tree.roots, &Item::Text { text: format!("![me]({name})\n") });
    let shown = "\u{1F469}<ZWJ>\u{1F4BB}.png";
    assert!(matches!(&told[..], [FromAgentd::Media { src, .. }] if src == shown), "{told:?}");
    let (_, src, media) = results.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((src.as_str(), media.state), (shown, MediaState::Ready));
    let _ = std::fs::remove_dir_all(&tree.root);
}

/// An address that isn't plain never gets a Load button.
#[test]
fn an_odd_address_is_refused_before_any_click() {
    let tree = tree("odd");
    let (mut watcher, _results) = watcher(&tree.root);
    let told = watcher.item("s1", &tree.roots, &Item::Text { text: "![x](https://good.example@evil.example/a.png)\n".into() });
    assert!(matches!(&told[..], [FromAgentd::Media { media, .. }] if media.state == MediaState::Refused && media.note == "not a plain web address"), "{told:?}");
    assert!(watcher.load("s1", "https://good.example@evil.example/a.png").is_empty());
    let _ = std::fs::remove_dir_all(&tree.root);
}

// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use crate::chat::Chats;
use crate::side::{Outcome, SideChat, Tab};
use crate::wire::{FromAgentd, Item, State};
use zydra_proto::input::{Key, KeyAction};

fn colors() -> Colors {
    Colors::new(&zydra_desktop_paint::palette::Colors::DEFAULT)
}

fn ready(width: u32, height: u32, frames: u32) -> Media {
    Media { state: MediaState::Ready, kind: if frames > 1 { MediaKind::Video } else { MediaKind::Image }, file: "/cache/x.rgba".into(), width, height, frames, gap_ms: if frames > 1 { 125 } else { 0 }, note: String::new() }
}

fn chats_with(answer: &str, media: &[(&str, Media)]) -> Chats {
    let mut chats = Chats::default();
    chats.apply(FromAgentd::Session { id: "g".into(), window: None, title: "General".into(), harness: "claude".into(), state: State::Idle });
    chats.apply(FromAgentd::Update { session: "g".into(), item: Item::Text { text: answer.into() } });
    for (src, media) in media {
        chats.apply(FromAgentd::Media { session: "g".into(), src: (*src).into(), media: media.clone() });
    }
    chats
}

const DOCK: Rect = Rect { left: 0, top: 0, width: 52, height: 37 };

fn esc() -> Key {
    Key { key: "Escape".into(), code: String::new(), mods: 0, text: String::new(), action: KeyAction::Press }
}

#[test]
fn the_side_chat_places_the_picture_and_a_click_opens_it_full_size_until_esc() {
    let chats = chats_with("Here:\n![Build times](plot.png)\n", &[("plot.png", ready(800, 400, 1))]);
    let mut side = SideChat::open(Tab::General);
    let title = |_: &str| None;
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    assert_eq!(drawn.pictures.len(), 1, "{:#?}", drawn.text());
    let picture = &drawn.pictures[0];
    assert_eq!((picture.media.width, picture.skip, picture.playing), (800, 0, false));
    assert_eq!(picture.rows, picture.rect.height);
    let row = picture.rect.top as usize;
    assert!(drawn.text()[row].contains("\u{25A3} Build times"), "{:#?}", drawn.text());
    let target = drawn.targets.iter().find(|target| target.rect.top == picture.rect.top && target.rect.left == picture.rect.left).expect("the picture is clickable");
    assert_eq!(side.action(target.action, &chats, &title), Outcome::Redraw);
    let area = Rect { left: 52, top: 0, width: 95, height: 36 };
    let viewer = side.viewer(&colors(), area, &chats).expect("open full size");
    assert_eq!(viewer.id, VIEWER_PANEL);
    // As large as the windows' room: 91 columns, against the chat's 49.
    assert_eq!(viewer.pictures[0].rect.width, 91);
    assert!(viewer.text().iter().any(|row| row.contains("esc close")));
    assert_eq!(side.key(&esc(), &chats, &title), Outcome::Redraw);
    assert!(side.viewer(&colors(), area, &chats).is_none());
}

#[test]
fn a_click_on_a_remote_picture_loads_it_and_on_a_video_pauses_it() {
    let remote = Media { state: MediaState::Remote, kind: MediaKind::Image, note: "cats.example".into(), ..Media::default() };
    let chats = chats_with("![a cat](https://cats.example/cat.png)\n\n![demo](demo.mp4)\n", &[("https://cats.example/cat.png", remote), ("demo.mp4", ready(480, 270, 40))]);
    let mut side = SideChat::open(Tab::General);
    let title = |_: &str| None;
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    let load_row = drawn.text().iter().position(|row| row.contains("Load image from cats.example")).expect("a Load button");
    let load = drawn.targets.iter().find(|target| target.rect.top == load_row as i32).unwrap();
    assert_eq!(side.action(load.action, &chats, &title), Outcome::LoadMedia { session: "g".into(), src: "https://cats.example/cat.png".into() });
    // The video plays until a click on it pauses it.
    assert!(drawn.pictures[0].playing);
    let video = drawn.targets.iter().find(|target| target.rect.top == drawn.pictures[0].rect.top).unwrap();
    assert_eq!(side.action(video.action, &chats, &title), Outcome::Redraw);
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    assert!(!drawn.pictures[0].playing);
    assert!(drawn.text().iter().any(|row| row.trim_end().ends_with("\u{F040C} click to play")), "{:#?}", drawn.text());
}

#[test]
fn a_picture_agentd_has_not_resolved_shows_as_a_line_until_it_has() {
    let mut chats = chats_with("![Build times](plot.png)\n", &[]);
    let mut side = SideChat::open(Tab::General);
    let title = |_: &str| None;
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    assert!(drawn.pictures.is_empty());
    assert!(drawn.text().iter().any(|row| row.contains("\u{25A3} Build times \u{2026}")));
    chats.apply(FromAgentd::Media { session: "g".into(), src: "plot.png".into(), media: ready(800, 400, 1) });
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    assert_eq!(drawn.pictures.len(), 1, "the answer is measured again");
    let _ = side.key(&esc(), &chats, &title);
}

#[test]
fn media_refs_lists_each_source_once_in_order_and_never_inside_code() {
    let refs = media_refs("![a](a.png)\ntext\n![b](b.mp4)\n![a again](a.png)\n```\n![c](c.png)\n```");
    assert_eq!(refs.iter().map(|media| (media.src.as_str(), kind_of(media))).collect::<Vec<_>>(), [("a.png", MediaKind::Image), ("b.mp4", MediaKind::Video)]);
}

#[test]
fn a_frame_is_read_from_the_decoded_file_cropped_and_resized() {
    let dir = std::env::temp_dir().join(format!("zydra-rich-pixels-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("clip.rgba");
    // Two opaque 2x4 frames: frame 0 grey 10, frame 1's rows 0..4 grey
    // 100+row.
    let grey = |value: u8, pixels: usize| [value, value, value, 255].repeat(pixels);
    let mut bytes = grey(10, 8);
    for row in 0..4u8 {
        bytes.extend(grey(100 + row, 2));
    }
    std::fs::write(&file, &bytes).unwrap();
    let media = Media { file: file.display().to_string(), ..ready(2, 4, 2) };
    // The bottom half of frame 1, at its own size.
    let shown = pixels(&media, 1, (0, 2, 2, 2), 2, 2, [0; 3]).unwrap();
    assert_eq!(shown.rgba(), [grey(102, 2), grey(103, 2)].concat());
    // Resized to one pixel: the average.
    assert_eq!(pixels(&media, 0, (0, 0, 2, 4), 1, 1, [0; 3]).unwrap().rgba(), [10, 10, 10, 255]);
    // A file of another length than agentd said is not read.
    assert!(pixels(&Media { frames: 3, ..media.clone() }, 0, (0, 0, 2, 4), 2, 4, [0; 3]).is_none());
    assert!(pixels(&media, 2, (0, 0, 2, 4), 2, 4, [0; 3]).is_none());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_transparent_picture_that_would_not_read_on_the_panel_gets_the_opposite_ground() {
    let dir = std::env::temp_dir().join(format!("zydra-rich-ground-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("logo.rgba");
    // A black logo pixel and a transparent one.
    std::fs::write(&file, [0, 0, 0, 255, 0, 0, 0, 0]).unwrap();
    let media = Media { file: file.display().to_string(), ..ready(2, 1, 1) };
    // On a dark panel the black logo stands on a light ground.
    assert_eq!(pixels(&media, 0, (0, 0, 2, 1), 2, 1, [30, 30, 40]).unwrap().rgba(), [0, 0, 0, 255, 236, 236, 236, 255]);
    // On a light panel it reads: the panel's own ground shows through.
    assert_eq!(pixels(&media, 0, (0, 0, 2, 1), 2, 1, [250; 3]).unwrap().rgba(), [0, 0, 0, 255, 250, 250, 250, 255]);
    let _ = std::fs::remove_dir_all(dir);
}

/// A Load button names its whole host, on more rows where it takes them: cut
/// at the edge, only the part made to be trusted would show.
#[test]
fn a_load_button_shows_its_whole_host() {
    let host = "raw.githubusercontent.com.pictures.for-you.attacker.example";
    let src = format!("https://{host}/cat.png");
    let chats = chats_with(&format!("![a cat]({src})\n"), &[(&src, Media { state: MediaState::Remote, note: host.into(), ..Media::default() })]);
    let mut side = SideChat::open(Tab::General);
    let title = |_: &str| None;
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    let rows = drawn.text();
    let first = rows.iter().position(|row| row.contains("Load image from")).expect("a Load button");
    let button: String = rows[first..first + 3].iter().map(|row| row.trim()).collect();
    assert!(button.contains(host), "{rows:#?}");
    let target = drawn.targets.iter().find(|target| target.rect.top == first as i32).unwrap();
    assert!(target.rect.height > 1, "all its rows are the button");
    assert_eq!(side.action(target.action, &chats, &title), Outcome::LoadMedia { session: "g".into(), src });
}

/// A picture whose decoded copy was dropped is a button that asks for it
/// again.
#[test]
fn a_dropped_picture_is_asked_for_again_on_a_click() {
    let chats = chats_with("![plot](plot.png)\n", &[("plot.png", Media { state: MediaState::Remote, ..Media::default() })]);
    let mut side = SideChat::open(Tab::General);
    let title = |_: &str| None;
    let drawn = side.draw(&colors(), DOCK, &chats, &title, "Claude Code", None);
    let row = drawn.text().iter().position(|row| row.contains("Show image again")).expect("the button");
    let target = drawn.targets.iter().find(|target| target.rect.top == row as i32).unwrap();
    assert_eq!(side.action(target.action, &chats, &title), Outcome::LoadMedia { session: "g".into(), src: "plot.png".into() });
}

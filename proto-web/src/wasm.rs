// SPDX-License-Identifier: AGPL-3.0-only
//! The C ABI the web app calls (`frontend/src/app/proto/client.ts`), in the
//! style of the timeline player's (`backend/timeline-player/src/wasm.rs`).
//!
//! One session per WebSocket instance; `pw_new` starts over for a new
//! connection. Inputs arrive in buffers JavaScript fills after `pw_alloc`;
//! ownership passes to the callee, which frees them. Answers are read
//! through `pw_out_ptr` and `pw_out_len`, valid until the next call.
//! Status codes: 1 done (the output holds the answer), 0 nothing (an
//! unknown pane, tile frame or image, no outgoing messages), -1 failed (the
//! output holds the message).
//!
//! The release build aborts on panic, so a failed allocation traps with
//! the session's `RefCell` still borrowed: every later call traps too,
//! `pw_new` included. After a trap the page instantiates the module again
//! (`ProtoClient.renew`). The session bounds what it holds per message
//! (`MAX_MESSAGE`) and keeps finished tile frames for one feed only.

use std::cell::{Cell, RefCell};

use zydra_proto::control::Resync;
use zydra_proto::input::{PasteAs, PasteData};

use crate::Session;

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::new());
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// What `pw_out_ptr` and `pw_out_len` show: `OUT`, or a tile frame's
    /// data or an image's pixels inside the session, which are not copied.
    static VIEW: Cell<(*const u8, usize)> = const { Cell::new((std::ptr::null(), 0)) };
}

fn answer(result: Result<Option<Vec<u8>>, String>) -> i32 {
    let (status, bytes) = match result {
        Ok(Some(bytes)) => (1, bytes),
        Ok(None) => (0, Vec::new()),
        Err(message) => (-1, message.into_bytes()),
    };
    OUT.with_borrow_mut(|out| {
        *out = bytes;
        VIEW.set((out.as_ptr(), out.len()));
    });
    status
}

fn with<T>(f: impl FnOnce(&mut Session) -> T) -> T {
    SESSION.with_borrow_mut(f)
}

/// Shows bytes the session holds in place, without a copy; 0 when it holds
/// none.
fn show(find: impl FnOnce(&Session) -> Option<&[u8]>) -> i32 {
    let view = with(|session| find(session).map(|data| (data.as_ptr(), data.len())));
    match view {
        Some(view) => {
            VIEW.set(view);
            1
        }
        None => answer(Ok(None)),
    }
}

/// Takes back a buffer handed out by `pw_alloc`.
unsafe fn take(ptr: *mut u8, len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    // SAFETY: `ptr` came from `pw_alloc(len)`, a boxed slice of exactly `len`.
    unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) }.into_vec()
}

#[unsafe(no_mangle)]
pub extern "C" fn pw_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::dangling().as_ptr();
    }
    Box::into_raw(vec![0u8; len].into_boxed_slice()).cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn pw_out_ptr() -> *const u8 {
    VIEW.get().0
}

#[unsafe(no_mangle)]
pub extern "C" fn pw_out_len() -> usize {
    VIEW.get().1
}

/// Starts a new connection: handshake, stream, mirror and queues forgotten.
#[unsafe(no_mangle)]
pub extern "C" fn pw_new() {
    with(|session| *session = Session::new());
    answer(Ok(None));
}

/// One binary WebSocket message from the server; answers the event batch
/// (`EventBatch` in types.ts).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pw_feed(ptr: *mut u8, len: usize) -> i32 {
    let message = unsafe { take(ptr, len) };
    answer(with(|session| session.feed(&message)).map(|json| Some(json.into_bytes())))
}

/// The messages to send, each as a `u32` little-endian length and its
/// bytes; 0 when there are none.
#[unsafe(no_mangle)]
pub extern "C" fn pw_take_outgoing() -> i32 {
    answer(Ok(with(Session::take_outgoing)))
}

/// Queues a `Resync` to send: `kind` 0 All, 1 Scene, 2 Pane `id`, 3 Tile
/// `id`. 1 when queued, 0 before the Welcome or after the stream ended, -1
/// for an unknown kind.
#[unsafe(no_mangle)]
pub extern "C" fn pw_resync(kind: u32, id: u32) -> i32 {
    let target = match kind {
        0 => Resync::All,
        1 => Resync::Scene,
        2 => Resync::Pane(id),
        3 => Resync::Tile(id),
        _ => return answer(Err(String::from("unknown resync kind"))),
    };
    let queued = with(|session| session.resync(target));
    answer(Ok(queued.then(Vec::new)))
}

/// A client message as JSON (`Hello`, `Ping`, `Close` or an `Input`);
/// answers its frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pw_encode(ptr: *mut u8, len: usize) -> i32 {
    let json = unsafe { take(ptr, len) };
    answer(with(|session| session.encode(&json)).map(Some))
}

/// One piece of a data paste (`PastePiece` in types.ts) as its input
/// frame, its type and its bytes in buffers of their own; answers the
/// frame. `scene` is the scene revision the page drew (an f64: revisions
/// stay below 2^53).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pw_encode_paste(
    scene: f64,
    id: u32,
    how: u32,
    size: u32,
    offset: u32,
    mime: *mut u8,
    mime_len: usize,
    data: *mut u8,
    data_len: usize,
) -> i32 {
    let (mime, data) = unsafe { (take(mime, mime_len), take(data, data_len)) };
    let frame = String::from_utf8(mime).map_err(|error| error.to_string()).and_then(|mime| {
        let how = PasteAs(u8::try_from(how).map_err(|error| error.to_string())?);
        with(|session| session.encode_paste(scene as u64, PasteData { id, mime, how, size, offset, data }))
    });
    answer(frame.map(Some))
}

/// The mirrored scene as JSON, `null` before the first snapshot.
#[unsafe(no_mangle)]
pub extern "C" fn pw_scene() -> i32 {
    answer(Ok(Some(with(|session| session.scene_json()).into_bytes())))
}

/// What the desktop paints over the scene as JSON, `null` for a scene
/// without it.
#[unsafe(no_mangle)]
pub extern "C" fn pw_rich() -> i32 {
    answer(Ok(Some(with(|session| session.rich_json()).into_bytes())))
}

/// The Cosmoja layout as JSON, `null` for a scene without it.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cosmoja() -> i32 {
    answer(Ok(Some(with(|session| session.cosmoja_json()).into_bytes())))
}

/// The panels' models as a JSON array (`models_json`).
#[unsafe(no_mangle)]
pub extern "C" fn pw_models() -> i32 {
    answer(Ok(Some(with(|session| session.models_json()).into_bytes())))
}

/// A pane's state without its rows and links; 0 for a pane the mirror
/// does not hold.
#[unsafe(no_mangle)]
pub extern "C" fn pw_pane(pane: u32) -> i32 {
    answer(Ok(with(|session| session.pane_json(pane)).map(String::into_bytes)))
}

/// A pane's hyperlink table; 0 for a pane the mirror does not hold.
#[unsafe(no_mangle)]
pub extern "C" fn pw_pane_links(pane: u32) -> i32 {
    answer(Ok(with(|session| session.links_json(pane)).map(String::into_bytes)))
}

/// `count` rows from stable index `first` (an f64: indices stay below
/// 2^53), `null` for rows not held; 0 for a pane the mirror does not hold.
#[unsafe(no_mangle)]
pub extern "C" fn pw_rows(pane: u32, first: f64, count: u32) -> i32 {
    answer(Ok(with(|session| session.rows_json(pane, first as u64, count)).map(String::into_bytes)))
}

/// The data of frame `index` of the window's `tile` event in the latest
/// batch, shown in place (no copy) until the next call that feeds or
/// resets; 0 when there is no such frame.
#[unsafe(no_mangle)]
pub extern "C" fn pw_tile_data(window: u32, index: u32) -> i32 {
    show(|session| session.tile_data(window, index))
}

/// The RGBA pixels of the rich scene's image `id`, shown in place (no
/// copy) until the next call that feeds or resets; 0 when the scene holds
/// no such image.
#[unsafe(no_mangle)]
pub extern "C" fn pw_image(id: u32) -> i32 {
    show(|session| session.image_data(id))
}

/// The JPEG file of the user's wallpaper picture `id` (Cosmoja's
/// `Wallpaper.image`), shown in place (no copy) until the next call that
/// feeds or resets; 0 when the mirror holds no such picture.
#[unsafe(no_mangle)]
pub extern "C" fn pw_picture(id: u32) -> i32 {
    show(|session| session.picture_data(id))
}

<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# zydra-proto

The protocol between a Zydra client and the Zydra desktop. A client opens the
`zydra` SSH subsystem (or, for the web app, the `/api/ws` WebSocket) and from
then on both sides exchange the frames described here. This crate holds the
message types, the framing codec, the validation the server applies to client
messages, the handshake order checks (`handshake.rs`), the flow control
accounting (`flow.rs`) and an optional streaming deflate. It is `no_std` with
`alloc` and builds for `wasm32-unknown-unknown`.

License: AGPL-3.0-only (see `LICENSE`).

## Frames

Every message is one frame:

```
varint len | u8 family | u8 version | body
```

- `len` is an unsigned LEB128 varint (7 bits per byte, low bits first, high
  bit set on every byte but the last). It counts the family byte, the version
  byte and the body, so it is at least 2.
- `len` is at most 4 MiB (4,194,304). Senders split bigger payloads. A reader
  refuses a larger `len` as soon as the varint shows it, before buffering.
  The server reads client frames with a 64 KiB limit.
- A reader that meets a family or a version it does not know skips the frame
  by its length. This is how the protocol grows without breaking old peers.

Example: `Ping(5)` is `04 00 01 02 05`: length 4, family 0, version 1, then
the body (variant 2 of `Control`, value 5).

## Bodies

A body is one value of its family's type, encoded with
[postcard 1.x](https://postcard.jamesmunns.com/wire-format). The parts used
here:

| Rust type | Wire form |
|---|---|
| `u8`, `bool` | one byte (`bool` is 0 or 1) |
| `u16`, `u32`, `u64` | LEB128 varint |
| `i16`, `i32` | zigzag, then LEB128 varint |
| `String`, `Vec<T>`, byte buffers | varint count, then the bytes or items |
| `[T; N]` | the N items, no count |
| `Option<T>` | `00` for none, `01` then the value |
| tuple, struct | the fields in declaration order, no names, no count |
| enum | varint variant index from 0, then the variant's fields |

A body must use all of its bytes; trailing bytes are an error. The types are
in `src/control.rs`, `src/scene.rs`, `src/pane.rs`, `src/tile.rs`,
`src/input.rs`, `src/clipboard.rs` and the shared ones in `src/common.rs`.
The order of fields and variants there is the wire order;
`tests/protocol.rs` pins it with golden bytes for every family.

## Families

| Family | Name | Direction | Carries |
|---|---|---|---|
| 0 | control | both | `Hello`, `Welcome`, `Ping`, `Pong`, `Credit`, `Resync`, `Close`, the host confirmation messages `HostConfirm`, `HostConfirmAnswer`, `HostConfirmClosed`, and `HostRequest` (desktop to relay only) |
| 1 | scene | server to client | the desktop around the windows: workspaces, windows, z-order, focus, panels (menus, launcher, dialogs, status bar), pointer shape, theme, notifications; for a client with `RICH_SCENE`, also what the desktop paints over its cells (see Rich scene) |
| 2 | pane | server to client | terminal grids: rows, scrolling, cursor, selection, hyperlinks, OSC 133 marks, history pages |
| 3 | tile | server to client | pixel windows as lossless damage rects (PNG, or raw RGBA for small rects) |
| 4 | input | client to server | keys, text and paste, pointer, scroll, focus, resize, panel actions, workspace commands, history requests, the launcher, data pastes (a picture from the device's clipboard) |
| 5 | clipboard | server to client | `Copy`: text for the client's clipboard or primary selection, caused by that client's own input |
| 6 | view | both | the desktop's host menus for a client that runs them itself: key bindings, menu pages and their deltas, `Open`, `Invoked` (server); `Invoke`, `Resync` (client). See Host menus |
| 7 | provider | both | a desktop's windows without placement for a client that places them itself: the provider scene's snapshot and deltas (server); `Provide`, `Hide`, window input and `Focus` (client). See Window providers |

Every family is at version 1, except the provider family (7), which is at
version 2. Its capability ids negotiate the version: 59 and 60 stand for
version 2, 54 and 55 stood for version 1. A client gets provider frames only
from a desktop that speaks its version; any other sends it the scene.

## Versioning

- Each family's body has a version byte. A change to an existing variant or
  struct (a new field, a removed field, a changed type) needs a new version
  of that family. A peer sends a newer version only to a peer that said it
  speaks it.
- New enum variants go at the end, after every existing one. A sender uses
  them only after the peer advertised the capability that introduced them.
- Capability ids, pointer shapes, panel kinds, device kinds, symbols, tones
  and roles are numbers rather than enums: a peer that sees a value it does
  not know keeps it and falls back to a default.
- `Hello.protocol` and `Welcome.protocol` carry the overall protocol version,
  1 here. It goes up when the set of family versions changes.
- `Hello` and `Welcome` are frozen. They always travel as control frames of
  version 1 with the fields they have now, whatever control version the peers
  move to later, so a peer of any version can read the handshake. New needs
  go into capabilities.

## Connection

1. The client sends `Hello { protocol, client, version, device, viewer,
   capabilities }`. `viewer` is its size in cells and the pixel size of one
   cell (0 if unknown). It sends nothing else until `Welcome` arrives.
2. The server answers `Welcome { protocol, viewer, capabilities, limits }`:
   the protocol version both speak, the viewer id, the capabilities both
   support (the client's list filtered by the server's, in the client's
   order) and its limits. A server that cannot serve the client sends
   `Close` instead.
3. The server sends a scene snapshot (a `RichSnapshot` to a client with
   `RICH_SCENE`) and a pane snapshot for each terminal window. For each
   pixel window it sends `Tile::Size`, then a keyframe commit (see Pixel
   windows). Deltas follow.
4. Either side may send `Ping(n)`; the other answers `Pong(n)`. The web app
   pings every 25 seconds. The guest pings each viewer every 2 seconds, one
   ping at a time (an unanswered one is given up after 30 seconds); the
   round trip is the ping that viewer's own status bar shows.
5. A side that ends the connection sends `Close { code, reason }` first.
   Errors never appear in the stream as text.

The handshake order is strict, and `ServerHandshake` and `ClientHandshake`
check it:

- The client's first frame is `Hello`. Anything else first closes the
  connection with code 1 (protocol error), including a frame of an unknown
  family or version.
- The client sends `Hello` once. A second `Hello`, or a `Welcome` from the
  client, closes with code 1.
- The server's first frame is `Welcome`, or `Close`. Anything else first, a
  second `Welcome`, or a message only clients send (`Hello`, `Credit`,
  `Resync`, `HostConfirmAnswer`, input) closes with code 1. A client that
  sends a message only servers send (`Welcome`, `HostConfirm`,
  `HostConfirmClosed`) is closed with code 1 too.
- `Close` is allowed at any point.

Capabilities in protocol version 1:

| Id | Name | Meaning |
|---|---|---|
| 1 | `DEFLATE` | the server compresses its stream (see below) |
| 2 | `TILE_RGBA` | the client accepts raw RGBA damage up to 64x64 pixels |
| 3 to 6 | `VIDEO_H264`, `VIDEO_HEVC`, `VIDEO_AV1`, `VIDEO_VP9` | reserved for video tiles; no video messages exist yet |
| 7 | `CLIPBOARD` | the client takes clipboard writes (family 5) |
| 8 | `HOST_CONFIRM` | the client draws host confirmations and answers them (see below) |
| 9 | `RICH_SCENE` | the client draws the desktop's shapes itself and moves the desktop itself (see Rich scene) |
| 10 | `LAUNCHER_INPUT` | the relay and the desktop both take the `Launcher` input. The relay grants it, when the desktop granted `RICH_SCENE`; the desktop never does, because an older relay passes a desktop's grants on and would then close on the frame |
| 11 | `DATA_PASTE` | the relay and the desktop both take the `PasteData` input (see Data paste). The relay grants it to a client that offered it, when the desktop granted the relay `DATA_PASTE_DESKTOP`; the desktop never grants this id |
| 12 | `DATA_PASTE_DESKTOP` | between the relay and the desktop only: the relay offers it to the desktop in place of a client's `DATA_PASTE`. A client never offers it and never gets it |
| 13 | `HOST_REQUESTS` | between the relay and the desktop only: the relay offers it when the connection's principal may ask the host for what the owner's terminal asks, and a desktop that sends `HostRequest` grants it (see Host requests). A client never offers it and never gets it |
| 14, 15 | `VIEWER_LIGHT`, `VIEWER_DARK` | statements, not features: the client's page (or the native client's terminal) is drawn in a light scheme, or a dark one. A client offers at most one; nobody grants either, and a relay passes them to the desktop as it passes every id it does not know. While no terminal of the owner's is attached, a desktop whose theme follows the client draws in the viewer's own terminal colours when it sent them (`TERMINAL_COLORS`), else the colours the owner's terminal reported last (saved across restarts), else Zydra's own colours for that scheme (the site's palette) |
| 16 | `LAUNCH_RECIPE` | the relay takes the `LaunchRecipe` input and draws the recipe's approval screen as a host confirmation (see Recipe launch). The relay grants it, to a client that offered it with `HOST_CONFIRM`, on a connection whose principal is the account itself; the desktop never does, and the relay never passes it to the desktop |
| 17 | `COSMOJA` | the client draws the Cosmoja layout's chrome itself (title bars, top bar, dock, wallpaper, snap preview) and gets the Cosmoja scene (see Cosmoja). It needs `RICH_SCENE`: a desktop grants it only together with that. The desktop grants it; a relay passes it on as it passes every id it does not know |
| 18 | `COSMOJA_INPUT` | the relay and the desktop both take the `Cosmoja` input (see Cosmoja). The relay grants it, when the desktop granted `COSMOJA`; the desktop never does, for the reason given for `LAUNCHER_INPUT` |
| 19 | `RECIPE_MANAGE` | the relay takes the `Recipes` input and answers each with `Control::Recipes` (see Recipe management). The relay grants it exactly where it grants `LAUNCH_RECIPE`, to a client that offered both; the desktop never does, and the relay never passes the id, the input or the answer to the desktop |
| 22 | `RECIPE_AUTHOR` | the relay takes the `RecipeWork` input and answers each with `Control::RecipeWork`, and takes `mine/<id>` in `LaunchRecipe` (see Recipe work). The relay grants it where it grants `RECIPE_MANAGE`, to a client that offered both, while the host's switch for it is on; the desktop never does, and the relay never passes the id, the input or the answer to the desktop |
| 23 | `RECIPE_COMMUNITY` | the community verbs of `RecipeWork`. The relay grants it only with `RECIPE_AUTHOR` and only while the host's publish switch is on |
| 24 | `HOST_WORKSPACES` | between the relay and the desktop only: the relay offers it when the host answers the Public workspaces panel for the connection's principal (the account itself, a demo's too, never a share-code guest's) and the host's switches are on, and a desktop that sends `HostRequest::Workspaces` grants it (see Host requests). A client never offers it (the relay drops a client's), and the relay never passes it on to a client |
| 25 | `HOST_CODES` | between the relay and the desktop only: the relay offers it when it shows the account's share code (and a developer's demo code) on this connection, to the account's own principal with a client that draws host confirmations, and a desktop that sends `HostRequest::ShareCode` or `DemoCode` grants it. A client never offers it and never gets it |
| 26 | `HOST_ENTRY` | the client draws `HostEntry` (a host confirmation with one text field) and answers it with `HostEntryAnswer`. Only the relay grants it, to a client that offered it with `HOST_CONFIRM`, for the credentials dialog; it never passes it, the entry or the answer to the desktop |
| 27 | `HOST_CREDS` | between the relay and the desktop only: the relay offers it when it runs the credentials dialog on this connection (the account's own paid principal, a client granted `HOST_ENTRY`, the host's switch on), and a desktop that sends `HostRequest::Credentials` grants it. A client never offers it |
| 28 | `HOST_WELCOME` | between the relay and the desktop only: the relay offers it where it takes recipe launches (the account's own connection, a demo's too), and a desktop that sends `HostRequest::Welcome` grants it (see Host requests: a `Launch(id)` step opens only a recipe of the host's catalog, rate-limited, through the approval). A client never offers it (the relay drops a client's), and the relay never passes it on to a client |
| 29 | `PREDICT` | the client predicts terminal echo: a desktop that grants it sends this client `InputAck` and `PaneOp::Line` (see Predicted echo). The relay passes the client's offer on only for accounts its switch allows (`ZYDRA_PREDICT`) and removes it otherwise |
| 30 | `PAGE_SHEETS` | the client opens its own Account, Subscription and Launch sheets on a click on a target with role `OPEN_ACCOUNT`, `OPEN_PLAN` or `OPEN_LAUNCH`, then sends the `PanelAction`. The desktop grants it with `RICH_SCENE`, and then gives those roles to the menu rows only the owner's SSH connection answers (GitHub, the signed-in browsers, the plan) and to the welcome card's launch rows, instead of a notice saying where the sheet is. A relay passes it on as any id it does not know |
| 32 | `TIMELINE_PIXELS` | the client draws Cosmoja's timeline over the dock itself and points at the desktop's timeline sheet by pixel: a `Pointer` on the sheet's cells while it is up carries `px` as the pixel in the desktop's own grid (columns times the `Screen` cell width, rows times its height), so a drag along the line moves by the pixel. The client sends `px` there only for its timeline, never for a window under the sheet. The desktop grants it with `RICH_SCENE`; a relay passes it on as any id it does not know. Without it the client points at the sheet by cell |
| 33 | `TERMINAL_COLORS` | the client sends `Control::TerminalColors` (its terminal's OSC 10, 11 and 4 colours) after the `Welcome` and again when a probe finds others. The local desktop draws in them. A guest of protocol 57 or later grants it too and, while no SSH terminal of the owner's is attached, draws in them and saves them as an SSH terminal's; its host must know 57 first, as an older relay closes on the control variant it cannot decode. A relay passes the offer and the grant on as any id it does not know |
| 34 | `PAST_PICTURE` | the client cannot read the recording itself (the native client): while it watches the past (`Rich.mode` is `Past`) the desktop sends it the recorded picture of its playhead as the window `PAST_WINDOW` over the desktop area, in front of the live windows, unframed, and the scrub preview of the moment under its pointer as another such window above the sheet; its sheet then follows the pointer as the owner's does. The desktop grants it with `RICH_SCENE`; a relay passes it on as any id it does not know. Without it the client shows the live windows with the past's badge |
| 35 | `SWITCH_PHASES` | the client shows the host's branch switch, restart and upgrade phases (`Control::Switch`). Only the host's relay grants it, on a connection whose principal is the account itself, and never passes it on to the desktop. Without it the client sees the desktop go away and reconnects as before |
| 48 | `FILE_OFFER` | the desktop may offer files (`Control::FileOffer`, an agent's download button). The client asks with its own card naming the source, the file name, its size and where it goes, answers `FileAccept`, and keeps the `FileChunk`s in its Downloads folder only when size and SHA-256 match at `FileDone`; it never takes a path from the desktop. The local desktop and `zydra ssh` grant it, and the cloud desktop through the host's relay, which passes the four messages only for a client it was granted to |
| 51 | `HOST_HOME` | between the host's relay and the desktop only, like `HOST_WELCOME`: the relay offers it while the first screen's staged rollout runs, on a connection whose principal is the account itself. A desktop that grants it opens a new workspace with the agent's side chat docked on its General tab and reports `WelcomeStep::HomeShown`, `HomeSignIn` and `HomeExample`. A client never offers it (the relay drops a client's), and the relay never passes it on |
| 40 | `VIEW_MENUS` | the client runs the desktop's host menus itself from the view family (see Host menus). Only the relay grants it, to a client that offered it, when the desktop granted the relay `VIEW_MENUS_DESKTOP`; the desktop never grants this id |
| 41 | `VIEW_MENUS_DESKTOP` | between the relay and the desktop only: the relay offers it in place of a client's `VIEW_MENUS`, and a desktop that sends the view family grants it with `RICH_SCENE` and `PANEL_MODEL`. A client never offers it and never gets it. (43 to 45 are kept for the rest of the view family; 46 and 47 are the client's `LOCAL_PACING` and `TILE_SHM`) |
| 42 | `VIEW_LAYOUT` | with `VIEW_MENUS`: the client takes this viewer's Tiling plane (`View::Layout`) and draws the navigation chords' result at once, then the desktop's scene settles it. The desktop grants it to a viewer it grants `VIEW_MENUS_DESKTOP` (the view family reaches the client only through a relay that knows it) |
| 49 | `TILE_COPY` | the client takes `TileFormat::Copy` damage: a rect of a pixel window's surface copied from elsewhere in it (data: the source's x and y, u32 little-endian), never in a keyframe, before the commit's other rects, each reading the surface as the commit before left it. The desktop grants it and sends a page that scrolled as one copy and the rows it brought in. Its host must know the format first (the relay decodes tile frames) |
| 50 | `TILE_CACHE` | the client keeps a block cache per pixel window and takes `TileFormat::Cached` damage: a run of whole 64x64 blocks of one grid row (smaller at the right and bottom edges) with one slot (below 1024) per block. Data: one byte, 0 to fill the blocks from their slots or 1 to store the commit's blocks in them once all its other rects are drawn, then the slots, u32 little-endian. Fills read the slots as the commits before left them and may be part of a keyframe; the client never empties a slot on its own (a window's slots go with the window, and stay across a `Size`); the server picks the slots and remembers what each holds, and forgets a window's on any `Resync` of it. A fill of a slot the client lacks, or one of another size, breaks the commit: the client asks `Resync::Tile`. The desktop grants it; its host must know the format first (the relay decodes tile frames) |
| 52 | `TILE_ZSTD` | the client takes `TileFormat::Zstd` damage: one byte, the channels a pixel has (3, every pixel opaque, or 4), then one zstd frame of the rect's rows, each byte less the same channel of the pixel to its left (PNG's Sub filter; the first pixel of a row as it is). The desktop grants it and sends such rects instead of PNG; its host must know the format first (the relay decodes tile frames). 51 is `HOST_HOME` |
| 54, 55 | `WINDOW_PROVIDER_V1`, `WINDOW_PROVIDER_V1_DESKTOP` | version 1 of the provider family, which only desktops of v1.21 speak. Nothing offers or grants them now, and the relay takes both out of a client's offer and a desktop's grant |
| 59 | `WINDOW_PROVIDER` | the client places the desktop's windows itself, among windows of other sources: the connection gets the provider family instead of the scene (see Window providers). The local desktop grants it. Through the host's relay only the relay grants it, to a client that offered it, when the desktop granted the relay `WINDOW_PROVIDER_DESKTOP`; the desktop never grants this id, since a relay from before the family passes such a grant on and drops the family's frames. The id stands for version 2 of the family |
| 60 | `WINDOW_PROVIDER_DESKTOP` | between the relay and the desktop only: the relay offers it in place of a client's `WINDOW_PROVIDER`, and a desktop that serves provider connections grants it. A client never offers it (the relay drops a client's) and never gets it |

## Compression

With `DEFLATE` accepted, every byte the server sends after the `Welcome`
frame is one raw deflate stream (RFC 1951, no zlib header), sync-flushed
after each frame, so each frame can be decoded as soon as its bytes arrive.
The client inflates the stream and feeds the output to its frame reader.
Client-to-server bytes are never compressed. On the WebSocket the same
`DEFLATE` capability applies: the `Welcome` arrives in a binary message of its
own, and each later message is one sync-flushed chunk of the stream, so a
browser inflates message by message (the server does not offer
permessage-deflate). The crate's `deflate` feature provides the compressor
and a decompressor with bounded output; it builds for wasm32.
`Decompressor::decompress` returns `true` when it stopped at its output limit
with more output possibly pending, even if the input is used up; call it
again until it returns `false`.

## Flow control

The scene (1), pane (2) and tile (3) families are flow-controlled channels;
control, input and clipboard are not. Each channel has a window: the credit granted,
`Welcome.limits.credit`, minus the bytes in flight, which are the bytes sent
minus the bytes the client returned. Bytes are whole frames, length varint
included, counted before compression (`Frame::size`). When the client has
handled frames, it returns `Credit { channel, bytes }` with the channel's
family number. Frames of the provider family (7) count on the scene
channel: a provider connection gets no scene, and the client returns their
credit as channel 1.

- The server may start a frame while any of the window remains, even a frame
  bigger than what is left. A channel overshoots by at most one frame, so a
  frame larger than the window never deadlocks.
- Credit returned beyond the bytes sent is ignored: a client cannot grow its
  window past the grant by returning more.
- Counts saturate in 64 bits.
- While a window is closed, the server queues that channel's frames. For
  tiles it drops whole older commits instead (see Pixel windows).

`CreditWindow` implements the send side.

## Requests the server limits

- The server keeps one history request per pane. A request that arrives
  while an earlier one for the same pane is unanswered replaces it, so a
  client waits for each page before asking for the next.
- The server coalesces `Resync` requests: several for the same target before
  the snapshot goes out produce one snapshot, and `Resync(All)` covers the
  others.

## Revisions

- Every scene message carries a scene revision; every pane message carries
  that pane's revision. A delta applies on top of the previous revision.
- Every input names the scene revision and the pane revision the user saw,
  so the server can apply a click to what was on screen at the time or drop
  it. The server owns the state; the client never runs anything it receives.
- A client that loses track (a decode failure in a delta, a gap it cannot
  explain) sends `Resync` for the scene, a pane, a tile or everything and
  gets a snapshot.

## Rich scene

The desktop paints more than cell text: key chips, icons, rounded fills,
the timeline's line. A terminal gets those as pixels. A client that
advertised `RICH_SCENE` gets them as data, draws them with its own
elements and animates the desktop itself. A client without the capability
gets none of this: no `RichSnapshot`, none of the ops below, none of the
panel kinds 7 to 15, and the same bytes as before the capability existed.

What changes for a client with `RICH_SCENE`:

- Snapshots. The server sends `Scene::RichSnapshot { scene, rich }` in
  place of `Scene::Snapshot`, on attach and on every scene resync. `scene`
  is the same `SceneSnapshot`; `rich` is the `Rich` state: one
  `PanelDetail` per panel that has one, the images, the camera, the
  timeline's strip, the overview, the reduced motion setting, the mode
  and the phone's windows.
- Deltas. `SceneDelta` may hold the ops after `Dismiss`: `PanelDetail`,
  `Image`, `Camera`, `Strip`, `Overview`, `ReducedMotion`, `Motion`,
  `Bounce`, `Mode` and `PhoneWindows`. `Motion` and `Bounce` change no
  state; each of the others replaces a part of `Rich`.
- Final geometry. `Place.rect` and `Chrome.tile` say where a window comes
  to rest, never a step of an animation. The windows of every workspace
  row are in the scene, those of other rows above or below the screen.
- The camera. `Camera { x, y }` is the plane cell at the screen's top-left
  corner. A window's place on the plane of windows is its screen rect plus
  the camera, so a pan changes the camera and every window's screen rect
  by the same amount and leaves the plane as it was.
- Motion. The client moves from the picture it shows to the new one. A
  delta animates unless its first op is `Motion(Snap)`, which the server
  sends for a resize or a first layout: the client then shows the result
  at once. A snapshot is always shown at once.
- Bounce. `Bounce(edge)` says the camera was asked to move past the
  `Left`, `Right`, `Top` or `Bottom` edge of the workspace. The client
  shows its edge bounce. It is an event: nothing holds it.
- Overview. `Overview { selected }` is set while the overview is open. The
  client zooms out over the plane; the windows' places stay those of the
  desktop. `selected` is the window the keyboard is on.
- Reduced motion. `ReducedMotion(true)` means the account asked for no
  animations.
- Mode. `Mode` is `Live`, or `Past { branch, time, playing }` while this
  viewer watches the recording: `branch` is the timeline branch, `time`
  the instant in the recording in microseconds since the Unix epoch (the
  timeline tree's clock), `playing` whether the playhead advances. In the
  past the client shows the recorded picture and a playback badge and
  takes no app input. The windows in the scene stay the live ones.
- Phone windows. `phone_windows` lists the handles of the windows a phone
  viewer of this desktop shows right now. The desktop marks such a tile
  with an accent border and a phone glyph in its title tag, and the client
  does the same. The client ignores a handle the scene does not hold.

A `PanelDetail` says what its panel paints besides its rows:

- `graphics`: shapes in place of cells, each covering `cols` by `rows`
  cells from `row`, `col`. The panel's row keeps a text substitute of the
  same width under each shape, so the rows alone still read. The shapes
  are `Keycap` (one key chip), `Icon` (a `Symbol` by number, 1 to 19 so
  far, 13 to 19 being the timeline's play, pause, previous, next, branch,
  back and history; a client draws the text substitute for one it does not know),
  `Image` (one of the scene's images by id, optionally clipped to a
  circle), `Check`, `Progress` (a percentage, or a sweeping block at
  `phase` of 16), `Signal`, `Arrow`, `Phone`, `BranchMark` and `Tree` (the
  timeline's branches).
- `decorations`: pixels under the cells, painted in order: `Fill`,
  `Outline`, `Edge`, `Rule`, `Divider`, `Seam`, `Caret`, `Dots`, `Qr` and
  `Selection`. Rects, rows and columns are in panel cells, lines are one
  pixel thick, colours are `Rgba` with straight alpha. With a detail the
  client paints no cell backgrounds for the panel: the decorations are its
  fills.
- Selection. The `Selection` decoration is the highlighted row or action,
  with a `Tone` (`PLAIN` 0, `ACCENT` 1, `DANGER` 2) and whether it is
  pressed. A panel has at most one, and the client moves it between rows
  itself.
- `roles`: what the panel's hit targets are, by action: `PLAIN` 0,
  `BUTTON` 1, `DEFAULT` 2 (Enter presses it), `CANCEL` 3 (Esc presses it),
  `DANGER` 4, `TOGGLE` 5, `LINK` 6, `ROW` 7, `UPLOAD` 8 (the client opens
  its own file picker on the click, then sends the `PanelAction`; the
  Zydra menu's Upload Files & Configs to a web page as wide as a desktop),
  `OPEN_ACCOUNT` 9, `OPEN_PLAN` 10, `OPEN_LAUNCH` 11 (the client opens its
  own Account sheet, Subscription or Launch sheet on the click, then sends
  the `PanelAction`; only to a client granted `PAGE_SHEETS`).
  A target without a role is a plain click area.
- `base`: the colour under the panel's cells as the desktop paints it,
  `Rgba` with straight alpha: a glass panel's tint with its alpha, an
  opaque panel's base with alpha 255. The client tints its glass with it
  and paints no cell background equal to it.

A detail belongs to its panel. A `Panel` op that replaces a panel drops
its detail, so the server sends the detail again after it; `RemovePanel`
drops it too.

An `Image` is a small picture a panel shows, such as an app's icon: an id
the server assigns, a width and a height of 1 to 128 pixels, and
`width * height * 4` bytes of raw RGBA. The `Image` op adds one or
replaces the one with the same id. A scene holds at most 256 images, and
they stay until the next snapshot: a server that needs more sends a fresh
snapshot with only those in use.

`Strip` is the timeline's line on the status bar's top edge: the screen
columns it spans, its recorded stretches, the watched stretch, the
snapshot dots, the playhead, whether the desktop is live, and its six
colours. Positions are in eighths of a column from the line's left end.
`Tree` is the same for the branches that grow out of the line: one `Limb`
per branch, with heights in sixteenths of a row above the line.

The panel kinds 7 to 15 (`KEYS`, `PORTS`, `SETTINGS`, `WAYS_IN`,
`TIMELINE_SHEET`, `NOTICE`, `UPLOAD`, `PAIRING`, `MAILBOX`) tell a
`RICH_SCENE` client which panel it draws. Other clients get `OTHER` or
`DIALOG` for the same panels (the mailbox's list gets `MENU`).

`InputEvent::Launcher` came with the rich scene. It opens the launcher in
the sender's view whatever key the account bound to it and whether the
status bar has room for its item; an open launcher stays open, and a
dialog the host asked for stays until it is answered. It is the
input family's last variant and has no fields, so the family stays at
version 1. A client sends it only after the `Welcome` granted
`LAUNCHER_INPUT`. Every hop decodes a client's frames before it acts on them
or passes them on, so a server or a relay built before the variant closes
the connection with code 1 for it. That is why the relay grants the
capability and the desktop does not: a relay that knows the input grants
it over a desktop that granted `RICH_SCENE`, and an older relay, which
passes a desktop's grants on as they are, has nothing to pass.

## Terminal rows

A row is a list of runs. A run is consecutive cells with one style: its text
(graphemes in order; a wide grapheme covers two cells and appears once), the
number of cells it covers, and a hyperlink id (0 for none). Cells after the
last run are blank in the default style. A client whose Unicode width table
disagrees with a run's text pads or clips the run to its cell count so later
runs stay aligned. Colours are as shown, reverse video already applied; the
client draws the selection itself from the pane's selection.

Rows in the history have stable indices; the screen's top row has index
`top`. `HistoryPage` answers a history request with rows `start` to
`start + rows.len() - 1`. A page may be shorter than requested so it fits in
a frame; the client asks again for the rest. Rows are gone only when they lie
before the page's `first_existing`, never because a page left them out.

## Predicted echo

A client granted `PREDICT` (29) draws typed text before the guest echoes it
and checks the guest's answer against it. The server helps in two ways.

- `PaneOp::Line(LineMode { echo, canonical })`: the termios `ECHO` and
  `ICANON` bits of the PTY of a native shell pane, in the delta right after
  each snapshot of the pane and whenever one of them changes. Echo off with
  canonical on is a password-style read (sudo, ssh, `read -s`): the client
  never predicts there. Echo off with canonical off is a program that
  echoes by itself (zsh, readline, full-screen programs). Echo on with
  canonical on is the kernel echoing a plain line. A pane without a PTY
  never gets the op.
- `Control::InputAck(n)`, the control family's variant 16: how many `Input`
  frames with `InputEvent::Key` (any action) or `InputEvent::Text` the
  client sent since its `Hello`, applied or refused, that the desktop took.
  It goes once the newest of them is 40 ms old, after every pane frame the
  server queued for the client before, and only when `n` grew. The relay
  keeps it behind pane frames that wait for credit. A client that sends
  one breaks the protocol.

A client that was not granted `PREDICT` gets neither. Guests send them
from guest protocol 53 on, and a host must know 53 first: an older relay
closes on a control variant it cannot decode.

## Switch phases

`Control::Switch(SwitchUpdate)`, the control family's variant 18, goes
only between a client granted `SWITCH_PHASES` and the host's relay:

- `SwitchUpdate::Phase(SwitchPhase)`, relay to client: the account's
  switch as the keeper reports it to the SSH overlay (`Queued`,
  `Fetching { percent }`, `Saving`, `Restoring { at }`, `Reconnecting`,
  `Done`, `Restarting { notice }`, `Restarted`, `Upgrading { percent }`,
  `Refused`, `Failed { reason }`), with the overlay's words for a restart
  and a failure (at most `MAX_SWITCH_REASON` bytes). From a phase that
  stops the desktop on, the relay keeps the client connected while the
  desktop goes away; after `Done` or `Restarted` it closes with
  `RESTARTING` and the client reconnects at once, after `Failed` with
  `GOING_AWAY`. A switch that ended before the connection is not sent.
- `SwitchUpdate::Cancel`, client to relay: stop fetching the point from
  storage offsite (Esc while `Fetching`). The desktop never hears it.

The desktop never sends either; the relay drops one from it.

## Hyperlinks

`Hyperlink.uri` comes from OSC 8 sequences that any program in the guest can
print, so it is untrusted. Clients open only `http`, `https` and `mailto`
links and show anything else as text. `Hyperlink::is_safe_scheme` checks
this: the scheme must start the URI (no leading whitespace), be made of the
characters RFC 3986 allows, match without case, and the URI must hold no
control characters. Clients never insert a URI as raw HTML.

## Clipboard

The server sends `Copy { target, text }` (family 5) only to a client that
advertised `CLIPBOARD`:

- for a copy action in the client's own input: a terminal selection (copy
  on select), a copy shortcut, a launcher result's copy;
- for a clipboard write by a program in a window this client gave input to
  last: an OSC 52 write, an agent's copy, or a graphical app's copy
  (including one made by a click in the app, such as its Copy menu item or
  a page's copy button). Input is a key, text, a paste or a pointer press;
  the desktop owner's terminal, phone and paste count as well. Whoever gave
  the window input last gets the copy: another client, or the owner's
  terminal as an OSC 52.

So a copy goes to the device that last gave its window input, which is
not always the device that caused it: a program that copies on a timer
copies to whoever touched its window last. Copies are never broadcast.
`target` is `Clipboard` (what paste reads) or `Primary` (the middle-click
selection; a client without one ignores it). `text` is at most
`clipboard::MAX_TEXT` (1 MiB); the server sends nothing for a longer copy,
and a client drops a longer one (`ClipboardMessage::is_consistent`). The
text is untrusted: it goes on the clipboard, and a client never types or
runs it. A newer copy may replace an older one that has not gone out yet.
The family is not flow controlled. Paste goes the other way: text as
`InputEvent::Text` with `paste` set, a picture as a data paste.

## Data paste

A client whose `Welcome` granted `DATA_PASTE` may paste a picture from its
device's clipboard with `InputEvent::PasteData`. It is the input family's
last variant, after `Launcher`, so the family stays at version 1.

- A paste goes in pieces. Each piece carries the paste's `id`, `mime`,
  `how`, the whole `size`, and its own `offset` and `data`. The first piece
  is at offset 0, each next one starts where the one before ended, and the
  last ends at `size`. A piece holds 1 to 32 KiB
  (`validate::MAX_PASTE_PIECE`), the whole at most 16 MiB
  (`validate::MAX_PASTE`). A client gives each paste another `id` than its
  last one.
- Other input may go between the pieces. A client sends the next piece
  only while its transport's send buffer is short, so a key typed during
  an upload waits for a piece or two, not for the picture.
- A piece at offset 0 starts a new paste and drops an unfinished one. A
  piece that does not follow the one before it drops the paste, and the
  server ignores the rest of its pieces.
- `mime` is one of `validate::PASTE_TYPES`: `image/png`, `image/jpeg`,
  `image/gif`, `image/webp`. The server checks that the data starts with
  that type's signature and drops the paste if not.
- `how` says what the desktop does with the whole picture. `KEY` (0): the
  picture becomes the clipboard that programs on the desktop read
  (`wl-paste`, Claude Code, Codex), and the window focused in the sender's
  view gets Ctrl+V, as it does from a terminal whose clipboard holds the
  picture. Those programs ask for `image/png`, so a client converts other
  types to PNG for a `KEY` paste. `PATH` (1): the picture becomes a file in
  the focused terminal's paste directory and its path is pasted as text,
  as dropping a file on a terminal types its path. A graphical window gets
  the picture as a paste either way. `UPLOAD` (2), only with the type
  `application/x-tar` (`validate::UPLOAD_TYPE`): the archive's files are
  saved into the home by the desktop's upload helper, which tells the
  sender how it went in a notice. A desktop from before `UPLOAD` would drop
  such a paste and keep the connection, so the host's relay stops it there
  (guest protocol below 49) and tells a client granted `HOST_CONFIRM` in a
  notice to restart the desktop.
- The server sends no answer. A paste it drops shows as a hint in the
  sender's status bar.
- The picture stays what programs read until something newer is on a
  clipboard: the desktop owner's terminal gives input (its clipboard
  answers again), a client pastes text or another picture, a program on
  the desktop copies, or the sender disconnects.

Two capability ids carry the grant, because every hop decodes a client's
frames: a relay or a desktop from before the input closes the connection
with code 1 for it. The client offers `DATA_PASTE` (11). The relay takes
it out of the `Hello` it forwards and offers the desktop
`DATA_PASTE_DESKTOP` (12) in its place. A desktop that takes the input
grants 12, and the relay then grants the client 11 and never passes 12
on. A relay from before the input forwards the client's 11 as it is, and
no desktop grants 11, so through such a relay the client is granted
nothing and sends nothing.

## Recipe launch

A client whose `Welcome` granted `LAUNCH_RECIPE` (16) may ask to launch a
recipe with `InputEvent::LaunchRecipe { recipe }`, the input family's
last variant, after `PasteData`, so the family stays at version 1.
`recipe` is a catalog id: 2 to 40 of `a-z`, `0-9` and `-`
(`validate::valid_recipe_id`), or, where the `Welcome` granted
`RECIPE_AUTHOR` (22), `mine/` and an id: one of the person's own recipes
(`validate::valid_launch_ref`). A reference of another form is dropped and
the connection stays: the web app takes ids from `#launch=` links. For a
`mine/` recipe the relay reads the file from the desktop itself
(`zydra recipe show`), checks it and draws the approval from that text;
the launch carries the text's digest and the desktop refuses another.

Only the host's relay takes the input. It looks the id up in the host's
own catalog and draws the approval screen as a host confirmation (see Host
confirmations) in the viewer that asked: what the recipe runs and which
credentials it needs, with Approve only once every credential is added.
An unknown id gets a notice with one action. On Approve the host runs the
recipe in the desktop and replaces the dialog with its progress, then
with the result. The relay consumes the input and never passes it to the
desktop. It grants 16 itself, only together with `HOST_CONFIRM`, and only
on a connection whose principal is the account itself (a demo too, never
a share-code guest); a relay from before the input closes the connection
with code 1 for it, so a client sends it only with 16 granted. A relay
drops the input from a client it did not grant 16 and keeps the
connection.

## Recipe management

A client whose `Welcome` granted `RECIPE_MANAGE` (19) may manage the
recipes installed in the desktop, as the SSH Launch panel does, with
`InputEvent::Recipes(RecipeAsk { serial, verb, recipe })`, the input
family's variant 13, after `Cosmoja`. `serial` is the client's own count.
`verb` is `LIST` 0, `STOP` 1, `RESTART` 2, `LOGS` 3 or `REMOVE` 4.
`recipe` is a catalog id for every verb but `LIST`, which names none, or,
where the `Welcome` granted `RECIPE_AUTHOR` (22), `mine/` and an id. An
unknown verb, a `LIST` with a recipe or another verb without a valid one
is dropped and the connection stays. Launch is not a verb here: it stays
`LaunchRecipe`, with its approval. The client asks the person before it
sends `REMOVE`; the relay does not ask again.

Only the host's relay takes the input. It runs the verb in the desktop as
the SSH panel does (`zydra recipe <verb> <id>`, at most 60 s), then reads
what is installed (`zydra recipe list`), and sends one
`Control::Recipes(RecipesAnswer)`, the control family's variant 11:

- `serial`, `verb` and `recipe` as asked;
- `ok`: the verb ran and exited 0 (`LIST`: the list was read);
- `message`: one line of at most 200 characters for the client's status,
  such as "Stopped Hermes Agent." or "Restart failed: ...", empty for a
  `LIST` or `LOGS` that worked;
- `installed`: what is installed now, at most 64 entries of `id`,
  `state`, `health` (one line of at most 40 characters each) and
  `approved` (the desktop's approval record allows a host restart; without
  it the client offers a launch in Restart's place), or None when the list
  could not be read;
- `lines`: for `LOGS` only, the newest log lines, oldest first, at most 14
  of at most 160 characters.

Every string from the desktop goes through the guest-text filter. Longer
lists do not decode; a client drops an answer that breaks the other
limits (`RecipesAnswer::is_consistent`). The relay runs one ask at a time
per connection: an ask that comes while one runs is answered at once with
`ok` false and "Your desktop is still answering the last request." A verb
that runs goes on when the client leaves. The relay grants 19 itself,
only together with `LAUNCH_RECIPE`, so never to a share-code guest, and
drops the input from a client it did not grant 19. A relay from before
the input closes the connection with code 1 for it; the desktop never
gets it, and the relay drops a `Control::Recipes` that comes from the
desktop. A client never sends `Control::Recipes`: the server closes the
connection with code 1 for it.

## Recipe work

A client whose `Welcome` granted `RECIPE_AUTHOR` (22) may make and change
its own recipes with `InputEvent::RecipeWork(RecipeWork { serial, verb,
recipe, text })`, the input family's variant 14, after `Recipes`. `serial`
is the client's own count. A reference is a catalog id, `mine/<id>` or
`community/<slug>`, a slug being 2 to 80 of `a-z`, `0-9` and `-`. The
verbs, the references they take and their `text`:

| verb | | recipe | text |
|---|---|---|---|
| 0 | `MINE_LIST` | none | none |
| 1 | `TEMPLATES` | none | none |
| 2 | `NEW` | `mine/<id>` | a recipe form as JSON, or `{"template":"web"}`; at most 8 KiB |
| 3 | `SAVE` | `mine/<id>` | the recipe file, YAML; at most 60 KiB |
| 4 | `SHOW` | any | none |
| 5 | `TEST` | any | none |
| 6 | `INSTALL` | none | one line of at most 240 bytes: an https link, a folder in the desktop or `community/<slug>` |
| 7 | `CONFIG` | catalog or `mine/` | a JSON object of setting ids to values; at most 8 KiB |
| 8 | `UPGRADE` | catalog or `mine/` | none |
| 9 | `REMOVE` | catalog or `mine/` | `keep` or `delete` (its data) |
| 10 | `EDIT` | `mine/<id>` | none |
| 11 | `PUBLISH` | `mine/<id>` | none |
| 12 | `UNPUBLISH` | `community/<slug>` | none |
| 13 | `COMMUNITY_LIST` | none | the search, one line of at most 100 bytes, or none |
| 14 | `COMMUNITY_SHOW` | `community/<slug>` | none |
| 15 | `REPORT` | `community/<slug>` | the reason, one line of 1 to 500 bytes |

An ask that breaks the table (`RecipeWork::fits`) is dropped and the
connection stays. Verbs 11 to 15 need `RECIPE_COMMUNITY` (23) as well; the
relay drops them from a client it did not grant 23. The client asks the
person before it sends `REMOVE`; `UPGRADE` runs only after the approval
the host draws as a host confirmation, as a launch does.

Only the host's relay takes the input. It runs the verb in the desktop as
`zydra recipe` (the community verbs at the host's own community list) and
sends one `Control::RecipeWork(RecipeWorkAnswer)`, the control family's
variant 12: `serial`, `verb` and `recipe` as asked (`NEW` and `INSTALL`:
the recipe made), `ok`, a one-line `message` of at most 200 characters, and
what the verb reads, the rest empty:

- `mine`: every recipe the desktop holds, at most 64, each `recipe`
  (catalog id or `mine/<id>`), `name`, `version`, `source`, `state`,
  `health`, `approved`, `origin` (`community/<slug>` while the file is the
  text it was installed as, or empty), `author` (with `origin`, the
  author's handle, at most 40 characters), `published` (`community/<slug>`
  when the person published it and may unpublish it, or empty) and at most
  16 `ports` (`name`, `port`, `protocol`, `publish`); None when it could
  not be read or the verb reads none;
- `templates`: at most 16 of `name` and `title`;
- `community`: at most 50 of `slug`, `author`, `name`, `summary`,
  `version`;
- `approval`: the approval the host would draw for a launch, from text it
  checked itself: at most 16 sections of a `title` and at most 32 `lines`
  of at most 200 characters;
- `checks`: a dry run's, at most 32 of `name`, `ok`, `detail`;
- `text`: the recipe file, at most 64 KiB, no control characters but tabs
  and line ends;
- `inputs`: the settings, at most 16 of `id`, `label`, `kind`, `value`,
  at most 32 `choices`, `min`, `max`, `help`.

Longer lists do not decode at any level; a client drops an answer that
breaks the other limits (`RecipeWorkAnswer::is_consistent`). The relay
runs one ask at a time per connection, as for `Recipes`, never passes the
input to the desktop and drops a `Control::RecipeWork` from it. A client
never sends `Control::RecipeWork`: the server closes the connection with
code 1 for it.

## Cosmoja

Cosmoja is the floating layout: windows with title bars over a wallpaper,
a top bar and a dock. The guest owns the geometry; a client draws what it
gets. `src/cosmoja.rs` holds the types and the shared metrics.

A client whose `Welcome` granted `COSMOJA` (17), with `RICH_SCENE`, gets
`Scene::CosmojaSnapshot { scene, rich, cosmoja, picture }` in place of
`RichSnapshot`, on attach and on every scene resync, and `SceneOp::Cosmoja`
ops in deltas. A client without 17 gets neither and sees the same desktop
as tiles. `Cosmoja` is:

- `layout`: the layout `mode` the desktop shows now (`TILING` 0 or
  `COSMOJA` 1; unknown values read as `TILING`), the `work_area` in screen
  cells (the screen minus the top bar and the dock), the `wallpaper`, the
  `glass` (`solid`, `clear` or `frosted`), the built-in wallpapers
  Settings offers, the user's picture path, `client_mode` (the layout the
  web app shows when it is the most recent client; None reads as
  `COSMOJA`) and `picture_error` (why the last picture was refused).
- `windows`: one `CosmojaWindow` per scene window while the mode is
  `COSMOJA`, none under `TILING`. Its `geometry` is in thousandths of the
  work area (`SCALE` 1000) and may lie partly off screen; `frame` is that
  geometry in whole cells (`frame_rect`), title bar included, and the scene
  window's `Place.rect` is the content under the title bar. `z` orders the
  windows of a row from 0 at the back, `state` is `NORMAL` 0, `MAXIMISED` 1
  or `MINIMISED` 2 (not drawn, it lives in the dock), and windows with the
  same nonzero `group` share edges and resize together. A client that draws
  in pixels places a frame on half cells with `window_frame_halves`.
- `top_bar`: the focused app's name and the status items, each with a kind
  (text, agent, ports, recording, ping, update, clock; unknown kinds draw
  as their text), a tone and an action (0 is not clickable).
  `TOP_BAR_MENU` (1) is the Zydra menu at the bar's left.
- `dock`: pinned apps, then running windows, then the launcher and the
  mailbox. An item has an id, a kind (`APP` 0, `WINDOW` 1, `LAUNCHER` 2,
  `GROUP` 3, `WELCOME` 4, `MAILBOX` 5: the desktop's mailbox, running while
  it holds unread mail), the window it stands for (0 for none), a title and
  whether it runs, has focus or is minimised.
- `snap`: while a window is dragged, the zone it lands in if dropped now.

The ops replace one part each: `Layout`, `Window` (insert or replace by
handle; ignored for a handle the scene does not hold), `RemoveWindow`,
`TopBar`, `Dock` and `Snap`. `Picture` carries the user's wallpaper as an
encoded image (JPEG, long side at most 2560 px, at most 3 MiB, a nonzero
id): it comes in its own delta right before the `Layout` whose
`Wallpaper.image` names it, and a snapshot drops it. A window's place and
content stay in the scene window: a window opened while the client is
attached usually comes with content `Empty` while its app starts, then a
`Window` op gives it `Pixels` or `Cells`. The client draws the new content
kind as soon as that op arrives, as it does for a new window.

A client whose `Welcome` granted `COSMOJA_INPUT` (18) sends clicks and
drags on the chrome it draws as `InputEvent::Cosmoja(CosmojaInput)`, the
input family's last variant, after `LaunchRecipe`, so the family stays at
version 1. The variants are:

- `Window { window, action }`: a click on a window or a title bar button.
  `FOCUS` 0, `CLOSE` 1, `MINIMISE` 2, `MAXIMISE` 3, `RESTORE` 4 (back from
  maximised or minimised), `TOGGLE_MAXIMISE` 5 (a title bar double click).
- `Drag(Drag { window, edges, geometry, pointer, phase })`: a move by the
  title bar (`edges` 0) or a resize by the edges in `edges` (left 1, top 2,
  right 4, bottom 8). `geometry` is where the client shows the window and
  `pointer` picks the snap zone, both in thousandths of the work area.
  The client sends `MOVING` (0) at most every 50 ms, then `DONE` (1) when
  the button comes up or `CANCEL` (2) on Escape, which puts the window back.
- `Dock { item }` and `TopBar { action }`: a click on a dock item by id, or
  on a top bar item by action.
- `Layout(mode)`: Settings' Layout row. It sets the sending client kind's
  choice and switches the desktop to it.
- `Glass(glass)`, `Wallpaper { id }` (a `Layout.wallpapers` id, `user`, or
  empty for none) and `WallpaperPicture { path }` (a JPEG, PNG or WebP file
  inside the home, at most 40 MiB and 64 million pixels): Settings' other
  rows.
- `Timeline { open }`: the pointer is on the dock or the timeline sheet
  above it, or left them (sent 300 ms after leaving). The guest raises or
  lowers the sheet.

A window handle the viewer does not hold, an unknown action, phase or
mode, or input from a viewer that was not granted 17 is dropped. The
relay grants 18 itself when the desktop granted 17, as it grants
`LAUNCHER_INPUT`: every hop decodes a client's frames, and a relay or a
desktop from before the input closes the connection with code 1 for it.

### Cosmoja rules

The guest decides every drop with the functions below, and a client can
call the same ones to draw a drag, its snap preview and a resize before
the guest answers. They are pure (no I/O, no clock), `no_std` with
`alloc`, and work in thousandths of the work area unless a parameter says
cells. They are not part of the wire: the guest's answer (the next
`Window` and `Snap` ops) still wins. The web app runs them in its
protocol module: `backend/proto-web/src/rules.rs` exports each with a C
ABI (`pw_cj_*`), and `frontend/src/app/cosmoja/model.ts` wraps them.

- `cosmoja::min_size(cols, rows)`: the least `(w, h)` in thousandths, a
  frame of `MIN_FRAME_COLS` by `MIN_FRAME_ROWS` cells on a work area of
  `cols` by `rows` cells.
- `cosmoja::clamp(geometry, min_w, min_h)`: the guest's limit on every
  geometry it stores: at least the least size, at most the work area, a
  tenth of the screen's width on screen, the top on screen.
- `cosmoja::keep_size(moved, from, work_area)`: a moved window resized by
  the fewest thousandths that keep its columns and rows.
- `cosmoja::drag::dragged(start, edges, origin, pointer)`: where a drag
  that began at `origin` puts the window: moved by the pointer's travel
  for `edges` 0, else with those edges following the pointer.
  `drag::shifted(start, from, to)` is the move alone.
- `cosmoja::drag::restored_at(normal, origin)`: where a maximised window
  dragged by its title bar comes back to its size, the pressed point as
  far along it as along the screen. The move goes on with
  `shifted(restored, origin, pointer)`.
- `cosmoja::drag::move_step(geometry, start, pointer, armed, reach, min,
  others, work_area)`: one step of a title bar move. Returns where the
  window shows (clamped, columns and rows kept) and, if a drop now would
  snap, the zone and the geometry it goes to: a screen zone under the
  pointer, else `NEIGHBOUR` where a neighbour's edge pulls it after it
  travelled more than `reach`. `others` are the other visible windows of
  its row. `MAXIMISE` maximises rather than placing the window there.
- `cosmoja::snap::Reach::for_cells(cols, rows)`: how far edges and the
  pointer snap (`SNAP_CELLS` cells per axis).
- `cosmoja::snap::Armed`: the screen edges a move may snap to.
  `Armed::at_start(origin, reach)` when the drag begins, then
  `armed.step(pointer, reach)` on every pointer move, so a click on a
  title bar at the top of the screen does not maximise.
- `cosmoja::snap::screen_zone(pointer, reach, armed)` and
  `zone_geometry(zone)`: the zone under the pointer and where it puts a
  window.
- `cosmoja::snap::align(geometry, edges, others, reach)`: a move (`edges`
  0) or the resized edges pulled onto a neighbour's edge within a cell or
  the screen's within `reach`; true when a neighbour pulled. The guest
  resizes with `align(dragged(..), edges, others, reach)`, then `clamp`.
- `cosmoja::snap::SharedEdge`, `share_edge(a, b)`,
  `SharedEdge::of_side(geometry, side)`, `SharedEdge::dragged_to(side,
  geometry)`, `shared_edge_at(geometries, members, point, reach)` and
  `move_shared_edge(geometries, members, edge, to, min)`: a resize by one
  side on an edge the window shares with its group (the windows with its
  `group`) moves that edge for every member, as far as each keeps `min`.
- `cosmoja::snap::split_for_new(largest, cols, rows)`: where the guest
  opens a new window, halving the largest one while the halves stay over
  `LEAST_SPLIT`.

## Host menus

A client granted `VIEW_MENUS` (40) runs the desktop's host menus itself:
the Zydra menu (Alt+M, the top bar's Zydra item) with the pages it opens,
and each window's menu. It opens them, moves through them, filters them
and closes them without a round trip, and tells the desktop only when an
item does something. Family 6 (`view`) carries them; it is not flow
controlled. `menus::Menus` is the state machine both clients use, through
`client::Session::menus_mut`.

Server to client:

- `KeyMap { bindings }`: the host's key bindings with the account's
  changes. A binding is a command name, its chords as the key list writes
  them (`alt+m`, `alt+?`, `ctrl+alt+left`), and the page it opens in the
  client (`opens`, 0 for none). The client opens that page on the chord and
  sends nothing; every other host chord goes to the desktop as a key.
- `Menus(MenuTree { rev, pages, images })`: every page, replacing what the
  client holds. `rev` counts up from 1 with every change.
- `MenuDelta { base, rev, pages, removed, images }`: pages inserted or
  replaced by id, pages removed, images inserted or replaced (images no
  page names any more go). A client applies it only at `base`; otherwise it
  sends `Resync` and waits for the whole tree.
- `Open(MenuOpen { page, selected })`: the desktop opens the menu on that
  page, for a reason other than the client's own key or click (a status bar
  click, a key the client passed on).
- `Invoked { seq, outcome }`: what became of the client's `Invoke` number
  `seq`: `CLOSE` 0 (it ran, the menu closes), `STAY` 1 (it ran, the menu
  stays and changed pages follow), `REFUSED` 2 (stale or unknown: nothing
  ran and the whole tree follows).

A page (`MenuPage`) is the panel the desktop would draw for this viewer at
the place it would open (`panel`, its `id` 0), its `detail` for a
`RICH_SCENE` client, its `model` as `PANEL_MODEL` sends one, and its
`items` in keyboard order. Every target's `action` and every model entry's
`action` is an item id of the page (0 for separators and headings). The
detail's one `Decoration::Selection` sits on the page's `selected` item;
the client moves it to the item it selects. `parent` is where Esc and Back
go (0 closes) and `back_to` the parent's item selected on the way back.
Page ids: `MAIN` 1, `SETTINGS` 2, `LOOK` 3, `UPDATES` 4, `WORKSPACES` 5,
`PERMISSIONS` 6, `PHONE` 7, a window's menu `1 << 31 | handle`.

An item's `act`: `NONE` 0 (a muted row), `INVOKE` 1 (send `Invoke`, close),
`STAY` 2 (send `Invoke`, stay open), `TOGGLE` 3 (send `Invoke`, stay open,
show the switch flipped until the page comes back), `PAGE` 4 (open `page`
locally), `BACK` 5 (go to the parent locally), `HANDOFF` 6 (send
`Invoke`, close: the desktop opens its own panel for what comes next, a
text field or a code, which the client draws and drives as before),
`DEFAULT` 7 (a dialog's "Do it": the selected row acts) and `CANCEL` 8 (a
dialog's Cancel: close). The two buttons stay out of the keyboard order.
An item's `key` acts on it at once, as on the desktop's own menu.

Client to server:

- `Invoke { seq, rev, page, item }`: `seq` counts up per connection, `rev`
  is the tree the client drew. The desktop runs the item through the code a
  click on its own menu runs, after it checked `rev`, `page` and `item`
  against the trees it sent this client: anything else is refused and runs
  nothing.
- `Resync`: send the key map and the whole tree again.

Keys while a menu is open: Up, Shift+Tab and Alt+K move up, Down, Tab and
Alt+J down (both wrap), Home and End, Enter acts, Right opens a page, Esc,
Backspace and Left go back (Esc and Backspace first clear a filter), an
item's key acts. On a page whose items have no keys, typing filters by
label and note; `/` starts a filter on any page. Every key stays in the
client while a menu is open.

A client without `VIEW_MENUS`, and `ssh zydra.sh`, keep the desktop's own
menus as before.

## Window providers

A client granted `WINDOW_PROVIDER` (59) places the desktop's windows
itself, next to windows of its other sources (the local desktop, an own
server, the cloud) in one layout of its own. The desktop then sends this
connection no scene (family 1) but the provider scene (family 7), and
gives each window the client shows the size the client asks for. Panes
(family 2) and pixel windows (family 3) come as on any connection, under
the windows' handles, for the windows shown. The client draws all chrome:
borders, tabs, bars, cards and notifications, labelled by the source the
bytes came from, never by anything a window says.

Server to client:

- `Snapshot(ProviderSnapshot)`: at the start and on `Resync(Scene)`. It
  holds the `revision`, the `theme` panes are drawn in, the `windows`
  oldest first, this connection's `focus`, the `pointer` shape the window
  under the client's last pointer input asks for, `notifications`, the
  desktop's `cards` and `images` (icons and the cards' pictures, together at
  most 48 MiB). A card
  (`ProviderCard`) is a `PanelModel` and the `window` it belongs to (a
  window's prompt box, its side chat tab), or none for a card of the whole
  desktop (a menu, a dialog); there is one per `window` and `model.panel`.
  The client draws a window's card over that window's pane.
- `Delta { revision, ops }`, one revision up per delta: `Window` (insert at
  the end, or replace in place by handle), `RemoveWindow`, `Title`, `Size`
  (the window's real size changed), `Flags`, `Focus`, `Theme`, `Pointer`,
  `Notify` (insert or replace by id), `Dismiss`, `Card` (insert or replace
  by `window` and `panel`), `RemoveCard { window, panel }`, `Image` (insert or replace by id).

A window (`ProvidedWindow`) has the scene's `handle`, stable `id`, `app`
and `title`, the Wayland `app_id` (empty for a terminal), an `icon` image
id (0 for none), its `content` (`Cells` with the pane, or `Pixels`), its
real `size` (`WindowSize`: `cols` and `rows`, and the surface in
`width_px` and `height_px`), the `min` size where the app gives one, a
transient window's `parent` and `flags`: `ATTENTION` 1 (a bell, an urgent
window), `CONTENT_HIDDEN` 2 (still loading) and `OVERLAY` 4 (pictures a
program drew over pane `parent`'s text, at cell `at` of it, `size` cells
large; the client draws it with its pane and never provides or focuses
it).

Client to server:

- `Provide { window, size }`: show the window at this size, the content
  rect of the client's pane for it with border and tab row left out. A
  terminal takes `cols` and `rows`, a pixel window `width_px` and
  `height_px`, or `cols` and `rows` at the `Hello`'s cell size when they
  are 0. The desktop resizes the app (a PTY resize, a Wayland configure)
  and the real size comes back as `Size`. While a provider shows a window
  its size wins; an ordinary viewer attached at the same time sees that
  window fitted or clipped into its own tile. Send sizes at the end of a
  drag, or at most every 100 ms: a Wayland app answers each configure in
  its own time.
- `Hide { window }`: the window left the client's screen; its content
  stops and other viewers size it again.
- `Input(WindowInput { window, revision, pane, event })`: a `Key`, `Text`,
  `Pointer` or `Scroll` for one window, positions in that window's own
  cells from its content's top-left and its surface pixels. The desktop
  runs none of its own hit tests or chords on it; the client keeps its own
  chords (Alt and the pane model's keys).
- `Focus { window }`: the window that has the keyboard, or none while the
  client's focus is on another source's window or on its own chrome.
- `CardAction { window, panel, action }`: a click on a card's button or
  entry, with the card's `window` and `panel`. Keys and text typed into a
  window's card go to that window as `Input`; the desktop gives them to
  the card while it is up.

Of the input family, a provider connection sends only `History` for a
pane's rows; the desktop drops the others. A handle the desktop does not hold (a window that just
closed) is ignored.

## Host confirmations

Some questions only the account's owner may answer, and only the host may
ask: whether a port of the desktop goes public is the first. The second is
the take-back notice: while a share-code guest's terminal holds the
desktop, the owner's web app connection (`/api/ws`) gets "Your guest is
using the desktop." with one `DEFAULT` action, Take back, which gives the
desktop back to the owner; `HostConfirmClosed` removes it once the guest no
longer holds it. The SSH-subsystem client does not get this notice yet. The server
sends `HostConfirm { id, title, body, actions }` only to a client that
advertised `HOST_CONFIRM`, and only on a connection whose principal is the
account itself. The client draws it as its own dialog, outside the
desktop's scene, and answers `HostConfirmAnswer { id, action }` with the
picked action's id. Enter picks the `DEFAULT` action, Esc the `CANCEL`
one; an unknown role reads as `NORMAL`. `DANGER` (3) is the default of a
dialog whose answer publishes, creates or deletes something: it starts
focused and Enter picks it, like `DEFAULT`, and the client draws it in its
danger colour. The host sends `DANGER` only to a client that offered
`RICH_SCENE`; every other client gets `DEFAULT` for the same action. A
newer `HostConfirm` with the same id replaces the shown one.
`HostConfirmClosed(id)` removes a dialog that was answered on another
device, expired or was withdrawn; the client sends no answer for it.

The host's relay, not the desktop, speaks these messages: it grants
`HOST_CONFIRM` itself, drops any `HostConfirm` or `HostConfirmClosed` that
comes from the desktop, and consumes every `HostConfirmAnswer` without
passing it to the desktop. A program in the VM therefore cannot draw,
answer or skip a host confirmation.

A client drops a `HostConfirm` that breaks these limits
(`HostConfirm::is_consistent`): a title of 1 to 120 characters on one line,
a body of at most 2048 bytes and 16 lines with no control characters but
line feed, 1 to 4 actions with unique ids and labels of 1 to 40 characters
on one line, at most one action that is `DEFAULT` or `DANGER` and at most
one `CANCEL` action. A `HostConfirm` with more than 4 actions does not
decode, which closes the connection with code 1, so a claimed count never
sizes the decoder's list.

## Host requests

Some of the desktop's menu rows ask the host, not the desktop: Restart
stops the VM and cold boots the current Zydra on the same files. Over SSH
the owner's terminal session asks. Over this protocol the desktop asks the
relay, on the connection of the viewer whose menu asked, with
`HostRequest::Restart`, once the workspace is saved. It does so only when
the relay offered `HOST_REQUESTS` (13) in the `Hello` it forwarded, which
it does for a paid account's own browser or key, never for a demo; without
it the desktop tells the viewer why the row does nothing here. The relay
consumes the request: while a share-code guest holds the desktop it
refuses, otherwise it asks the host for the restart. Once the desktop goes
away it closes the client with `RESTARTING` (11), and the client
reconnects at once; the new connection waits until the desktop is back. A
refusal is a host confirmation with one action that says why. The relay
drops a `HostRequest` from a desktop it did not offer 13, and a client's
`HostRequest` closes the connection with code 1, as any message from the
wrong side does.

A demo's welcome card, a small Launch screen of the catalog's recipes,
reports what the visitor did with it as `HostRequest::Welcome(step)`
(`Shown`, `Closed`, `Minecraft`, `Publish`, `Rewind`, `Launch(id)`), on
the connection of the viewer that answered it, only where the relay
offered `HOST_WELCOME` (28). The relay writes a journal line for each, at
most 20 per connection, and for `Minecraft` (`minecraft-paper`),
`Publish` (`static-page`) and `Launch(id)` draws that recipe's approval
screen, as for the client's own `LaunchRecipe` (so only for a client
granted `LAUNCH_RECIPE`, and the visitor approves with their own keys).
The relay takes `Launch(id)` only for an id of the form `[a-z0-9-]{2,40}`
that the host's own catalog holds, and at most 10 launches per
connection, 3 seconds apart; anything else opens nothing and writes one
line saying why. A desktop keeps `Minecraft` and `Publish` for those two
recipes, so a relay from before `Launch` still opens them. Neither the
capability nor the control version changed for `Launch`, so a relay or
SSH front door from before `Launch` cannot decode a `Launch(id)` step and
closes the connection: the host must run 1.7 or later before a desktop
that sends it. The desktop draws the card for a `PANEL_MODEL` client as a
`ModelKind::GRID` model (scene family).

The Public workspaces panel asks the relay with
`HostRequest::Workspaces` where it offered `HOST_WORKSPACES` (24); the
relay asks the owner on a host confirmation before anything that changes
what the account shows the world, runs the ask, and answers the desktop
with `Control::HostAnswer`. The menu's "Share this workspace" (and a
developer's demo code) asks with `HostRequest::ShareCode` or `DemoCode`
where it offered `HOST_CODES` (25), and "Credentials" with
`HostRequest::Credentials` where it offered `HOST_CREDS` (27): the relay
shows the code, or runs the credentials dialog in host confirmations and
entries the client draws, so no code or key passes through the desktop.

## Pixel windows

A pixel window's surface changes in commits. A commit is one or more
`Damage` frames for the window with the same `commit` number, in order;
the one with `last` set ends it. The client applies a commit's rects together
when `last` arrives, so a commit split over several frames never tears.

- The server sends `Tile::Size` before the first commit of every pixel
  window (on attach and on resync too) and before any size change. A client
  drops damage for a window with no `Size` yet, and damage whose surface size
  differs from the last `Size`.
- Commit numbers rise by one per commit for each window.
- A keyframe is a commit whose rects together cover the whole surface. Each
  of its frames sets `keyframe`, so a keyframe can span several frames. The
  first commit after a `Size` is a keyframe.
- Under credit pressure the server drops whole older commits, never part of
  one. After a drop, the next commit it sends for that window is a keyframe.
- A client that sees a gap in a window's commit numbers before a commit that
  is not a keyframe drops that commit and sends `Resync(Tile)` for the
  window, unless a keyframe arrives first.

## Keys

`Key.key` is exactly the web's `KeyboardEvent.key`, with Shift and AltGr
already applied: Shift+1 sends `!`, AltGr+Q on a German layout sends `@`.
`Key.code` is the physical key as `KeyboardEvent.code` spells it (`KeyA`,
`Digit1`, `AltRight`), or empty when unknown; it does not change with the
layout, so Ctrl+C works on a Russian layout. Native clients map their key
events to the same names. A `key` made of two or more ASCII letters and
digits is a named key and must be in `NAMED_KEYS` (the UI Events key list);
anything else is the printable string the key makes.

## What the server checks

The server reads client frames with a 64 KiB limit and refuses the
server-only families (scene, pane, tile, clipboard) before decoding them;
those, and bodies that do not decode, close the connection with code 1 (protocol
error). So does a frame out of the handshake order. It validates the rest
(`validate.rs`). A failed check closes the connection with code 3 (invalid
input), except for the droppable ones marked below: the server drops that
one event and keeps the connection. A newer client or another platform sends
those in good faith. `ClientError::close_code` returns no code for them.

| Field | Limit | On failure |
|---|---|---|
| `Hello` client name and version | 64 bytes each, no control characters | close |
| `Hello` capabilities | 64 | close |
| viewer size (`Hello`, `Resize`) | 1 to 1024 columns, 1 to 512 rows, cells 0 to 256 px | close |
| `Text` | 1 to 32 KiB; no control characters but tab, line feed and carriage return | close |
| `PasteData.size` | 1 to 16 MiB | close |
| `PasteData.data` | 1 to 32 KiB, inside `size` from `offset` | close |
| `PasteData.mime`, `PasteData.how` | a type of `PASTE_TYPES`; `KEY` or `PATH` | drop |
| `LaunchRecipe.recipe` | 2 to 40 of `a-z`, `0-9` and `-`, maybe after `mine/` | drop |
| `Recipes` ask | verb 0 to 4; no recipe for `LIST`, a catalog id or `mine/` and an id for the others | drop |
| `RecipeWork` ask | verb 0 to 15; the recipe and text its verb takes (see Recipe work) | drop |
| `Cosmoja` drag edges, size, place | edges 0 to 15; width and height 1 to 1000; x and y -1000 to 2000 | close |
| `Cosmoja` drag pointer | x and y -1000 to 2000 | drop |
| `Cosmoja` wallpaper id, picture path | 64 bytes, 4096 bytes; no control characters | close |
| `Key.key` | 1 to 32 bytes, no control characters | close |
| `Key.key` of the named form | a name from `NAMED_KEYS` | drop |
| `Key.code` | up to 32 ASCII letters and digits | close |
| `Key.text` | 32 bytes, no control characters | close |
| modifiers | shift 1, alt 2, ctrl 4, super 8; other bits refused | close |
| pointer and scroll position | column under 1024, row under 512, pixels under 32768 | drop |
| scroll | at most 1000 rows or columns per event | drop |
| `Workspace::Activate` | index under 256 | close |
| history request | 1 to 1000 rows | close |
| `Credit` | channel 1, 2 or 3 (provider frames are credited as 1); at most 64 MiB | close |
| `Close.reason` | 256 bytes, no control characters | close |
| `Provide` size | 1 to 1024 columns, 1 to 512 rows, pixels 0 to 32767 | close |
| window input (`Provider::Input`) | as `Key`, `Text`, pointer and scroll above, in the window's own cells and pixels | as above |

An event with a closing failure closes even when it also has a droppable one.

## Close codes

| Code | Meaning |
|---|---|
| 0 | normal |
| 1 | protocol error: an undecodable frame or body, a message from the wrong side, or a frame out of the handshake order |
| 2 | unsupported protocol version |
| 3 | invalid input |
| 4 | frame too large |
| 5 | unauthorized |
| 6 | the desktop is unavailable |
| 7 | overloaded: too many connections, or the client stopped reading |
| 8 | going away: the server restarts or the desktop parks; reconnect later |
| 9 | timeout |
| 10 | left: the person left the desktop from its menu (Exit); the desktop keeps running. Do not reconnect by yourself |
| 11 | restarting: the desktop restarts because this client's menu asked; reconnect at once, the connection waits until it is back |
| 12 | shutting down: the person left with "Update and shut down"; the tools update, then the desktop shuts down. Do not reconnect by yourself; a new connection keeps it running |

Unknown codes mean an error.

## Mirror

`mirror.rs` is a client's model of what the server sent. It does no I/O.
`Mirror::apply` takes each server message and returns an `Outcome`: the
`Resync` requests to send (deduplicated) and, when a tile commit completes,
the commit to draw. Control, input and clipboard messages are ignored: the
mirror keeps no clipboard. No input makes it panic.

- Scene. A snapshot replaces everything. Pane state stays only for panes a
  window's `Content::Cells` names, and tile state only for windows whose
  content is `Pixels`. The server raises the scene revision by one per
  delta, so a delta applies only at the held revision plus one. Before the
  first snapshot, or after a gap, the mirror ignores it and asks
  `Resync(Scene)`. A delta at or below the held revision is stale and
  ignored. `Window` inserts at the front or replaces in place by handle. A
  replacement with other content drops the old pane or tile state, and so
  does `RemoveWindow`. `ZOrder` puts the windows in the listed order and
  drops the windows it leaves out, with their state. `PanelRows` past the
  panel's height are ignored.
- Rich scene. `Mirror::rich` holds the `Rich` state only next to a scene
  that came as a `RichSnapshot`; a plain snapshot leaves none. `PanelDetail`
  sets or replaces a panel's detail and is ignored for a panel the scene
  does not hold; a `Panel` op that replaces the panel and `RemovePanel`
  drop it. `Image` inserts or replaces by id. `Camera`, `Strip`, `Overview`,
  `ReducedMotion`, `Mode` and `PhoneWindows` replace their value; the
  phone's windows are kept as sent, also handles the scene does not hold.
  `Motion` and `Bounce` change nothing held. A rich op for a scene without
  rich state, and an image whose bytes are not `width * height * 4` or
  with a side of 0 or above 128, leave no scene and ask `Resync(Scene)`.
- Panes. A snapshot replaces the pane, cached history included. A delta
  follows the same revision rule and asks `Resync(Pane)` on a gap or for an
  unknown pane. A scroll with `history` at region top 0 and `lines > 0`
  caches the rows leaving the screen at stable indices from the old `top`.
  `History(n)` drops cached rows and marks before `top - n`. The pane keeps
  the newest 256 marks, as the guest does. A history page applies
  only at the held pane revision; otherwise the client asks again. `Cells`
  splits a run at a column only when its text has one char per cell; a run
  that cannot split turns its kept cells into spaces in its style. `Line`
  sets the pane's line mode (`PaneMirror::line`); a snapshot clears it.
- Tiles. `Size` sets the surface size, forgets a partial commit and
  requires a keyframe. Damage before any `Size`, with another surface size
  or failing `is_consistent` is dropped. A commit applies when its `last`
  frame arrives. A keyframe always applies. Any other commit applies only
  when it follows the last one directly and no keyframe is awaited; if not,
  the mirror drops it and asks `Resync(Tile)` once per gap.
- Provider scene (`Mirror::provider`). A provider snapshot replaces
  everything held, a scene of the other kind included, and keeps pane and
  tile state only for its windows' content; a scene snapshot drops the
  provider scene. Deltas follow the scene's revision rule. `Window`
  replaces in place by handle or appends; a replacement with other content
  and `RemoveWindow` drop the old pane or tile state. Ops naming a window
  the scene does not hold change nothing.

The mirror caps what it holds, so a hostile server cannot make a browser
tab hold unbounded memory. Each cap is above what the guest sends.

| What | Cap | Past it |
|---|---|---|
| Windows, panels, notifications in the scene | 1024, 256, 256 | no scene, `Resync(Scene)` |
| Hit targets per panel | 4096 | no scene, `Resync(Scene)` |
| Panes, tiles held | 1024 each | the new one is ignored, `Resync(Scene)` |
| Pane grid | 1024 x 512 cells | the pane is dropped, `Resync(Pane)` |
| Hyperlinks per pane | 8192 | the pane is dropped, `Resync(Pane)` |
| Cached history rows per pane | 16384 rows, 64 MiB | the oldest are forgotten |
| Frames of one unfinished commit | 1024 | the commit is dropped, `Resync(Tile)` |
| Data of all unfinished commits | 96 MiB | the commit is dropped, `Resync(Tile)` |
| Graphics, decorations, roles per panel detail | 4096 each | no scene, `Resync(Scene)` |
| Limbs per `Tree` | 1024 | no scene, `Resync(Scene)` |
| Stretches, and dots, per `Strip` or `Limb` | 8192 each | no scene, `Resync(Scene)` |
| Colours per `Dots` | 64 | no scene, `Resync(Scene)` |
| Module bytes per `Qr` | 8 KiB | no scene, `Resync(Scene)` |
| Images in the scene | 256, each 1 to 128 pixels a side | no scene, `Resync(Scene)` |
| Phone windows in the scene | 1024 | no scene, `Resync(Scene)` |
| Windows, notifications, cards, images in the provider scene | 1024, 256, 256, 256 (cards within the panel model caps, images 1 to 128 pixels a side) | no provider scene, `Resync(Scene)` |

`normalize_row` gives a row its canonical form. It drops runs with 0 cols,
merges adjacent runs with equal style and link, and drops trailing runs of
spaces with the default style and link 0. When the last run left has the
default style, link 0 and one char per cell, its trailing spaces go too.
Servers call it before sending, and the mirror normalizes every row it
stores, so equal screens encode equally.

## Client session

With the `client` feature, `client::Session` drives one connection for a
client: the web app's `proto-web` uses it over the WebSocket
(`Framing::Messages`), the native client over the SSH subsystem
(`Framing::Stream`). It holds a `Mirror` and does no I/O.

- `Session::encode(message)` frames what the client sends: `Hello`, `Ping`,
  `Close`, input, `HostConfirmAnswer` once the Welcome granted
  `HOST_CONFIRM`, and the provider family's client messages once it
  granted `WINDOW_PROVIDER` (offered too). Before the Welcome only `Hello`
  and `Close` pass, and
  `Hello` only once. Each message passes `validate_from_client` first, so
  the server never closes the connection over it. The client stamps input
  with the scene and pane revisions it drew.
- `Session::feed(bytes)` takes what the server sent. `Framing::Stream`
  takes chunks cut anywhere; with `DEFLATE` the deflate stream starts at
  the byte after the `Welcome` frame, in the same chunk or a later one.
  `Framing::Messages` takes one WebSocket message per call and refuses
  bytes after the `Welcome` in its message. One call inflates at most
  8 MiB, in steps of 256 KiB.
- `feed` answers `Events`: what changed, coalesced to one entry per scene,
  pane, window and history page, read against the mirror after the call,
  plus the call's pongs, clipboard copies (only with `CLIPBOARD` offered),
  host confirmations (only with `HOST_CONFIRM` granted), the resyncs it
  queued, the server's `Close`, a protocol error, the newest
  `InputAck` (only with `PREDICT` granted) and the provider scene's change
  (`Events::provider`, only with `WINDOW_PROVIDER` granted: its revision,
  whether a snapshot applied and the windows the call changed). The scene's entry
  names the parts that changed (for the rich scene: `camera`, `strip`,
  `overview`, `reduced_motion`, `images`, `mode`, `phone_windows`; a
  changed panel detail counts as its panel), its `motion` (`Snap` when a
  snapshot or a delta with `Motion(Snap)` applied in the call, else
  `Animate`) and the call's last `Bounce`. `Events::tiles` hands over the
  frames of the commits the call finished, per window from its last
  keyframe on; the session keeps none of them.
- The session queues its own frames: `Pong` per `Ping`, `Credit` per
  channel for every frame it read (at most `MAX_CREDIT` per frame, none
  once the stream ended), the mirror's `Resync` requests once per target
  per call, `Session::resync(target)` from the client (after the Welcome,
  before the stream ends), and the `Close` of a protocol error.
  `take_outgoing` returns them oldest first, one frame each: a stream
  writes them in order, a WebSocket sends one message each.
- After the server's `Close` the session reads no more frames, from that
  chunk or later ones. With `DEFLATE` the rest of the inflate step that
  held the `Close` is still inflated, so corrupt bytes there fail. A
  protocol error from the server (a bad frame, a
  handshake out of order, `DEFLATE` granted but not offered, a corrupt
  deflate stream, too much in one call) queues a `Close` with its code;
  every later `feed` fails.

// SPDX-License-Identifier: AGPL-3.0-only
//! Zydra's two layouts, shared by the guest desktop and the native client's
//! local desktop (`zydra --local-server`), generic over the window id `W`
//! (the guest's `Uuid`, the local server's `u32`).
//!
//! - [`plane`]: Tiling's rows of columns, each column a stack of windows,
//!   with focus, the anchor and each row's remembered focus, and every
//!   operation the guest's keys and mouse run on them.
//! - [`geometry`]: where each window of a plane lands on the screen: the
//!   16 px gaps and 24 px peeks rounded to cells, stacks of 2 or 3 sharing
//!   the height, 4 or more as an accordion.
//! - [`camera`]: the horizontal and vertical offsets the desktop eases
//!   towards, and the edge bounce.
//! - [`cosmoja`]: floating windows: settle, new windows' places, Tiling to
//!   Cosmoja, raise, maximise and minimise.
//! - [`panes`]: the pane model (AgentHome v2 spec 8.2): a tree of splits
//!   and tabbed panes with docks, focus history and a boxy style, placed
//!   into a screen rectangle. A prototype: neither desktop runs it yet.
//!
//! The first four move out of the guest's `window_manager` unchanged in
//! behaviour; the guest's own tests moved with them.

pub mod camera;
pub mod cosmoja;
pub mod geometry;
pub mod panes;
pub mod plane;

pub use camera::Camera;
pub use geometry::{Inset, Placed, Viewport, fullscreen_rect, place};
pub use plane::{Column, LAYOUT_SCALE, MIN_COLUMN_WIDTH, Plane, Row, RowStep, StackWindow};
pub use zydra_desktop_paint::frame::AppSize;
pub use zydra_desktop_paint::layout::{CornerMask, Edges, Rect, Visible, visible};

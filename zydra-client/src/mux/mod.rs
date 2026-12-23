// SPDX-License-Identifier: AGPL-3.0-only
//! The local desktop: `zydra` with no account.
//!
//! The boundary is the client protocol itself. `zydra --local-server SOCKET`
//! is a small desktop of its own: it runs shells in PTYs, keeps their
//! screens in a terminal emulator, lays them out with the guest's Tiling and
//! Cosmoja (`zydra-layout`) and speaks `zydra-proto` to one client at a time
//! over a private Unix socket. The client reaches it through
//! [`LocalTransport`], so the mirror, the renderer, every tier's presenter
//! and the input parser run unchanged. Closing the client leaves the server
//! and its shells running; `zydra` attaches again.

mod agent;
mod capture;
mod compat;
mod embed;
mod ended;
mod cosmoja;
mod desktop;
#[allow(unused_imports)]
pub(crate) use desktop::{Desktop, RowMeta};
#[allow(unused_imports)]
pub(crate) use gestures::Gestures;
mod emu;
mod gestures;
mod graphics;
mod history;
mod idle;
mod keymap;
mod osc;
mod overlay;
mod overview;
mod persist;
mod pixels;
mod process;
mod programs;
mod provider;
mod relay;
mod server;
mod socket;
mod termapi;
mod transport;
mod ui;
mod window;

pub use compat::run as compat_run;
pub use persist::state_dir;
pub use relay::run as relay;
pub use server::serve;
pub use transport::LocalTransport;

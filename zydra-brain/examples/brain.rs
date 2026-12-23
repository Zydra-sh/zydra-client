// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra brain` on its own, for trying the view without a desktop build.
fn main() -> std::process::ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    zydra_brain::main(&args, include_bytes!("../../ui/JetBrainsMono-Regular.ttf"), zydra_brain::Opener::Local)
}

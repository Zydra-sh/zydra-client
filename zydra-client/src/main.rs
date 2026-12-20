// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra`: the Zydra desktop inside the terminal you already use, over the
//! `zydra` SSH subsystem (the client phase 3 plan).
//!
//! The module list is the plan's; each module names the outcome that owns
//! it. Main owns this file, `app.rs` and `frame.rs`.

mod app;
mod cli;
mod config;
mod frame;
mod local;
mod login;
mod paint;
#[cfg(all(unix, feature = "local"))]
mod mux;
mod present;
mod qr;
mod render;
mod session;
mod settings;
mod shared;
mod side;
mod surfaces;
mod term;
mod transport;
mod update;
mod wallpaper;
mod writer;

use std::process::ExitCode;

/// musl's allocator is slow under the draw loop's allocations; the static
/// builds take mimalloc instead (Cargo.toml).
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The licences of the crates zydra links (`packaging/third-party.sh`), for
/// installs that put only the binary on disk (dist's shell and PowerShell
/// installers).
const THIRD_PARTY: &str = include_str!("../THIRD_PARTY.txt");

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            let see = if error.contains("--help") { "" } else { "; see zydra --help" };
            eprintln!("zydra: {error}{see}");
            return ExitCode::from(2);
        }
    };
    match command {
        cli::Command::Version => {
            if cli::LOCAL_BUILT {
                println!("zydra {} (local desktop preview)", env!("CARGO_PKG_VERSION"));
            } else {
                println!("zydra {}", env!("CARGO_PKG_VERSION"));
            }
            ExitCode::SUCCESS
        }
        cli::Command::Licenses => {
            // Not print!, which panics when the reader (`| head`) has gone.
            match std::io::Write::write_all(&mut std::io::stdout().lock(), THIRD_PARTY.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        cli::Command::PrintConfig => print_config(),
        cli::Command::Help => {
            use std::io::IsTerminal;
            let bold = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
            print!("{}", cli::help(bold));
            ExitCode::SUCCESS
        }
        cli::Command::Run(mut args) if args.dump => {
            if let Some(path) = &args.log
                && let Err(error) = session::open_log(path)
            {
                eprintln!("zydra: --log {}: {error}", path.display());
                return ExitCode::from(2);
            }
            if let Err(error) = transport::own::prepare(&mut args) {
                eprintln!("zydra: {error}");
                return ExitCode::from(1);
            }
            match session::dump(&args) {
                Ok(true) => ExitCode::SUCCESS,
                Ok(false) => ExitCode::from(1),
                Err(error) => {
                    eprintln!("zydra: {error}");
                    ExitCode::from(1)
                }
            }
        }
        cli::Command::Run(mut args) => {
            // `zydra ssh`: the zydra on the other machine, found or copied
            // there, while this terminal still reads lines.
            if let Err(error) = transport::own::prepare(&mut args) {
                eprintln!("zydra: {error}");
                return ExitCode::from(1);
            }
            start(&args, false)
        }
        cli::Command::Login(args) => start(&args, true),
        cli::Command::Update => update::run(),
        #[cfg(all(unix, feature = "local"))]
        cli::Command::List => {
            print!("{}", mux::LocalTransport::list_running());
            ExitCode::SUCCESS
        }
        #[cfg(not(all(unix, feature = "local")))]
        cli::Command::List => {
            eprintln!("zydra: built without the local desktop");
            ExitCode::from(2)
        }
        #[cfg(all(unix, feature = "local"))]
        cli::Command::LocalServer(socket) => match mux::serve(&socket) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("zydra: {error}");
                ExitCode::FAILURE
            }
        },
        #[cfg(not(all(unix, feature = "local")))]
        cli::Command::LocalServer(_) => {
            eprintln!("zydra: built without the local desktop");
            ExitCode::from(2)
        }
        #[cfg(all(unix, feature = "local"))]
        cli::Command::CompatRun(args) => mux::compat_run(args),
        #[cfg(not(all(unix, feature = "local")))]
        cli::Command::CompatRun(_) => {
            eprintln!("zydra: built without the local desktop");
            ExitCode::from(2)
        }
        #[cfg(all(unix, feature = "local"))]
        cli::Command::Relay { session, other } => mux::relay(&session, other),
        #[cfg(not(all(unix, feature = "local")))]
        cli::Command::Relay { .. } => {
            eprintln!("zydra: built without the local desktop");
            ExitCode::from(2)
        }
    }
}

/// The desktop in this terminal; `sign_in_first` for `zydra login`.
fn start(args: &cli::Args, sign_in_first: bool) -> ExitCode {
    if let Some(path) = &args.log
        && let Err(error) = session::open_log(path)
    {
        eprintln!("zydra: --log {}: {error}", path.display());
        return ExitCode::from(2);
    }
    app::run(args, sign_in_first)
}

/// `zydra --print-config`: every setting in effect on stdout, as
/// `config.toml` takes them; what the file got wrong on stderr.
fn print_config() -> ExitCode {
    let Some(path) = settings::path() else {
        eprintln!("zydra: no home directory, so no config.toml");
        return ExitCode::from(1);
    };
    let loaded = settings::load(&path);
    for warning in &loaded.warnings {
        eprintln!("zydra: {}: {warning}", path.display());
    }
    let text = format!("# The settings in effect, from {}\n{}", path.display(), settings::effective(&loaded.settings));
    // Not print!, which panics when the reader (`| head`) has gone.
    match std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

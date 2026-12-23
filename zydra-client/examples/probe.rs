// SPDX-License-Identifier: AGPL-3.0-only
//! `probe`: what zydra detects about this terminal, and every input event it
//! decodes, with the bytes behind it, logged to `zydra-probe.txt`. On
//! Windows, run it in both Windows Terminal and conhost. Type keys with and
//! without modifiers, paste two lines, move and click the mouse, scroll,
//! resize the window, switch focus away
//! and back. Ctrl+C twice in a row quits.
//!
//! It uses the client's own terminal code (`src/term/`), included by path.

#[path = "../src/term/mod.rs"]
#[allow(dead_code)]
mod term;

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Instant;

use term::input::{Event, Parser};
use term::probe::{self, Env};
use term::raw::{self, Modes, Terminal};
use zydra_proto::input::{KeyAction, mods};

const LOG: &str = "zydra-probe.txt";

fn main() -> ExitCode {
    let env = Env::from_process();
    if let Err(refusal) = probe::preflight_process(&env, false) {
        eprintln!("{refusal}");
        return ExitCode::from(2);
    }
    let log = match File::create(LOG) {
        Ok(log) => log,
        Err(error) => {
            eprintln!("cannot create {LOG}: {error}");
            return ExitCode::from(1);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start: {error}");
            return ExitCode::from(1);
        }
    };
    let mut out = Out { log };
    let result = runtime.block_on(run(env, &mut out));
    // `run` restored the terminal; say where the log is on the normal screen.
    match result {
        Ok(()) => {
            println!("zydra probe: wrote {LOG}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            out.line(&format!("error: {error}"));
            eprintln!("zydra probe: {error} (log in {LOG})");
            ExitCode::from(1)
        }
    }
}

/// Lines to the terminal (in raw mode, so with CR LF) and to the log.
struct Out {
    log: File,
}

impl Out {
    fn line(&mut self, text: &str) {
        let mut stdout = io::stdout();
        let _ = write!(stdout, "{}\r\n", text.replace('\n', "\r\n"));
        let _ = stdout.flush();
        let _ = writeln!(self.log, "{text}");
    }
}

async fn run(env: Env, out: &mut Out) -> Result<(), Box<dyn std::error::Error>> {
    out.line(&format!(
        "zydra probe {} on {} {}; TERM={:?} COLORTERM={:?} TERM_PROGRAM={:?} WT_SESSION set: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        env.term,
        env.colorterm,
        env.term_program,
        env.wt_session,
    ));
    let mut terminal = Terminal::raw()?;
    let mut input = raw::spawn_reader()?;
    let mut resized = raw::spawn_watchers()?;
    let started = Instant::now();
    let (capabilities, probe, leftover) = probe::run(&mut io::stdout(), &mut input, env, None).await?;
    // Some terminals print what they do not understand: start on a new line.
    out.line("");
    out.line(&format!(
        "probe: {} after {} ms",
        if capabilities.answered { "answered" } else { "timed out (text tier, 256 colours)" },
        started.elapsed().as_millis()
    ));
    out.line(&format!("{capabilities:#?}"));
    out.line(&format!("Mac Option characters as Alt chords: {}", capabilities.option_characters()));
    for reply in probe.replies() {
        out.line(&format!("reply: {}", escape(reply)));
    }
    let screen = raw::screen(capabilities.cell_pixels)?;
    out.line(&format!("screen: {screen:?}"));

    // The desktop's modes, but on the normal screen with the cursor shown,
    // so the lines stay visible and can be copied.
    let modes = Modes { hide_cursor: false, ..Modes::desktop(&capabilities) };
    terminal.enable(modes, &mut io::stdout())?;
    out.line(&format!("modes: {modes:?}"));
    let mut parser = Parser::new();
    parser.set_option_chords(capabilities.option_characters());
    if modes.pixel_mouse {
        parser.set_pixel_mouse(capabilities.cell_pixels);
    }
    if let Some(flags) = modes.kitty_keyboard {
        parser.set_kitty_flags(flags);
        // The terminal's answer sets the flags it really applies.
        let mut stdout = io::stdout();
        stdout.write_all(b"\x1b[?u")?;
        stdout.flush()?;
    }
    out.line("Type, paste, click, scroll, resize, switch focus. Ctrl+C twice quits.");

    let mut events = Vec::new();
    if !leftover.is_empty() {
        out.line(&format!("read during the probe: {}", escape(&leftover)));
        parser.feed(&leftover, &mut events);
    }
    let mut last_ctrl_c = false;
    loop {
        for event in events.drain(..) {
            out.line(&format!("  {event:?}"));
            let Event::Key(key) = &event else {
                last_ctrl_c = false;
                continue;
            };
            // Releases and the modifier keys themselves (reported under the
            // Kitty protocol) come between two Ctrl+C presses.
            if key.action == KeyAction::Release || matches!(key.key.as_str(), "Control" | "Shift" | "Alt" | "Meta") {
                continue;
            }
            let ctrl_c = key.action == KeyAction::Press && key.code == "KeyC" && key.mods == mods::CTRL;
            if ctrl_c && last_ctrl_c {
                out.line(&format!("kitty flags at the end: {}", parser.kitty_flags()));
                terminal.restore()?;
                return Ok(());
            }
            if ctrl_c {
                out.line("  (Ctrl+C again quits)");
            }
            last_ctrl_c = ctrl_c;
        }
        let timeout = parser.timeout();
        tokio::select! {
            bytes = input.recv() => match bytes {
                Some(bytes) => {
                    out.line(&format!("read {} bytes: {}", bytes.len(), escape(&bytes)));
                    let flags = parser.kitty_flags();
                    parser.feed(&bytes, &mut events);
                    if parser.kitty_flags() != flags {
                        out.line(&format!("  kitty flags reported: {}", parser.kitty_flags()));
                    }
                }
                None => {
                    out.line("stdin closed");
                    terminal.restore()?;
                    return Ok(());
                }
            },
            Some(()) = resized.recv() => {
                out.line(&format!("resized: {:?}", raw::screen(capabilities.cell_pixels)?));
            }
            () = tokio::time::sleep(timeout.unwrap_or_default()), if timeout.is_some() => {
                out.line("  (input timeout)");
                parser.flush(&mut events);
            }
        }
    }
}

/// Printable ASCII as it is, ESC as `\e`, anything else as `\xNN`.
fn escape(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for byte in bytes {
        match byte {
            0x1b => text.push_str("\\e"),
            b'\\' => text.push_str("\\\\"),
            0x20..=0x7e => text.push(char::from(*byte)),
            _ => {
                let _ = write!(text, "\\x{byte:02x}");
            }
        }
    }
    text
}

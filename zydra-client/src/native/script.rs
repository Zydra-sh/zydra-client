// SPDX-License-Identifier: AGPL-3.0-only
//! `ZYDRA_WINDOW_SCRIPT=FILE`: input played into the window as if typed and
//! clicked, for runs where nothing can reach the window's seat (a headless
//! nested compositor): the same events a backend makes, through the same
//! view. One step a line:
//!
//! - `sleep SECONDS`
//! - `key CHORD` (`alt+shift+s`, `enter`, `ctrl+c`, `a`), pressed and released
//! - `text WORDS` typed as text
//! - `click X Y` and `press X Y`, `move X Y`, `release X Y`, in logical px
//! - `drag` the first vertical hairline 60 steps of 6 px left and back
//! - `mark NAME` a line `mark NAME` in the stats file (a screenshot's cue)
//! - `quit`
//!
//! Steps wait for the desktop's welcome and the first layout.

use std::time::{Duration, Instant};

use zydra_proto::input::{Button, KeyAction, PointerAction, mods};

use super::WinEvent;
use super::fb::PxRect;
use crate::term::keymap::{make_key, us_code};

pub struct Script {
    steps: Vec<String>,
    at: usize,
    next: Instant,
    drag: Option<(usize, PxRect)>,
}

/// What a poll asks of the loop.
#[derive(Default)]
pub struct Played {
    pub events: Vec<WinEvent>,
    pub marks: Vec<String>,
    pub quit: bool,
}

impl Script {
    pub fn load(path: &str) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let steps = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).map(str::to_owned).collect();
        Ok(Self { steps, at: 0, next: Instant::now(), drag: None })
    }

    /// When the next step is due.
    pub fn deadline(&self) -> Option<Instant> {
        (self.at < self.steps.len() || self.drag.is_some()).then_some(self.next)
    }

    /// The steps due by `now`; `grip` is the first vertical hairline's grab
    /// zone in the current layout; `scale` turns logical px to device px.
    pub fn poll(&mut self, now: Instant, ready: bool, grip: Option<PxRect>, scale: f64) -> Played {
        let mut played = Played::default();
        if !ready || now < self.next {
            return played;
        }
        if let Some((step, rect)) = self.drag {
            let y = f64::from(rect.y + rect.h as i32 / 2);
            let x0 = f64::from(rect.x + rect.w as i32 / 2);
            let shift = (if step <= 60 { step } else { 120 - step.min(120) }) as f64 * 6.0 * scale;
            let (action, button) = match step {
                0 => (PointerAction::Press, Button::Left),
                121 => (PointerAction::Release, Button::Left),
                _ => (PointerAction::Move, Button::None),
            };
            played.events.push(WinEvent::Pointer { x: x0 - shift, y, action, button });
            self.drag = (step < 121).then_some((step + 1, rect));
            self.next = now + Duration::from_millis(16);
            return played;
        }
        while self.at < self.steps.len() {
            let line = self.steps[self.at].clone();
            self.at += 1;
            let (word, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            let point = |rest: &str| -> Option<(f64, f64)> {
                let mut numbers = rest.split_whitespace().map(|number| number.parse::<f64>().ok());
                Some((numbers.next()?? * scale, numbers.next()?? * scale))
            };
            match word {
                "sleep" => {
                    self.next = now + Duration::from_secs_f64(rest.trim().parse().unwrap_or(1.0));
                    return played;
                }
                "key" => {
                    if let Some((name, code, held)) = chord(rest.trim()) {
                        for action in [KeyAction::Press, KeyAction::Release] {
                            played.events.extend(make_key(name.clone(), &code, held, action).map(WinEvent::Key));
                        }
                    }
                }
                "text" => played.events.push(WinEvent::Text(rest.to_owned())),
                "click" | "press" | "move" | "release" => {
                    if let Some((x, y)) = point(rest) {
                        let actions: &[(PointerAction, Button)] = match word {
                            "click" => &[(PointerAction::Press, Button::Left), (PointerAction::Release, Button::Left)],
                            "press" => &[(PointerAction::Press, Button::Left)],
                            "release" => &[(PointerAction::Release, Button::Left)],
                            _ => &[(PointerAction::Move, Button::None)],
                        };
                        played.events.extend(actions.iter().map(|&(action, button)| WinEvent::Pointer { x, y, action, button }));
                    }
                }
                "drag" => {
                    if let Some(rect) = grip {
                        self.drag = Some((0, rect));
                        self.next = now;
                        return played;
                    }
                }
                "mark" => played.marks.push(rest.trim().to_owned()),
                "quit" => {
                    played.quit = true;
                    return played;
                }
                _ => played.marks.push(format!("unknown step {line}")),
            }
        }
        played
    }
}

/// `alt+shift+s` to the key's name, code and modifier bits.
fn chord(text: &str) -> Option<(String, String, u8)> {
    let mut held = 0;
    let mut parts: Vec<&str> = text.split('+').collect();
    let last = parts.pop()?;
    for part in parts {
        held |= match part.to_lowercase().as_str() {
            "shift" => mods::SHIFT,
            "alt" => mods::ALT,
            "ctrl" | "control" => mods::CTRL,
            "super" | "meta" => mods::SUPER,
            _ => return None,
        };
    }
    let named = |name: &str, code: &str| Some((name.to_owned(), code.to_owned(), held));
    match last.to_lowercase().as_str() {
        "enter" | "return" => named("Enter", "Enter"),
        "tab" => named("Tab", "Tab"),
        "esc" | "escape" => named("Escape", "Escape"),
        "backspace" => named("Backspace", "Backspace"),
        "space" => named(" ", "Space"),
        "up" => named("ArrowUp", "ArrowUp"),
        "down" => named("ArrowDown", "ArrowDown"),
        "left" => named("ArrowLeft", "ArrowLeft"),
        "right" => named("ArrowRight", "ArrowRight"),
        "f10" => named("F10", "F10"),
        _ => {
            let mut characters = last.chars();
            let character = characters.next()?;
            if characters.next().is_some() {
                return None;
            }
            let shown = if held & mods::SHIFT != 0 { character.to_ascii_uppercase() } else { character };
            named(&shown.to_string(), us_code(character))
        }
    }
}

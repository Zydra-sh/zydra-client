// SPDX-License-Identifier: AGPL-3.0-only
//! The agent UI's screens as the desktops draw them, for looking at them in
//! a real terminal: the side chat, the Feed, the settings and the prompt
//! box from this crate's own `draw`, on example sessions, beside a terminal
//! window and a status bar drawn here so the screen reads like a desktop.
//! It prints the rows as truecolour text, then waits.
//!
//!   preview SCREEN [dark|light] [text]
//!
//! Screens: settings, settings-menu, feed, side, side-run, prompt, prompt-run.
//! `text` prints the rows' text and exits.

use std::io::Write as _;

use zydra_agent_ui::chat::Chats;
use zydra_agent_ui::side::{SideChat, Tab};
use zydra_agent_ui::wire::{FromAgentd, Provider, Slots};
use zydra_agent_ui::{Colors, Drawn};
use zydra_desktop_paint::cells::{Cell, CellRow};
use zydra_ui::layout::*;
use zydra_ui::{Rect, St, Surface, Theme, W};

/// The owner's Kitty: 147 by 37 cells.
const COLS: u16 = 147;
const ROWS: u16 = 37;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let screen = args.first().map_or("settings", String::as_str);
    let dark = args.get(1).is_none_or(|a| a != "light");
    let text_only = args.iter().any(|a| a == "text");
    let palette = zydra_ui::theme::kitty(dark);
    let colors = Colors::new(&palette);
    let Some((panel, bar)) = panel(screen, &colors) else {
        eprintln!("no screen {screen}");
        std::process::exit(2);
    };
    let s = desktop(&colors.ui, &panel, bar);
    if text_only {
        for y in 0..s.h {
            println!("{}", s.row_text(y).trim_end());
        }
        return;
    }
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(ansi(&s.lower().rows).as_bytes());
    let _ = out.flush();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

fn provider(recipe: &str, name: &str, slot: &str, url: &str, protocol: &str) -> Provider {
    Provider { recipe: recipe.into(), name: name.into(), slot: slot.into(), url: url.into(), protocol: protocol.into() }
}

/// The action of the target under `needle` on the first row with it.
fn target_at(drawn: &Drawn, needle: &str) -> Option<u32> {
    let rows = drawn.text();
    let (y, text) = rows.iter().enumerate().find(|(_, text)| text.contains(needle))?;
    let x = unicode_width::UnicodeWidthStr::width(&text[..text.find(needle)?]) as i32;
    drawn.targets.iter().rev().find(|t| t.rect.top == y as i32 && t.rect.left <= x && x < t.rect.left + i32::from(t.rect.width)).map(|t| t.action)
}

/// The agent UI panel of `screen`, as its own `draw` paints it.
fn panel(screen: &str, colors: &Colors) -> Option<(Drawn, Option<CellRow>)> {
    let title = |id: &str| (id == "w1").then(|| "bash".to_owned());
    let mut chats = Chats::default();
    let dock = zydra_proto::Rect { left: 0, top: 0, width: zydra_agent_ui::side::DEFAULT_WIDTH, height: ROWS - 1 };
    match screen {
        "settings" | "settings-menu" => {
            let providers = vec![
                provider("hindsight", "Hindsight", "memory", "http://127.0.0.1:8888/mcp", "mcp-http"),
                provider("github", "GitHub", "tools", "http://127.0.0.1:8090/mcp", "mcp-http"),
                provider("notes", "Notes", "tools", "http://127.0.0.1:8091/mcp", "mcp-http"),
                provider("browser", "Browser", "tools", "http://127.0.0.1:8092/mcp", "mcp-http"),
            ];
            chats.apply(FromAgentd::Slots { slots: Slots { memory: Some("hindsight".into()), tools: vec!["github".into(), "notes".into()], ..Slots::default() }, providers });
            chats.offered = vec![provider("ollama", "Ollama", "model", "", "openai"), provider("tabby", "TabbyAPI", "model", "", "openai")];
            chats.machine_note = Some("This machine has no GPU: local models run slowly here, good for small tasks.".into());
            let mut side = SideChat::open(Tab::General);
            side.passkey_from = Some(4);
            side.open_settings();
            let drawn = side.draw(colors, dock, &chats, &title, "Claude Code", None);
            if screen == "settings-menu" {
                let pick = target_at(&drawn, "Claude Code")?;
                side.action(pick, &chats, &title);
                // The arrows light the next row, as a person would.
                side.draw(colors, dock, &chats, &title, "Claude Code", None);
                side.key(&zydra_proto::input::Key { key: "ArrowDown".into(), code: String::new(), mods: 0, text: String::new(), action: zydra_proto::input::KeyAction::Press }, &chats, &title);
            }
            Some((side.draw(colors, dock, &chats, &title, "Claude Code", None), None))
        }
        "feed" => {
            use zydra_agent_ui::wire::{Item, Job, Run, State};
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let job = |id: &str, title: &str, approved: bool, next: i64| Job { id: id.into(), title: title.into(), file: "jobs.org".into(), schedule: "<2026-12-22 Tue 05:02 +1d>".into(), next: Some(next), approved, hash: format!("h{id}"), tools: Vec::new() };
            chats.apply(FromAgentd::Jobs { jobs: vec![job("digest", "Digest", true, now + 3600 * 9), job("wake", "Wakecheck", true, now + 3600 * 20), job("clean", "Cleanup", true, now + 3600 * 30), job("park", "Wakepark", false, now + 3600 * 12)] });
            chats.apply(FromAgentd::Approval { job: "park".into(), hash: "hpark".into(), title: "Wakepark".into(), text: "Write the word woke into a note in ~/notes.".into(), tools: vec!["writes ~/notes".into()], change: None });
            let run = |id: &str, job: &str, ago: i64, state: &str, summary: &str| Run { id: id.into(), job: job.into(), session: format!("s-{job}"), started: now - ago, state: state.into(), note: None, summary: summary.into() };
            for (id, job) in [("s-digest", "job:digest"), ("s-wake", "job:wake"), ("s-clean", "job:clean")] {
                chats.apply(FromAgentd::Session { id: id.into(), window: Some(job.into()), title: String::new(), harness: "claude".into(), state: State::Idle });
                chats.apply(FromAgentd::Update { session: id.into(), item: Item::Text { text: "ok".into() } });
            }
            chats.apply(FromAgentd::Run { run: run("r3", "clean", 3600 * 30, "done", "Removed 14 old downloads (2.1 GB) from ~/Downloads.") });
            chats.apply(FromAgentd::Run { run: run("r2", "wake", 3600 * 5, "failed", "Claude Code was signed out. Sign in and run it again.") });
            chats.apply(FromAgentd::Run { run: run("r1", "digest", 3600 * 3, "done", "3 pull requests wait for review; the nightly build failed in cargo test.") });
            let side = SideChat::open(Tab::Feed);
            Some((side.draw(colors, dock, &chats, &title, "Claude Code", None), None))
        }
        "side" | "side-float" | "side-run" | "side-ask" | "prompt" | "prompt-run" => {
            let ask = screen == "side-ask";
            let run = screen.ends_with("run") || ask;
            use zydra_agent_ui::wire::{Choice, Item, State, Tool, ToolContent, ToolStatus};
            let old = "pub fn add(left: u64, right: u64) -> u64 {\n    left - right\n}\n";
            let new = old.replace("left - right", "left + right");
            let file = "pub fn add(left: u64, right: u64) -> u64 {\n    left - right\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn two_and_two() {\n        assert_eq!(add(2, 2), 4);\n    }\n}\n";
            let tool = |id: &str, title: &str, kind: &str, status: ToolStatus, content: Vec<ToolContent>| Item::Tool { tool: Tool { id: id.into(), title: title.into(), kind: kind.into(), status, content, ..Tool::default() } };
            let edit = vec![ToolContent::Diff { path: "src/lib.rs".into(), old: Some(old.into()), new, cut: false }];
            let failing = "running 1 test\ntest tests::two_and_two ... FAILED\n\nfailures:\n  left: 0\n right: 4\ntest result: FAILED. 0 passed; 1 failed\n";
            let mut items = vec![Item::User { text: if !run { "why does this fail? fix it".into() } else { "run the tests and fix what fails".into() }, attached: if !run { vec!["bash \u{00B7} 22 lines".into()] } else { Vec::new() } }];
            if !run {
                items.push(tool("r", "Read src/lib.rs", "read", ToolStatus::Completed, vec![ToolContent::Text { text: file.into(), more: 0 }]));
                items.push(Item::Text { text: "The test fails because `add` subtracts:\n\n```rust\npub fn add(left: u64, right: u64) -> u64 {\n    left - right // should be +\n}\n```\nso `add(2, 2)` gives 0 where the test wants 4.".into() });
                items.push(tool("e", "Edit src/lib.rs", "edit", ToolStatus::Completed, edit));
                items.push(tool("b", "Bash cargo test 2>&1 | tail -3", "execute", ToolStatus::Completed, vec![ToolContent::Text { text: "test tests::two_and_two ... ok\n\ntest result: ok. 1 passed; 0 failed".into(), more: 0 }]));
                items.push(Item::Text { text: "### Fixed\n- `add` returns `left + right`\n- `cargo test`: 1 passed, 0 failed".into() });
                items.push(Item::TurnEnd { stop: "end_turn".into() });
            } else {
                items.push(tool("b", "Bash cargo test 2>&1 | tail -8", "execute", ToolStatus::Failed, vec![ToolContent::Text { text: failing.into(), more: 14 }]));
                items.push(tool("r", "Read src/lib.rs", "read", ToolStatus::Completed, vec![ToolContent::Text { text: file.into(), more: 0 }]));
                items.push(Item::Text { text: "`add` subtracts where it should add. I'll change line 2.".into() });
                items.push(tool("e", "Edit src/lib.rs", "edit", ToolStatus::Pending, Vec::new()));
            }
            chats.apply(FromAgentd::Session { id: "s".into(), window: Some("w1".into()), title: "bash".into(), harness: "claude".into(), state: if run { State::Running } else { State::Idle } });
            for item in items {
                chats.apply(FromAgentd::Update { session: "s".into(), item });
            }
            if ask {
                // A command's request: its input as a `$` line, Claude
                // Code's long option wrapping, and the context and cost.
                let options = vec![
                    Choice { id: "y".into(), name: "Yes".into(), kind: "allow_once".into() },
                    Choice { id: "all".into(), name: "Yes, and don't ask again for cargo test * commands in /home/me/projects/bakery-site".into(), kind: "allow_always".into() },
                    Choice { id: "n".into(), name: "No, and tell Claude what to do differently".into(), kind: "reject_once".into() },
                ];
                let detail = "{\"command\":\"cargo test 2>&1 | tail -8\",\"description\":\"Run the tests\"}".into();
                let tool = Tool { id: "c".into(), title: "cargo test 2>&1 | tail -8".into(), kind: "execute".into(), status: ToolStatus::Pending, detail, title_cut: Some(0), detail_cut: Some(0), ..Tool::default() };
                chats.apply(FromAgentd::Permission { request: 1, session: "s".into(), tool, options, risk: None, expires: None });
                chats.apply(FromAgentd::Update { session: "s".into(), item: Item::Usage { used: 53_000, size: 200_000, cost: Some("$0.05".into()) } });
            } else if run {
                let options = vec![Choice { id: "a".into(), name: "Allow".into(), kind: "allow_once".into() }, Choice { id: "all".into(), name: "Allow all edits".into(), kind: "allow_always".into() }, Choice { id: "d".into(), name: "Deny".into(), kind: "reject_once".into() }];
                let tool = Tool { id: "e".into(), title: "Edit src/lib.rs".into(), kind: "edit".into(), status: ToolStatus::Pending, title_cut: Some(0), detail_cut: Some(0), content: vec![ToolContent::Diff { path: "src/lib.rs".into(), old: Some(old.into()), new: old.replace("left - right", "left + right"), cut: false }], ..Tool::default() };
                chats.apply(FromAgentd::Permission { request: 1, session: "s".into(), tool, options, risk: None, expires: None });
            }
            if screen.starts_with("prompt") {
                // The prompt box: the bar is its ask line, the turn above it.
                let prompt = zydra_agent_ui::prompt::PromptBox::open(1u32, "bash", zydra_agent_ui::composer::Composer::default());
                let chat = chats.by_window("w1");
                let area = zydra_proto::Rect { left: 0, top: 0, width: COLS, height: ROWS - 1 };
                let drawn = prompt.draw(colors, area, chat, "Claude Code", false)?;
                let footer = zydra_desktop_paint::status::FooterColors::new(&zydra_ui::theme::kitty(colors.ui.dark));
                let line = prompt.ask_line(60, "Claude Code");
                let input = zydra_desktop_paint::status::AskInput { window: "bash", harness: "Claude Code", text: &line.text, cursor: Some(line.cursor), placeholder: line.placeholder };
                return Some((drawn, Some(zydra_desktop_paint::status::ask_bar(COLS, &input, &footer).row)));
            }
            let mut side = SideChat::open(Tab::Window("w1".into()));
            side.floating = screen == "side-float";
            Some((side.draw(colors, dock, &chats, &title, "Claude Code", None), None))
        }
        _ => None,
    }
}

/// Cell rows as a widget.
struct Rows(Vec<CellRow>);

impl W for Rows {
    fn height(&self, _: u16) -> u32 {
        count(self.0.len())
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        for (y, row) in self.0.iter().enumerate() {
            for (x, cell) in row.positioned() {
                let style = cell.style();
                let st = St { fg: Some(style.fg), bg: Some(style.bg), bold: style.bold, italic: style.italic, underline: style.underline };
                let text = match cell {
                    Cell::Text { grapheme, .. } => grapheme.to_string(),
                    Cell::Graphic(g) => g.substitute.to_string(),
                };
                s.put(r.x + i32::from(x), r.y + y as i32, &text, st, cell.columns());
            }
        }
    }
}

/// The screen: the panel at its rect, a terminal window beside it, the
/// status bar under both.
fn desktop(t: &Theme, panel: &Drawn, bar: Option<CellRow>) -> Surface {
    let mut s = Surface::new(COLS, ROWS, t.text, t.canvas);
    let body = ROWS - 1;
    // The side chat docks left of the window; the prompt's sheet floats
    // over a full-width window.
    let side = if bar.is_some() { 0 } else { panel.rect.width + 1 };
    let window = Rect::new(i32::from(side), 0, COLS - side, body.into());
    terminal(t).paint(&mut s, window);
    let at = Rect::new(panel.rect.left, panel.rect.top, panel.rect.width, panel.rect.height.into());
    s.push_clip(at);
    Rows(panel.rows.clone()).paint(&mut s, at);
    s.pop_clip();
    match bar {
        Some(row) => Rows(vec![row]).paint(&mut s, Rect::new(0, i32::from(body), COLS, 1)),
        None => status_bar(t).paint(&mut s, Rect::new(0, i32::from(body), COLS, 1)),
    }
    s
}

fn status_bar(t: &Theme) -> El<'static> {
    let right = row(vec![auto(line(vec![sp("Cloud   ", St::fg(t.text))])), auto(zydra_ui::parts::hints(t, &[("alt+space", "overview"), ("alt+/", "keys"), ("alt+p", "apps"), ("alt+m", "menu")]))]);
    let seg = St::on(t.segment_text, t.segment);
    let left = line(vec![sp(" main ", seg), sp("\u{E0B0}", St::on(t.segment, t.base)), sp("  \u{203A} bash", St::fg(t.text))]);
    frame(row(vec![auto(left), fill(gap(1)), auto(right), auto(hgap(1))])).bg(t.base).el()
}

fn terminal(t: &Theme) -> El<'static> {
    let p = St::fg(t.text);
    let g = St::fg(if t.dark { [0x19, 0xcb, 0x00] } else { [0x10, 0x80, 0x00] });
    let r = St::fg([0xf2, 0x20, 0x1f]);
    let lines = vec![
        vec![sp("/dev/shm/zpkm-demo/adder $ cargo test", p)],
        vec![sp("   Compiling", g.bold()), sp(" adder v0.1.0 (/dev/shm/zpkm-demo/adder)", p)],
        vec![sp("    Finished", g.bold()), sp(" `test` profile [unoptimized + debuginfo] target(s) in 0.32s", p)],
        vec![sp("     Running", g.bold()), sp(" unittests src/lib.rs (target/debug/deps/adder-91a7d469ceb0899d)", p)],
        vec![],
        vec![sp("running 1 test", p)],
        vec![sp("test tests::two_and_two ... ", p), sp("FAILED", r)],
        vec![],
        vec![sp("thread 'tests::two_and_two' panicked at src/lib.rs:12:9:", p)],
        vec![sp("assertion `left == right` failed", p)],
        vec![sp("  left: 0", p)],
        vec![sp(" right: 4", p)],
        vec![],
        vec![sp("test result: ", p), sp("FAILED", r), sp(". 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out", p)],
        vec![sp("/dev/shm/zpkm-demo/adder $ cargo test 2>&1 | tail -3", p)],
        vec![sp("test tests::two_and_two ... ", p), sp("ok", g)],
        vec![],
        vec![sp("test result: ", p), sp("ok", g), sp(". 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", p)],
        vec![sp("/dev/shm/zpkm-demo/adder $ ", p)],
    ];
    frame(text(lines, Wrap::Elide)).border(Border::Round(t.hairline)).title(" bash ", St::on([0xff; 3], [0xcc, 0x04, 0x03])).pad(1, 1, 0, 1).el()
}

/// The rows as a terminal draws them: SGR truecolour, one write.
fn ansi(rows: &[CellRow]) -> String {
    let mut s = String::from("\x1b[?25l\x1b[?7l\x1b[2J");
    for (y, row) in rows.iter().enumerate() {
        s.push_str(&format!("\x1b[{};1H\x1b[0m", y + 1));
        let mut last = None;
        for cell in row.cells() {
            let st = cell.style();
            let key = (st.fg, st.bg, st.bold, st.italic, st.underline);
            if last != Some(key) {
                let [fr, fg, fb] = st.fg;
                let [br, bg, bb] = st.bg;
                s.push_str(&format!("\x1b[0;38;2;{fr};{fg};{fb};48;2;{br};{bg};{bb}"));
                for (on, code) in [(st.bold, ";1"), (st.italic, ";3"), (st.underline, ";4")] {
                    if on {
                        s.push_str(code);
                    }
                }
                s.push('m');
                last = Some(key);
            }
            match cell {
                Cell::Text { grapheme, .. } => s.push_str(grapheme),
                Cell::Graphic(g) => s.push_str(&g.substitute),
            }
        }
    }
    s.push_str("\x1b[0m");
    s
}

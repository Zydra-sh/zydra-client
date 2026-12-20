// SPDX-License-Identifier: AGPL-3.0-only
//! The UI thread's event loop: terminal input, the network thread's events,
//! the renderer and the presenter. Owner: Main (integration).
//!
//! One tokio current-thread runtime runs it. Each turn of the loop takes
//! what came (the network thread's updates, stdin bytes, a resize, a PTY
//! session's output), applies it to the client's own state, then renders
//! the mirror (read under the session's lock, [`Net::with_session`]) into a
//! [`Frame`], lays the client's own notice and the local menu over it and
//! hands it to the presenter, which writes the difference.
//!
//! Where the parts plug in: the renderer and its local state (`render`,
//! outcome 6), the presenter chosen by tier (`present`, outcomes 6 to 8)
//! with pixel windows' pictures composed by `surfaces`, the paint layers
//! (`paint`, outcome 7), the clipboard, notifications, pointer shapes and
//! the Alt+Shift+Z menu (`local::Local`, outcome 9), the first-run prompt
//! (`login`, outcome 11).

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, mpsc as std_mpsc};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;
use zydra_proto::client::SendError;
use zydra_proto::control::{Control, SwitchPhase, SwitchUpdate, TerminalColors, TileShown, close};
use zydra_proto::cosmoja::TopBarKind;
use zydra_proto::input::{Input, InputEvent, Key, KeyAction, mods};
use zydra_desktop_paint::palette::{Colors, contrast, luminance};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{ModelKind, PanelKind};
use zydra_proto::{Capability, Message, Screen};

use crate::cli::{Args, Desk, Tier};
use crate::frame::{CellText, Frame, HitMap, ImageStore, Revisions};
use crate::local::{self, Local, MenuAction, MenuContext};
use crate::login;
use crate::paint::{Moving, Painter, Tiles};
use crate::present::Presenter;
use crate::present::halfblock::HalfBlockPresenter;
use crate::present::kitty::{self, KittyPresenter};
use crate::present::sixel::{CanvasPresenter, Format};
use crate::side::{self, Bar, Card, Hint, Look, Side, Tone};
use crate::surfaces::Surfaces;
use crate::writer::Writer;
use crate::render::{self, Ui, View};
use crate::session::{self, Cause, Command, Net, NetOptions, Update};
use crate::term::input::{Event, Parser};
use crate::term::probe::{self, Capabilities, Env};
use crate::term::profile::{GraphicsTier, Terminal as Program};
use crate::term::raw::{self, Modes, Terminal};
use crate::transport::{self, Passthrough, Prompt, PtyOutput, PtyRequest, PtySize, SharedPrompt};
use crate::update;

/// What the client offers in its `Hello`, by capability id
/// (`zydra_proto::control::Capability`, ids 0 to 32 as of 2026-12-12):
///
/// | id | capability | offered | why |
/// |---|---|---|---|
/// | 0 | `DEFLATE` | always | SSH carries the stream as it is. |
/// | 1, 2 | `TILE_PNG`, `TILE_RGBA` | `TILE_RGBA` to the local desktop on this computer only | Tiles come as PNG over SSH, `zydra ssh`'s relay included. The local desktop's pixel windows (captured GUI apps, `mux/capture`, and terminal-browser or tode hosted in a window, `mux/embed`) send changed 64x64 squares raw over the local socket, so the picture is not encoded to PNG and decoded again before the Kitty presenter encodes it once. |
/// | 3 to 6 | video | no | No decoder. |
/// | 7 | `CLIPBOARD` | always | Copies go to arboard, else OSC 52 (`local::clipboard`). |
/// | 8 | `HOST_CONFIRM` | no | Nothing draws host dialogs yet. |
/// | 9 | `RICH_SCENE` | not with `--plain` | Final geometry and panel kinds, held in the mirror; the renderer draws from it. |
/// | 10 | `LAUNCHER_INPUT` | no | The relay grants it; no launcher button yet. |
/// | 11, 12, 13 | data paste, relay-only | no | 12 and 13 are between relay and desktop. |
/// | 14, 15 | `VIEWER_LIGHT`/`DARK` | when the terminal reported its colours | The scheme those colours were made for (`viewer_scheme`, the guest's `scheme_of` rule). A desktop that no terminal attached to since it booted gives a viewer that names a scheme the colours the owner's terminal saved last; one that names none gets the fallback theme (violet prompts and tabs, a grey selection). |
/// | 16, 19, 22, 23 | recipes | no | No recipe screens in the client. |
/// | 17 | `COSMOJA` | not with `--plain` | Cosmoja's layout as data in the mirror (`Mirror::cosmoja`); outcome 6 draws it as cells, outcome 7 with `desktop-paint`. |
/// | 18 | `COSMOJA_INPUT` | not with `--plain` | The relay grants it with `COSMOJA` whether offered or not; offered so a server that grants only what was offered grants it too. Clicks and drags on the chrome the client draws (`render::Ui`). |
/// | 20 | `PANEL_MODEL` | not with `--plain` | Menus and dialogs as items in the mirror. Under Cosmoja the Zydra menu and its Settings pages drop down from the top bar, drawn from their models (`render::dropdown`); elsewhere the renderer draws the panel rows, which stay their text. |
/// | 21 | `FRAME_RATE_120` | no | A statement about the display; a terminal client paces at 60. |
/// | 24, 25, 27, 28 | relay-only | never | A client never offers them. |
/// | 26 | `HOST_ENTRY` | no | Needs `HOST_CONFIRM`. |
/// | 29 | `PREDICT` | yes | Predicted echo in the focused pane (`render::predict`, the web app's `render/predict.ts`); the desktop acks inputs and sends line modes. The front door passes the offer on per account (`ZYDRA_PREDICT`). |
/// | 30, 31 | `PAGE_SHEETS`, `PORT_TABS` | no | The web app's own sheets and browser tabs. |
/// | 32 | `TIMELINE_PIXELS` | no | Needs the pixel timeline (outcome 7). |
/// | 33 | `TERMINAL_COLORS` | always | The probe's colours go to a server that grants it (the local desktop) as `Control::TerminalColors`; the cloud desktop never grants it and gets nothing. |
/// | 34 | `PAST_PICTURE` | not with `--plain` | The client cannot read the recording: a desktop that grants it sends the recorded picture of this viewer's playhead and the scrub preview as unframed pixel windows in front of the live ones, drawn as any pixel window (Cosmoja: over its windows). A desktop without it sends no picture, and the client shows the live windows with the past's badge (`render::past`). |
/// | 35 | `SWITCH_PHASES` | always | The host's relay sends where a branch switch, restart or upgrade is (`Control::Switch`); the switch's card shows them until the restored desktop's first frame, and Esc cancels a fetch from storage offsite. Without them the card follows the desktop's switch hint (`Switch`). |
/// | 46 | `LOCAL_PACING` | local desktop, here or through `zydra ssh` | Each pixel window commit the presenter shows goes back as `Control::TileShown` (`Presenter::shown`: Kitty once its fence is answered); the local desktop takes a window's next picture only then, so pictures never pile up in front of the presenter. |
/// | 47 | `TILE_SHM` | local desktop on this computer on Linux, unless `ZYDRA_LOCAL_SHM=0` | Pixel windows' pictures in shared memory (`crate::shared`): the desktop passes a sealed memfd per window over the socket and each commit's rects name a picture in it, so a full-window picture is not 7 MB through the socket and the decoder. The `TileShown`s free its slots. |
///
/// `--plain` shows the focused pane alone, so it takes the plain scene.
/// No tier changes the list: every tier draws Cosmoja (Kitty with
/// `desktop-paint`, the others as cells).
pub fn offered(plain: bool, colors: Option<&Colors>, desk: Desk) -> Vec<Capability> {
    let mut offered = vec![Capability::DEFLATE, Capability::CLIPBOARD, Capability::PREDICT, Capability::TERMINAL_COLORS, Capability::SWITCH_PHASES];
    if !plain {
        offered.extend([Capability::RICH_SCENE, Capability::PANEL_MODEL, Capability::COSMOJA, Capability::COSMOJA_INPUT, Capability::PAST_PICTURE]);
    }
    offered.extend(colors.map(viewer_scheme));
    match desk {
        Desk::Local => {
            offered.extend([Capability::LOCAL_PACING, Capability::TILE_RGBA]);
            if crate::shared::supported() {
                offered.push(Capability::TILE_SHM);
            }
        }
        Desk::Own => offered.push(Capability::LOCAL_PACING),
        Desk::Cloud => {}
    }
    offered
}

/// `VIEWER_DARK` when the terminal's background is the darker of its two
/// colours, else `VIEWER_LIGHT`: the guest's rule for a terminal's scheme
/// (`appearance::scheme_of`).
fn viewer_scheme(colors: &Colors) -> Capability {
    let (foreground, background) = (luminance(colors.foreground), luminance(colors.canvas));
    let dark = background < foreground || background == foreground && contrast(colors.canvas, [255; 3]) > contrast(colors.canvas, [0; 3]);
    if dark { Capability::VIEWER_DARK } else { Capability::VIEWER_LIGHT }
}

/// The code the Zydra menu's "Continue from your phone" shows: the web
/// app on the host given (`zydra.sh` for a name without a dot, an SSH
/// alias), as the web app shows its own address.
fn phone_code(host: &str) -> Option<Arc<crate::qr::Code>> {
    let host = if host.contains('.') { host } else { crate::cli::DEFAULT_HOST };
    crate::qr::Code::own(host).map(Arc::new)
}

/// `zydra` with no `--dump`: the desktop in this terminal. Returns when the
/// user quits. `sign_in_first` (`zydra login`): ask for the key code
/// before connecting.
pub fn run(args: &Args, sign_in_first: bool) -> ExitCode {
    let env = Env::from_process();
    if let Err(refusal) = probe::preflight_process(&env, false) {
        eprintln!("zydra: {refusal}");
        return ExitCode::from(2);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("zydra: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(start(args, env, sign_in_first)) {
        // Ended by a signal: its status, as a shell reports it.
        Ok(Some(code)) => ExitCode::from(code),
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            raw::restore_now();
            eprintln!("zydra: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn start(args: &Args, env: Env, sign_in_first: bool) -> io::Result<Option<u8>> {
    let nudge = update::spawn_nudge();
    let mut terminal = Terminal::raw().map_err(io::Error::other)?;
    let mut stdin = raw::spawn_reader()?;
    let resized = raw::spawn_watchers()?;
    let signals = raw::take_signals();
    terminal.enter_alternate(&mut io::stdout())?;
    let (capabilities, _probe, leftover) = probe::run(&mut io::stdout(), &mut stdin, env.clone(), kitty::ShmProbe::new().name()).await?;
    session::log(format_args!("probe: {capabilities:?}"));
    let screen = raw::screen(capabilities.cell_pixels)?;
    let tier = match args.tier {
        Some(Tier::Kitty) => GraphicsTier::Kitty,
        Some(Tier::Iterm) => GraphicsTier::Iterm,
        Some(Tier::Sixel) => GraphicsTier::Sixel,
        Some(Tier::Text) => GraphicsTier::Text,
        None => capabilities.profile.tier,
    };
    session::log(format_args!("tier {}", tier.name()));
    let (to_ui, from_net) = unbounded_channel();
    let desk = args.desk();
    local::menu::set_desk(desk);
    let net = spawn_net(args, screen, capabilities.colors.as_ref(), &to_ui, sign_in_first).map_err(|error| io::Error::other(format!("{error:#}")))?;
    let tiles = Tiles::default();
    let host = if desk == Desk::Local { LOCAL_LABEL.to_owned() } else { args.host.clone() };
    let mut app = App {
        local: Local::new(&capabilities, tier.name(), &host),
        host,
        args: args.clone(),
        desk,
        to_ui,
        farewell: None,
        plain: args.plain,
        net,
        from_net,
        stdin,
        resized,
        signals,
        signaled: None,
        terminal,
        env,
        capabilities,
        parser: Parser::new(),
        flush_at: None,
        screen,
        presenter: presenter(tier, &capabilities, &tiles),
        writer: Writer::new()?,
        behind: false,
        quiet: false,
        reported: std::collections::HashMap::new(),
        tier,
        images: ImageStore::default(),
        surfaces: Surfaces::default(),
        tiles,
        painter: Painter::default(),
        phone: if desk == Desk::Cloud { phone_code(&args.host) } else { None },
        status: if sign_in_first { Status::Ended(first_run("Sign in", Vec::new(), true, crate::cli::LOCAL_BUILT && desk == Desk::Cloud)) } else { Status::Connecting },
        notices: Vec::new(),
        asking: None,
        drawn: render::blank(screen),
        desktop: None,
        under: None,
        switch: Switch::default(),
        generation: 0,
        live: false,
        ui: Ui::new(),
        passthrough: None,
        welcomed: false,
        quit: false,
        side: Side::default(),
        shown: ("", false),
        since: std::time::Instant::now(),
        tick_at: None,
        nudge,
        update: None,
    };
    app.configure_input(leftover)?;
    if sign_in_first {
        app.sign_in(false);
    }
    let result = app.run().await;
    app.clear_images()?;
    if let Some((ask, _)) = app.asking.take()
        && let Reply::Net(reply) = ask.reply
    {
        let _ = reply.send(None);
    }
    app.poll_nudge();
    let exit_line = app.update.as_ref().and_then(|nudge| nudge.exit.clone());
    let place = app.place();
    let App { net, terminal, mut local, farewell, capabilities, signaled, .. } = app;
    let mut out = Vec::new();
    local.leave(&mut out);
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(&out).and_then(|()| stdout.flush());
    drop(stdout);
    terminal.restore()?;
    // Why the client ended, on the bar's segment, under the command that
    // started it. A terminal that hung up takes nothing.
    if let Some(farewell) = farewell {
        use std::io::IsTerminal;
        let color = capabilities.truecolor && io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        let _ = writeln!(io::stderr(), "{}", side::farewell(&Look::new(capabilities.colors, false).theme, &place, &farewell, color));
    }
    if let Some(line) = exit_line {
        eprintln!("{line}");
    }
    // The terminal is the user's again; the Close goes out after.
    net.quit();
    result.map(|()| signaled)
}

/// Frames queued for the terminal at most; a draw past it waits.
const MAX_QUEUED: usize = 2;

/// What the screen calls the local desktop while it connects.
const LOCAL_LABEL: &str = "your local desktop";

/// The network thread for `args`, reporting to the UI on `to_ui`.
/// `sign_in_first` (`zydra login`): it waits for the key code.
fn spawn_net(args: &Args, screen: Screen, colors: Option<&Colors>, to_ui: &UnboundedSender<FromNet>, sign_in_first: bool) -> anyhow::Result<Net> {
    let prompt: SharedPrompt = Arc::new(Mutex::new(AppPrompt { to_ui: to_ui.clone() }));
    let plan = transport::plan(args, prompt)?;
    let options = NetOptions { viewer: screen, capabilities: offered(args.plain, colors, args.desk()), retry: true, sign_in_first };
    let to_ui = to_ui.clone();
    Ok(Net::spawn(plan, options, move |update| {
        let _ = to_ui.send(FromNet::Update(update));
    })?)
}

/// A question asked in the UI: the connection's (a key's passphrase, an
/// unknown host key), whose answer the network thread waits for, or the
/// app's own (the key code of `zydra login`).
struct Ask {
    question: Question,
    reply: Reply,
}

enum Reply {
    Net(std_mpsc::Sender<Option<String>>),
    KeyCode,
}

enum Question {
    Passphrase(String),
    Confirm(String),
    /// One key of the given ones answers (`\r` for Enter).
    Choose(String, String),
    /// The key code from the web app's Account sheet: `page` was opened in
    /// the browser when `opened`; `again` after an answer that held none.
    KeyCode { page: String, opened: bool, again: bool },
}

enum FromNet {
    Update(Update),
    Ask(Ask),
    Notice(String),
}

/// The connection's questions, asked on the UI's screen: the stdin reader
/// owns stdin, so [`transport::TtyPrompt`] cannot read it.
struct AppPrompt {
    to_ui: UnboundedSender<FromNet>,
}

impl AppPrompt {
    fn ask(&self, question: Question) -> Option<String> {
        let (reply, answer) = std_mpsc::channel();
        self.to_ui.send(FromNet::Ask(Ask { question, reply: Reply::Net(reply) })).ok()?;
        answer.recv().ok().flatten()
    }
}

impl Prompt for AppPrompt {
    fn interactive(&self) -> bool {
        true
    }

    fn passphrase(&mut self, key: &Path) -> Option<String> {
        self.ask(Question::Passphrase(key.display().to_string())).filter(|passphrase| !passphrase.is_empty())
    }

    fn confirm(&mut self, question: &str) -> bool {
        self.ask(Question::Confirm(question.to_owned())).is_some_and(|answer| answer.trim().eq_ignore_ascii_case("yes"))
    }

    fn notice(&mut self, line: &str) {
        session::log(line);
        let _ = self.to_ui.send(FromNet::Notice(line.to_owned()));
    }

    fn choose(&mut self, question: &str, keys: &str) -> Option<char> {
        self.ask(Question::Choose(question.to_owned(), keys.to_owned()))?.chars().next()
    }
}

/// What the screen shows besides the desktop.
enum Status {
    Connecting,
    Desktop,
    /// Nothing is connected; the card says why and which keys do what.
    Ended(Ended),
    /// A terminal session owns the terminal.
    Passthrough,
}

/// Why nothing is connected, and what the keys do about it.
struct Ended {
    card: Card,
    /// The bar's phase.
    phase: &'static str,
    /// It goes on by itself (reconnecting): the bar's sweep moves.
    busy: bool,
    /// Enter opens a terminal session; r reconnects; l opens the local
    /// desktop instead; d starts the demo and s signs in (`sign_in`).
    terminal: bool,
    reconnect: bool,
    local: bool,
    sign_in: bool,
    /// The line printed when the user quits from here.
    leave: String,
}

impl Ended {
    fn new(card: Card, leave: String) -> Self {
        Self { card, phase: "Not connected", busy: false, terminal: false, reconnect: false, local: false, sign_in: false, leave }
    }
}

struct App {
    host: String,
    /// The command line, for opening the local desktop instead.
    args: Args,
    /// The local desktop (here, or another machine's through `zydra ssh`)
    /// or a cloud one.
    desk: Desk,
    to_ui: UnboundedSender<FromNet>,
    /// Printed after the terminal is restored.
    farewell: Option<String>,
    plain: bool,
    net: Net,
    from_net: UnboundedReceiver<FromNet>,
    stdin: UnboundedReceiver<Vec<u8>>,
    resized: UnboundedReceiver<()>,
    /// A termination signal's exit status (`raw::take_signals`): the
    /// client ends as when the user quits, then exits with it.
    signals: UnboundedReceiver<u8>,
    signaled: Option<u8>,
    terminal: Terminal,
    env: Env,
    capabilities: Capabilities,
    parser: Parser,
    /// When the parser's pending bytes are flushed (a lone ESC).
    flush_at: Option<Instant>,
    screen: Screen,
    presenter: Box<dyn Presenter>,
    /// Frames go to the terminal from here, off the UI thread.
    writer: Writer,
    /// The last draw waited for the writer.
    behind: bool,
    /// Every net message since the last frame left the screen as drawn
    /// ([`unseen`]): the next draw is skipped.
    quiet: bool,
    /// The newest commit of each pixel window reported shown
    /// (`Control::TileShown`).
    reported: std::collections::HashMap<u32, u64>,
    /// The graphics tier, as asked or as the first probe found it.
    tier: GraphicsTier,
    images: ImageStore,
    /// Pixel windows' pictures, stored in `images`.
    surfaces: Surfaces,
    /// The tile commits as they came, for the Kitty tier's frame edits.
    tiles: Tiles,
    /// The Kitty tier's paint layers.
    painter: Painter,
    /// The Zydra menu's phone code: the web app on this host.
    phone: Option<Arc<crate::qr::Code>>,
    status: Status,
    /// Lines the connection reported while connecting.
    notices: Vec<String>,
    /// The question on screen and what was typed so far.
    asking: Option<(Ask, String)>,
    /// The clipboard, notifications, pointer shapes and the local menu.
    local: Local,
    /// The last frame presented: input reads its hits and revisions.
    drawn: Frame,
    /// The last desktop drawn, kept under the notices while no session
    /// holds a scene (reconnecting).
    desktop: Option<Frame>,
    /// The last live frame as the scene drew it, before a card, the bar
    /// or the menu went over it: the desktop kept when the scene goes.
    under: Option<Frame>,
    /// A branch switch or restore the desktop started: its card covers the
    /// reconnect until the restored desktop's first frame.
    switch: Switch,
    /// The connection the last batch came on.
    generation: u64,
    /// The last frame presented came from a scene.
    live: bool,
    /// The client's own state between frames: hover, scrollback, a drag,
    /// toasts.
    ui: Ui,
    passthrough: Option<Passthrough>,
    welcomed: bool,
    quit: bool,
    /// The client's own screens (`side`).
    side: Side,
    /// What the last frame showed (`status_name`, live) and since when:
    /// the sweep moves from then, and a card waits a moment before it
    /// shows, so a quick start never flashes one.
    shown: (&'static str, bool),
    since: std::time::Instant,
    /// The next frame of a screen that moves by itself.
    tick_at: Option<Instant>,
    /// The update nudge, once its thread answered (`update::spawn_nudge`).
    nudge: std_mpsc::Receiver<update::Nudge>,
    update: Option<update::Nudge>,
}

impl App {
    async fn run(&mut self) -> io::Result<()> {
        self.draw()?;
        while !self.quit {
            let flush_at = self.flush_at;
            // The empty workspace's dashes move on the painter's clock.
            let tick_at = self.ui.deadline().into_iter().chain(self.painter.deadline()).min().map(Instant::from_std);
            let in_terminal = self.passthrough.is_some();
            let images_wait = !in_terminal && (self.presenter.pending() || self.behind);
            // Kitty's touch: the loop wakes when it is due. It holds no
            // batch back ([`unseen`]): new pixels draw at once and drop it.
            let redraw_at = self.presenter.redraw_at().filter(|_| !in_terminal).map(Instant::from_std);
            let pty = &mut self.passthrough;
            let side_at = self.tick_at;
            tokio::select! {
                message = self.from_net.recv() => {
                    let Some(message) = message else { break };
                    self.quiet = true;
                    self.net_message(message)?;
                    while let Ok(message) = self.from_net.try_recv() {
                        self.net_message(message)?;
                    }
                }
                chunk = self.stdin.recv() => {
                    let Some(bytes) = chunk else { break };
                    self.stdin(bytes).await?;
                }
                Some(()) = self.resized.recv() => self.resize().await?,
                Some(code) = self.signals.recv() => self.signaled(code),
                () = tokio::time::sleep_until(flush_at.unwrap_or_else(Instant::now)), if flush_at.is_some() => {
                    self.flush_at = None;
                    let mut events = Vec::new();
                    self.parser.flush(&mut events);
                    self.events(events);
                }
                () = tokio::time::sleep_until(tick_at.unwrap_or_else(Instant::now)), if tick_at.is_some() => {
                    let now = Instant::now().into_std();
                    let ui = &mut self.ui;
                    // Predictions the desktop left unanswered expire.
                    self.net.with_session(|session| ui.settle(session.mirror(), now));
                    let sends = self.ui.tick(now);
                    self.send_all(sends);
                }
                () = tokio::time::sleep_until(side_at.unwrap_or_else(Instant::now)), if side_at.is_some() => self.tick_at = None,
                () = tokio::time::sleep_until(redraw_at.unwrap_or_else(Instant::now)), if redraw_at.is_some() => {}
                output = async { pty.as_mut().expect("a terminal session").output.recv().await }, if in_terminal => {
                    self.terminal_output(output).await?;
                }
                // A frame held back for the terminal, or a picture the
                // encoder finished: the next frame goes at once.
                () = crate::writer::WAKE.notified(), if images_wait => {}
                // Images that waited for room go in the next frame.
                () = tokio::time::sleep(std::time::Duration::from_millis(16)), if images_wait => {}
            }
            if self.quit {
                break;
            }
            self.draw()?;
        }
        Ok(())
    }

    /// The input parser for the terminal as probed, its modes set, fed
    /// what came during the probe.
    fn configure_input(&mut self, leftover: Vec<u8>) -> io::Result<()> {
        let modes = Modes::desktop(&self.capabilities);
        self.terminal.enable(modes, &mut io::stdout())?;
        self.parser = Parser::new();
        // The Kitty presenter's fences come back as graphics replies.
        crate::term::input::on_graphics_reply(kitty::fence_reply);
        self.parser.set_kitty_flags(modes.kitty_keyboard.unwrap_or(0));
        self.parser.set_pixel_mouse(if modes.pixel_mouse { self.capabilities.cell_pixels } else { None });
        self.parser.set_option_chords(self.capabilities.option_characters());
        self.presenter = presenter(self.tier, &self.capabilities, &self.tiles);
        let mut events = Vec::new();
        self.parser.feed(&leftover, &mut events);
        self.flush_at = self.parser.timeout().map(|wait| Instant::now() + wait);
        // Keys typed during the probe wait for the desktop.
        drop(events);
        Ok(())
    }

    fn net_message(&mut self, message: FromNet) -> io::Result<()> {
        match message {
            FromNet::Update(update) => {
                if let Update::Batch { events, .. } = &update {
                    self.quiet &= unseen(events, self.presenter.pending());
                } else {
                    self.quiet = false;
                }
                self.update(update)?;
            }
            FromNet::Ask(ask) => {
                self.quiet = false;
                if let Some((earlier, _)) = self.asking.replace((ask, String::new()))
                    && let Reply::Net(reply) = earlier.reply
                {
                    let _ = reply.send(None);
                }
            }
            FromNet::Notice(line) => {
                self.quiet = false;
                self.notices.push(line);
                let excess = self.notices.len().saturating_sub(4);
                self.notices.drain(..excess);
            }
        }
        Ok(())
    }

    fn update(&mut self, update: Update) -> io::Result<()> {
        session::log(format_args!("update {update:?}"));
        let ended = |card: Card, terminal: bool, reconnect: bool| {
            let leave = sentence(&card.title);
            Status::Ended(Ended { terminal, reconnect, ..Ended::new(card, leave) })
        };
        // The cloud's refusals offer the local desktop too, before quit.
        let offer = crate::cli::LOCAL_BUILT && self.desk == Desk::Cloud;
        let quit = || Hint::new(&["q"], "quit");
        self.status = match update {
            Update::Connecting => {
                self.welcomed = false;
                self.local.new_session();
                Status::Connecting
            }
            Update::Batch { events, generation } => {
                self.local.batch(&events);
                self.generation = generation;
                let now = std::time::Instant::now();
                if let Some(welcome) = &events.welcome {
                    session::log(format_args!("welcome: granted {:?}", welcome.capabilities));
                    self.ui.welcome(welcome);
                    self.surfaces.clear(&mut self.images);
                    self.reported.clear();
                    self.tiles.clear();
                }
                if let Some(composed) = self.surfaces.apply(&events.tiles, &mut self.images) {
                    session::log(composed);
                }
                self.tiles.commits(&events.tiles, &mut self.images);
                let (ui, surfaces, tiles, images, switch) = (&mut self.ui, &mut self.surfaces, &self.tiles, &mut self.images, &mut self.switch);
                self.net.with_session(|session| {
                    let mirror = session.mirror();
                    ui.batch(&events, mirror, now);
                    if events.scene.is_some() {
                        surfaces.retain(images, |window| mirror.tile(window).is_some());
                        tiles.retain(|window| mirror.tile(window).is_some());
                        switch.scene(generation, SwitchSigns::read(mirror), now);
                    }
                });
                if let Some(phase) = &events.switch {
                    self.switch.phase(phase.clone(), generation, now);
                }
                if events.welcome.is_some() {
                    session::log("welcome");
                    self.welcomed = true;
                    self.send_colors();
                    self.notices.clear();
                    Status::Desktop
                } else {
                    return Ok(());
                }
            }
            // No key opened a desktop: the demo, `zydra login`, the local
            // desktop, or quit. Nothing opened by itself.
            Update::Refused { hint, .. } => Status::Ended(first_run("No cloud desktop for this key", vec![(hint.as_str().to_owned(), Tone::Body)], false, offer)),
            Update::NoKey => Status::Ended(first_run(
                "No SSH key to sign in with",
                vec![
                    ("zydra signs in to the cloud with an SSH key and found none here.".into(), Tone::Body),
                    ("Pass --identity FILE for a key kept elsewhere.".into(), Tone::Muted),
                ],
                true,
                offer,
            )),
            Update::CodeUser => ended(
                card("A code opens a terminal session", vec![("Share and key codes open a terminal session, not the desktop.".into(), Tone::Body)], vec![Hint::new(&[ENTER], "open it"), quit()]),
                true,
                false,
            ),
            Update::Retrying { after, reason, cause } => Status::Ended(self.reconnecting(after, reason.as_str(), cause)),
            Update::Stopped { code, reason } if code == Some(close::UNAUTHORIZED) => {
                self.switch.clear();
                ended(card("The desktop closed this session", vec![(reason.as_str().to_owned(), Tone::Body)], vec![Hint::new(&[ENTER], "terminal session"), quit()]), true, false)
            }
            // The person left from the desktop's menu (Exit, Update and
            // shut down), or the local desktop said goodbye (detached,
            // attached elsewhere, its last window closed): the client ends,
            // as it came.
            Update::Stopped { code: Some(code @ (close::LEFT | close::SHUTTING_DOWN)), reason } => {
                self.farewell = Some(match code {
                    _ if self.desk != Desk::Cloud => goodbye(reason.as_str(), &self.keeps()),
                    close::LEFT => format!("You left your desktop. It keeps running; {} opens it again.", self.again()),
                    _ => format!("Your desktop updates its tools, then shuts down. {} starts it again.", self.again()),
                });
                self.quit = true;
                return Ok(());
            }
            Update::Stopped { reason, .. } => {
                self.switch.clear();
                let card = card("Disconnected", vec![(sentence(reason.as_str()), Tone::Body)], vec![Hint::new(&["r"], "reconnect"), quit()]);
                Status::Ended(Ended { reconnect: true, ..Ended::new(card, format!("Disconnected. {}", self.keeps())) })
            }
            Update::Failed { message } => {
                self.switch.clear();
                let title = match self.desk {
                    Desk::Local => "Could not open the local desktop".to_owned(),
                    Desk::Own => format!("Could not open the desktop on {}", self.host),
                    Desk::Cloud => "Could not connect".to_owned(),
                };
                ended(card(&title, vec![(message.as_str().to_owned(), Tone::Body)], vec![Hint::new(&["r"], "try again"), quit()]), false, true)
            }
            Update::Passthrough(passthrough) => {
                self.clear_images()?;
                let mut out = Vec::new();
                self.local.leave(&mut out);
                io::stdout().lock().write_all(&out)?;
                self.terminal.passthrough()?;
                self.presenter.invalidate();
                self.passthrough = Some(passthrough);
                Status::Passthrough
            }
        };
        Ok(())
    }

    async fn stdin(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        if let Some(passthrough) = &self.passthrough {
            // Raw, as `ssh` sends it; a closed session ends on its output.
            let _ = passthrough.stdin.send(bytes).await;
            return Ok(());
        }
        session::log(format_args!("input {} bytes", bytes.len()));
        let mut events = Vec::new();
        self.parser.feed(&bytes, &mut events);
        self.flush_at = self.parser.timeout().map(|wait| Instant::now() + wait);
        self.events(events);
        Ok(())
    }

    fn events(&mut self, events: Vec<Event>) {
        for event in events {
            if self.quit {
                return;
            }
            self.event(event);
        }
    }

    fn event(&mut self, event: Event) {
        if let Event::Focus(focused) = event {
            self.local.focus(focused);
        }
        if let Some((ask, typed)) = &mut self.asking {
            let answer = match (&event, &ask.question) {
                (Event::Key(key), _) if key.action == zydra_proto::input::KeyAction::Release => return,
                (Event::Key(key), Question::Choose(_, keys)) => {
                    let pressed = if key.key == "Enter" { "\r" } else { key.key.as_str() };
                    match pressed.chars().next() {
                        Some(char) if pressed.chars().count() == 1 && keys.contains(char) && key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 => {
                            Some(Some(char.to_string()))
                        }
                        _ if key.key == "Escape" || is_ctrl_c(key) => Some(None),
                        _ => None,
                    }
                }
                (_, Question::Choose(..)) => None,
                (event, _) => match event {
                    Event::Key(key) if key.key == "Enter" => Some(Some(std::mem::take(typed))),
                    Event::Key(key) if key.key == "Escape" || is_ctrl_c(key) => Some(None),
                    Event::Key(key) if key.key == "Backspace" => {
                        typed.pop();
                        None
                    }
                    Event::Key(key) if key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 && !key.text.is_empty() => {
                        typed.push_str(&key.text);
                        None
                    }
                    Event::Text { text, .. } => {
                        typed.extend(text.chars().filter(|char| !char.is_control()));
                        None
                    }
                    _ => None,
                },
            };
            if let Some(answer) = answer
                && let Some((ask, _)) = self.asking.take()
            {
                match ask.reply {
                    Reply::Net(reply) => {
                        let _ = reply.send(answer);
                    }
                    Reply::KeyCode => self.key_code(answer, &ask.question),
                }
            }
            return;
        }
        if !self.local.menu_open()
            && let Event::Key(key) = &event
            && local::menu::is_menu_key(key)
        {
            let windows = self.net.with_session(|session| local::menu::windows(session.mirror()));
            self.poll_nudge();
            let update = self.update.as_ref().and_then(|nudge| nudge.menu.as_deref()).map(CellText::new);
            self.local.open_menu(MenuContext { plain: self.plain, windows, update }, self.status_name());
            return;
        }
        if self.local.menu_open() {
            if let Some(action) = self.local.menu_input(&event) {
                self.menu_action(action);
            }
            return;
        }
        // The switch's card: q leaves, Esc puts it away while the desktop
        // is still there; nothing else reaches a desktop on its way out.
        if let Some(over_live) = self.switch_card(self.live).map(|(_, over_live)| over_live) {
            if let Event::Key(key) = &event
                && key.action != KeyAction::Release
            {
                match key.key.as_str() {
                    "q" => self.leave(),
                    _ if is_ctrl_c(key) => self.leave(),
                    "Escape" if self.switch.shown(std::time::Instant::now()).is_some_and(Switching::fetching) => self.cancel_fetch(),
                    "Escape" if over_live => self.switch.hide(),
                    _ => {}
                }
            }
            return;
        }
        match &self.status {
            Status::Desktop => self.desktop_input(event),
            Status::Connecting => {
                if let Event::Key(key) = &event
                    && is_ctrl_c(key)
                {
                    self.leave();
                }
            }
            Status::Ended(ended) => {
                let (terminal, reconnect, local, sign_in) = (ended.terminal, ended.reconnect, ended.local, ended.sign_in);
                let Event::Key(key) = &event else { return };
                if key.action == KeyAction::Release {
                    return;
                }
                match key.key.as_str() {
                    "q" => self.leave(),
                    _ if is_ctrl_c(key) => self.leave(),
                    "Enter" if terminal => self.open_terminal(),
                    "r" if reconnect => self.net.command(Command::Reconnect),
                    "l" if local => self.open_local_desktop(),
                    "d" if sign_in => {
                        self.net.command(Command::Demo(self.pty_request()));
                        self.status = Status::Connecting;
                    }
                    "s" if sign_in => self.sign_in(false),
                    _ => {}
                }
            }
            Status::Passthrough => {}
        }
    }

    /// The user (or a signal) ends the client here: the line printed after
    /// says what was left and how to come back.
    fn leave(&mut self) {
        self.farewell = self.leaving();
        self.quit = true;
    }

    /// Esc while the host fetches the point from storage offsite: it stops.
    fn cancel_fetch(&self) {
        if let Err(error) = self.net.send(Message::Control(Control::Switch(SwitchUpdate::Cancel))) {
            session::log(format_args!("switch cancel not sent: {error}"));
        }
    }

    /// What [`Self::leave`] prints for the screen shown now.
    fn leaving(&self) -> Option<String> {
        if self.switch_card(self.live).is_some() {
            return Some(format!("Left while your desktop switches branches. {} opens it when it is back.", self.again()));
        }
        match &self.status {
            Status::Connecting => Some("Stopped before the desktop opened.".into()),
            Status::Desktop => Some(format!("Closed. {}", self.keeps())),
            Status::Ended(ended) => Some(ended.leave.clone()),
            Status::Passthrough => None,
        }
    }

    /// A termination signal: the client ends as when the user quits, and
    /// exits with `code`.
    fn signaled(&mut self, code: u8) {
        session::log(format_args!("signal: exit status {code}"));
        self.signaled = Some(code);
        self.leave();
    }

    /// The command that opens this desktop again.
    fn again(&self) -> String {
        match &self.args.target {
            crate::cli::Target::Local(_) => "zydra".into(),
            crate::cli::Target::Cloud if self.args.host == crate::cli::DEFAULT_HOST => "zydra cloud".into(),
            crate::cli::Target::Cloud => format!("zydra --host {}", self.args.host),
            crate::cli::Target::Ssh(remote) => {
                let port = self.args.port.map_or_else(String::new, |port| format!("-p {port} "));
                let session = if remote.session == crate::cli::DEFAULT_SESSION { String::new() } else { format!(" -s {}", remote.session) };
                format!("zydra ssh {port}{}{session}", self.args.destination())
            }
        }
    }

    /// What runs on after the client went: the desktop, or the local
    /// desktop's shells (here or on the other machine).
    fn keeps(&self) -> String {
        match self.desk {
            Desk::Local => "Your shells keep running; zydra brings them back.".into(),
            Desk::Own => format!("Your shells keep running on {}; {} brings them back.", self.args.host, self.again()),
            Desk::Cloud => format!("Your desktop keeps running; {} opens it again.", self.again()),
        }
    }

    /// What the local menu's pick asks for.
    fn menu_action(&mut self, action: MenuAction) {
        match action {
            MenuAction::Detach => {
                self.farewell = Some(if self.desk == Desk::Cloud { format!("Detached. {}", self.keeps()) } else { goodbye("detached", &self.keeps()) });
                self.quit = true;
            }
            MenuAction::Reconnect => self.net.command(Command::Reconnect),
            MenuAction::Classic => self.open_terminal(),
            MenuAction::Plain(plain) => self.plain = plain,
            MenuAction::Focus(window) => self.send(0, InputEvent::Focus { window }),
        }
    }

    /// The local desktop instead of the cloud one that refused (NoKey,
    /// Refused): a new network thread on the local transport.
    fn open_local_desktop(&mut self) {
        let args = self.args.local();
        match spawn_net(&args, self.screen, self.capabilities.colors.as_ref(), &self.to_ui, false) {
            Ok(net) => std::mem::replace(&mut self.net, net).quit(),
            Err(error) => {
                let card = card("Could not open the local desktop", vec![(format!("{error:#}"), Tone::Body)], vec![Hint::new(&["q"], "quit")]);
                self.status = Status::Ended(Ended::new(card, "Could not open the local desktop.".into()));
                return;
            }
        }
        self.args = args;
        self.desk = Desk::Local;
        local::menu::set_desk(Desk::Local);
        LOCAL_LABEL.clone_into(&mut self.host);
        self.phone = None;
        self.welcomed = false;
        self.status = Status::Connecting;
    }

    /// A terminal session, as `ssh zydra.sh` opens it.
    fn open_terminal(&mut self) {
        self.net.command(Command::Passthrough(self.pty_request()));
        self.status = Status::Connecting;
    }

    /// A terminal session's PTY: this terminal's `TERM` and size.
    fn pty_request(&self) -> PtyRequest {
        let term = self.env.term.clone().unwrap_or_else(|| "xterm-256color".into());
        PtyRequest { term, size: pty_size(self.screen), sign: None }
    }

    /// `zydra login` (or `s` on the first-run card): the web app in the
    /// browser, then the key code it shows, asked here (`again` after an
    /// answer that held none).
    fn sign_in(&mut self, again: bool) {
        let page = login::sign_in_page(&self.host);
        let opened = !again && login::open_browser(&page);
        let question = Question::KeyCode { page, opened, again };
        self.asking = Some((Ask { question, reply: Reply::KeyCode }, String::new()));
    }

    /// The answer to the key code question: a key code opens the terminal
    /// session where the host asks to add the key; Esc goes back to the
    /// first-run prompt.
    fn key_code(&mut self, answer: Option<String>, question: &Question) {
        let Some(answer) = answer else {
            self.status = Status::Ended(first_run("No key code given", Vec::new(), true, crate::cli::LOCAL_BUILT && self.desk == Desk::Cloud));
            return;
        };
        match login::key_code(&answer) {
            Some(code) => {
                self.net.command(Command::Login { code, pty: self.pty_request() });
                self.status = Status::Connecting;
            }
            None => {
                let Question::KeyCode { page, opened, .. } = question else { return };
                let question = Question::KeyCode { page: page.clone(), opened: *opened, again: true };
                self.asking = Some((Ask { question, reply: Reply::KeyCode }, String::new()));
            }
        }
    }

    /// Takes the nudge once its thread answered.
    fn poll_nudge(&mut self) {
        if self.update.is_none()
            && let Ok(nudge) = self.nudge.try_recv()
        {
            self.update = Some(nudge);
        }
    }

    /// The app's state in a word or two, for the diagnostics.
    fn status_name(&self) -> &'static str {
        match self.status {
            Status::Connecting => "connecting",
            Status::Desktop => "desktop",
            Status::Ended(_) => "ended",
            Status::Passthrough => "terminal session",
        }
    }

    /// Input for the desktop: the renderer's state takes what it answers
    /// locally (hover, scrollback, a drag, the chrome), the rest goes
    /// stamped with what the last frame drew.
    fn desktop_input(&mut self, event: Event) {
        let now = std::time::Instant::now();
        let (ui, drawn) = (&mut self.ui, &self.drawn);
        let sends = self.net.with_session(|session| ui.event(event, drawn, session.mirror(), now));
        self.send_all(sends);
    }

    /// The terminal's colours, to a server that granted `TERMINAL_COLORS`
    /// (the local desktop); the session sends nothing elsewhere.
    fn send_colors(&self) {
        let Some(colors) = self.capabilities.colors else { return };
        let colors = TerminalColors { foreground: colors.foreground, background: colors.canvas, palette: colors.palette };
        match self.net.send(Message::Control(Control::TerminalColors(colors))) {
            Ok(()) | Err(SendError::NotSent) => {}
            Err(error) => session::log(format_args!("terminal colours not sent: {error}")),
        }
    }

    fn send_all(&self, sends: Vec<(u64, InputEvent)>) {
        for (pane, event) in sends {
            self.send(pane, event);
        }
    }

    fn send(&self, pane: u64, event: InputEvent) {
        if !self.welcomed {
            return;
        }
        let message = Message::Input(Input { scene: self.drawn.drawn.scene, pane, event });
        session::log("sent input");
        if let Err(error) = self.net.send(message) {
            session::log(format_args!("input not sent: {error}"));
        }
    }

    async fn resize(&mut self) -> io::Result<()> {
        let screen = raw::screen(self.capabilities.cell_pixels)?;
        if screen == self.screen {
            return Ok(());
        }
        self.screen = screen;
        self.presenter.invalidate();
        if let Some(passthrough) = &self.passthrough {
            let _ = passthrough.resize.send(pty_size(screen)).await;
            return Ok(());
        }
        // The network thread tells the server (now, or at the Welcome).
        self.net.command(Command::Viewer(screen));
        Ok(())
    }

    async fn terminal_output(&mut self, output: Option<PtyOutput>) -> io::Result<()> {
        let status = match output {
            Some(PtyOutput::Data(bytes)) => {
                let mut out = io::stdout().lock();
                out.write_all(&bytes)?;
                return out.flush();
            }
            Some(PtyOutput::Ended { status }) => status,
            None => None,
        };
        self.passthrough = None;
        session::log(format_args!("terminal session ended, status {status:?}"));
        self.terminal.enter_alternate(&mut io::stdout())?;
        let (capabilities, _probe, leftover) = probe::run(&mut io::stdout(), &mut self.stdin, self.env.clone(), kitty::ShmProbe::new().name()).await?;
        self.capabilities = capabilities;
        self.screen = raw::screen(capabilities.cell_pixels)?;
        self.configure_input(leftover)?;
        self.local.configure(&capabilities);
        self.net.command(Command::Viewer(self.screen));
        let lines = match status {
            Some(status) => vec![(format!("Exit status {status}."), Tone::Muted)],
            None => Vec::new(),
        };
        let card = card("Terminal session ended", lines, vec![Hint::new(&[ENTER], "another"), Hint::new(&["r"], "desktop"), Hint::new(&["q"], "quit")]);
        self.status = Status::Ended(Ended { terminal: true, reconnect: true, ..Ended::new(card, "Terminal session ended.".into()) });
        Ok(())
    }

    /// What the bar calls where this client goes: the local desktop's
    /// name, or the host (`HOST:NAME` for `zydra ssh -s NAME`).
    fn place(&self) -> String {
        match &self.args.target {
            crate::cli::Target::Local(name) => name.clone(),
            crate::cli::Target::Cloud => self.args.host.clone(),
            crate::cli::Target::Ssh(remote) if remote.session == crate::cli::DEFAULT_SESSION => self.args.host.clone(),
            crate::cli::Target::Ssh(remote) => format!("{}:{}", self.args.host, remote.session),
        }
    }

    /// The client's own screen over (or instead of) the desktop: its card,
    /// if one shows now, and its bar; `None` while the desktop shows.
    /// `live`: the session holds a scene. `waited`: how long this has
    /// shown; a card for a wait comes after [`CARD_DELAY`], so a quick
    /// start shows the bar alone.
    fn screen(&self, live: bool, waited: std::time::Duration) -> Option<(Option<Card>, Bar)> {
        let sweep = Some(((waited.as_millis() / SWEEP_STEP.as_millis()) % u128::from(zydra_desktop_paint::cells::PROGRESS_PHASES)) as u8);
        let bar = |phase: &str, sweep: Option<u8>, hints: Vec<Hint>| Bar { place: self.place(), phase: Some(phase.to_owned()), sweep, percent: None, hints };
        let quit = || vec![Hint::new(&["ctrl", "c"], "quit")];
        if let Some((ask, typed)) = &self.asking {
            let card = match &ask.question {
                Question::Passphrase(key) => Card {
                    title: "Unlock your SSH key".into(),
                    lines: vec![(format!("{} has a passphrase.", home_relative(key)), Tone::Body)],
                    field: Some("\u{2022}".repeat(typed.chars().count())),
                    hints: vec![Hint::new(&[ENTER], "unlock"), Hint::new(&["esc"], "skip this key")],
                    ..Card::default()
                },
                Question::Confirm(question) => Card {
                    title: "Trust this host?".into(),
                    lines: question.lines().map(|line| (line.trim_end().to_owned(), Tone::Body)).collect(),
                    field: Some(typed.clone()),
                    hints: vec![Hint::new(&[ENTER], "answer"), Hint::new(&["esc"], "cancel")],
                    ..Card::default()
                },
                Question::Choose(question, _) => {
                    let (lines, hints) = choices(question);
                    Card { title: "Choose how to go on".into(), lines, hints, ..Card::default() }
                }
                Question::KeyCode { page, opened, again } => {
                    let mut lines = Vec::new();
                    if *again {
                        lines.push(("That holds no key code.".to_owned(), Tone::Body));
                    }
                    let open = if *opened { "In the page your browser opened" } else { "Open" };
                    lines.push((format!("{open} {page}, sign in, open Account and pick Add an SSH key. Paste the key code it shows here."), Tone::Body));
                    Card {
                        title: "Sign in with an account made on the web".into(),
                        lines,
                        field: Some(typed.clone()),
                        hints: vec![Hint::new(&[ENTER], "add this computer's key"), Hint::new(&["esc"], "back")],
                        ..Card::default()
                    }
                }
            };
            return Some((Some(card), bar("Waiting for you", None, Vec::new())));
        }
        let late = waited >= CARD_DELAY;
        if let Some((switching, over_live)) = self.switch_card(live) {
            let bar = Bar { percent: switching.percent(), ..bar(switching.word(), sweep.filter(|_| !switching.failed()), Vec::new()) };
            return Some((Some(switching.card(over_live, self.ui.desktop_zone())), bar));
        }
        match &self.status {
            Status::Connecting => {
                let (title, phase, line) = match self.desk {
                    Desk::Local => ("Starting your desktop", "Starting", "Your windows open in a moment.".to_owned()),
                    Desk::Own => ("Connecting", "Connecting", format!("Opening your desktop on {} over ssh.", self.args.host)),
                    Desk::Cloud => ("Connecting", "Connecting", format!("Signing in to {} with your SSH key.", self.args.host)),
                };
                let mut lines = vec![(line, Tone::Body)];
                lines.extend(self.notices.iter().map(|notice| (notice.clone(), Tone::Muted)));
                let card = (late || !self.notices.is_empty()).then(|| Card { title: title.into(), lines, ..Card::default() });
                Some((card, bar(phase, sweep, quit())))
            }
            Status::Desktop if !live => {
                let card = late.then(|| card("Opening your desktop", vec![("Drawing your windows.".into(), Tone::Body)], Vec::new()));
                Some((card, bar("Opening", sweep, Vec::new())))
            }
            Status::Desktop | Status::Passthrough => None,
            Status::Ended(ended) => Some((Some(ended.card.clone()), bar(ended.phase, sweep.filter(|_| ended.busy), Vec::new()))),
        }
    }

    /// The switch's card while it covers the screen, and whether the
    /// desktop it covers is still connected. It covers the reconnect (and
    /// a desktop still drawing its first frame) and, for a while, the
    /// desktop that started it; any other ending shows its own card.
    fn switch_card(&self, live: bool) -> Option<(&Switching, bool)> {
        let switching = self.switch.shown(std::time::Instant::now())?;
        let over_live = live && matches!(self.status, Status::Desktop);
        let covers = match &self.status {
            Status::Connecting => true,
            Status::Ended(ended) => ended.busy,
            Status::Desktop => !live || switching.over_live(self.generation, std::time::Instant::now()),
            Status::Passthrough => false,
        };
        covers.then_some((switching, over_live))
    }

    /// The card for a connection the client retries.
    fn reconnecting(&self, after: std::time::Duration, reason: &str, cause: Cause) -> Ended {
        let wait = (format!("Trying again in {} s.", after.as_secs().max(1)), Tone::Muted);
        let keys = vec![Hint::new(&["r"], "reconnect now"), Hint::new(&["q"], "quit")];
        let (title, phase, lines, leave) = match cause {
            // The desktop the menu restarted: the next connection waits for it.
            Cause::Closed(close::RESTARTING) => (
                "Restarting your desktop",
                "Restarting",
                vec![("Your files are kept. The desktop comes back here once it has started.".to_owned(), Tone::Body)],
                format!("Left while your desktop restarts. {} opens it when it is back.", self.again()),
            ),
            Cause::Lost if self.desk == Desk::Local => ("Reconnecting", "Reconnecting", vec![("The connection to the local desktop dropped.".to_owned(), Tone::Body), wait], format!("Connection lost. {}", self.keeps())),
            Cause::Lost => (
                "Reconnecting",
                "Reconnecting",
                vec![(format!("The connection to {} dropped. Your desktop keeps running.", self.host), Tone::Body), wait],
                format!("Connection lost. {}", self.keeps()),
            ),
            // The connection's own error goes under the plain words, muted.
            Cause::Unreachable => (
                "Reconnecting",
                "Reconnecting",
                vec![(format!("zydra cannot reach {} right now.", self.host), Tone::Body), (sentence(reason), Tone::Muted), wait],
                format!("Could not reach {}. {}", self.host, self.keeps()),
            ),
            Cause::Closed(_) => ("Reconnecting", "Reconnecting", vec![(sentence(reason), Tone::Body), wait], format!("Not connected. {}", self.keeps())),
        };
        let keys = if cause == Cause::Closed(close::RESTARTING) { keys[1..].to_vec() } else { keys };
        Ended { phase, busy: true, reconnect: true, ..Ended::new(card(title, lines, keys), leave) }
    }

    fn draw(&mut self) -> io::Result<()> {
        if self.passthrough.is_some() {
            return Ok(());
        }
        if std::mem::take(&mut self.quiet) {
            return Ok(());
        }
        // The terminal is behind: the next frame waits for it, so frames do
        // not pile up between the UI and the terminal.
        self.behind = self.writer.queued() >= MAX_QUEUED;
        if self.behind {
            return Ok(());
        }
        let screen = self.screen;
        let plain = self.plain;
        let now = std::time::Instant::now();
        let (ui, local) = (&self.ui, &mut self.local);
        let painted = self.tier == GraphicsTier::Kitty && !plain;
        let (painter, images, phone) = (&mut self.painter, &mut self.images, self.phone.as_ref());
        let mut rendered = now;
        let frame = self.net.with_session(|session| {
            let mirror = session.mirror();
            if let Some(scene) = mirror.scene() {
                local.scene(&scene.notifications);
            }
            let mut frame = render::render(&View { screen, mirror, plain, painted, ui, phone });
            rendered = std::time::Instant::now();
            if painted && let Some(frame) = &mut frame {
                painter.paint(frame, mirror, ui.slides(), moving(ui, mirror), ui.pointer(), ui.gap_drag(), images);
            }
            frame
        });
        let painted_at = std::time::Instant::now();
        if let Some(error) = self.painter.take_error() {
            session::log(format_args!("paint: {error}"));
        }
        let live = frame.is_some();
        let mut frame = match frame {
            Some(frame) => {
                self.desktop = None;
                frame
            }
            None => {
                // No scene in this session (yet): the last desktop, if the
                // screen kept its size, under the notice. It hits nothing.
                // The one kept is as the scene drew it, without the cards
                // drawn over it.
                if self.live {
                    let drawn = std::mem::replace(&mut self.drawn, render::blank(screen));
                    self.desktop = Some(self.under.take().unwrap_or(drawn));
                }
                match &self.desktop {
                    Some(desktop) if desktop.screen == screen => {
                        Frame { cursor: None, hits: HitMap::default(), drawn: Revisions::default(), ..desktop.clone() }
                    }
                    _ => render::blank(screen),
                }
            }
        };
        // The restored desktop's first frame ends the switch's card.
        if live && matches!(self.status, Status::Desktop) {
            self.switch.live(self.generation);
        }
        self.live = live;
        // The switch's card stays one screen from the confirm to the
        // restored desktop: its sweep runs on through the reconnect.
        let switching = self.switch_card(live).is_some();
        let shown = if switching { ("switching", false) } else { (self.status_name(), live) };
        if shown != self.shown {
            self.shown = shown;
            self.since = now;
        }
        let look = Look::new(self.capabilities.colors, painted);
        let waited = now.duration_since(self.since);
        self.tick_at = None;
        let overlay = self.screen(live, waited);
        if live {
            self.under = (!painted && (overlay.is_some() || self.local.menu_open())).then(|| frame.clone());
        }
        if let Some((card, bar)) = overlay {
            // The text tiers keep the desktop under the card, dimmed: the
            // session's own while it still holds a scene, else the one
            // kept. Kitty draws the card on the canvas, as the host does
            // there: a kept desktop's pictures are gone from the terminal
            // (or sit at z -1 over the card, placed by placeholders).
            if !painted && (live || self.desktop.as_ref().is_some_and(|desktop| desktop.screen == screen)) {
                self.side.frozen(&mut frame, &look, &mut self.images);
            } else {
                self.side.canvas(&mut frame, &look);
            }
            self.side.bar(&mut frame, &look, &bar, &mut self.images);
            if let Some(card) = &card {
                self.side.card(&mut frame, &look, card, &mut self.images);
            }
            // The sweep's next step, or the moment a card for a wait is
            // due, whichever comes first.
            let step = bar.sweep.map(|_| SWEEP_STEP - std::time::Duration::from_millis((waited.as_millis() % SWEEP_STEP.as_millis()) as u64));
            let card_due = (card.is_none() && waited < CARD_DELAY).then(|| CARD_DELAY - waited);
            self.tick_at = step.into_iter().chain(card_due).min().map(|wait| Instant::now() + wait);
        }
        self.local.draw_menu(&mut frame, &mut self.side, &look, &mut self.images);
        self.side.finish(&mut self.images);
        for (bytes, took) in self.writer.wrote() {
            self.presenter.wrote(bytes, took);
        }
        let mut out = Vec::new();
        self.presenter.present(&frame, &mut self.images, &mut out);
        self.local.after_present(&frame, &mut out);
        for (window, commit) in self.presenter.shown(&frame) {
            if self.reported.insert(window, commit) != Some(commit) {
                let _ = self.net.send(Message::Control(Control::TileShown(TileShown { window, commit })));
            }
        }
        let presented = std::time::Instant::now();
        self.drawn = frame;
        if live && self.welcomed {
            let ui = &mut self.ui;
            let requests = self.net.with_session(|session| ui.requests(session.mirror(), now));
            self.send_all(requests);
        }
        let bytes = out.len();
        if !out.is_empty() {
            self.writer.send(out)?;
        }
        let ms = |duration: std::time::Duration| duration.as_secs_f64() * 1000.0;
        let drawn = self.painter.take_drawn();
        session::log(format_args!(
            "draw render {:.2} paint {:.2} present {:.2} ms, {bytes} bytes; {} new pictures, {:.2} Mpx in {:.2} ms",
            ms(rendered - now),
            ms(painted_at - rendered),
            ms(presented - painted_at),
            drawn.pictures,
            drawn.pixels as f64 / 1e6,
            ms(drawn.time)
        ));
        Ok(())
    }

    /// Takes the presenter's images off the terminal, before a terminal
    /// session or the end.
    fn clear_images(&mut self) -> io::Result<()> {
        let mut out = Vec::new();
        self.presenter.clear(&mut out);
        self.presenter.invalidate();
        // Whatever follows writes to the terminal itself.
        self.writer.send(out)?;
        self.writer.drain();
        Ok(())
    }
}

/// Whether a batch leaves the screen as drawn: it carries nothing but
/// pixel windows' finished commits, and none (damage still arriving) or
/// ones that cannot go to the terminal yet (`pixels_wait`, the Kitty
/// presenter's fence): the frame its wait ends draws them. In a Firefox
/// capture scroll 84% of the client's 1238 draws a second wrote nothing.
fn unseen(events: &zydra_proto::client::Events, pixels_wait: bool) -> bool {
    let zydra_proto::client::Events { welcome, scene, tile_sizes, panes, history, tiles, pongs, clipboard, confirms, recipes, work, ack, switch, resyncs, close, error } = events;
    let pixels_only = welcome.is_none()
        && scene.is_none()
        && tile_sizes.is_empty()
        && panes.is_empty()
        && history.is_empty()
        && pongs.is_empty()
        && clipboard.is_empty()
        && confirms.is_empty()
        && recipes.is_empty()
        && work.is_empty()
        && ack.is_none()
        && switch.is_none()
        && resyncs.is_empty()
        && close.is_none()
        && error.is_none();
    pixels_only && (tiles.is_empty() || pixels_wait)
}

/// The Cosmoja window the user drags, where the renderer shows it.
fn moving(ui: &Ui, mirror: &zydra_proto::mirror::Mirror) -> Option<Moving> {
    let preview = ui.drag_preview()?;
    let work = mirror.cosmoja()?.layout.work_area;
    let frame = zydra_proto::cosmoja::window_frame(preview.geometry, zydra_proto::cosmoja::WindowState::NORMAL, work);
    Some(Moving { window: preview.window, frame, snap: preview.snap })
}

/// The presenter for `tier`: Kitty graphics with the paint layers; Sixel
/// and iTerm2 compose a local canvas; the text tier draws pictures as half
/// blocks.
fn presenter(tier: GraphicsTier, capabilities: &Capabilities, tiles: &Tiles) -> Box<dyn Presenter> {
    let (truecolor, sync) = (capabilities.truecolor, capabilities.sync_updates);
    match tier {
        GraphicsTier::Kitty => {
            let options = kitty::Options {
                placeholders: capabilities.profile.placeholders,
                sync,
                edits: capabilities.identity.terminal == Program::Kitty,
                background: true,
                tiles: true,
                // On unless `ZYDRA_KITTY_SHM=0` (`kitty::ShmProbe`).
                shm: capabilities.shm,
            };
            Box::new(KittyPresenter::new(options, Some(tiles.clone())))
        }
        GraphicsTier::Sixel => Box::new(CanvasPresenter::new(Format::Sixel, truecolor, sync)),
        GraphicsTier::Iterm => Box::new(CanvasPresenter::new(Format::Iterm, truecolor, sync)),
        GraphicsTier::Text => Box::new(HalfBlockPresenter::new(truecolor, sync)),
    }
}

fn is_ctrl_c(key: &Key) -> bool {
    key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == mods::CTRL && (key.code == "KeyC" || key.key.eq_ignore_ascii_case("c"))
}

/// The first-run card: no key opened a cloud desktop. d starts the demo, s
/// signs in (`zydra login`), l opens the local desktop where this build has
/// one (`local`), r tries again when there was no key at all (`again`), q
/// quits. Nothing opens by itself.
fn first_run(title: &str, lines: Vec<(String, Tone)>, again: bool, local: bool) -> Ended {
    let mut hints = vec![Hint::new(&["d"], &format!("{}-minute demo", login::DEMO_MINUTES)), Hint::new(&["s"], "sign in")];
    if local {
        hints.push(Hint::new(&["l"], "local desktop"));
    }
    if again {
        hints.push(Hint::new(&["r"], "try again"));
    }
    hints.push(Hint::new(&["q"], "quit"));
    let leave = sentence(title);
    Ended { reconnect: again, local, sign_in: true, ..Ended::new(card(title, lines, hints), leave) }
}

fn pty_size(screen: Screen) -> PtySize {
    PtySize {
        cols: u32::from(screen.cols),
        rows: u32::from(screen.rows),
        width: u32::from(screen.cols) * u32::from(screen.cell_width),
        height: u32::from(screen.rows) * u32::from(screen.cell_height),
    }
}

/// Enter's key chip, as the host's dialogs draw it.
const ENTER: &str = "\u{21B5}";
/// How long a wait shows the bar alone before its card comes.
const CARD_DELAY: std::time::Duration = std::time::Duration::from_millis(400);
/// One step of the bar's sweep: the host loading screen's pace.
const SWEEP_STEP: std::time::Duration = std::time::Duration::from_millis(500);

fn card(title: &str, lines: Vec<(String, Tone)>, hints: Vec<Hint>) -> Card {
    Card { title: title.to_owned(), lines, hints, ..Card::default() }
}

/// `path` with the home directory written `~`.
fn home_relative(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&format!("{}/", home.trim_end_matches('/'))) => format!("~{}", &path[home.trim_end_matches('/').len()..]),
        _ => path.to_owned(),
    }
}

/// What the line printed on leaving says for the local desktop's reason
/// (`mux::server`'s `Close { LEFT }` reasons); `keeps` says what runs on
/// and which command brings it back.
fn goodbye(reason: &str, keeps: &str) -> String {
    match reason {
        "detached" => format!("Detached. {keeps}"),
        "the desktop quit" => "Quit. Every shell closed.".into(),
        "the last window closed" => "The last window closed, so the desktop stopped.".into(),
        "attached elsewhere" => "Opened in another terminal, so this one let go.".into(),
        other => sentence(other),
    }
}

/// A reason from the other side as a sentence: capitalised, ending in a
/// full stop, without the relay's "; reconnect" advice (the client
/// reconnects by itself and says so).
fn sentence(reason: &str) -> String {
    let reason = reason.split_once("; reconnect").map_or(reason, |(said, _)| said).trim();
    let mut chars = reason.chars();
    let mut text: String = chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default();
    if !text.is_empty() && !text.ends_with(['.', '!', '?', '\u{2026}']) {
        text.push('.');
    }
    text
}

/// How long after the desktop said it switches a connection that ends
/// still means the switch: a point stored offsite takes a minute or two
/// to come down, and a switch can wait for the last save.
const SWITCH_HOLD: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// How long the switch's card covers the desktop that is still
/// connected. A switch the host takes closes it within seconds; past this
/// the desktop shows again, so the word of a refused switch is not hidden.
const SWITCH_OVER_LIVE: std::time::Duration = std::time::Duration::from_secs(20);
/// A timeline dialog names the point for this long after it showed.
const DIALOG_MEMORY: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a failed switch's reason shows (the host overlay's).
const FAILED_SHOWN: std::time::Duration = std::time::Duration::from_secs(3);
/// The desktop's status hints while a branch or a switch it asked for is
/// on its way (the guest's `ui/timeline_desktop.rs`: `BRANCHING_HINT`,
/// `switching_hint`): "Branching…", "Switching to the branch from 01:59…".
const BRANCHING_HINT: &str = "Branching\u{2026}";
const SWITCHING_HINT: &str = "Switching to ";
/// The timeline's confirm dialogs: "Go back to 03:37?", "Branch from
/// 03:37?" (a restore of that point) and "Switch to the branch from
/// 01:59?".
const RESTORE_DIALOGS: [&str; 2] = ["Go back to ", "Branch from "];
const SWITCH_DIALOG: &str = "Switch to ";

/// The switch hint in a status bar's text, if it shows one.
fn switch_hint(text: &str) -> Option<&str> {
    if let Some(at) = text.find(BRANCHING_HINT) {
        return Some(&text[at..at + BRANCHING_HINT.len()]);
    }
    let start = text.find(SWITCHING_HINT)?;
    let end = start + text[start..].find('\u{2026}')? + '\u{2026}'.len_utf8();
    Some(&text[start..end])
}

/// A timeline confirm dialog's title in `text`, if it holds one.
fn timeline_dialog(text: &str) -> Option<&str> {
    RESTORE_DIALOGS.iter().chain([&SWITCH_DIALOG]).find_map(|prefix| {
        let start = text.find(prefix)?;
        let end = start + text[start..].find('?')? + 1;
        Some(&text[start..end])
    })
}

/// "Restoring 03:37…" for a dialog that restores a point ("Go back to
/// 03:37?"); `None` for a switch to a branch.
fn restoring(dialog: &str) -> Option<String> {
    let point = RESTORE_DIALOGS.iter().find_map(|prefix| dialog.strip_prefix(prefix))?.strip_suffix('?')?.trim();
    (!point.is_empty()).then(|| format!("Restoring {point}\u{2026}"))
}

/// What a scene says about a branch switch.
#[derive(Clone, Debug, Default, PartialEq)]
struct SwitchSigns {
    /// The desktop's switch hint, in its status bar (Tiling) or its top
    /// bar (Cosmoja).
    hint: Option<String>,
    /// A timeline confirm dialog on screen: its title.
    dialog: Option<String>,
    /// The dialogs and notices on screen, by panel id.
    notices: Vec<u32>,
}

impl SwitchSigns {
    fn read(mirror: &Mirror) -> Self {
        let Some(scene) = mirror.scene() else { return Self::default() };
        let text = |row: &zydra_proto::Row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>();
        let bars = scene.panels.iter().filter(|panel| panel.kind == PanelKind::STATUS_BAR).flat_map(|panel| &panel.rows).map(text);
        let top = mirror.cosmoja().into_iter().flat_map(|cosmoja| &cosmoja.top_bar.items).filter(|item| item.kind == TopBarKind::TEXT).map(|item| item.text.clone());
        let hint = bars.chain(top).find_map(|text| switch_hint(&text).map(str::to_owned));
        // The dialog's model names it; without one, its rows do.
        let modelled = mirror.models().iter().filter(|model| model.kind == ModelKind::DIALOG).find_map(|model| timeline_dialog(&model.title).map(str::to_owned));
        let dialogs = || scene.panels.iter().filter(|panel| panel.kind == PanelKind::DIALOG);
        let dialog = modelled.or_else(|| dialogs().flat_map(|panel| &panel.rows).find_map(|row| timeline_dialog(&text(row)).map(str::to_owned)));
        let notices = scene.panels.iter().filter(|panel| matches!(panel.kind, PanelKind::DIALOG | PanelKind::NOTICE)).map(|panel| panel.id).collect();
        Self { hint, dialog, notices }
    }
}

/// A branch switch or a restore the desktop started.
#[derive(Clone, Debug, PartialEq)]
struct Switching {
    /// The scene's guess: "Restoring 03:37…", "Switching branches…".
    title: String,
    /// A point restored, not a branch switched to.
    restore: bool,
    /// When it started, or the host's last phase came.
    at: std::time::Instant,
    /// The connection it started on.
    generation: u64,
    /// The dialogs and notices on screen when it started.
    notices: Vec<u32>,
    /// Esc put the card away from the desktop still connected.
    hidden: bool,
    /// The host's word on it (`SWITCH_PHASES`); without one the scene's
    /// guess stands in.
    phase: Option<SwitchPhase>,
}

impl Switching {
    /// The bar's phase.
    fn word(&self) -> &'static str {
        match &self.phase {
            None if self.restore => "Restoring",
            None => "Switching",
            Some(SwitchPhase::Queued | SwitchPhase::Saving) => "Saving",
            Some(SwitchPhase::Fetching { .. }) => "Fetching",
            Some(SwitchPhase::Restoring { .. }) => "Restoring",
            Some(SwitchPhase::Reconnecting | SwitchPhase::Done) => "Reconnecting",
            Some(SwitchPhase::Restarting { .. } | SwitchPhase::Restarted) => "Restarting",
            Some(SwitchPhase::Upgrading { .. }) => "Upgrading",
            Some(SwitchPhase::Refused | SwitchPhase::Failed { .. }) => "Failed",
        }
    }

    /// How far a fetch or an upgrade is.
    fn percent(&self) -> Option<u8> {
        match self.phase {
            Some(SwitchPhase::Fetching { percent } | SwitchPhase::Upgrading { percent }) => Some(percent),
            _ => None,
        }
    }

    fn failed(&self) -> bool {
        matches!(self.phase, Some(SwitchPhase::Failed { .. }))
    }

    fn fetching(&self) -> bool {
        matches!(self.phase, Some(SwitchPhase::Fetching { .. }))
    }

    /// The card covers the desktop that started the switch, on its own
    /// connection: while the host reports phases, or for the scene's guess
    /// until [`SWITCH_OVER_LIVE`]; Esc puts it away.
    fn over_live(&self, generation: u64, now: std::time::Instant) -> bool {
        generation == self.generation && !self.hidden && (self.phase.is_some() || now.duration_since(self.at) < SWITCH_OVER_LIVE)
    }

    /// The card, in the host overlay's words when the host reports phases
    /// (`ssh/transport/switch_overlay.rs`). `zone`: the desktop's offset
    /// from UTC in seconds, for a restored point's clock.
    fn card(&self, over_live: bool, zone: Option<i64>) -> Card {
        let (title, line) = match &self.phase {
            None => {
                let what = if self.restore { "point" } else { "branch" };
                (self.title.clone(), format!("The desktop restarts on the {what} you picked. This takes a few seconds; a point stored offsite takes a minute or two."))
            }
            Some(SwitchPhase::Queued) => ("Saving this branch\u{2026}".into(), "Waiting for the last save to finish.".into()),
            Some(SwitchPhase::Saving) => ("Saving this branch\u{2026}".into(), "The branch you leave keeps its state.".into()),
            Some(SwitchPhase::Fetching { .. }) => ("Stored offsite, fetching\u{2026}".into(), "About a minute or two. Esc cancels.".into()),
            Some(SwitchPhase::Restoring { at }) => {
                let title = match zone {
                    Some(zone) => format!("Restoring {}\u{2026}", &crate::render::past::clock_in(*at, zone)[..5]),
                    None => "Restoring your point\u{2026}".into(),
                };
                (title, "Starting the snapshot you chose.".into())
            }
            Some(SwitchPhase::Reconnecting | SwitchPhase::Done | SwitchPhase::Restarted) => {
                let title = if matches!(self.phase, Some(SwitchPhase::Restarted)) { "Restarting your workspace\u{2026}" } else { "Reconnecting\u{2026}" };
                (title.into(), "Your desktop is coming back.".into())
            }
            Some(SwitchPhase::Restarting { notice }) => {
                ("Restarting your workspace\u{2026}".into(), notice.clone().unwrap_or_else(|| "Your files are kept.".into()))
            }
            Some(SwitchPhase::Upgrading { .. }) => ("Upgrading your workspace\u{2026}".into(), "Your desktop is coming back.".into()),
            Some(SwitchPhase::Refused) => ("The branch switch was refused".into(), String::new()),
            Some(SwitchPhase::Failed { reason }) => ("The branch switch failed".into(), sentence(reason)),
        };
        let mut lines = vec![(line, Tone::Body)];
        if let Some(percent) = self.percent() {
            lines.push((format!("{percent} %"), Tone::Muted));
        }
        let mut hints = vec![Hint::new(&["q"], "quit")];
        if self.fetching() {
            hints.insert(0, Hint::new(&["esc"], "cancel"));
        } else if over_live {
            hints.insert(0, Hint::new(&["esc"], "hide"));
        } else if !self.failed() {
            lines.push(("It comes back here by itself.".into(), Tone::Muted));
        }
        card(&title, lines, hints)
    }
}

/// Follows a switch, restart or upgrade of the desktop: the host's phases
/// (`SWITCH_PHASES`) where its relay sends them, else the scene. There the
/// desktop shows its switch hint as it sends the request (and, after a
/// timeline dialog, that dialog named the point), then the connection
/// closes as the desktop goes away, and the restored desktop comes on the
/// next one.
#[derive(Debug, Default)]
struct Switch {
    /// The connection the last scene came on, and whether that scene
    /// showed the hint (`None` before the connection's first scene: a
    /// restored desktop can come back with the hint it was saved with).
    generation: u64,
    hinted: Option<bool>,
    /// The last timeline dialog and when it showed.
    dialog: Option<(String, std::time::Instant)>,
    on: Option<Switching>,
}

impl Switch {
    /// The scene changed on connection `generation`.
    fn scene(&mut self, generation: u64, signs: SwitchSigns, now: std::time::Instant) {
        if generation != self.generation {
            self.generation = generation;
            self.hinted = None;
        }
        if let Some(title) = signs.dialog {
            self.dialog = Some((title, now));
        }
        // Without the host's phases, a dialog or a notice coming up says
        // the switch did not happen (refused, could not save).
        if self.on.as_ref().is_some_and(|on| on.phase.is_none() && on.generation == generation && signs.notices.iter().any(|id| !on.notices.contains(id))) {
            session::log("switch: a dialog or notice came up instead");
            self.on = None;
        }
        if let Some(hint) = &signs.hint
            && self.hinted == Some(false)
            && self.shown(now).is_none()
        {
            let point = self.dialog.take().filter(|(_, seen)| now.duration_since(*seen) <= DIALOG_MEMORY).map(|(title, _)| restoring(&title));
            let restore = matches!(point, Some(Some(_))) || hint == BRANCHING_HINT && point.is_none();
            let title = match point {
                Some(Some(title)) => title,
                _ if restore => "Restoring a saved point\u{2026}".into(),
                _ => "Switching branches\u{2026}".into(),
            };
            session::log(format_args!("switch: {hint:?} on connection {generation}: {title}"));
            self.on = Some(Switching { title, restore, at: now, generation, notices: signs.notices, hidden: false, phase: None });
        }
        self.hinted = Some(signs.hint.is_some());
    }

    /// The host's phase, on connection `generation`. `Refused` takes the
    /// card down; the ending phases only update one that is up.
    fn phase(&mut self, phase: SwitchPhase, generation: u64, now: std::time::Instant) {
        session::log(format_args!("switch phase {phase:?} on connection {generation}"));
        if phase == SwitchPhase::Refused {
            self.on = None;
            return;
        }
        let ending = matches!(phase, SwitchPhase::Reconnecting | SwitchPhase::Done | SwitchPhase::Restarted);
        match &mut self.on {
            Some(on) if now.duration_since(on.at) < SWITCH_HOLD => {
                on.phase = Some(phase);
                on.at = now;
            }
            _ if ending => {}
            _ => {
                let restore = matches!(phase, SwitchPhase::Restoring { .. });
                self.on = Some(Switching { title: String::new(), restore, at: now, generation, notices: Vec::new(), hidden: false, phase: Some(phase) });
            }
        }
    }

    /// A frame of connection `generation` was drawn: a newer one than the
    /// switch's is the restored desktop.
    fn live(&mut self, generation: u64) {
        if self.on.as_ref().is_some_and(|on| generation > on.generation) {
            self.on = None;
        }
    }

    /// The switch, while a connection that ends still means it; a failure
    /// shows why for [`FAILED_SHOWN`].
    fn shown(&self, now: std::time::Instant) -> Option<&Switching> {
        self.on.as_ref().filter(|on| now.duration_since(on.at) < if on.failed() { FAILED_SHOWN } else { SWITCH_HOLD })
    }

    fn hide(&mut self) {
        if let Some(on) = &mut self.on {
            on.hidden = true;
        }
    }

    fn clear(&mut self) {
        self.on = None;
    }
}

/// A choice the connection asks (`Prompt::choose`): its lines, the last
/// one naming the keys (`Enter: attach anyway   q: quit`) as chips.
fn choices(question: &str) -> (Vec<(String, Tone)>, Vec<Hint>) {
    let mut lines: Vec<&str> = question.lines().collect();
    let hints: Option<Vec<Hint>> = lines.last().and_then(|last| {
        last.split("   ")
            .map(|choice| {
                let (key, label) = choice.trim().split_once(": ")?;
                let key = if key == "Enter" { ENTER } else { key };
                (key.chars().count() <= 5).then(|| Hint::new(&[key], label))
            })
            .collect()
    });
    if hints.is_some() {
        lines.pop();
    }
    (lines.into_iter().map(|line| (line.to_owned(), Tone::Body)).collect(), hints.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choices_last_line_becomes_its_key_chips() {
        let (lines, hints) = choices("The local desktop runs zydra 0.0.9; this is zydra 0.1.0.\nEnter: attach anyway   r: restart it (your shells close)   q: quit");
        assert_eq!(lines, [("The local desktop runs zydra 0.0.9; this is zydra 0.1.0.".to_owned(), Tone::Body)]);
        assert_eq!(hints, [Hint::new(&[ENTER], "attach anyway"), Hint::new(&["r"], "restart it (your shells close)"), Hint::new(&["q"], "quit")]);
        let (lines, hints) = choices("Just a question: really?");
        assert_eq!((lines.len(), hints.len()), (1, 0));
    }

    #[test]
    fn the_local_desktops_reasons_read_as_sentences() {
        let keeps = "Your shells keep running; zydra brings them back.";
        assert_eq!(goodbye("detached", keeps), "Detached. Your shells keep running; zydra brings them back.");
        assert_eq!(goodbye("the server stopped", keeps), "The server stopped.");
    }

    /// The relay's reasons read as the card's sentence, without the
    /// "reconnect" advice the client follows by itself.
    #[test]
    fn the_relays_reasons_read_as_sentences_without_their_advice() {
        assert_eq!(sentence("the desktop went away; reconnect"), "The desktop went away.");
        assert_eq!(sentence("the server is restarting; reconnect in a moment"), "The server is restarting.");
        assert_eq!(sentence("You left your desktop. It keeps running."), "You left your desktop. It keeps running.");
        assert_eq!(sentence("Connection lost"), "Connection lost.");
        assert_eq!(sentence("  "), "");
    }

    #[test]
    fn the_switch_hint_is_found_in_a_status_bars_text() {
        assert_eq!(switch_hint(" main \u{258C}  Switching to the branch from 01:59\u{2026}   alt k keys"), Some("Switching to the branch from 01:59\u{2026}"));
        assert_eq!(switch_hint("Branching\u{2026}"), Some("Branching\u{2026}"));
        // An elided hint still ends in the ellipsis.
        assert_eq!(switch_hint("Switching to the bra\u{2026}"), Some("Switching to the bra\u{2026}"));
        assert_eq!(switch_hint("Switching to Tiling"), None);
        assert_eq!(switch_hint("workspace 1/2"), None);
        assert_eq!(timeline_dialog("  Go back to 03:37?  "), Some("Go back to 03:37?"));
        assert_eq!(restoring("Go back to 03:37?").as_deref(), Some("Restoring 03:37\u{2026}"));
        assert_eq!(restoring("Branch from 14:02?").as_deref(), Some("Restoring 14:02\u{2026}"));
        assert_eq!(restoring("Switch to the branch from 01:59?"), None);
    }

    fn signs(hint: Option<&str>, dialog: Option<&str>, notices: &[u32]) -> SwitchSigns {
        SwitchSigns { hint: hint.map(str::to_owned), dialog: dialog.map(str::to_owned), notices: notices.to_vec() }
    }

    /// Go back to 03:37, confirmed: the dialog closes as the hint comes up,
    /// the card names the point, covers the desktop for a while, holds over
    /// the reconnect and ends on the restored desktop's first frame.
    #[test]
    fn a_restore_starts_with_its_hint_names_the_dialogs_point_and_ends_on_the_next_desktop() {
        let start = std::time::Instant::now();
        let mut switch = Switch::default();
        switch.scene(1, signs(None, None, &[]), start);
        switch.scene(1, signs(None, Some("Go back to 03:37?"), &[9]), start);
        assert!(switch.shown(start).is_none(), "a dialog alone starts nothing");
        switch.scene(1, signs(Some(BRANCHING_HINT), None, &[]), start);
        let on = switch.shown(start).expect("the switch");
        assert_eq!((on.title.as_str(), on.restore, on.word()), ("Restoring 03:37\u{2026}", true, "Restoring"));
        assert!(on.over_live(1, start + std::time::Duration::from_secs(5)));
        assert!(!on.over_live(1, start + SWITCH_OVER_LIVE), "the desktop shows again if nothing closes it");
        let card = on.card(true, None);
        assert_eq!(card.title, "Restoring 03:37\u{2026}");
        assert!(card.lines[0].0.starts_with("The desktop restarts on the point you picked."), "{card:?}");
        assert_eq!(card.hints, [Hint::new(&["esc"], "hide"), Hint::new(&["q"], "quit")]);
        assert_eq!(on.card(false, None).hints, [Hint::new(&["q"], "quit")]);
        // Esc hides it from the desktop still there, not from the reconnect.
        switch.hide();
        let on = switch.shown(start).expect("still on");
        assert!(!on.over_live(1, start));
        // The old desktop's frames end nothing; the next connection's do.
        switch.live(1);
        assert!(switch.shown(start).is_some());
        switch.live(2);
        assert!(switch.shown(start).is_none());
    }

    #[test]
    fn a_switch_to_a_branch_says_so_and_holds_ten_minutes() {
        let start = std::time::Instant::now();
        let mut switch = Switch::default();
        switch.scene(3, signs(None, Some("Switch to the branch from 01:59?"), &[4]), start);
        switch.scene(3, signs(Some("Switching to the branch from 01:59\u{2026}"), None, &[]), start);
        let on = switch.shown(start).expect("the switch");
        assert_eq!((on.title.as_str(), on.restore, on.word()), ("Switching branches\u{2026}", false, "Switching"));
        assert!(on.card(false, None).lines[0].0.starts_with("The desktop restarts on the branch you picked."));
        assert!(switch.shown(start + SWITCH_HOLD - std::time::Duration::from_secs(1)).is_some());
        assert!(switch.shown(start + SWITCH_HOLD).is_none(), "a close ten minutes later is not the switch's");
    }

    /// A restored desktop can come back with the hint it was saved with:
    /// in a connection's first scene the hint starts nothing.
    #[test]
    fn a_hint_already_there_when_a_connection_starts_is_a_leftover() {
        let now = std::time::Instant::now();
        let mut switch = Switch::default();
        switch.scene(2, signs(Some(BRANCHING_HINT), None, &[]), now);
        switch.scene(2, signs(Some(BRANCHING_HINT), None, &[]), now);
        assert!(switch.shown(now).is_none());
        // It goes and comes back: that one is new.
        switch.scene(2, signs(None, None, &[]), now);
        switch.scene(2, signs(Some(BRANCHING_HINT), None, &[]), now);
        assert_eq!(switch.shown(now).map(|on| on.title.as_str()), Some("Restoring a saved point\u{2026}"));
    }

    /// A dialog or a notice that comes up after the hint (the switch was
    /// refused, the desktop could not save) ends it; one already up when
    /// it started does not.
    #[test]
    fn a_notice_after_the_hint_means_the_switch_did_not_happen() {
        let now = std::time::Instant::now();
        let mut switch = Switch::default();
        switch.scene(1, signs(None, None, &[5]), now);
        switch.scene(1, signs(Some(BRANCHING_HINT), None, &[5]), now);
        switch.scene(1, signs(None, None, &[5]), now);
        assert!(switch.shown(now).is_some());
        switch.scene(1, signs(None, None, &[5, 6]), now);
        assert!(switch.shown(now).is_none());
    }

    /// The host's phases drive the card with the SSH overlay's words; the
    /// card holds over the reconnect and ends on the next connection's
    /// first frame.
    #[test]
    fn the_hosts_phases_show_the_overlays_words_until_the_restored_desktop() {
        let start = std::time::Instant::now();
        let mut switch = Switch::default();
        // An ending phase alone brings up nothing.
        switch.phase(SwitchPhase::Done, 1, start);
        assert!(switch.shown(start).is_none());
        switch.phase(SwitchPhase::Queued, 1, start);
        let card = |switch: &Switch, over_live: bool, zone: Option<i64>| switch.shown(start).expect("the card").card(over_live, zone);
        assert_eq!(card(&switch, true, None).title, "Saving this branch\u{2026}");
        assert_eq!(card(&switch, true, None).lines[0].0, "Waiting for the last save to finish.");
        switch.phase(SwitchPhase::Fetching { percent: 40 }, 1, start);
        let on = switch.shown(start).unwrap();
        assert_eq!((on.word(), on.percent()), ("Fetching", Some(40)));
        let fetching = on.card(true, None);
        assert_eq!(fetching.title, "Stored offsite, fetching\u{2026}");
        assert_eq!(fetching.hints, [Hint::new(&["esc"], "cancel"), Hint::new(&["q"], "quit")]);
        assert!(fetching.lines.iter().any(|(line, _)| line == "40 %"));
        // The host's phases keep the card over the desktop past the
        // scene's guess's twenty seconds.
        assert!(on.over_live(1, start + SWITCH_OVER_LIVE * 3));
        switch.phase(SwitchPhase::Saving, 1, start);
        assert_eq!(card(&switch, true, None).lines[0].0, "The branch you leave keeps its state.");
        // 03:37:00 UTC, on a desktop two hours east.
        let at = (3 * 3600 + 37 * 60) * 1_000_000;
        switch.phase(SwitchPhase::Restoring { at }, 1, start);
        assert_eq!(card(&switch, false, Some(2 * 3600)).title, "Restoring 05:37\u{2026}");
        assert_eq!(card(&switch, false, None).title, "Restoring your point\u{2026}");
        assert_eq!(switch.shown(start).unwrap().word(), "Restoring");
        switch.phase(SwitchPhase::Done, 1, start);
        let done = card(&switch, false, None);
        assert_eq!((done.title.as_str(), done.lines[0].0.as_str()), ("Reconnecting\u{2026}", "Your desktop is coming back."));
        switch.live(1);
        assert!(switch.shown(start).is_some(), "the old desktop's frames end nothing");
        switch.live(2);
        assert!(switch.shown(start).is_none());
    }

    #[test]
    fn a_refused_switch_takes_the_card_down_and_a_failed_one_says_why_for_three_seconds() {
        let start = std::time::Instant::now();
        let mut switch = Switch::default();
        switch.phase(SwitchPhase::Saving, 1, start);
        switch.phase(SwitchPhase::Refused, 1, start);
        assert!(switch.shown(start).is_none());
        switch.phase(SwitchPhase::Saving, 1, start);
        switch.phase(SwitchPhase::Failed { reason: "the snapshot could not be read".into() }, 1, start);
        let on = switch.shown(start).expect("the failure");
        let card = on.card(true, None);
        assert_eq!((card.title.as_str(), card.lines[0].0.as_str()), ("The branch switch failed", "The snapshot could not be read."));
        assert_eq!(on.word(), "Failed");
        assert!(switch.shown(start + FAILED_SHOWN).is_none());
        // A restart the host reports, with the operator's words.
        switch.phase(SwitchPhase::Restarting { notice: Some("Zydra restarts it on the current version.".into()) }, 4, start);
        let card = switch.shown(start).unwrap().card(false, None);
        assert_eq!((card.title.as_str(), card.lines[0].0.as_str()), ("Restarting your workspace\u{2026}", "Zydra restarts it on the current version."));
    }

    #[test]
    fn plain_offers_deflate_the_clipboard_predicted_echo_the_terminal_colours_and_switch_phases_alone_and_raw_tiles_go_local_only() {
        assert_eq!(offered(true, None, Desk::Cloud), [Capability::DEFLATE, Capability::CLIPBOARD, Capability::PREDICT, Capability::TERMINAL_COLORS, Capability::SWITCH_PHASES]);
        assert_eq!(
            offered(false, None, Desk::Cloud),
            [
                Capability::DEFLATE,
                Capability::CLIPBOARD,
                Capability::PREDICT,
                Capability::TERMINAL_COLORS,
                Capability::SWITCH_PHASES,
                Capability::RICH_SCENE,
                Capability::PANEL_MODEL,
                Capability::COSMOJA,
                Capability::COSMOJA_INPUT,
                Capability::PAST_PICTURE
            ]
        );
        // Raw tiles and shared pictures only over the local desktop's
        // socket, never over SSH; shared pictures on Linux.
        let local = offered(true, None, Desk::Local);
        assert!(local.contains(&Capability::TILE_RGBA));
        assert_eq!(local.contains(&Capability::TILE_SHM), cfg!(target_os = "linux") && crate::shared::supported());
        assert!(!offered(false, None, Desk::Cloud).contains(&Capability::TILE_RGBA));
        assert!(!offered(false, None, Desk::Cloud).contains(&Capability::TILE_SHM));
    }

    /// `zydra ssh`: the other machine's local desktop through the relay
    /// over SSH gets PNG tiles, as the cloud's do (no raw squares through
    /// the network, no shared memory, which is this computer's alone),
    /// and paces its pixel windows to what the presenter shows.
    #[test]
    fn a_desktop_through_zydra_ssh_gets_no_raw_or_shared_pictures_but_is_paced() {
        for plain in [false, true] {
            let own = offered(plain, None, Desk::Own);
            assert!(!own.contains(&Capability::TILE_RGBA), "{own:?}");
            assert!(!own.contains(&Capability::TILE_SHM), "{own:?}");
            assert!(own.contains(&Capability::LOCAL_PACING), "{own:?}");
            let cloud = offered(plain, None, Desk::Cloud);
            assert_eq!(own.iter().filter(|capability| !cloud.contains(capability)).collect::<Vec<_>>(), [&Capability::LOCAL_PACING]);
        }
    }

    /// A desktop no terminal attached to since it booted takes the owner's
    /// saved colours only for a viewer that names its scheme.
    #[test]
    fn a_terminal_that_reported_its_colours_names_their_scheme() {
        let palette = Colors::DEFAULT.palette;
        let dark = Colors::from_terminal([220, 220, 220], [16, 16, 20], palette);
        let light = Colors::from_terminal([30, 30, 34], [250, 250, 250], palette);
        assert_eq!(offered(false, Some(&dark), Desk::Cloud).last(), Some(&Capability::VIEWER_DARK));
        assert_eq!(offered(true, Some(&light), Desk::Cloud).last(), Some(&Capability::VIEWER_LIGHT));
        let grey = Colors::from_terminal([128; 3], [128; 3], palette);
        assert_eq!(offered(false, Some(&grey), Desk::Cloud).last(), Some(&Capability::VIEWER_LIGHT), "grey reads best in black, as the guest's rule says");
        assert!(!offered(false, None, Desk::Cloud).iter().any(|capability| [Capability::VIEWER_DARK, Capability::VIEWER_LIGHT].contains(capability)));
    }
}

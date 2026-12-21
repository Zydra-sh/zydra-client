// SPDX-License-Identifier: AGPL-3.0-only
//! The built-in SSH client: the `zydra` subsystem over russh.
//!
//! - The port race: the port given with `--port`, else the remembered one
//!   (22 at first), starts; when it has sent no SSH banner within
//!   2 s the other port starts too, the first SSH banner wins (an HTTPS
//!   server's answer does not) and the loser is closed before key
//!   exchange, so only one connection ever authenticates.
//! - Host keys per [`super::known_hosts`].
//! - One signed key per connection in [`super::keys`] order; a subsystem
//!   refusal moves on to the next key on a new connection.
//! - A refusal (the server accepts the subsystem, writes a hint on stderr
//!   and exits 1 without a byte on stdout) comes back as
//!   [`Opened::Refused`]; the connection stays open, with the refused
//!   channel closed, for a passthrough the user may ask for.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use russh::client::{self, Handle, Handler, Msg};
use russh::keys::PublicKeyOrCertificate;
use russh::{Channel, ChannelMsg, Disconnect, SshId};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::keys::{self, Agent, Auth, Candidate, KeyFile};
use super::known_hosts::{Decision, HostKeys};
use super::passthrough::{self, Passthrough, PtyRequest};
use super::{Opened, SharedPrompt, Stop, Transport, is_code_user};
use crate::config::{AgentSetting, Dirs};
use crate::frame::CellText;

/// Before the other port starts.
const RACE_DELAY: Duration = Duration::from_secs(2);
/// From connecting to a port to its banner.
const BANNER_TIMEOUT: Duration = Duration::from_secs(20);
/// The most bytes read for a banner: russh allows 20 lines of 255 bytes
/// before it.
const BANNER_PEEK: usize = 8192;
/// From the subsystem request to its first byte or its end. A cold
/// desktop start sits inside it.
const OPEN_TIMEOUT: Duration = Duration::from_secs(90);
/// The most stderr bytes kept from a refusal.
const HINT_BYTES: usize = 4096;
const SUBSYSTEM: &str = "zydra";
/// How long a closing protocol channel may take to send what is queued.
const WRITER_DRAIN: Duration = Duration::from_secs(1);
/// Sent as soon as TCP connects, so sslh on 443 routes the connection to
/// SSH at once instead of after its 2 s timeout. russh writes the same
/// line again, and [`PreSent`] swallows that copy.
const CLIENT_ID: &str = concat!("SSH-2.0-zydra_", env!("CARGO_PKG_VERSION"));

/// Everything [`SshTransport`] needs, read from the command line, the SSH
/// config and the config directory.
#[derive(Clone, Debug)]
pub struct SshOptions {
    pub host_keys: HostKeys,
    pub user: String,
    /// `--port` (or `Port`, or 22).
    pub port: u16,
    /// `--fallback-port`, `None` when it equals `port`.
    pub fallback: Option<u16>,
    /// `--port` was given: the remembered port does not go first.
    pub explicit_port: bool,
    pub identity: Option<PathBuf>,
    pub config_files: Vec<PathBuf>,
    pub default_files: Vec<PathBuf>,
    pub identities_only: bool,
    pub agent: Option<AgentSetting>,
    pub dirs: Option<Dirs>,
}

pub struct SshTransport {
    options: SshOptions,
    prompt: SharedPrompt,
    live: Option<Live>,
    /// The port whose banner won this launch's last race: later
    /// connections (the next key, a reconnect, a passthrough) start there.
    winner: Option<u16>,
}

/// The current connection, authenticated with `candidate`.
struct Live {
    handle: Handle<Client>,
    candidate: Option<Candidate>,
    /// Whether it carries the protocol (else its subsystem was refused and
    /// its channel has closed).
    protocol: bool,
    /// The protocol channel's writer: it ends once the session dropped its
    /// sender and everything queued (a last `Close`) went out.
    writer: Option<tokio::task::JoinHandle<()>>,
}

impl Live {
    /// Disconnects once the frames already queued (the session's last
    /// `Close`) reached the server, and returns the key it signed with.
    async fn end(self) -> Option<Candidate> {
        if let Some(writer) = self.writer
            && tokio::time::timeout(WRITER_DRAIN, writer).await.is_err()
        {
            crate::session::log(format_args!("the protocol channel did not drain within {} s", WRITER_DRAIN.as_secs()));
        }
        let _ = self.handle.disconnect(Disconnect::ByApplication, "", "en").await;
        self.candidate
    }
}

impl SshTransport {
    pub fn new(options: SshOptions, prompt: SharedPrompt) -> Self {
        Self { options, prompt, live: None, winner: None }
    }

    /// The ports in race order: the port that won this launch's race, else
    /// the remembered one unless `--port` named one, first when it is one
    /// of the two.
    fn ports(&self) -> (u16, Option<u16>) {
        let (port, fallback) = (self.options.port, self.options.fallback);
        let remembered = || match &self.options.dirs {
            Some(dirs) if !self.options.explicit_port => dirs.remembered(&self.options.host_keys.logical).port,
            _ => None,
        };
        let preferred = self.winner.or_else(remembered);
        match (preferred, fallback) {
            (Some(preferred), Some(fallback)) if preferred == fallback => (fallback, Some(port)),
            _ => (port, fallback),
        }
    }

    fn candidates(&self, agent: Option<&Agent>) -> Vec<Candidate> {
        let options = &self.options;
        let read_all = |paths: &[PathBuf]| paths.iter().filter_map(|path| KeyFile::read(path)).collect::<Vec<_>>();
        let identity = options.identity.as_ref().map(|path| KeyFile {
            public: KeyFile::read(path).and_then(|file| file.public),
            path: path.clone(),
        });
        let inputs = keys::Inputs {
            identity,
            remembered: options.dirs.as_ref().and_then(|dirs| dirs.remembered(&options.host_keys.logical).key),
            own: options.dirs.as_ref().and_then(|dirs| KeyFile::read(&dirs.own_key())),
            config_files: read_all(&options.config_files),
            agent: agent.map(|agent| agent.keys().to_vec()).unwrap_or_default(),
            defaults: read_all(&options.default_files),
            identities_only: options.identities_only,
        };
        keys::order(inputs)
    }

    /// TCP through the port race, then key exchange with the host key
    /// check. A refused host key is a [`Stop`].
    async fn connect(&mut self) -> Result<(Handle<Client>, u16)> {
        let host_name = self.options.host_keys.host_name.clone();
        let (first, second) = self.ports();
        let (stream, port) = race(&host_name, first, second).await?;
        self.winner = Some(port);
        let refusal = Arc::new(Mutex::new(None));
        let client = Client { keys: self.options.host_keys.clone(), port, prompt: self.prompt.clone(), refusal: refusal.clone() };
        let config = client::Config {
            client_id: SshId::Standard(CLIENT_ID.into()),
            nodelay: true,
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 4,
            // The host key types known_hosts lists for this host first.
            preferred: russh::Preferred { key: self.options.host_keys.algorithms(port).into(), ..Default::default() },
            ..Default::default()
        };
        match client::connect_stream(Arc::new(config), PreSent::new(stream), client).await {
            Ok(handle) => Ok((handle, port)),
            Err(error) => match refusal.lock().expect("refusal lock").take() {
                Some(message) => Err(Stop(message).into()),
                None => Err(anyhow!(error).context(format!("SSH to {host_name}:{port}"))),
            },
        }
    }

    async fn sign(&self, handle: &mut Handle<Client>, user: &str, candidate: Option<&Candidate>, agent: Option<&mut Agent>) -> Result<Auth> {
        if user.starts_with("pass-") {
            // A share code is its own identity: no key is offered.
            let result = handle.authenticate_none(user).await?;
            return Ok(if result.success() { Auth::Accepted } else { Auth::Rejected });
        }
        let Some(candidate) = candidate else { bail!("no SSH key to sign with") };
        keys::authenticate(handle, user, candidate, agent, &self.prompt).await
    }

    async fn drop_live(&mut self) {
        if let Some(live) = self.live.take() {
            live.end().await;
        }
    }
}

impl Transport for SshTransport {
    async fn open(&mut self, hello: &[u8]) -> Result<Opened> {
        if is_code_user(&self.options.user) {
            bail!("the user name {} is a code, which opens a terminal session, not the desktop", self.options.user);
        }
        self.drop_live().await;
        let mut agent = Agent::connect(self.options.agent.as_ref()).await;
        let candidates = self.candidates(agent.as_ref());
        if candidates.is_empty() {
            return Ok(Opened::NoKey);
        }
        let mut connection: Option<(Handle<Client>, u16)> = None;
        let mut signed = 0;
        let mut refusal = None;
        for candidate in candidates {
            if signed == keys::MAX_ATTEMPTS {
                crate::session::log(format_args!("stopped after {signed} keys"));
                break;
            }
            let (mut handle, port) = match connection.take() {
                Some(connection) => connection,
                None => {
                    // Only the last refused connection is kept, for a
                    // passthrough the user may ask for.
                    self.drop_live().await;
                    self.connect().await?
                }
            };
            match self.sign(&mut handle, &self.options.user, Some(&candidate), agent.as_mut()).await? {
                Auth::Accepted => signed += 1,
                Auth::Rejected => {
                    signed += 1;
                    crate::session::log(format_args!("{}: the server refused key {}", self.options.host_keys.logical, candidate.describe()));
                    connection = Some((handle, port));
                    continue;
                }
                Auth::Unusable(why) => {
                    crate::session::log(format_args!("skipped key {}: {why}", candidate.describe()));
                    connection = Some((handle, port));
                    continue;
                }
            }
            match open_subsystem(&handle, hello).await? {
                Subsystem::Started { rx, tx, writer } => {
                    crate::session::log(format_args!("port {port}: the desktop opened with key {}", candidate.describe()));
                    let key = candidate.fingerprint();
                    self.live = Some(Live { handle, candidate: Some(candidate), protocol: true, writer: Some(writer) });
                    return Ok(Opened::Protocol { rx, tx, key, port: Some(port) });
                }
                Subsystem::Refused { hint, status } => {
                    crate::session::log(format_args!(
                        "port {port}: key {} refused (status {status:?}): {}",
                        candidate.describe(),
                        hint.as_str()
                    ));
                    self.live = Some(Live { handle, candidate: Some(candidate), protocol: false, writer: None });
                    refusal = Some((hint, status));
                }
            }
        }
        match refusal {
            Some((hint, status)) => Ok(Opened::Refused { hint, status }),
            None => bail!("no SSH key could sign in to {}", self.options.host_keys.logical),
        }
    }

    async fn passthrough(&mut self, pty: &PtyRequest) -> Result<Passthrough> {
        let (handle, candidate) = match (self.live.take(), &pty.sign) {
            // The demo or `zydra login`: a new connection signed with that
            // key alone, as that user.
            (live, Some(sign)) => {
                if let Some(live) = live {
                    live.end().await;
                }
                let public = KeyFile::read(&sign.key).and_then(|file| file.public);
                let candidate = Candidate { step: keys::Step::Own, source: keys::Source::File(sign.key.clone()), public };
                let user = sign.user.clone().unwrap_or_else(|| self.options.user.clone());
                let (mut handle, _) = self.connect().await?;
                match self.sign(&mut handle, &user, Some(&candidate), None).await? {
                    Auth::Accepted => {}
                    Auth::Rejected => bail!("the server refused the client's own key for the terminal session"),
                    Auth::Unusable(why) => bail!("the client's own key is unusable: {why}"),
                }
                (handle, Some(candidate))
            }
            // The refused channel has closed (`open_subsystem` waited for
            // it), so the one channel a new key may hold is free.
            (Some(live), None) if !live.protocol && !live.handle.is_closed() => (live.handle, live.candidate),
            (live, None) => {
                let previous = match live {
                    Some(live) => live.end().await,
                    None => None,
                };
                let mut agent = Agent::connect(self.options.agent.as_ref()).await;
                let candidate = previous.or_else(|| self.candidates(agent.as_ref()).into_iter().next());
                let (mut handle, _) = self.connect().await?;
                match self.sign(&mut handle, &self.options.user, candidate.as_ref(), agent.as_mut()).await? {
                    Auth::Accepted => {}
                    Auth::Rejected => bail!("the server refused the key for the terminal session"),
                    Auth::Unusable(why) => bail!("the key for the terminal session is unusable: {why}"),
                }
                (handle, candidate)
            }
        };
        let mut channel = handle.channel_open_session().await.context("open the terminal session")?;
        let size = pty.size;
        channel.request_pty(true, &pty.term, size.cols, size.rows, size.width, size.height, &[]).await?;
        expect_success(&mut channel, "the terminal").await?;
        channel.request_shell(true).await?;
        expect_success(&mut channel, "the shell").await?;
        self.live = Some(Live { handle, candidate, protocol: false, writer: None });
        Ok(passthrough::over_channel(channel))
    }

    async fn close(&mut self) {
        self.drop_live().await;
    }
}

async fn expect_success(channel: &mut Channel<Msg>, what: &str) -> Result<()> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => bail!("the server refused {what}"),
            Some(ChannelMsg::Close) | None => bail!("the server closed the channel before {what} started"),
            Some(_) => {}
        }
    }
}

enum Subsystem {
    Started { rx: mpsc::Receiver<Vec<u8>>, tx: mpsc::Sender<Vec<u8>>, writer: tokio::task::JoinHandle<()> },
    Refused { hint: CellText, status: Option<u32> },
}

/// Opens the subsystem and sends the Hello. The first byte on stdout means
/// the protocol started; the channel's end without one is a refusal, whose
/// stderr is the hint. A refusal returns only once the channel closed.
async fn open_subsystem(handle: &Handle<Client>, hello: &[u8]) -> Result<Subsystem> {
    let channel = handle.channel_open_session().await.context("open the zydra channel")?;
    channel.request_subsystem(true, SUBSYSTEM).await?;
    let (mut read, write) = channel.split();
    let mut stderr = Vec::new();
    let mut status = None;
    let mut started = false;
    let first = tokio::time::timeout(OPEN_TIMEOUT, async {
        loop {
            match read.wait().await {
                Some(ChannelMsg::Success) if !started => {
                    started = true;
                    write.data_bytes(hello.to_vec()).await?;
                }
                Some(ChannelMsg::Failure) if !started => return Ok(None),
                Some(ChannelMsg::Data { data }) if !data.is_empty() => return Ok(Some(data.to_vec())),
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    let room = HINT_BYTES.saturating_sub(stderr.len());
                    stderr.extend_from_slice(&data[..data.len().min(room)]);
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
                Some(ChannelMsg::Close) | None => return Ok(None),
                Some(_) => {}
            }
        }
    })
    .await
    .map_err(|_| anyhow!("the zydra subsystem sent nothing within {} s", OPEN_TIMEOUT.as_secs()))?;
    let first: Option<Vec<u8>> = first.map_err(|error: russh::Error| anyhow!(error))?;
    let Some(first) = first else {
        let text = String::from_utf8_lossy(&stderr);
        let hint = CellText::new(text.trim());
        return Ok(Subsystem::Refused { hint, status });
    };
    let (rx_tx, rx) = mpsc::channel::<Vec<u8>>(64);
    let (tx, mut tx_rx) = mpsc::channel::<Vec<u8>>(64);
    tokio::spawn(async move {
        if rx_tx.send(first).await.is_err() {
            return;
        }
        loop {
            match read.wait().await {
                Some(ChannelMsg::Data { data }) => {
                    if rx_tx.send(data.to_vec()).await.is_err() {
                        return;
                    }
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    let text = String::from_utf8_lossy(&data);
                    crate::session::log(format_args!("server stderr: {}", CellText::new(text.trim()).as_str()));
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => crate::session::log(format_args!("zydra channel exit status {exit_status}")),
                Some(ChannelMsg::Close) | None => return,
                Some(_) => {}
            }
        }
    });
    let writer = tokio::spawn(async move {
        while let Some(bytes) = tx_rx.recv().await {
            if write.data_bytes(bytes).await.is_err() {
                return;
            }
        }
        let _ = write.eof().await;
        let _ = write.close().await;
    });
    Ok(Subsystem::Started { rx, tx, writer })
}

/// The russh handler: the host key check.
struct Client {
    keys: HostKeys,
    port: u16,
    prompt: SharedPrompt,
    /// Why the host key was refused, for the caller.
    refusal: Arc<Mutex<Option<String>>>,
}

impl Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            *self.refusal.lock().expect("refusal lock") =
                Some("The server sent a host certificate, which the built-in client does not check. Use --ssh-program ssh.".into());
            return Ok(false);
        };
        let decision = {
            let mut prompt = self.prompt.lock().expect("prompt lock");
            if prompt.interactive() {
                self.keys.check(self.port, key, Some(&mut |question: &str| prompt.confirm(question)))
            } else {
                self.keys.check(self.port, key, None)
            }
        };
        match decision {
            Decision::Accept | Decision::Learned => Ok(true),
            Decision::Refuse(refusal) => {
                *self.refusal.lock().expect("refusal lock") = Some(refusal.0);
                Ok(false)
            }
        }
    }
}

/// Connects to `host` on `first`, and on `second` too once `first` has
/// sent no banner within [`RACE_DELAY`] (or failed). The first SSH banner
/// wins; a port that answers with anything else (an HTTPS or HTTP server,
/// a captive portal) drops out, and the other connection is dropped before
/// any key exchange.
async fn race(host: &str, first: u16, second: Option<u16>) -> Result<(TcpStream, u16)> {
    let a = reach(host, first);
    let Some(second) = second else {
        return Ok((a.await?, first));
    };
    tokio::pin!(a);
    let first_error = tokio::select! {
        result = &mut a => match result {
            Ok(stream) => return Ok((stream, first)),
            Err(error) => Some(error),
        },
        () = tokio::time::sleep(RACE_DELAY) => None,
    };
    match &first_error {
        Some(error) => crate::session::log(format_args!("port {first}: {error:#}; trying port {second}")),
        None => crate::session::log(format_args!("port {first} sent no SSH banner within {} s; trying port {second} too", RACE_DELAY.as_secs())),
    }
    let b = reach(host, second);
    tokio::pin!(b);
    if let Some(error) = first_error {
        return match b.await {
            Ok(stream) => Ok((stream, second)),
            Err(other) => Err(other.context(format!("port {first}: {error:#}"))),
        };
    }
    tokio::select! {
        result = &mut a => match result {
            Ok(stream) => Ok((stream, first)),
            Err(_) => Ok((b.await?, second)),
        },
        result = &mut b => match result {
            Ok(stream) => Ok((stream, second)),
            Err(_) => Ok((a.await?, first)),
        },
    }
}

/// TCP to one port, our identification line at once, then the server's
/// first bytes until they are an SSH banner (peeked, so russh reads the
/// banner itself).
async fn reach(host: &str, port: u16) -> Result<TcpStream> {
    tokio::time::timeout(BANNER_TIMEOUT, async {
        let mut stream = TcpStream::connect((host, port)).await.with_context(|| format!("connect to {host}:{port}"))?;
        stream.set_nodelay(true)?;
        stream.write_all(format!("{CLIENT_ID}\r\n").as_bytes()).await?;
        let mut probe = vec![0u8; BANNER_PEEK];
        loop {
            let seen = stream.peek(&mut probe).await?;
            if seen == 0 {
                bail!("{host}:{port} closed before its SSH banner");
            }
            match banner(&probe[..seen]) {
                Some(true) => return Ok(stream),
                Some(false) => bail!("{host}:{port} answered with something other than SSH"),
                None if seen == probe.len() => bail!("{host}:{port} sent no SSH banner in its first {BANNER_PEEK} bytes"),
                // peek returns what is there at once: wait for more.
                None => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .map_err(|_| anyhow!("{host}:{port} sent no SSH banner within {} s", BANNER_TIMEOUT.as_secs()))?
}

/// Whether a server's first bytes are an SSH banner: `None` until that is
/// known. Text lines may come before it (RFC 4253, section 4.2, which
/// russh reads past); a byte that is not text (a TLS record) or an HTTP
/// status line is something else.
fn banner(bytes: &[u8]) -> Option<bool> {
    let mut rest = bytes;
    loop {
        let end = rest.iter().position(|byte| *byte == b'\n');
        let line = &rest[..end.unwrap_or(rest.len())];
        if line.starts_with(b"SSH-") {
            return Some(true);
        }
        if !line.iter().all(|byte| matches!(byte, b'\t' | b'\r' | 0x20..=0x7e)) {
            return Some(false);
        }
        let end = end?;
        if line.starts_with(b"HTTP/") {
            return Some(false);
        }
        rest = &rest[end + 1..];
    }
}

/// A stream whose identification line went out already: the copy russh
/// writes first is dropped.
struct PreSent {
    inner: TcpStream,
    skip: Vec<u8>,
}

impl PreSent {
    fn new(inner: TcpStream) -> Self {
        Self { inner, skip: format!("{CLIENT_ID}\r\n").into_bytes() }
    }
}

impl AsyncRead for PreSent {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PreSent {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        if !self.skip.is_empty() {
            let same = buf.iter().zip(&self.skip).take_while(|(a, b)| a == b).count();
            if same > 0 {
                self.skip.drain(..same);
                return Poll::Ready(Ok(same));
            }
            // russh wrote something else: send it as it is.
            self.skip.clear();
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    /// A listener that answers with a banner after `delay`, or never.
    async fn server(delay: Option<Duration>) -> (u16, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        answering(delay, &[b"SSH-2.0-test\r\n"]).await
    }

    /// A listener that writes `reply` after `delay` (or never), one write
    /// per piece, 100 ms apart.
    async fn answering(delay: Option<Duration>, reply: &'static [&'static [u8]]) -> (u16, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let mut received = Vec::new();
            let Ok((mut socket, _)) = listener.accept().await else { return received };
            let mut buffer = vec![0; 256];
            match delay {
                Some(delay) => {
                    tokio::time::sleep(delay).await;
                    for (index, piece) in reply.iter().enumerate() {
                        if index > 0 {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        let _ = socket.write_all(piece).await;
                    }
                }
                None => tokio::time::sleep(Duration::from_secs(30)).await,
            }
            if let Ok(Ok(read)) = tokio::time::timeout(Duration::from_millis(200), socket.read(&mut buffer)).await {
                received.push(buffer[..read].to_vec());
            }
            received
        });
        (port, task)
    }

    #[test]
    fn a_silent_port_loses_the_race_after_two_seconds() {
        runtime().block_on(async {
            let (silent, _silent) = server(None).await;
            let (good, good_task) = server(Some(Duration::ZERO)).await;
            let started = Instant::now();
            let (_stream, port) = race("127.0.0.1", silent, Some(good)).await.unwrap();
            let waited = started.elapsed();
            assert_eq!(port, good);
            assert!(waited >= RACE_DELAY && waited < RACE_DELAY + Duration::from_secs(1), "{waited:?}");
            // The client spoke first: its identification line arrived.
            let received = good_task.await.unwrap();
            assert_eq!(received.concat(), format!("{CLIENT_ID}\r\n").into_bytes());
        });
    }

    #[test]
    fn a_port_that_answers_wins_without_the_wait_and_a_refused_one_falls_over_at_once() {
        runtime().block_on(async {
            let (good, _task) = server(Some(Duration::ZERO)).await;
            let (other, _other) = server(None).await;
            let started = Instant::now();
            assert_eq!(race("127.0.0.1", good, Some(other)).await.unwrap().1, good);
            assert!(started.elapsed() < Duration::from_secs(1));
            // A closed port: the connection is refused, the fallback starts
            // with no 2 s wait. Windows reports a refused connection only
            // after its own SYN retries, about 2 s on 127.0.0.1 (GitHub's
            // windows-latest runner, 2026-12-12), so there the fallback starts
            // about when the race delay would have started it anyway.
            let closed = {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                listener.local_addr().unwrap().port()
            };
            let (good, _task) = server(Some(Duration::ZERO)).await;
            let started = Instant::now();
            assert_eq!(race("127.0.0.1", closed, Some(good)).await.unwrap().1, good);
            let bound = if cfg!(windows) { RACE_DELAY + Duration::from_secs(1) } else { Duration::from_secs(1) };
            assert!(started.elapsed() < bound, "{:?}", started.elapsed());
        });
    }

    #[test]
    fn a_slow_first_port_still_wins_if_its_banner_comes_first() {
        runtime().block_on(async {
            let (slow, _slow) = server(Some(Duration::from_millis(2500))).await;
            let (silent, _silent) = server(None).await;
            assert_eq!(race("127.0.0.1", slow, Some(silent)).await.unwrap().1, slow);
        });
    }

    #[test]
    fn only_an_ssh_banner_wins_the_race() {
        runtime().block_on(async {
            // An HTTPS server (a TLS alert) or an HTTP server (a 400) on the
            // fallback port answers our identification line at once; the
            // real SSH port answers after the race delay and still wins.
            const TLS_ALERT: &[&[u8]] = &[b"\x15\x03\x03\x00\x02\x02\x46"];
            const HTTP_400: &[&[u8]] = &[b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n"];
            for reply in [TLS_ALERT, HTTP_400] {
                let (slow, _slow) = server(Some(Duration::from_millis(2500))).await;
                let (web, _web) = answering(Some(Duration::ZERO), reply).await;
                assert_eq!(race("127.0.0.1", slow, Some(web)).await.unwrap().1, slow, "{reply:?}");
                let (web, _web) = answering(Some(Duration::ZERO), reply).await;
                assert!(race("127.0.0.1", web, None).await.is_err(), "{reply:?}");
            }
            // A banner split across writes, and text lines before it (RFC
            // 4253, section 4.2, which russh reads past), are SSH.
            const SPLIT: &[&[u8]] = &[b"SS", b"H-2.0-test\r\n"];
            const PRE_BANNER: &[&[u8]] = &[b"Welcome.\r\n", b"SSH-2.0-test\r\n"];
            for reply in [SPLIT, PRE_BANNER] {
                let (port, _task) = answering(Some(Duration::ZERO), reply).await;
                assert_eq!(race("127.0.0.1", port, None).await.unwrap().1, port, "{reply:?}");
            }
        });
    }

    #[test]
    fn an_explicit_port_goes_first_even_after_the_fallback_won() {
        let config = std::env::temp_dir().join(format!("zydra-ports-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&config);
        let dirs = Dirs { config: config.clone() };
        dirs.remember("zydra.sh", &crate::config::Remembered { port: Some(443), key: None }).unwrap();
        let transport = |explicit_port| {
            let host_keys = HostKeys { logical: "zydra.sh".into(), host_name: "zydra.sh".into(), files: Vec::new(), learn_to: None };
            let options = SshOptions {
                host_keys,
                user: "zydra".into(),
                port: 22,
                fallback: Some(443),
                explicit_port,
                identity: None,
                config_files: Vec::new(),
                default_files: Vec::new(),
                identities_only: false,
                agent: None,
                dirs: Some(dirs.clone()),
            };
            SshTransport::new(options, super::super::TtyPrompt::shared())
        };
        // 443 won last time: it goes first, unless `--port 22` asked for 22.
        assert_eq!(transport(false).ports(), (443, Some(22)));
        assert_eq!(transport(true).ports(), (22, Some(443)));
        // A race won in this launch still decides where the next connection
        // starts.
        let mut explicit = transport(true);
        explicit.winner = Some(443);
        assert_eq!(explicit.ports(), (443, Some(22)));
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn the_pre_sent_line_is_not_written_twice() {
        runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let reader = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut all = Vec::new();
                socket.read_to_end(&mut all).await.unwrap();
                all
            });
            let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let mut wrapped = PreSent::new(stream);
            wrapped.write_all(format!("{CLIENT_ID}\r\n").as_bytes()).await.unwrap();
            wrapped.write_all(b"after").await.unwrap();
            wrapped.shutdown().await.unwrap();
            drop(wrapped);
            assert_eq!(reader.await.unwrap(), b"after");
        });
    }
}

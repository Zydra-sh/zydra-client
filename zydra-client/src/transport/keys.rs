// SPDX-License-Identifier: AGPL-3.0-only
//! Which key signs.
//!
//! The front door accepts every unsigned key offer and maps the first
//! signed key of a connection to its account, or mints a new key for it.
//! So the client signs with exactly one key per connection, in this order:
//!
//! 1. `--identity FILE`, alone.
//! 2. The key that last opened a desktop (its fingerprint is remembered).
//! 3. The client's own key.
//! 4. `IdentityFile` keys from the matching config blocks.
//! 5. Agent keys in agent order, unless `IdentitiesOnly yes`.
//! 6. The default key files, with a passphrase prompt.
//!
//! A key the subsystem refuses (the demo hint: no paid account has it) is
//! followed by the next one on a new connection, at most
//! [`MAX_ATTEMPTS`] per launch.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use russh::client::{AuthResult, Handle, Handler};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};

use super::{Prompt, SharedPrompt};
use super::known_hosts::fingerprint;
use crate::config::AgentSetting;

/// Keys tried per launch. The front door allows 16 SSH connections per
/// network.
pub const MAX_ATTEMPTS: usize = 6;

/// The default key files, in OpenSSH's order of the ones Zydra accepts.
pub const DEFAULT_FILES: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];

/// A key file and its public half, when it could be read without the
/// passphrase.
#[derive(Clone, Debug)]
pub struct KeyFile {
    pub path: PathBuf,
    pub public: Option<PublicKey>,
}

impl KeyFile {
    /// The file's public half from `<path>.pub`, else from the private
    /// file (the OpenSSH format keeps it outside the encryption). `None`
    /// when the private file does not exist.
    pub fn read(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(".pub");
        let public = russh::keys::load_public_key(PathBuf::from(sidecar))
            .ok()
            .or_else(|| std::fs::read_to_string(path).ok().and_then(|text| PrivateKey::from_openssh(text).ok()).map(|key| key.public_key().clone()));
        Some(Self { path: path.to_path_buf(), public })
    }
}

/// Which rule put a key in the list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Identity,
    Remembered,
    Own,
    ConfigFile,
    Agent,
    Default,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Source {
    File(PathBuf),
    Agent,
}

/// One key the client may sign with.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub step: Step,
    pub source: Source,
    pub public: Option<PublicKey>,
}

impl Candidate {
    pub fn fingerprint(&self) -> Option<String> {
        self.public.as_ref().map(fingerprint)
    }

    /// The key as the log names it: the fingerprint, or the file.
    pub fn describe(&self) -> String {
        match (&self.public, &self.source) {
            (Some(public), Source::File(path)) => format!("{} ({})", fingerprint(public), path.display()),
            (Some(public), Source::Agent) => format!("{} (agent)", fingerprint(public)),
            (None, Source::File(path)) => path.display().to_string(),
            (None, Source::Agent) => "an agent key".into(),
        }
    }
}

/// Everything the order depends on, read beforehand.
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub identity: Option<KeyFile>,
    /// The remembered fingerprint (`SHA256:...`).
    pub remembered: Option<String>,
    pub own: Option<KeyFile>,
    pub config_files: Vec<KeyFile>,
    pub agent: Vec<PublicKey>,
    pub defaults: Vec<KeyFile>,
    pub identities_only: bool,
}

/// The keys in signing order, each once.
pub fn order(inputs: Inputs) -> Vec<Candidate> {
    if let Some(identity) = inputs.identity {
        return vec![Candidate { step: Step::Identity, source: Source::File(identity.path), public: identity.public }];
    }
    let file = |step, key: KeyFile| Candidate { step, source: Source::File(key.path), public: key.public };
    let mut all: Vec<Candidate> = Vec::new();
    all.extend(inputs.own.map(|key| file(Step::Own, key)));
    all.extend(inputs.config_files.into_iter().map(|key| file(Step::ConfigFile, key)));
    if !inputs.identities_only {
        all.extend(inputs.agent.into_iter().map(|public| Candidate { step: Step::Agent, source: Source::Agent, public: Some(public) }));
    }
    all.extend(inputs.defaults.into_iter().map(|key| file(Step::Default, key)));

    let mut unique: Vec<Candidate> = Vec::with_capacity(all.len());
    for candidate in all {
        let seen = unique.iter().any(|kept| match (&kept.public, &candidate.public) {
            (Some(kept), Some(new)) => kept.key_data() == new.key_data(),
            _ => kept.source == candidate.source,
        });
        if !seen {
            unique.push(candidate);
        }
    }
    if let Some(remembered) = inputs.remembered
        && let Some(index) = unique.iter().position(|candidate| candidate.fingerprint().as_deref() == Some(remembered.as_str()))
    {
        let mut candidate = unique.remove(index);
        candidate.step = Step::Remembered;
        unique.insert(0, candidate);
    }
    unique
}

type DynAgent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

/// The agent connection and its keys.
pub struct Agent {
    client: DynAgent,
    keys: Vec<PublicKey>,
}

impl Agent {
    /// The agent `IdentityAgent` names, else `SSH_AUTH_SOCK` (on Windows
    /// the OpenSSH agent's pipe, then Pageant). `None` when it is off or
    /// not running.
    pub async fn connect(setting: Option<&AgentSetting>) -> Option<Self> {
        let client = match setting {
            Some(AgentSetting::None) => return None,
            Some(AgentSetting::Path(path)) => connect_path(path).await,
            Some(AgentSetting::Environment) | None => connect_default().await,
        };
        let mut client = match client {
            Ok(client) => client,
            Err(error) => {
                crate::session::log(format_args!("no SSH agent: {error:#}"));
                return None;
            }
        };
        let keys = match client.request_identities().await {
            Ok(identities) => identities
                .into_iter()
                .filter_map(|identity| match identity {
                    AgentIdentity::PublicKey { key, .. } => Some(key),
                    AgentIdentity::Certificate { .. } => None,
                })
                .collect(),
            Err(error) => {
                crate::session::log(format_args!("SSH agent did not list its keys: {error}"));
                return None;
            }
        };
        Some(Self { client, keys })
    }

    pub fn keys(&self) -> &[PublicKey] {
        &self.keys
    }

    fn holds(&self, public: &PublicKey) -> bool {
        self.keys.iter().any(|key| key.key_data() == public.key_data())
    }
}

#[cfg(unix)]
async fn connect_path(path: &Path) -> Result<DynAgent> {
    let client = AgentClient::connect_uds(path).await.with_context(|| format!("IdentityAgent {}", path.display()))?;
    Ok(client.dynamic())
}

#[cfg(windows)]
async fn connect_path(path: &Path) -> Result<DynAgent> {
    let client = AgentClient::connect_named_pipe(path).await.with_context(|| format!("IdentityAgent {}", path.display()))?;
    Ok(client.dynamic())
}

#[cfg(unix)]
async fn connect_default() -> Result<DynAgent> {
    let client = AgentClient::connect_env().await.context("SSH_AUTH_SOCK")?;
    Ok(client.dynamic())
}

#[cfg(windows)]
async fn connect_default() -> Result<DynAgent> {
    if let Some(socket) = std::env::var_os("SSH_AUTH_SOCK") {
        return Ok(AgentClient::connect_named_pipe(socket).await.context("SSH_AUTH_SOCK")?.dynamic());
    }
    // Windows' OpenSSH agent first, as ssh.exe asks it. Pageant only after:
    // its connection always opens (the window it talks to is looked up per
    // request), so nothing after it would ever be tried.
    match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        Ok(client) => Ok(client.dynamic()),
        Err(_) => Ok(AgentClient::connect_pageant().await.context("no OpenSSH agent pipe and no Pageant")?.dynamic()),
    }
}

/// How signing with one candidate went.
#[derive(Debug)]
pub enum Auth {
    Accepted,
    /// The server refused the key: nothing is bound to it, so the next key
    /// may go on the same connection.
    Rejected,
    /// The key could not be used here (no passphrase, unreadable file, the
    /// agent failed); the server saw no signature.
    Unusable(String),
}

/// Signs in as `user` with `candidate` alone: through the agent when it
/// holds the key, else from the file, asking for its passphrase.
pub async fn authenticate<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    candidate: &Candidate,
    agent: Option<&mut Agent>,
    prompt: &SharedPrompt,
) -> Result<Auth> {
    if let (Some(agent), Some(public)) = (agent, candidate.public.as_ref())
        && agent.holds(public)
    {
        let hash = if public.algorithm().is_rsa() { rsa_hash(handle).await } else { None };
        return match handle.authenticate_publickey_with(user, public.clone(), hash, &mut agent.client).await {
            Ok(result) => Ok(auth_result(result)),
            Err(error) => Ok(Auth::Unusable(format!("the agent did not sign: {error}"))),
        };
    }
    let Source::File(path) = &candidate.source else {
        return Ok(Auth::Unusable("the agent no longer holds this key".into()));
    };
    let loaded = load_private(path, &mut *prompt.lock().expect("prompt lock"));
    let key = match loaded {
        Ok(key) => key,
        Err(error) => return Ok(Auth::Unusable(format!("{error:#}"))),
    };
    let hash = if key.algorithm().is_rsa() { rsa_hash(handle).await } else { None };
    let result = handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?;
    Ok(auth_result(result))
}

fn auth_result(result: AuthResult) -> Auth {
    if result.success() { Auth::Accepted } else { Auth::Rejected }
}

/// The RSA signature hash the server takes, SHA-512 when it does not say.
async fn rsa_hash<H: Handler>(handle: &Handle<H>) -> Option<HashAlg> {
    handle.best_supported_rsa_hash().await.ok().flatten().unwrap_or(Some(HashAlg::Sha512))
}

/// Reads a private key, asking for its passphrase up to three times.
pub fn load_private(path: &Path, prompt: &mut dyn Prompt) -> Result<PrivateKey> {
    match russh::keys::load_secret_key(path, None) {
        Ok(key) => return Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => {}
        Err(error) => return Err(error).with_context(|| format!("{}", path.display())),
    }
    for _ in 0..3 {
        let Some(passphrase) = prompt.passphrase(path) else {
            if prompt.interactive() {
                anyhow::bail!("no passphrase given for {}", path.display());
            }
            anyhow::bail!("{} needs a passphrase and there is no terminal to ask on", path.display());
        };
        // The file read and parsed without the passphrase, so a failure
        // now is the decryption: ssh-key reports a wrong passphrase as a
        // cryptographic error, not as `KeyIsEncrypted`.
        match russh::keys::load_secret_key(path, Some(&passphrase)) {
            Ok(key) => return Ok(key),
            Err(_) => prompt.notice(&format!("Wrong passphrase for {}.", path.display())),
        }
    }
    anyhow::bail!("no passphrase opened {}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINIMaYe6aIWrja0RFSZAVKHT30kP45gXBmFlwRVp9L0s";
    const B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJXuHr8oyXP/XdkrvIkCdL1f02ONe3vN5xtaJz09P3bh";
    const C: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBB0i3eOelq2X5H/xU/x+EkmD0ASexFCzPbu6rpobcy9nuh76aR1aFLmdUDfT98fIocgVgh9nI4uQ2eO3xkn2ljc=";

    fn public(text: &str) -> PublicKey {
        PublicKey::from_openssh(text).unwrap()
    }

    fn file(path: &str, key: Option<&str>) -> KeyFile {
        KeyFile { path: PathBuf::from(path), public: key.map(public) }
    }

    fn summary(candidates: &[Candidate]) -> Vec<(Step, String)> {
        candidates
            .iter()
            .map(|candidate| {
                let which = match &candidate.source {
                    Source::File(path) => path.display().to_string(),
                    Source::Agent => format!("agent {}", candidate.fingerprint().unwrap()),
                };
                (candidate.step, which)
            })
            .collect()
    }

    fn inputs() -> Inputs {
        Inputs {
            identity: None,
            remembered: None,
            own: Some(file("/cfg/id_ed25519", Some(A))),
            config_files: vec![file("/h/.ssh/work", Some(B)), file("/h/.ssh/old_rsa_pem", None)],
            agent: vec![public(C), public(B)],
            defaults: vec![file("/h/.ssh/id_ed25519", Some(C)), file("/h/.ssh/id_rsa", None)],
            identities_only: false,
        }
    }

    #[test]
    fn keys_come_in_the_plan_order_each_once() {
        let fc = fingerprint(&public(C));
        assert_eq!(
            summary(&order(inputs())),
            [
                (Step::Own, "/cfg/id_ed25519".into()),
                (Step::ConfigFile, "/h/.ssh/work".into()),
                (Step::ConfigFile, "/h/.ssh/old_rsa_pem".into()),
                // B came already as a config file; C first shows in the
                // agent, so the default file holding C is not tried again.
                (Step::Agent, format!("agent {fc}")),
                (Step::Default, "/h/.ssh/id_rsa".into()),
            ]
        );
    }

    #[test]
    fn the_identity_flag_signs_alone() {
        let mut inputs = inputs();
        inputs.identity = Some(file("/tmp/only", Some(B)));
        inputs.remembered = Some(fingerprint(&public(A)));
        assert_eq!(summary(&order(inputs)), [(Step::Identity, "/tmp/only".into())]);
    }

    #[test]
    fn the_remembered_key_goes_first_wherever_it_was_found() {
        let mut inputs = inputs();
        inputs.remembered = Some(fingerprint(&public(C)));
        let order = order(inputs);
        assert_eq!(order[0].step, Step::Remembered);
        assert_eq!(order[0].source, Source::Agent);
        assert_eq!(order[0].fingerprint(), Some(fingerprint(&public(C))));
        assert_eq!(order.len(), 5);
        assert_eq!(order[1].step, Step::Own);
        // A fingerprint no key has changes nothing.
        let mut inputs = super::tests::inputs();
        inputs.remembered = Some("SHA256:nothing".into());
        assert_eq!(super::order(inputs)[0].step, Step::Own);
    }

    #[test]
    fn identities_only_leaves_out_the_agent_keys() {
        let mut inputs = inputs();
        inputs.identities_only = true;
        // The default file holding C is no longer hidden behind the agent.
        assert_eq!(
            summary(&order(inputs.clone())),
            [
                (Step::Own, "/cfg/id_ed25519".into()),
                (Step::ConfigFile, "/h/.ssh/work".into()),
                (Step::ConfigFile, "/h/.ssh/old_rsa_pem".into()),
                (Step::Default, "/h/.ssh/id_ed25519".into()),
                (Step::Default, "/h/.ssh/id_rsa".into()),
            ]
        );
        // A remembered agent-only key is not used either.
        inputs.defaults.clear();
        inputs.remembered = Some(fingerprint(&public(C)));
        assert!(order(inputs).iter().all(|candidate| candidate.source != Source::Agent));
    }

    #[test]
    fn with_no_key_anywhere_the_list_is_empty() {
        assert!(order(Inputs::default()).is_empty());
    }

    #[test]
    fn a_key_file_gives_its_public_half_without_the_passphrase() {
        let dir = std::env::temp_dir().join(format!("zydra-keyfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("id_ed25519");
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "secret phrase", "-C", "", "-f"])
            .arg(&path)
            .status();
        if !matches!(status, Ok(status) if status.success()) {
            eprintln!("ssh-keygen is not installed; skipped");
            return;
        }
        let with_sidecar = KeyFile::read(&path).unwrap();
        let expected = russh::keys::load_public_key(dir.join("id_ed25519.pub")).unwrap();
        assert_eq!(with_sidecar.public.as_ref().map(PublicKey::key_data), Some(expected.key_data()));
        std::fs::remove_file(dir.join("id_ed25519.pub")).unwrap();
        let without = KeyFile::read(&path).unwrap();
        assert_eq!(without.public.as_ref().map(PublicKey::key_data), Some(expected.key_data()));
        assert!(KeyFile::read(&dir.join("missing")).is_none());

        struct Answers(Vec<&'static str>, Vec<String>);
        impl Prompt for Answers {
            fn passphrase(&mut self, _: &Path) -> Option<String> {
                (!self.0.is_empty()).then(|| self.0.remove(0).to_owned())
            }
            fn interactive(&self) -> bool {
                false
            }
            fn confirm(&mut self, _: &str) -> bool {
                false
            }
            fn notice(&mut self, line: &str) {
                self.1.push(line.to_owned());
            }
        }
        let mut answers = Answers(vec!["wrong", "secret phrase"], Vec::new());
        let key = load_private(&path, &mut answers).unwrap();
        assert_eq!(key.public_key().key_data(), expected.key_data());
        assert_eq!(answers.1.len(), 1, "{:?}", answers.1);
        let mut none = Answers(Vec::new(), Vec::new());
        let error = load_private(&path, &mut none).unwrap_err();
        assert!(format!("{error:#}").contains("no terminal"), "{error:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Windows' own OpenSSH agent (the `ssh-agent` service, what ssh.exe
    /// asks) listens on `\\.\pipe\openssh-ssh-agent`. With no Pageant
    /// running, its keys are the agent's keys.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_openssh_agent_pipe_lists_its_keys_when_pageant_is_not_running() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ServerOptions;
        let Ok(mut server) = ServerOptions::new().first_pipe_instance(true).create(r"\\.\pipe\openssh-ssh-agent") else {
            eprintln!("an OpenSSH agent already holds its pipe here; nothing to test");
            return;
        };
        let blob = public(A).to_bytes().unwrap();
        tokio::spawn(async move {
            server.connect().await.unwrap();
            let mut len = [0; 4];
            while server.read_exact(&mut len).await.is_ok() {
                let mut request = vec![0; u32::from_be_bytes(len) as usize];
                server.read_exact(&mut request).await.unwrap();
                // SSH_AGENTC_REQUEST_IDENTITIES, answered with
                // SSH_AGENT_IDENTITIES_ANSWER holding one key.
                assert_eq!(request, [11]);
                let mut answer = vec![12];
                answer.extend(1u32.to_be_bytes());
                answer.extend((blob.len() as u32).to_be_bytes());
                answer.extend(&blob);
                answer.extend(4u32.to_be_bytes());
                answer.extend(b"test");
                server.write_all(&(answer.len() as u32).to_be_bytes()).await.unwrap();
                server.write_all(&answer).await.unwrap();
            }
        });
        let agent = Agent::connect(None).await.expect("the agent behind the OpenSSH pipe");
        assert_eq!(agent.keys().iter().map(PublicKey::key_data).collect::<Vec<_>>(), vec![public(A).key_data()]);
    }
}

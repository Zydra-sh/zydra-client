// SPDX-License-Identifier: AGPL-3.0-only
//! Updates.
//!
//! - Package managers own their installs: brew, winget, Chocolatey, apt,
//!   rpm, the AUR, Void and Nix installs never replace themselves.
//!   `zydra update` names their command instead ([`how_to_update`]).
//! - Direct installs (dist's shell and PowerShell installers) update with
//!   `zydra update` ([`run`]). It does what axoupdater does, without its
//!   reqwest, aws-lc-rs and `image` dependencies: it reads dist's install
//!   receipt (`<config>/zydra-client/zydra-client-receipt.json`, the file
//!   and fields axoupdater reads), checks that the receipt is for the
//!   running binary, takes the newest version from [`LATEST_URL`], and runs
//!   that release's dist installer with the receipt's install prefix
//!   forced (`CARGO_DIST_FORCE_INSTALL_DIR`, `ZYDRA_CLIENT_INSTALL_DIR`,
//!   `ZYDRA_CLIENT_NO_MODIFY_PATH` as the receipt says).
//! - The nudge ([`nudge`]): at most once a day the client fetches
//!   [`LATEST_URL`] (`{version, minimum}`, a static file in the site
//!   build). While a newer version is known the local menu shows a line,
//!   and the exit shows it at most once a day. It never updates by itself.
//!
//! `ZYDRA_CLIENT_LATEST_URL` and `ZYDRA_CLIENT_INSTALLER_GITHUB_BASE_URL`
//! (the variable dist's installers and axoupdater read too) point both at
//! another server, for tests of a local dist install.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::config::Dirs;

/// The newest release, written by the site build
/// (`frontend/public/client/latest.json`).
pub const LATEST_URL: &str = "https://zydra.sh/client/latest.json";
/// dist's name for the app: the package name. Its receipt, installers and
/// environment variables are named after it.
const APP: &str = "zydra-client";
const APP_ENV: &str = "ZYDRA_CLIENT";
const DOWNLOAD_PAGE: &str = "https://zydra.sh/download";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const DAY: u64 = 24 * 60 * 60;
/// What one check may read: `latest.json` is a few dozen bytes, an
/// installer some tens of KiB.
const MAX_BODY: u64 = 4 * 1024 * 1024;

/// `latest.json`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Latest {
    pub version: String,
    /// The oldest version the server still serves. Not enforced by the
    /// client; the relay would close older clients with
    /// `UNSUPPORTED_VERSION`.
    pub minimum: String,
}

/// Whether `latest` is a newer version than `current` (`MAJOR.MINOR.PATCH`
/// with an optional `-pre` part, which sorts before its release; a
/// leading `v` is allowed). An unreadable version is never newer.
pub fn newer(current: &str, latest: &str) -> bool {
    match (parse(current), parse(latest)) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

/// `(major, minor, patch, is_release, pre)`: a release sorts after its
/// pre-releases.
fn parse(version: &str) -> Option<(u64, u64, u64, bool, String)> {
    let version = version.trim().strip_prefix('v').unwrap_or(version.trim());
    let version = version.split('+').next()?;
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, pre.is_none(), pre.unwrap_or_default().to_owned()))
}

// --- The nudge --------------------------------------------------------

/// What the nudge decided for this launch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Nudge {
    /// The local menu's line while a newer version is known.
    pub menu: Option<String>,
    /// The line to print on exit: the menu's, at most once a day.
    pub exit: Option<String>,
}

/// `<config>/update-check`: `checked=SECONDS shown=SECONDS latest=VERSION`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Check {
    /// When `latest.json` was last fetched (or tried).
    checked: u64,
    /// When the exit last showed the line.
    shown: u64,
    latest: Option<String>,
}

impl Check {
    fn read(path: &Path) -> Self {
        let mut check = Self::default();
        for word in fs::read_to_string(path).unwrap_or_default().split_whitespace() {
            match word.split_once('=') {
                Some(("checked", value)) => check.checked = value.parse().unwrap_or(0),
                Some(("shown", value)) => check.shown = value.parse().unwrap_or(0),
                Some(("latest", value)) if parse(value).is_some() => check.latest = Some(value.to_owned()),
                _ => {}
            }
        }
        check
    }

    fn text(&self) -> String {
        format!("checked={} shown={} latest={}\n", self.checked, self.shown, self.latest.as_deref().unwrap_or_default())
    }
}

/// The nudge at `now` (seconds since the epoch): `fetch` runs at most once
/// a day (a failed fetch counts, so an offline launch does not retry each
/// time), a newer version it found gives the menu line, and the exit line
/// shows at most once a day. A clock that went back counts as a day later.
pub fn nudge(dirs: &Dirs, now: u64, fetch: impl FnOnce() -> Result<Latest, String>) -> Nudge {
    let path = dirs.config.join("update-check");
    let before = Check::read(&path);
    let mut check = before.clone();
    let due = |at: u64| now < at || now - at >= DAY;
    if due(check.checked) {
        check.checked = now;
        match fetch() {
            Ok(latest) if parse(&latest.version).is_some() => check.latest = Some(latest.version),
            Ok(latest) => crate::session::log(format_args!("{LATEST_URL}: unreadable version {:?}", latest.version)),
            Err(error) => crate::session::log(format_args!("update check: {error}")),
        }
    }
    let mut nudge = Nudge::default();
    if let Some(latest) = check.latest.as_deref().filter(|latest| newer(CURRENT, latest)) {
        let line = format!("zydra {latest} is out (this is {CURRENT}): {}", how_to_update(&install()));
        if due(check.shown) {
            check.shown = now;
            nudge.exit = Some(line.clone());
        }
        nudge.menu = Some(line);
    }
    if check != before
        && let Err(error) = dirs.write_private(&path, check.text().as_bytes())
    {
        crate::session::log(format_args!("could not write {}: {error}", path.display()));
    }
    nudge
}

/// The nudge for this launch, on a thread of its own so a slow network
/// never holds the start. `ZYDRA_NO_UPDATE_CHECK=1` or `update_check =
/// false` in `config.toml` turns it off.
pub fn spawn_nudge() -> std::sync::mpsc::Receiver<Nudge> {
    let (sender, receiver) = std::sync::mpsc::channel();
    if env::var_os("ZYDRA_NO_UPDATE_CHECK").is_some_and(|value| value == "1") {
        return receiver;
    }
    let spawned = std::thread::Builder::new().name("zydra-update".into()).spawn(move || {
        let Some(dirs) = Dirs::locate() else { return };
        if !wanted(&dirs.config.join(crate::settings::FILE)) {
            return;
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs()).unwrap_or(0);
        let _ = sender.send(nudge(&dirs, now, fetch_latest));
    });
    if let Err(error) = spawned {
        crate::session::log(format_args!("update check: {error}"));
    }
    receiver
}

/// Whether `config` (`config.toml`) leaves the update check on.
fn wanted(config: &Path) -> bool {
    crate::settings::load(config).settings.update_check
}

/// Fetches and reads `latest.json`.
pub fn fetch_latest() -> Result<Latest, String> {
    let url = env::var(format!("{APP_ENV}_LATEST_URL")).unwrap_or_else(|_| LATEST_URL.into());
    let body = get(&url)?;
    serde_json::from_slice(&body).map_err(|error| format!("{url}: {error}"))
}

/// An HTTPS client on rustls with ring (the crypto russh uses) and
/// Mozilla's roots built in. rustls marks its ring provider deprecated for
/// lacking post-quantum key exchange, which only its aws-lc-rs provider
/// has; this client fetches public files over TLS 1.3 with X25519, and
/// the cross builds stay free of aws-lc-rs's C build.
#[allow(deprecated)]
pub(crate) fn agent(timeout: Duration) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .user_agent(concat!("zydra/", env!("CARGO_PKG_VERSION")))
        .build();
    ureq::Agent::new_with_config(config)
}

fn get(url: &str) -> Result<Vec<u8>, String> {
    let mut response = agent(Duration::from_secs(30)).get(url).call().map_err(|error| format!("{url}: {error}"))?;
    response.body_mut().with_config().limit(MAX_BODY).read_to_vec().map_err(|error| format!("{url}: {error}"))
}

// --- How this copy was installed ---------------------------------------

/// dist's install receipt: the fields `zydra update` needs, of those
/// axoupdater reads.
#[derive(Clone, Debug, Deserialize)]
pub struct Receipt {
    pub install_prefix: PathBuf,
    pub source: Source,
    /// Absent in receipts before dist 0.23, which always changed the path.
    #[serde(default = "yes")]
    pub modify_path: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize)]
pub struct Source {
    pub app_name: String,
    pub name: String,
    pub owner: String,
    pub release_type: String,
}

/// How the running binary was installed.
#[derive(Clone, Debug)]
pub enum Install {
    /// dist's shell or PowerShell installer, with its receipt.
    Direct(Receipt),
    /// A package manager, by the binary's path.
    Managed(Manager),
    /// Unknown: the download page.
    Unknown,
}

/// The package managers zydra comes from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Manager {
    Nix,
    Homebrew,
    Winget,
    Chocolatey,
    Pacman,
    Xbps,
    Apt,
    Dnf,
    Zypper,
}

impl Manager {
    /// Its command that updates zydra.
    fn command(self) -> &'static str {
        match self {
            Self::Nix => "update your Nix profile or configuration (nix profile upgrade, or your flake's NUR input)",
            Self::Homebrew => "brew upgrade zydra",
            Self::Winget => "winget upgrade Zydra.Zydra",
            Self::Chocolatey => "choco upgrade zydra",
            Self::Pacman => "sudo pacman -Syu (zydra-bin from the zydra repository), or makepkg -si with the newest release's PKGBUILD",
            Self::Xbps => "sudo xbps-install -Su zydra",
            Self::Apt => "sudo apt-get update && sudo apt-get install --only-upgrade zydra",
            Self::Dnf => "sudo dnf upgrade zydra",
            Self::Zypper => "sudo zypper update zydra",
        }
    }

    /// Its word in the usage report (`usage::CHANNELS`).
    fn channel(self) -> &'static str {
        match self {
            Self::Nix => "nix",
            Self::Homebrew => "homebrew",
            Self::Winget => "winget",
            Self::Chocolatey => "chocolatey",
            Self::Pacman => "aur",
            Self::Xbps => "void",
            Self::Apt => "apt",
            Self::Dnf | Self::Zypper => "rpm",
        }
    }
}

/// The receipt's possible places, as axoupdater looks: `XDG_CONFIG_HOME`
/// first when set, then `~/.config` (`%LOCALAPPDATA%` on Windows).
fn receipt_paths() -> Vec<PathBuf> {
    let file = format!("{APP}-receipt.json");
    let mut paths = Vec::new();
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|xdg| !xdg.is_empty()) {
        paths.push(PathBuf::from(xdg).join(APP).join(&file));
    }
    let home = if cfg!(windows) { env::var_os("LOCALAPPDATA").map(PathBuf::from) } else { env::home_dir().map(|home| home.join(".config")) };
    paths.extend(home.map(|home| home.join(APP).join(&file)));
    paths
}

/// The receipt, if one names the directory the running binary is in.
fn receipt_for(exe: &Path) -> Option<Receipt> {
    receipt_paths().into_iter().find_map(|path| {
        let receipt: Receipt = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
        receipt_names(&receipt, exe).then_some(receipt)
    })
}

/// Whether `receipt` installed `exe`: the binary's directory, without a
/// final `bin` unless the prefix itself ends in `bin`, is the prefix
/// (axoupdater's `check_receipt_is_for_this_executable`).
fn receipt_names(receipt: &Receipt, exe: &Path) -> bool {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let prefix = canonical(&receipt.install_prefix);
    let Some(mut root) = exe.parent().map(canonical) else { return false };
    if root.file_name().is_some_and(|name| name == "bin") && prefix.file_name().is_none_or(|name| name != "bin") {
        root = root.parent().map(Path::to_path_buf).unwrap_or(root);
    }
    root == prefix
}

/// How the running binary was installed.
pub fn install() -> Install {
    let Ok(exe) = env::current_exe().and_then(|exe| exe.canonicalize()) else { return Install::Unknown };
    match receipt_for(&exe) {
        Some(receipt) => Install::Direct(receipt),
        None => managed(&exe, Path::exists).map_or(Install::Unknown, Install::Managed),
    }
}

/// How the running binary was installed, as the usage report says it: a word
/// of `usage::CHANNELS`.
pub fn channel() -> &'static str {
    match install() {
        Install::Direct(_) => "script",
        Install::Managed(manager) => manager.channel(),
        Install::Unknown => env::current_exe().map_or("other", |exe| unmanaged(&exe, |name| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from))),
    }
}

/// The channel of a binary no receipt or package manager explains: an
/// AppImage, `cargo install` or the MSI, by where it runs from.
fn unmanaged(exe: &Path, var: impl Fn(&str) -> Option<PathBuf>) -> &'static str {
    // The AppImage runtime mounts the image at APPDIR. The variables alone
    // may be another program's: a terminal that is an AppImage itself.
    if var("APPDIR").is_some_and(|mount| exe.starts_with(mount)) {
        return "appimage";
    }
    let cargo = var("CARGO_HOME").or_else(|| Some(var("HOME").or_else(|| var("USERPROFILE"))?.join(".cargo")));
    if cargo.is_some_and(|cargo| exe.parent() == Some(cargo.join("bin").as_path())) {
        return "cargo";
    }
    if exe.to_string_lossy().replace('\\', "/").to_ascii_lowercase().contains("/program files") {
        return "msi";
    }
    "other"
}

/// The package manager that installed `exe`, from where the binary lives
/// and which package tools the system has (`exists`, injected for tests).
fn managed(exe: &Path, exists: impl Fn(&Path) -> bool) -> Option<Manager> {
    let text = exe.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if text.starts_with("/nix/store/") {
        return Some(Manager::Nix);
    }
    if text.contains("/cellar/") || text.contains("/homebrew/") || text.contains("/linuxbrew/") {
        return Some(Manager::Homebrew);
    }
    if text.contains("/winget/") || text.contains("/windowsapps/") {
        return Some(Manager::Winget);
    }
    if text.contains("/chocolatey/") {
        return Some(Manager::Chocolatey);
    }
    if text.starts_with("/usr/bin/") {
        let tools = [
            ("/usr/bin/pacman", Manager::Pacman),
            ("/usr/bin/xbps-install", Manager::Xbps),
            ("/usr/bin/apt-get", Manager::Apt),
            ("/usr/bin/dnf", Manager::Dnf),
            ("/usr/bin/zypper", Manager::Zypper),
        ];
        return tools.into_iter().find(|(tool, _)| exists(Path::new(tool))).map(|(_, manager)| manager);
    }
    None
}

/// What the user runs to update this copy.
pub fn how_to_update(install: &Install) -> String {
    match install {
        Install::Direct(_) => "run zydra update".into(),
        Install::Managed(manager) => manager.command().into(),
        Install::Unknown => format!("get it from {DOWNLOAD_PAGE}"),
    }
}

// --- zydra update -------------------------------------------------------

/// `zydra update`.
pub fn run() -> ExitCode {
    let receipt = match install() {
        Install::Direct(receipt) => receipt,
        Install::Managed(manager) => {
            println!("This zydra was installed by a package manager, which updates it: {}", manager.command());
            return ExitCode::from(1);
        }
        Install::Unknown => {
            println!("This zydra has no install receipt from the zydra installer, so it cannot update itself. Get the newest from {DOWNLOAD_PAGE}");
            return ExitCode::from(1);
        }
    };
    let latest = match fetch_latest() {
        Ok(latest) => latest,
        Err(error) => {
            eprintln!("zydra update: {error}");
            return ExitCode::FAILURE;
        }
    };
    if !newer(CURRENT, &latest.version) {
        println!("zydra {CURRENT} is the newest version.");
        return ExitCode::SUCCESS;
    }
    println!("Updating zydra {CURRENT} to {}...", latest.version);
    match install_release(&receipt, &latest.version) {
        Ok(()) => {
            println!("zydra {} is installed in {}.", latest.version, receipt.install_prefix.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("zydra update: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The address of `version`'s dist installer for this OS, from the
/// receipt's source.
fn installer_url(receipt: &Receipt, version: &str) -> Result<String, String> {
    if receipt.source.release_type != "github" {
        return Err(format!("the receipt's release source {:?} is not GitHub", receipt.source.release_type));
    }
    let base = env::var(format!("{APP_ENV}_INSTALLER_GITHUB_BASE_URL")).unwrap_or_else(|_| "https://github.com".into());
    let extension = if cfg!(windows) { "ps1" } else { "sh" };
    let Source { owner, name, app_name, .. } = &receipt.source;
    Ok(format!("{}/{owner}/{name}/releases/download/v{version}/{app_name}-installer.{extension}", base.trim_end_matches('/')))
}

/// Downloads and runs `version`'s installer into the receipt's prefix.
fn install_release(receipt: &Receipt, version: &str) -> Result<(), String> {
    let url = installer_url(receipt, version)?;
    let script = get(&url)?;
    let dir = env::temp_dir().join(format!("zydra-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    private_dir(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let path = dir.join(if cfg!(windows) { "installer.ps1" } else { "installer.sh" });
    fs::write(&path, &script).map_err(|error| format!("{}: {error}", path.display()))?;
    let result = run_installer(receipt, &path);
    let _ = fs::remove_dir_all(&dir);
    result
}

fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn run_installer(receipt: &Receipt, script: &Path) -> Result<(), String> {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("powershell");
        // Lets the downloaded script run where the default policy refuses
        // scripts; a policy an organisation set still applies.
        command.args(["-ExecutionPolicy", "ByPass", "-File"]).arg(script);
        // PowerShell Core as the parent breaks Windows PowerShell's modules.
        command.env_remove("PSModulePath");
        command
    } else {
        let mut command = Command::new("sh");
        command.arg(script);
        command
    };
    let prefix = &receipt.install_prefix;
    command.env("CARGO_DIST_FORCE_INSTALL_DIR", prefix).env(format!("{APP_ENV}_INSTALL_DIR"), prefix);
    if !receipt.modify_path {
        command.env(format!("{APP_ENV}_NO_MODIFY_PATH"), "1");
    }
    // Windows keeps a running binary from being replaced: move it aside
    // first, back if the installer fails.
    let aside = if cfg!(windows) {
        let exe = env::current_exe().map_err(|error| error.to_string())?;
        let mut previous = exe.clone().into_os_string();
        previous.push(".previous.exe");
        let previous = PathBuf::from(previous);
        fs::rename(&exe, &previous).map_err(|error| format!("move {} aside: {error}", exe.display()))?;
        Some((previous, exe))
    } else {
        None
    };
    let status = command.status();
    let ok = matches!(&status, Ok(status) if status.success());
    if let Some((previous, exe)) = aside
        && !ok
    {
        let _ = fs::rename(previous, exe);
    }
    match status {
        Ok(_) if ok => Ok(()),
        Ok(status) => Err(format!("the installer failed ({status})")),
        Err(error) => Err(format!("could not run the installer: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// `update_check = false` in config.toml keeps the check from running;
    /// a first run (no file yet) or the template leaves it on.
    #[test]
    fn update_check_false_in_config_toml_turns_the_check_off() {
        let dir = env::temp_dir().join(format!("zydra-update-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let config = dir.join("config.toml");
        assert!(wanted(&config), "the first run");
        assert!(wanted(&config), "the template it wrote");
        fs::write(&config, "update_check = false\n").unwrap();
        assert!(!wanted(&config));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn versions_compare_as_semver_with_pre_releases_first() {
        assert!(newer("0.1.0", "0.1.1"));
        assert!(newer("0.1.0", "v0.2.0"));
        assert!(newer("0.9.9", "1.0.0"));
        assert!(newer("0.1.0-beta.1", "0.1.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.1.0-beta.2"));
        assert!(!newer("0.2.0", "0.1.9"));
        assert!(!newer("0.1.0", "x"));
        assert!(!newer("0.1.0", "1.0"));
        assert!(!newer("0.1.0", "1.0.0.0"));
    }

    fn dirs(name: &str) -> Dirs {
        let dir = env::temp_dir().join(format!("zydra-update-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Dirs { config: dir }
    }

    /// The fetch runs at most once a day, the menu line stays while a
    /// newer version is known, and the exit line shows once a day.
    #[test]
    fn the_nudge_checks_and_shows_once_a_day() {
        let dirs = dirs("nudge");
        let fetches = Cell::new(0);
        let serve = |version: &'static str| {
            let fetches = &fetches;
            move || {
                fetches.set(fetches.get() + 1);
                Ok(Latest { version: version.into(), minimum: "0.1.0".into() })
            }
        };
        let start = 1_800_000_000;
        // Nothing newer: no line, and one fetch.
        assert_eq!(nudge(&dirs, start, serve(CURRENT)), Nudge::default());
        assert_eq!(fetches.get(), 1);
        // Later the same day: no fetch, even with a newer release out.
        assert_eq!(nudge(&dirs, start + 3600, serve("99.0.0")), Nudge::default());
        assert_eq!(fetches.get(), 1);
        // A day later: fetched, both lines.
        let day = start + DAY;
        let first = nudge(&dirs, day, serve("99.0.0"));
        assert_eq!(fetches.get(), 2);
        let line = first.menu.clone().expect("a menu line");
        assert!(line.starts_with(&format!("zydra 99.0.0 is out (this is {CURRENT}): ")), "{line}");
        assert_eq!(first.exit.as_deref(), Some(line.as_str()));
        // The rest of that day: the menu line from what was fetched, no
        // fetch, no exit line.
        for later in [day + 1, day + 12 * 3600, day + DAY - 1] {
            assert_eq!(nudge(&dirs, later, || panic!("fetched twice in a day")), Nudge { menu: Some(line.clone()), exit: None });
        }
        // The next day: fetched again and the exit line again.
        assert_eq!(nudge(&dirs, day + DAY, serve("99.0.0")), Nudge { menu: Some(line.clone()), exit: Some(line.clone()) });
        assert_eq!(fetches.get(), 3);
        // A failed fetch counts as the day's check and keeps what was known.
        let failed = nudge(&dirs, day + 2 * DAY, || Err("offline".into()));
        assert_eq!(failed.menu.as_deref(), Some(line.as_str()));
        assert_eq!(nudge(&dirs, day + 2 * DAY + 60, || panic!("retried within the day")).exit, None);
        // A clock set back is a new day.
        assert_eq!(fetches.get(), 3);
        nudge(&dirs, start - 10, serve("99.0.0"));
        assert_eq!(fetches.get(), 4);
        fs::remove_dir_all(&dirs.config).unwrap();
    }

    #[test]
    fn package_manager_installs_name_their_command() {
        let none = |_: &Path| false;
        let managed = |exe: &Path, exists: &dyn Fn(&Path) -> bool| managed(exe, exists).map(Manager::command);
        assert_eq!(managed(Path::new("/opt/homebrew/Cellar/zydra/0.1.0/bin/zydra"), &none), Some("brew upgrade zydra"));
        assert_eq!(managed(Path::new("/home/linuxbrew/.linuxbrew/bin/zydra"), &none), Some("brew upgrade zydra"));
        assert!(managed(Path::new("/nix/store/abc-zydra-0.1.0/bin/zydra"), &none).unwrap().contains("Nix"));
        assert_eq!(
            managed(Path::new(r"C:\Users\u\AppData\Local\Microsoft\WinGet\Packages\Zydra.Zydra_x\zydra.exe"), &none),
            Some("winget upgrade Zydra.Zydra")
        );
        assert_eq!(managed(Path::new(r"C:\ProgramData\chocolatey\lib\zydra\tools\zydra.exe"), &none), Some("choco upgrade zydra"));
        let only = |tool: &'static str| move |path: &Path| path == Path::new(tool);
        assert_eq!(managed(Path::new("/usr/bin/zydra"), &only("/usr/bin/apt-get")), Some("sudo apt-get update && sudo apt-get install --only-upgrade zydra"));
        assert_eq!(managed(Path::new("/usr/bin/zydra"), &only("/usr/bin/xbps-install")), Some("sudo xbps-install -Su zydra"));
        assert!(managed(Path::new("/usr/bin/zydra"), &only("/usr/bin/pacman")).unwrap().contains("zydra-bin"));
        assert_eq!(managed(Path::new("/usr/bin/zydra"), &none), None);
        assert_eq!(managed(Path::new("/home/u/.cargo/bin/zydra"), &|_: &Path| true), None);
    }

    #[test]
    fn the_report_names_how_zydra_was_installed_with_a_listed_word() {
        use zydra_proto::usage::CHANNELS;
        for manager in [Manager::Nix, Manager::Homebrew, Manager::Winget, Manager::Chocolatey, Manager::Pacman, Manager::Xbps, Manager::Apt, Manager::Dnf, Manager::Zypper] {
            assert!(CHANNELS.contains(&manager.channel()), "{manager:?}");
        }
        assert!(CHANNELS.contains(&channel()));
        let cases: [(&str, &[(&str, &str)], &str); 7] = [
            ("/tmp/.mount_zydraX/usr/bin/zydra", &[("APPDIR", "/tmp/.mount_zydraX"), ("HOME", "/home/u")], "appimage"),
            // The terminal is an AppImage, zydra is not.
            ("/home/u/.cargo/bin/zydra", &[("APPDIR", "/tmp/.mount_termX"), ("HOME", "/home/u")], "cargo"),
            ("/opt/cargo/bin/zydra", &[("CARGO_HOME", "/opt/cargo"), ("HOME", "/home/u")], "cargo"),
            ("/home/u/.cargo/bin/zydra", &[("CARGO_HOME", "/opt/cargo"), ("HOME", "/home/u")], "other"),
            (r"C:\Program Files\zydra-client\bin\zydra.exe", &[("USERPROFILE", r"C:\Users\u")], "msi"),
            ("/home/u/bin/zydra", &[("HOME", "/home/u")], "other"),
            ("/home/u/bin/zydra", &[], "other"),
        ];
        for (exe, vars, expected) in cases {
            let var = |name: &str| vars.iter().find(|(known, _)| *known == name).map(|(_, value)| PathBuf::from(value));
            assert_eq!(unmanaged(Path::new(exe), var), expected, "{exe} {vars:?}");
            assert!(CHANNELS.contains(&expected));
        }
    }

    #[test]
    fn a_receipt_names_the_binary_in_its_prefix_or_its_bin() {
        let receipt = |prefix: &str| Receipt {
            install_prefix: prefix.into(),
            source: Source { app_name: APP.into(), name: APP.into(), owner: "o".into(), release_type: "github".into() },
            modify_path: true,
        };
        assert!(receipt_names(&receipt("/nonexistent/u/.cargo"), Path::new("/nonexistent/u/.cargo/bin/zydra")));
        assert!(receipt_names(&receipt("/nonexistent/u/.cargo/bin"), Path::new("/nonexistent/u/.cargo/bin/zydra")));
        assert!(receipt_names(&receipt("/nonexistent/opt/zydra"), Path::new("/nonexistent/opt/zydra/zydra")));
        assert!(!receipt_names(&receipt("/nonexistent/u/.cargo"), Path::new("/usr/bin/zydra")));
        assert_eq!(
            installer_url(&receipt("/x"), "0.2.0").unwrap(),
            format!("https://github.com/o/{APP}/releases/download/v0.2.0/{APP}-installer.{}", if cfg!(windows) { "ps1" } else { "sh" })
        );
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! The launcher's Web browser on the local desktop. The cloud desktop
//! opens pages in WebKit as a pixel window; the local one runs a terminal
//! browser in a window of its own. Carbonyl (Chromium) and Browsh (Firefox)
//! draw the page itself in coloured half blocks, so a page looks like a
//! page in every tier the client has, Kitty or a plain terminal; the text
//! browsers come after them.
//!
//! `Settings::browser` names the command when the user wants another one:
//! `{url}` in it takes the address, else the address goes last. With no
//! setting the first known browser on PATH wins. With none at all the
//! launcher's Web browser row opens a card that says how to add one
//! ([`installs`]).

use std::path::{Path, PathBuf};

use crate::settings::{ZPKM_VIEWS as EMACS_VIEW, zpkm_installed};

/// A browser the launcher can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    /// What the launcher's row and chip call it ("Carbonyl").
    pub label: String,
    /// The command line, `{url}` where the address goes.
    template: String,
}

/// A terminal browser Zydra knows, best first.
struct Known {
    program: &'static str,
    label: &'static str,
    /// Another program it cannot run without (Browsh drives Firefox).
    needs: Option<&'static str>,
    template: &'static str,
}

const KNOWN: [Known; 8] = [
    Known { program: "terminal-browser", label: "terminal-browser", needs: None, template: "terminal-browser open {url}" },
    Known { program: "carbonyl", label: "Carbonyl", needs: None, template: "carbonyl {url}" },
    Known { program: "browsh", label: "Browsh", needs: Some("firefox"), template: "browsh --startup-url {url}" },
    Known { program: "cha", label: "Chawan", needs: None, template: "cha {url}" },
    Known { program: "w3m", label: "w3m", needs: None, template: "w3m {url}" },
    Known { program: "lynx", label: "Lynx", needs: None, template: "lynx {url}" },
    Known { program: "elinks", label: "ELinks", needs: None, template: "elinks {url}" },
    Known { program: "links", label: "Links", needs: None, template: "links {url}" },
];

/// Where the browser starts when nothing is typed, and where a query that
/// is not an address goes: Google, as the cloud's launcher searches.
pub const START_PAGE: &str = "https://www.google.com/";
const SEARCH_URL: &str = "https://www.google.com/search?q=";

impl Browser {
    /// The browser the launcher runs: the setting's command when there is
    /// one, else the first known browser on PATH.
    pub fn find(setting: &str) -> Option<Self> {
        Self::find_in(setting, &|program| on_path(program).is_some())
    }

    fn find_in(setting: &str, installed: &dyn Fn(&str) -> bool) -> Option<Self> {
        let setting = setting.trim();
        if !setting.is_empty() {
            let program = super::program_name(setting);
            let label = KNOWN.iter().find(|known| known.program == program).map_or(program, |known| known.label);
            let template = if setting.contains("{url}") { setting.to_owned() } else { format!("{setting} {{url}}") };
            return Some(Self { label: label.to_owned(), template });
        }
        KNOWN
            .iter()
            .find(|known| installed(known.program) && known.needs.is_none_or(installed))
            .map(|known| Self { label: known.label.to_owned(), template: known.template.to_owned() })
    }

    /// The command line that opens `url`, the address quoted for the shell.
    pub fn command(&self, url: &str) -> String {
        self.template.replace("{url}", &shell_quote(url))
    }
}

/// What the launcher's field means as an address: an `http(s)` URL as
/// typed, or a host-looking word with `https://` before it. None for
/// anything else (a search, or a command).
pub fn address(query: &str) -> Option<String> {
    let query = query.trim();
    if query.is_empty() || query.chars().any(|char| char.is_whitespace() || char.is_control()) {
        return None;
    }
    let lowered = query.to_ascii_lowercase();
    if let Some(rest) = lowered.strip_prefix("https://").or_else(|| lowered.strip_prefix("http://")) {
        return (!rest.is_empty()).then(|| query.to_owned());
    }
    let host = query.split(['/', '?', '#']).next().unwrap_or("");
    let host_name = host.rsplit_once(':').map_or(host, |(name, port)| if port.chars().all(|char| char.is_ascii_digit()) { name } else { host });
    let dotted = host_name.split('.').count() >= 2 && host_name.split('.').all(|label| !label.is_empty() && label.chars().all(|char| char.is_alphanumeric() || char == '-'));
    let local = host_name.eq_ignore_ascii_case("localhost");
    let tld_alpha = host_name.rsplit('.').next().is_some_and(|tld| tld.chars().any(|char| char.is_alphabetic()) || host_name.split('.').count() == 4);
    if (dotted && tld_alpha) || local {
        let url = format!("https://{query}");
        return Some(if url[8..].contains('/') { url } else { format!("{url}/") });
    }
    None
}

/// How the launcher shows an address: without its trailing slash, as the
/// cloud's rows do.
pub fn display(url: &str) -> &str {
    url.strip_suffix('/').unwrap_or(url)
}

/// The host part of an address, for a row's note.
pub fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// A Google search for `query`.
pub fn search(query: &str) -> String {
    let mut url = String::from(SEARCH_URL);
    for byte in query.trim().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => url.push(char::from(byte)),
            b' ' => url.push('+'),
            byte => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// One way to install a browser, as the card lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    /// The package manager, the row's chip ("nix").
    pub manager: &'static str,
    /// The command the user runs.
    pub line: &'static str,
    /// What it gets them.
    pub what: &'static str,
}

/// terminal-browser (zenbu): real Chromium pixels, drawn through the
/// window (`mux::embed`). Its installer's Electron build needs the usual
/// Linux libraries; on NixOS the desktop gets them from nixpkgs when `nix`
/// is here (`mux::compat`), else they need `programs.nix-ld`.
const TERMINAL_BROWSER: Install = Install { manager: "curl", line: "curl -fsSL https://terminal-browser.sh/install | bash", what: "terminal-browser: Chromium, real pixels" };
const TERMINAL_BROWSER_NIXOS: Install =
    Install { manager: "curl", line: "curl -fsSL https://terminal-browser.sh/install | bash", what: "terminal-browser: Chromium, real pixels (its libraries come from nixpkgs)" };
const TERMINAL_BROWSER_NIXOS_NO_NIX: Install =
    Install { manager: "curl", line: "curl -fsSL https://terminal-browser.sh/install | bash", what: "terminal-browser: Chromium, real pixels (needs programs.nix-ld)" };
const TERMINAL_BROWSER_BREW: Install = Install { manager: "brew", line: "brew install terminal-browser", what: "terminal-browser: Chromium, real pixels" };
const TERMINAL_BROWSER_WSL: Install = Install { manager: "WSL", line: "curl -fsSL https://terminal-browser.sh/install | bash", what: "terminal-browser: in WSL, Chromium, real pixels" };
const NIX: [Install; 2] = [
    Install { manager: "nix", line: "nix profile install nixpkgs#browsh nixpkgs#firefox", what: "Browsh: Firefox, the page in colour" },
    Install { manager: "nix", line: "nix profile install nixpkgs#chawan", what: "Chawan: light, text and pictures" },
];
const NPM: Install = Install { manager: "npm", line: "npm install --global carbonyl", what: "Carbonyl: Chromium, the page in colour" };
const APT: [Install; 2] = [
    Install { manager: "apt", line: "sudo apt install nodejs npm && sudo npm install --global carbonyl", what: "Carbonyl: Chromium, the page in colour" },
    Install { manager: "apt", line: "sudo apt install w3m", what: "w3m: text only" },
];
const BREW: [Install; 2] = [
    Install { manager: "brew", line: "brew install node && npm install --global carbonyl", what: "Carbonyl: Chromium, the page in colour" },
    Install { manager: "brew", line: "brew install chawan", what: "Chawan: light, text and pictures" },
];
const WINGET: [Install; 2] = [
    Install { manager: "winget", line: "winget install OpenJS.NodeJS.LTS; npm install --global carbonyl", what: "Carbonyl: Chromium, the page in colour" },
    Install { manager: "winget", line: "winget install browsh.browsh Mozilla.Firefox", what: "Browsh: Firefox, the page in colour" },
];

/// The ways to install a browser on this computer: terminal-browser first
/// everywhere, then the terminal browsers of the package managers it has;
/// every one this OS has when none is found. NixOS gets no npm row:
/// Carbonyl's Chromium is a generic Linux build that does not start there.
pub fn installs() -> Vec<Install> {
    installs_for(std::env::consts::OS, Path::new("/etc/NIXOS").exists(), &|program| on_path(program).is_some())
}

fn installs_for(os: &str, nixos: bool, installed: &dyn Fn(&str) -> bool) -> Vec<Install> {
    let mut rows = Vec::new();
    match os {
        "macos" => {
            rows.push(TERMINAL_BROWSER_BREW);
            rows.push(TERMINAL_BROWSER);
            rows.extend(BREW);
        }
        "windows" => {
            rows.push(TERMINAL_BROWSER_WSL);
            rows.extend(WINGET);
        }
        _ => {
            rows.push(match (nixos, installed("nix")) {
                (false, _) => TERMINAL_BROWSER,
                (true, true) => TERMINAL_BROWSER_NIXOS,
                (true, false) => TERMINAL_BROWSER_NIXOS_NO_NIX,
            });
            if !nixos && installed("brew") {
                rows.push(TERMINAL_BROWSER_BREW);
            }
            let before = rows.len();
            if nixos || installed("nix") {
                rows.extend(NIX);
            }
            if !nixos && installed("npm") {
                rows.push(NPM);
            }
            if !nixos && installed("apt") {
                rows.extend(APT.iter().filter(|install| !(installed("npm") && install.line.contains("carbonyl"))).cloned());
            }
            if !nixos && installed("brew") {
                rows.extend(BREW);
            }
            if rows.len() == before {
                rows.extend(NIX);
                rows.push(NPM);
                rows.extend(APT.iter().skip(1).cloned());
            }
        }
    }
    rows
}

/// The full path of `program` on PATH, when it is an executable file there.
pub fn on_path(program: &str) -> Option<PathBuf> {
    if program.is_empty() || program.contains('/') {
        return None;
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(program)).find(|path| {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    })
}

/// `text` as one shell word.
fn shell_quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|char| char.is_ascii_alphanumeric() || "-_./:=@%+,".contains(char)) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// A terminal app the cloud launcher has a row for, found on PATH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub label: &'static str,
    /// The program that runs, the row's note.
    pub program: String,
}

/// The cloud launcher's rows that have a terminal app here, each with the
/// first one installed: Code (terminal-code, `tode`, VS Code drawn through
/// the window as the cloud desktop ships it; an empty program when it is
/// not installed: the row opens the card that says how to add it), Files,
/// Git and System monitor, then Notes, Calendar and Inbox where ZPKM's
/// Emacs is installed, and Brain (`zydra brain`, this program).
pub fn apps() -> Vec<App> {
    let mut apps = Vec::new();
    let mut add = |label: &'static str, program: Option<String>| {
        if let Some(program) = program {
            apps.push(App { label, program });
        }
    };
    let first = |candidates: &[&str]| candidates.iter().find(|program| on_path(program).is_some()).map(|program| (*program).to_owned());
    add("Code", Some(first(&["tode"]).unwrap_or_default()));
    add("Files", first(&["yazi", "lf", "nnn", "ranger", "broot", "mc"]));
    add("Git", first(&["lazygit", "gitui", "tig"]));
    add("System monitor", first(&["btop", "btm", "htop", "top"]));
    // ZPKM's Emacs views (the zpkm-emacs package): each starts the zydra
    // daemon when none answers. ZPKM's Brain: the notes as a turning 3D
    // graph, drawn by this program. Plain Zydra has neither.
    if zpkm_installed() {
        for (label, view) in [("Notes", "notes"), ("Calendar", "calendar"), ("Inbox", "inbox")] {
            add(label, Some(format!("{EMACS_VIEW} {view}")));
        }
        add("Brain", brain_command());
    }
    apps
}

/// The Calendar view as a command line, where ZPKM is installed.
pub fn calendar_command() -> Option<String> {
    zpkm_installed().then(|| format!("{EMACS_VIEW} calendar"))
}

/// `zydra brain` as a command line: by name when PATH finds this program,
/// else by its path.
pub fn brain_command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    if on_path("zydra").is_some_and(|found| found.canonicalize().ok() == exe.canonicalize().ok()) {
        return Some("zydra brain".to_owned());
    }
    let path = exe.to_str()?;
    Some(if path.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/._-+".contains(&byte)) { format!("{path} brain") } else { format!("'{}' brain", path.replace('\'', "'\\''")) })
}

/// Which of ZPKM's views a launch line runs: "calendar" for the Calendar
/// view, "brain" for `zydra brain` (by name or by path). A provider client
/// (the native window) places them by it (`ProvidedWindow::app`).
pub fn zpkm_view(line: &str) -> Option<&'static str> {
    let line = line.trim();
    if line == format!("{EMACS_VIEW} calendar") {
        return Some("calendar");
    }
    let program = line.strip_suffix(" brain")?.trim_matches('\'');
    (program.rsplit('/').next() == Some("zydra")).then_some("brain")
}

/// Editors installed here, the user's `$VISUAL` and `$EDITOR` first: the
/// Code card's other rows.
pub fn editors() -> Vec<String> {
    let named = ["VISUAL", "EDITOR"].into_iter().filter_map(|name| std::env::var(name).ok()).map(|value| super::program_name(&value).to_owned());
    let mut found: Vec<String> = Vec::new();
    for program in named.chain(["hx", "nvim", "vim", "micro", "nano"].map(str::to_owned)) {
        if on_path(&program).is_some() && !found.contains(&program) {
            found.push(program);
        }
    }
    found
}

/// How to install terminal-code (`tode`), as the Code card lists it; with
/// tode installed on a NixOS that cannot start the code-server tode
/// downloads ([`tode_lacks_code_server`]), nixpkgs' code-server instead.
pub fn code_installs() -> Vec<Install> {
    if on_path("tode").is_some() && tode_lacks_code_server() {
        return vec![Install { manager: "nix", line: "nix profile install nixpkgs#code-server", what: "code-server from nixpkgs, for tode on NixOS" }];
    }
    let line = "curl -fsSL https://tode.sh/install | bash";
    let install = |manager, what| Install { manager, line, what };
    vec![match std::env::consts::OS {
        "windows" => install("WSL", "terminal-code: in WSL, VS Code drawn in the window"),
        "linux" if Path::new("/etc/NIXOS").exists() => install("curl", "terminal-code: VS Code drawn in the window (needs programs.nix-ld)"),
        _ => install("curl", "terminal-code: VS Code drawn in the window"),
    }]
}

/// NixOS runs no generic Linux binary unless `programs.nix-ld` is on: the
/// loader at the usual path is then nix-ld, else a stub that refuses.
fn nixos_without_nix_ld() -> bool {
    Path::new("/etc/NIXOS").exists() && !std::fs::canonicalize("/lib64/ld-linux-x86-64.so.2").is_ok_and(|loader| loader.to_string_lossy().contains("nix-ld"))
}

/// The code-server tode should run, for `TODE_CODE_SERVER` in every window:
/// on NixOS the one tode downloads is a generic Linux build, so nixpkgs'
/// `code-server` on PATH takes its place. None when the user set
/// `TODE_CODE_SERVER` already, on other systems, or with none on PATH.
pub fn tode_code_server() -> Option<PathBuf> {
    if std::env::var_os("TODE_CODE_SERVER").is_some() || !Path::new("/etc/NIXOS").exists() {
        return None;
    }
    on_path("code-server")
}

/// tode would fetch a code-server that cannot start here: NixOS without
/// nix-ld, no `TODE_CODE_SERVER` and no `code-server` on PATH. The Code
/// row opens the card that says so.
pub fn tode_lacks_code_server() -> bool {
    std::env::var_os("TODE_CODE_SERVER").is_none() && nixos_without_nix_ld() && on_path("code-server").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ZPKM's views go by their launch lines, Brain by name or by path.
    #[test]
    fn zpkm_views_are_known_by_their_launch_lines() {
        assert_eq!(zpkm_view("zydra-emacs-view calendar"), Some("calendar"));
        assert_eq!(zpkm_view("zydra brain"), Some("brain"));
        assert_eq!(zpkm_view("/nix/store/x-zydra/bin/zydra brain"), Some("brain"));
        assert_eq!(zpkm_view("'/home/a b/zydra' brain"), Some("brain"));
        for other in ["zydra-emacs-view notes", "htop", "bash", "notzydra brain", ""] {
            assert_eq!(zpkm_view(other), None, "{other}");
        }
    }

    #[test]
    fn the_setting_wins_then_the_first_known_browser_on_path() {
        let none = |_: &str| false;
        assert_eq!(Browser::find_in("", &none), None);
        let browser = Browser::find_in("", &|program| matches!(program, "w3m" | "cha"));
        assert_eq!(browser.as_ref().map(|browser| browser.label.as_str()), Some("Chawan"));
        assert_eq!(browser.unwrap().command("https://example.com/"), "cha https://example.com/");
        // Browsh needs Firefox.
        assert_eq!(Browser::find_in("", &|program| program == "browsh").map(|browser| browser.label), None);
        let browsh = Browser::find_in("", &|program| matches!(program, "browsh" | "firefox")).unwrap();
        assert_eq!(browsh.command("https://a.b/?q=x y"), "browsh --startup-url 'https://a.b/?q=x y'");
        // A setting runs as written, the address last or at {url}.
        let set = Browser::find_in("/opt/carbonyl/carbonyl --zoom=50", &none).unwrap();
        assert_eq!((set.label.as_str(), set.command("https://x.org/").as_str()), ("Carbonyl", "/opt/carbonyl/carbonyl --zoom=50 https://x.org/"));
        let placed = Browser::find_in("mybrowser --open {url} --new-tab", &none).unwrap();
        assert_eq!((placed.label.as_str(), placed.command("https://x.org/").as_str()), ("mybrowser", "mybrowser --open https://x.org/ --new-tab"));
        assert_eq!(placed.command("https://x.org/'; rm -rf ~"), "mybrowser --open 'https://x.org/'\\''; rm -rf ~' --new-tab");
    }

    #[test]
    fn addresses_searches_and_commands_are_told_apart() {
        assert_eq!(address("example.com").as_deref(), Some("https://example.com/"));
        assert_eq!(address("docs.rs/serde").as_deref(), Some("https://docs.rs/serde"));
        assert_eq!(address("http://localhost:8080/x").as_deref(), Some("http://localhost:8080/x"));
        assert_eq!(address("localhost:3000").as_deref(), Some("https://localhost:3000/"));
        assert_eq!(address("HTTPS://Example.com").as_deref(), Some("HTTPS://Example.com"));
        assert_eq!(address("192.168.1.1").as_deref(), Some("https://192.168.1.1/"));
        for not in ["", "htop", "cargo test", "rust book", "python3.12", "1.5", "https://", "a..b"] {
            assert_eq!(address(not), None, "{not}");
        }
        assert_eq!(search("rust & tokio"), "https://www.google.com/search?q=rust+%26+tokio");
        assert_eq!((display("https://a.org/"), host("https://a.org/x?y")), ("https://a.org", "a.org"));
    }

    #[test]
    fn the_card_lists_this_computers_package_managers() {
        let has = |set: &'static [&'static str]| move |program: &str| set.contains(&program);
        let first_is_terminal_browser = |rows: &[Install]| rows.first().is_some_and(|install| install.what.starts_with("terminal-browser"));
        let nixos = installs_for("linux", true, &has(&["nix", "npm"]));
        assert!(first_is_terminal_browser(&nixos) && nixos[0].what.contains("nixpkgs"), "{nixos:?}");
        let nixos_without_nix = installs_for("linux", true, &has(&["npm"]));
        assert!(nixos_without_nix[0].what.contains("nix-ld"), "{nixos_without_nix:?}");
        assert!(nixos[1..].iter().all(|install| install.manager == "nix"), "{nixos:?}");
        let debian = installs_for("linux", false, &has(&["apt"]));
        assert_eq!(debian.iter().map(|install| install.manager).collect::<Vec<_>>(), ["curl", "apt", "apt"]);
        assert!(debian[1].line.contains("npm install --global carbonyl"));
        let debian_npm = installs_for("linux", false, &has(&["apt", "npm"]));
        assert_eq!(debian_npm[1..].iter().map(|install| install.line).collect::<Vec<_>>(), ["npm install --global carbonyl", "sudo apt install w3m"]);
        let bare = installs_for("linux", false, &has(&[]));
        assert!(first_is_terminal_browser(&bare));
        assert!(bare.iter().any(|install| install.manager == "nix") && bare.iter().any(|install| install.manager == "apt"));
        let mac = installs_for("macos", false, &has(&[]));
        assert_eq!(mac[0].line, "brew install terminal-browser");
        let windows = installs_for("windows", false, &has(&[]));
        assert!(windows[0].manager == "WSL" && windows[1..].iter().all(|install| install.manager == "winget"), "{windows:?}");
    }
}

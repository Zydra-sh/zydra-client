// SPDX-License-Identifier: AGPL-3.0-only
//! The launcher's Apps rows: the GUI apps this computer's desktop entries
//! list (`*.desktop` in the XDG `applications` directories, the user's
//! first), when GUI apps open in tiles by capture (`mux/capture`), and how
//! to install the Xvfb they run on.

use std::collections::BTreeSet;
use std::io::Read;

use super::browser::{Install, on_path};
use super::cloud::{MAX_ENTRY_BYTES, application_dirs};

/// One GUI app a desktop entry lists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopApp {
    pub name: String,
    /// `GenericName`, else `Comment`; empty when it has neither.
    pub note: String,
    /// `Exec` as a POSIX shell line: its arguments unquoted by the desktop
    /// entry rules, field codes (`%u`, `%F` ...) out, each quoted again,
    /// for `/bin/sh -c 'exec ...'`.
    pub command: String,
    /// `Icon`: a name in the icon theme, or an absolute path.
    pub icon: String,
}

/// How to install Xvfb, which apps in tiles run on: the rows for the
/// package managers here (the GUI apps card, [`super::Menu::gui_help`]).
pub fn xvfb_installs() -> Vec<Install> {
    xvfb_installs_for(std::path::Path::new("/etc/NIXOS").exists(), &|program| on_path(program).is_some())
}

fn xvfb_installs_for(nixos: bool, installed: &dyn Fn(&str) -> bool) -> Vec<Install> {
    let what = "Xvfb: a private X display for apps";
    if nixos {
        return vec![Install { manager: "nix", line: "nix profile install nixpkgs#xvfb", what }];
    }
    let rows = [
        ("apt", Install { manager: "apt", line: "sudo apt install xvfb", what }),
        ("dnf", Install { manager: "dnf", line: "sudo dnf install xorg-x11-server-Xvfb", what }),
        ("pacman", Install { manager: "pacman", line: "sudo pacman -S xorg-server-xvfb", what }),
        ("zypper", Install { manager: "zypper", line: "sudo zypper install xorg-x11-server-Xvfb", what }),
        ("nix", Install { manager: "nix", line: "nix profile install nixpkgs#xvfb", what }),
    ];
    rows.into_iter().filter(|(program, _)| installed(program)).map(|(_, install)| install).collect()
}

/// Every GUI app the desktop entries list, by name, each desktop id once
/// (the user's own entry hides a system one of the same file name).
pub fn desktop_apps() -> Vec<DesktopApp> {
    let mut seen = BTreeSet::new();
    let mut apps = Vec::new();
    for dir in application_dirs() {
        let Ok(listing) = std::fs::read_dir(&dir) else { continue };
        for entry in listing.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "desktop") || !seen.insert(entry.file_name()) {
                continue;
            }
            let mut text = String::new();
            if std::fs::File::open(&path).and_then(|file| file.take(MAX_ENTRY_BYTES).read_to_string(&mut text)).is_ok()
                && let Some(app) = parse(&text)
            {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|app| app.name.to_lowercase());
    apps.dedup_by(|a, b| a.name == b.name && a.command == b.command);
    apps
}

/// A desktop entry's app, when it is one shown in menus that runs outside
/// a terminal.
fn parse(text: &str) -> Option<DesktopApp> {
    let mut in_entry = false;
    let (mut name, mut generic, mut comment, mut exec, mut icon) = (None, None, None, None, None);
    let mut shown = true;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| in_entry) else { continue };
        let value = value.trim();
        match key.trim() {
            "Name" => name = Some(unescape(value)),
            "GenericName" => generic = Some(unescape(value)),
            "Comment" => comment = Some(unescape(value)),
            "Exec" => exec = Some(unescape(value)),
            "Icon" => icon = Some(unescape(value)),
            "Type" => shown &= value == "Application",
            "Terminal" | "NoDisplay" | "Hidden" => shown &= !value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    let args = exec_args(&exec?)?;
    if !shown || args.is_empty() {
        return None;
    }
    let command = args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ");
    Some(DesktopApp { name: name?, note: generic.or(comment).unwrap_or_default(), command, icon: icon.unwrap_or_default() })
}

/// A desktop entry string value's escapes: `\s`, `\n`, `\t`, `\r`, `\\`.
fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(char) = chars.next() {
        if char != '\\' {
            out.push(char);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `Exec`'s arguments by the desktop entry rules: separated by spaces, a
/// double-quoted one may hold spaces and `\"`, `` \` ``, `\$`, `\\`; field
/// codes go (`%f %F %u %U` and the deprecated ones, `%i %c %k` too: the
/// app opens with no file and its own icon), `%%` is a `%`. None for a
/// quote left open.
fn exec_args(exec: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut chars = exec.chars().peekable();
    loop {
        while chars.next_if(|char| *char == ' ' || *char == '\t').is_some() {}
        let Some(&first) = chars.peek() else { break };
        let mut arg = String::new();
        if first == '"' {
            chars.next();
            loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => arg.push(chars.next()?),
                    char => arg.push(char),
                }
            }
            args.push(arg);
            continue;
        }
        let mut field_code = false;
        while let Some(char) = chars.next_if(|char| *char != ' ' && *char != '\t') {
            if char == '%' {
                match chars.next() {
                    Some('%') => arg.push('%'),
                    Some(_) => field_code = true,
                    None => {}
                }
                continue;
            }
            arg.push(char);
        }
        // A field code alone is no argument at all.
        if !(field_code && arg.is_empty()) {
            args.push(arg);
        }
    }
    Some(args)
}

/// One argument for a POSIX shell: as it is when it holds only safe
/// characters, else in single quotes.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|char| char.is_ascii_alphanumeric() || "_@%+=:,./-".contains(char)) {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_entry_gives_a_name_a_note_an_icon_and_its_command_without_field_codes() {
        let firefox = "[Desktop Entry]\nType=Application\nName=Firefox\nGenericName=Web Browser\nComment=Browse the Web\nIcon=firefox\nExec=firefox --name firefox %U\n\n[Desktop Action new-window]\nName=New Window\nExec=firefox --new-window %U\n";
        assert_eq!(parse(firefox), Some(DesktopApp { name: "Firefox".into(), note: "Web Browser".into(), command: "firefox --name firefox".into(), icon: "firefox".into() }));
        assert_eq!(parse("[Desktop Entry]\nName=Top\nExec=htop\nTerminal=true\n"), None, "a terminal app");
        assert_eq!(parse("[Desktop Entry]\nName=Helper\nExec=helper\nNoDisplay=true\n"), None, "hidden from menus");
        assert_eq!(parse("[Desktop Entry]\nType=Link\nName=Site\nExec=x\n"), None);
        assert_eq!(exec_args("app --rate 100%% %f"), Some(vec!["app".into(), "--rate".into(), "100%".into()]));
        assert_eq!(exec_args("app \"open"), None, "a quote left open");
    }

    /// Emacs's client entry (as nixpkgs ships it): a `sh -c` script in
    /// double quotes with escaped quotes and dollars. Taken word by word
    /// it was a broken script that ended at once.
    #[test]
    fn a_quoted_exec_runs_as_one_argument_and_its_escapes_are_undone() {
        let entry = r#"[Desktop Entry]
Name=Emacs (Client)
Exec=sh -c "if [ -n \\"\\$*\\" ]; then exec emacsclient --alternate-editor= --display=\\"\\$DISPLAY\\" \\"\\$@\\"; else exec emacsclient --alternate-editor= --create-frame; fi" sh %F
Icon=emacs
Type=Application
"#;
        let app = parse(entry).unwrap();
        let script = r#"if [ -n "$*" ]; then exec emacsclient --alternate-editor= --display="$DISPLAY" "$@"; else exec emacsclient --alternate-editor= --create-frame; fi"#;
        assert_eq!(exec_args(&unescape(r#"sh -c "if [ -n \\"\\$*\\" ]; then x; fi" sh %F"#)), Some(vec!["sh".into(), "-c".into(), r#"if [ -n "$*" ]; then x; fi"#.into(), "sh".into()]));
        assert_eq!(app.command, format!("sh -c '{script}' sh"));
        assert_eq!(app.icon, "emacs");
        assert_eq!(shell_quote("it's"), r#"'it'\''s'"#);
    }

    #[test]
    fn xvfb_installs_name_the_package_managers_found_here() {
        assert_eq!(xvfb_installs_for(true, &|_| false).iter().map(|install| install.line).collect::<Vec<_>>(), ["nix profile install nixpkgs#xvfb"]);
        let debian = xvfb_installs_for(false, &|program| program == "apt");
        assert_eq!(debian.iter().map(|install| install.line).collect::<Vec<_>>(), ["sudo apt install xvfb"]);
        assert!(xvfb_installs_for(false, &|_| false).is_empty());
    }
}

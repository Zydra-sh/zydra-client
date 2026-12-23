// SPDX-License-Identifier: AGPL-3.0-only
//! Prebuilt pixel apps on NixOS. terminal-browser and tode install a
//! generic Linux Electron that needs glib, NSS, GTK, the X11 libraries and
//! more. NixOS runs such a binary only through nix-ld, with the libraries
//! `programs.nix-ld.libraries` lists, and the default list has none of
//! these: the owner's terminal-browser ended with status 127, "libglib-2.0.so.0:
//! cannot open shared object file". Without nix-ld at all, NixOS's stub
//! loader refuses every such binary.
//!
//! The desktop runs these apps through `zydra compat-run PROGRAM ARGS...`,
//! which needs no change to the NixOS configuration:
//! 1. It finds the app's Electron binary ([`electron_of`]). With nix-ld it
//!    asks the loader which libraries it cannot find (`ldd`'s trace);
//!    none missing: the app runs as it is.
//! 2. Otherwise it uses one environment from nixpkgs with everything
//!    Electron loads, its glibc, nix-ld and bubblewrap ([`LIBS_NIX`]),
//!    built with `nix build` the first time (its progress shows in the
//!    window) and kept under a GC root in `~/.local/state/zydra/compat`,
//!    so later starts take no time.
//! 3. With nix-ld, the app gets `NIX_LD` (that glibc's loader, so the
//!    libraries and the C library match) and `NIX_LD_LIBRARY_PATH` (those
//!    libraries first, the user's after). With the stub loader, it runs in
//!    a bubblewrap mount namespace where `/lib64/ld-linux-x86-64.so.2` is
//!    nix-ld. Both pass to every process the app starts.
//!
//! When `nix` is missing too, the app runs as it is and its window keeps
//! the failure with the hint (`ended`). Typed in a pane, `terminal-browser`
//! and `tode` reach the same runner through small scripts first on the
//! panes' `PATH` ([`shim_dir`]); with nix-ld, panes also get the kept
//! libraries after the user's in `NIX_LD_LIBRARY_PATH`
//! ([`pane_library_path`]), for shells whose rc file puts `~/.local/bin`
//! first. The server builds the environment in the background at its
//! start when an installed app needs it ([`prepare`]).

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

/// The hidden subcommand: `zydra compat-run [--skip DIR] PROGRAM ARGS...`.
pub const SUBCOMMAND: &str = "compat-run";

/// The loader every generic x86-64 Linux binary names.
const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
/// What nix-ld loads when `NIX_LD` and `NIX_LD_LIBRARY_PATH` are unset
/// (the NixOS module's defaults).
const NIX_LD_DEFAULT: &str = "/run/current-system/sw/share/nix-ld/lib/ld.so";
const NIX_LD_LIBRARY_DEFAULT: &str = "/run/current-system/sw/share/nix-ld/lib";

/// The GC root's name; a new expression gets a new number.
const ROOT: &str = "electron-libs-1";

/// The environment from nixpkgs: the libraries Electron links (its
/// `DT_NEEDED`) and loads later (GL dispatch, VA-API, audio, secrets),
/// glibc (its loader becomes `NIX_LD`), nix-ld and bubblewrap: 430 MiB
/// of closure, nearly all of it already in a desktop NixOS's store when
/// the flake registry's `nixpkgs` is the system's own. Not Mesa's drivers
/// (900 MiB with LLVM): the apps draw offscreen, with SwiftShader, and
/// only `libgbm` is linked (Mesa itself where nixpkgs has no `libgbm`).
/// Names missing from an older or newer nixpkgs are skipped (`pick`); X11
/// libraries are looked up under their new top-level names first, then
/// under `xorg`.
pub const LIBS_NIX: &str = r#"
let
  pkgs = import (builtins.getFlake "nixpkgs") { };
  inherit (pkgs) lib;
  x = pkgs.xorg or { };
  pick = names: lib.concatMap (name: lib.optional (pkgs ? ${name}) pkgs.${name}) names;
  pickX = names: lib.concatMap (name: if pkgs ? ${lib.toLower name} then [ pkgs.${lib.toLower name} ] else lib.optional (x ? ${name}) x.${name}) names;
in
pkgs.buildEnv {
  name = "zydra-electron-libs-1";
  pathsToLink = [ "/lib" "/bin" "/libexec" ];
  ignoreCollisions = true;
  paths = map lib.getLib (
    pick [ "glibc" "glib" "nss" "nspr" "at-spi2-atk" "at-spi2-core" "atk" "cups" "dbus" "cairo" "pango" "gtk3" "gdk-pixbuf" "expat" "libxkbcommon" "systemd" "alsa-lib" "libgbm" "libdrm" "libglvnd" "libva" "libnotify" "libsecret" "libuuid" "fontconfig" "freetype" "zlib" "libpulseaudio" ]
    ++ lib.optional (!(pkgs ? libgbm)) pkgs.mesa
    ++ [ pkgs.stdenv.cc.cc ]
    ++ pickX [ "libX11" "libxcb" "libXcomposite" "libXdamage" "libXext" "libXfixes" "libXrandr" "libXcursor" "libXi" "libXrender" "libXtst" "libXScrnSaver" "libxshmfence" "libXau" "libXdmcp" ]
  ) ++ [ pkgs.nix-ld pkgs.bubblewrap ];
}
"#;

/// What `/lib64/ld-linux-x86-64.so.2` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loader {
    /// nix-ld: it loads with `NIX_LD`, from `NIX_LD_LIBRARY_PATH`.
    NixLd,
    /// NixOS's stub, which refuses to load anything.
    Stub,
    /// Another system's own loader, or none: nothing to do here.
    Other,
}

impl Loader {
    pub fn here() -> Self {
        if !Path::new("/etc/NIXOS").exists() {
            return Self::Other;
        }
        Self::of(&std::fs::canonicalize(LOADER).map(|path| path.to_string_lossy().into_owned()).unwrap_or_default())
    }

    /// From the loader's resolved path.
    fn of(resolved: &str) -> Self {
        if resolved.contains("nix-ld") {
            Self::NixLd
        } else if resolved.is_empty() || resolved.contains("stub-ld") {
            Self::Stub
        } else {
            Self::Other
        }
    }
}

/// What the runner does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// The app runs as it is.
    Direct,
    /// With the kept environment.
    Use(PathBuf),
    /// Build the environment with this `nix` first.
    Build(PathBuf),
}

/// The choice: `missing` is what the loader cannot find (None: no binary
/// to check), `kept` the environment a GC root still holds, `nix` the
/// `nix` on PATH.
pub fn plan(loader: Loader, missing: Option<&[String]>, kept: Option<PathBuf>, nix: Option<PathBuf>) -> Plan {
    let needs = match loader {
        Loader::Other => false,
        Loader::NixLd => missing.is_some_and(|missing| !missing.is_empty()),
        // The stub loads nothing: any generic binary needs it.
        Loader::Stub => true,
    };
    if !needs {
        return Plan::Direct;
    }
    match (kept, nix) {
        (Some(kept), _) => Plan::Use(kept),
        (None, Some(nix)) => Plan::Build(nix),
        (None, None) => Plan::Direct,
    }
}

/// Where the GC root and the panes' scripts live.
fn compat_dir() -> PathBuf {
    super::persist::state_dir().join("compat")
}

/// Whether `arg` names a desktop's GC root: a `nix build` for it.
pub fn is_root(arg: &str) -> bool {
    Path::new(arg).ends_with(Path::new("zydra/compat").join(ROOT))
}

/// The environment the GC root holds, when it is complete.
pub fn kept() -> Option<PathBuf> {
    let target = std::fs::canonicalize(compat_dir().join(ROOT)).ok()?;
    let complete = ["lib/ld-linux-x86-64.so.2", "lib/libglib-2.0.so.0", "bin/bwrap"].iter().all(|file| target.join(file).exists()) && nix_ld_of(&target).is_some();
    complete.then_some(target)
}

/// nix-ld in the environment (`libexec/nix-ld` in 2.x, `bin/nix-ld` too).
fn nix_ld_of(libs: &Path) -> Option<PathBuf> {
    ["libexec/nix-ld", "bin/nix-ld"].iter().map(|file| libs.join(file)).find(|path| path.exists())
}

/// Builds the environment with `nix`, its progress on stderr, under the
/// GC root.
fn build(nix: &Path) -> Result<PathBuf, String> {
    let dir = compat_dir();
    std::fs::create_dir_all(&dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let output = Command::new(nix)
        .args(["--extra-experimental-features", "nix-command flakes", "build", "--impure", "--print-out-paths", "--out-link"])
        .arg(dir.join(ROOT))
        .arg("--expr")
        .arg(LIBS_NIX)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("cannot run {}: {error}", nix.display()))?;
    if !output.status.success() {
        return Err(format!("nix build ended with {}", output.status));
    }
    kept().ok_or_else(|| format!("nix built {} without the libraries", String::from_utf8_lossy(&output.stdout).trim()))
}

/// The Electron binary a pixel app runs: the program itself when it is an
/// ELF file, else one under an install root its launcher script names
/// (terminal-browser's `app/electron/pixel`, tode's
/// `node_modules/@zenbu-labs/pixel/electron/dist/pixel`) or the
/// installers' default roots.
pub fn electron_of(program: &Path) -> Option<PathBuf> {
    let mut head = [0u8; 4];
    if std::fs::File::open(program).and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head)).is_ok() && head == *b"\x7fELF" {
        return Some(program.to_owned());
    }
    let script = std::fs::read(program).ok().filter(|bytes| bytes.len() <= 64 << 10).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let data = std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()).map_or_else(|| home.join(".local/share"), PathBuf::from);
    let mut roots: Vec<PathBuf> = Vec::new();
    for word in script.split(|char: char| char.is_whitespace() || "\"'=;:()".contains(char)).filter(|word| word.starts_with('/')) {
        // Each absolute path the script names and up to three levels above.
        roots.extend(Path::new(word).ancestors().take(4).map(Path::to_path_buf));
    }
    if let Some(dir) = program.parent() {
        roots.extend(dir.ancestors().take(3).map(Path::to_path_buf));
    }
    roots.push(data.join("terminal-browser/app"));
    roots.extend(std::env::var_os("TODE_INSTALL_ROOT").map(PathBuf::from));
    roots.push(home.join(".local/lib/tode"));
    const BINARIES: [&str; 4] = ["electron/pixel", "electron/electron", "node_modules/@zenbu-labs/pixel/electron/dist/pixel", "node_modules/@zenbu-labs/pixel/electron/dist/electron"];
    roots.iter().filter(|root| root.is_absolute() && root.parent().is_some()).flat_map(|root| BINARIES.iter().map(move |binary| root.join(binary))).find(|path| path.is_file())
}

/// The libraries the loader's trace says it cannot find, from its output.
pub fn not_found(listing: &str) -> Vec<String> {
    let mut missing: Vec<String> = listing
        .lines()
        .filter(|line| line.contains("=> not found"))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect();
    missing.sort();
    missing.dedup();
    missing
}

/// What glibc's loader `ld_so` cannot find for `elf` with `library_path`:
/// `ldd`'s trace (`LD_TRACE_LOADED_OBJECTS`), which loads nothing of the
/// program and lists every library, where `--list` stops at the first
/// missing one. None when the check could not run.
fn missing_with(ld_so: &Path, library_path: &OsStr, elf: &Path) -> Option<Vec<String>> {
    let output = Command::new(ld_so)
        .arg(elf)
        .env("LD_TRACE_LOADED_OBJECTS", "1")
        .env("LD_LIBRARY_PATH", library_path)
        .env_remove("LD_PRELOAD")
        .env_remove("LD_BIND_NOW")
        .env_remove("LD_VERBOSE")
        .env_remove("LD_WARN")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let listing = String::from_utf8_lossy(&output.stdout);
    // A loader that ran prints one line per library; one that could not
    // run prints nothing useful.
    (listing.contains("=>") || output.status.success()).then(|| not_found(&listing))
}

/// The user's nix-ld settings: its glibc loader and its library path.
fn nix_ld_settings() -> (PathBuf, OsString) {
    let ld = std::env::var_os("NIX_LD").filter(|value| !value.is_empty()).map_or_else(|| PathBuf::from(NIX_LD_DEFAULT), PathBuf::from);
    let path = std::env::var_os("NIX_LD_LIBRARY_PATH").filter(|value| !value.is_empty()).unwrap_or_else(|| NIX_LD_LIBRARY_DEFAULT.into());
    (ld, path)
}

/// `first`, then `rest` (a `:` list).
fn joined(first: &Path, rest: &OsStr) -> OsString {
    let mut value = first.as_os_str().to_owned();
    if !rest.is_empty() {
        value.push(":");
        value.push(rest);
    }
    value
}

/// How the app runs with the environment `libs` under `loader`: the
/// command to exec (bubblewrap under the stub) and its variables.
pub fn wrapped(loader: Loader, libs: &Path, program: &Path, args: &[OsString]) -> (PathBuf, Vec<OsString>, Vec<(&'static str, OsString)>) {
    let lib = libs.join("lib");
    let ld = lib.join("ld-linux-x86-64.so.2").into_os_string();
    match loader {
        Loader::Stub => {
            let nix_ld = nix_ld_of(libs).unwrap_or_else(|| libs.join("libexec/nix-ld"));
            let mut argv: Vec<OsString> = ["--dev-bind", "/", "/", "--tmpfs", "/lib64", "--symlink"].iter().map(OsString::from).collect();
            argv.extend([nix_ld.into_os_string(), LOADER.into(), "--".into(), program.as_os_str().to_owned()]);
            argv.extend(args.iter().cloned());
            (libs.join("bin/bwrap"), argv, vec![("NIX_LD", ld), ("NIX_LD_LIBRARY_PATH", lib.into_os_string())])
        }
        _ => {
            let (_, user) = nix_ld_settings();
            (program.to_owned(), args.to_vec(), vec![("NIX_LD", ld), ("NIX_LD_LIBRARY_PATH", joined(&lib, &user))])
        }
    }
}

/// A line in the local server's log, from the runner.
fn log(line: &str) {
    let path = super::persist::log_path();
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "zydra compat-run: {line}");
    }
}

/// `PROGRAM` on PATH, skipping `skip` (the panes' scripts).
fn resolve(program: &OsStr, skip: Option<&Path>) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return Some(path.to_owned());
    }
    std::env::split_paths(&std::env::var_os("PATH")?).filter(|dir| skip.is_none_or(|skip| dir != skip)).map(|dir| dir.join(program)).find(|candidate| {
        use std::os::unix::fs::PermissionsExt;
        candidate.metadata().is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    })
}

/// `zydra compat-run [--skip DIR] PROGRAM ARGS...`: runs the program,
/// with nixpkgs' libraries when this NixOS cannot load it (module docs).
/// Returns only when it could not exec.
pub fn run(mut args: Vec<OsString>) -> ExitCode {
    let mut skip = None;
    if args.first().is_some_and(|arg| arg == "--skip") && args.len() >= 2 {
        skip = Some(PathBuf::from(args.remove(1)));
        args.remove(0);
    }
    if args.first().is_some_and(|arg| arg == "--") {
        args.remove(0);
    }
    if args.is_empty() {
        eprintln!("zydra {SUBCOMMAND}: no program");
        return ExitCode::from(2);
    }
    let name = args.remove(0);
    let label = Path::new(&name).file_name().map_or_else(|| name.to_string_lossy().into_owned(), |file| file.to_string_lossy().into_owned());
    // Its PATH with the panes' scripts left out, so what it starts by name
    // is the real program.
    if let (Some(skip), Some(path)) = (&skip, std::env::var_os("PATH")) {
        let kept: Vec<PathBuf> = std::env::split_paths(&path).filter(|dir| dir != skip).collect();
        if let Ok(path) = std::env::join_paths(kept) {
            // SAFETY: single-threaded here, before any other thread starts.
            unsafe { std::env::set_var("PATH", path) };
        }
    }
    let Some(program) = resolve(&name, skip.as_deref()) else {
        eprintln!("{label}: command not found");
        return ExitCode::from(127);
    };
    let loader = Loader::here();
    let elf = (loader != Loader::Other).then(|| electron_of(&program)).flatten();
    let missing = match (loader, &elf) {
        (Loader::NixLd, Some(elf)) => {
            let (ld, path) = nix_ld_settings();
            missing_with(&ld, &path, elf)
        }
        _ => None,
    };
    let nix = (loader != Loader::Other).then(|| super::ui::on_path("nix")).flatten();
    let libs = match plan(loader, missing.as_deref(), kept(), nix) {
        Plan::Direct => None,
        Plan::Use(libs) => Some(libs),
        Plan::Build(nix) => {
            let needs = match &missing {
                Some(missing) if !missing.is_empty() => missing.join(", "),
                _ => "the libraries a generic Linux program needs".to_owned(),
            };
            eprintln!("\x1b[1m{label}\x1b[0m needs libraries this NixOS does not give prebuilt programs ({needs}).");
            eprintln!("Getting them from nixpkgs once; later starts reuse them (GC root in {}).", compat_dir().display());
            let started = Instant::now();
            match build(&nix) {
                Ok(libs) => {
                    let took = started.elapsed().as_secs_f64();
                    eprintln!("Done in {took:.1} s.");
                    log(&format!("{label} needed {needs}: built {} in {took:.1} s", libs.display()));
                    Some(libs)
                }
                Err(error) => {
                    eprintln!("Could not get them: {error}");
                    log(&format!("{label} needed {needs}; nix build failed: {error}"));
                    None
                }
            }
        }
    };
    let mut command = match &libs {
        None => {
            let mut command = Command::new(&program);
            command.args(&args);
            command
        }
        Some(libs) => {
            if let (Some(elf), Loader::NixLd) = (&elf, loader) {
                let lib = libs.join("lib");
                let (_, user) = nix_ld_settings();
                if let Some(still) = missing_with(&lib.join("ld-linux-x86-64.so.2"), &joined(&lib, &user), elf).filter(|still| !still.is_empty()) {
                    log(&format!("{label}: still missing with {}: {}", libs.display(), still.join(", ")));
                }
            }
            let (exec, argv, env) = wrapped(loader, libs, &program, &args);
            let mut command = Command::new(exec);
            command.args(argv).envs(env);
            command
        }
    };
    let error = command.exec();
    eprintln!("{label}: {error}");
    ExitCode::from(if error.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 })
}

/// A pane's `NIX_LD_LIBRARY_PATH` with nix-ld and the kept environment:
/// the user's libraries, then the environment's. A shell's rc file that
/// puts `~/.local/bin` first hides the panes' scripts; this way
/// `terminal-browser` typed there still finds its libraries, and every
/// program that loaded before resolves each library as before (the
/// environment's only fill the gaps).
pub fn pane_library_path() -> Option<OsString> {
    if Loader::here() != Loader::NixLd {
        return None;
    }
    let libs = kept()?;
    let (_, user) = nix_ld_settings();
    Some(after(&user, &libs.join("lib")))
}

/// `rest` (a `:` list), then `last`.
fn after(rest: &OsStr, last: &Path) -> OsString {
    let mut value = rest.to_owned();
    if !value.is_empty() {
        value.push(":");
    }
    value.push(last);
    value
}

/// At the server's start: when an installed pixel app cannot load here and
/// `nix` is on PATH, builds the environment in the background, so the
/// first launch and panes opened from then on need not wait.
pub fn prepare() {
    let loader = Loader::here();
    if loader == Loader::Other || kept().is_some() {
        return;
    }
    let Some(nix) = super::ui::on_path("nix") else { return };
    let needing: Vec<String> = super::embed::HOSTED
        .iter()
        .filter(|program| {
            let Some(elf) = super::ui::on_path(program).and_then(|path| electron_of(&path)) else { return false };
            match loader {
                Loader::NixLd => {
                    let (ld, path) = nix_ld_settings();
                    missing_with(&ld, &path, &elf).is_some_and(|missing| !missing.is_empty())
                }
                _ => true,
            }
        })
        .map(|program| (*program).to_owned())
        .collect();
    if needing.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let started = Instant::now();
        eprintln!("zydra --local-server: {} cannot load here; getting its libraries from nixpkgs", needing.join(" and "));
        match build(&nix) {
            Ok(libs) => eprintln!("zydra --local-server: built {} in {:.1} s", libs.display(), started.elapsed().as_secs_f64()),
            Err(error) => eprintln!("zydra --local-server: could not get the libraries: {error}"),
        }
    });
}

/// The panes' scripts ([`write_shims`]), written once per server start.
static SHIMS: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(write_shims);

/// Where the panes' scripts are, first on their `PATH`.
pub fn shim_dir() -> Option<PathBuf> {
    SHIMS.clone()
}

/// `terminal-browser` and `tode` running through the runner, for the pixel
/// apps installed here; None off NixOS or when none is installed.
fn write_shims() -> Option<PathBuf> {
    if Loader::here() == Loader::Other {
        return None;
    }
    let zydra = std::env::current_exe().ok()?;
    let dir = compat_dir().join("bin");
    let mut any = false;
    for program in super::embed::HOSTED {
        if super::ui::on_path(program).is_none() {
            continue;
        }
        std::fs::create_dir_all(&dir).ok()?;
        let script = format!("#!/bin/sh\nexec {} {SUBCOMMAND} --skip {} {program} \"$@\"\n", quote(&zydra), quote(&dir));
        let path = dir.join(program);
        let temporary = dir.join(format!(".{program}.{}", std::process::id()));
        std::fs::write(&temporary, script).ok()?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755)).ok()?;
        std::fs::rename(&temporary, &path).ok()?;
        any = true;
    }
    any.then_some(dir)
}

/// The command a hosted app's window runs: through the runner on NixOS.
pub fn command(program: OsString, args: Vec<OsString>) -> (OsString, Vec<OsString>) {
    match (Loader::here(), std::env::current_exe()) {
        (Loader::Other, _) | (_, Err(_)) => (program, args),
        (_, Ok(zydra)) => {
            let mut wrapped = vec![OsString::from(SUBCOMMAND), program];
            wrapped.extend(args);
            (zydra.into_os_string(), wrapped)
        }
    }
}

/// A launcher shell line (`exec terminal-browser open URL`) through the
/// runner on NixOS: `exec 'zydra' compat-run terminal-browser open URL`.
pub fn shell_line(command: &str) -> String {
    match (Loader::here(), std::env::current_exe()) {
        (Loader::Other, _) | (_, Err(_)) => format!("exec {command}"),
        (_, Ok(zydra)) => format!("exec {} {SUBCOMMAND} {command}", quote(&zydra)),
    }
}

/// A path as one POSIX shell word.
fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loader_is_told_by_where_its_path_leads() {
        assert_eq!(Loader::of("/nix/store/abc-nix-ld-2.0.6/libexec/nix-ld"), Loader::NixLd);
        assert_eq!(Loader::of("/nix/store/abc-stub-ld-x86_64-unknown-linux-musl"), Loader::Stub);
        assert_eq!(Loader::of(""), Loader::Stub);
        assert_eq!(Loader::of("/usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2"), Loader::Other);
    }

    #[test]
    fn nix_ld_missing_libraries_use_the_kept_environment_else_build_it_else_run_as_is() {
        let kept = Some(PathBuf::from("/nix/store/x-zydra-electron-libs-1"));
        let nix = Some(PathBuf::from("/run/current-system/sw/bin/nix"));
        let glib = vec!["libglib-2.0.so.0".to_owned()];
        // The owner's case: nix-ld without glib.
        assert_eq!(plan(Loader::NixLd, Some(&glib), None, nix.clone()), Plan::Build(nix.clone().unwrap()));
        assert_eq!(plan(Loader::NixLd, Some(&glib), kept.clone(), nix.clone()), Plan::Use(kept.clone().unwrap()));
        // No nix: as it is, and the window keeps the failure and the hint.
        assert_eq!(plan(Loader::NixLd, Some(&glib), None, None), Plan::Direct);
        // nix-ld already gives it everything, or no binary to check.
        assert_eq!(plan(Loader::NixLd, Some(&[]), kept.clone(), nix.clone()), Plan::Direct);
        assert_eq!(plan(Loader::NixLd, None, kept.clone(), nix.clone()), Plan::Direct);
    }

    #[test]
    fn the_stub_loader_always_needs_the_environment_and_other_systems_never() {
        let nix = Some(PathBuf::from("/bin/nix"));
        assert_eq!(plan(Loader::Stub, None, None, nix.clone()), Plan::Build(PathBuf::from("/bin/nix")));
        assert_eq!(plan(Loader::Stub, None, None, None), Plan::Direct);
        assert_eq!(plan(Loader::Other, Some(&["libglib-2.0.so.0".to_owned()]), Some(PathBuf::from("/k")), nix), Plan::Direct);
    }

    #[test]
    fn not_found_lists_each_missing_library_once() {
        let listing = "\tlinux-vdso.so.1 (0x00007ffd)\n\tlibffmpeg.so => /opt/app/electron/libffmpeg.so (0x7f)\n\tlibglib-2.0.so.0 => not found\n\tlibnss3.so => not found\n\tlibglib-2.0.so.0 => not found\n\tlibc.so.6 => /nix/store/glibc/lib/libc.so.6 (0x7f)\n";
        assert_eq!(not_found(listing), vec!["libglib-2.0.so.0".to_owned(), "libnss3.so".to_owned()]);
        assert!(not_found("\tlibc.so.6 => /lib/libc.so.6 (0x7f)\n").is_empty());
    }

    #[test]
    fn panes_keep_the_users_libraries_first_and_get_the_environments_after() {
        assert_eq!(after(OsStr::new("/run/current-system/sw/share/nix-ld/lib"), Path::new("/nix/store/x-libs/lib")), OsString::from("/run/current-system/sw/share/nix-ld/lib:/nix/store/x-libs/lib"));
        assert_eq!(after(OsStr::new(""), Path::new("/nix/store/x-libs/lib")), OsString::from("/nix/store/x-libs/lib"));
    }

    #[test]
    fn with_nix_ld_the_app_gets_the_environments_glibc_and_its_libraries_before_the_users() {
        let libs = Path::new("/nix/store/x-libs");
        let (exec, argv, env) = wrapped(Loader::NixLd, libs, Path::new("/home/u/.local/bin/terminal-browser"), &["open".into(), "https://a.b/".into()]);
        assert_eq!(exec, PathBuf::from("/home/u/.local/bin/terminal-browser"));
        assert_eq!(argv, vec![OsString::from("open"), OsString::from("https://a.b/")]);
        assert_eq!(env[0], ("NIX_LD", OsString::from("/nix/store/x-libs/lib/ld-linux-x86-64.so.2")));
        assert_eq!(env[1].0, "NIX_LD_LIBRARY_PATH");
        assert!(env[1].1.to_string_lossy().starts_with("/nix/store/x-libs/lib:"), "{:?}", env[1].1);
    }

    #[test]
    fn under_the_stub_the_app_runs_in_bubblewrap_with_nix_ld_as_the_loader() {
        let libs = Path::new("/nix/store/x-libs");
        let (exec, argv, env) = wrapped(Loader::Stub, libs, Path::new("/t/terminal-browser"), &["open".into()]);
        assert_eq!(exec, PathBuf::from("/nix/store/x-libs/bin/bwrap"));
        let argv: Vec<String> = argv.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(argv, ["--dev-bind", "/", "/", "--tmpfs", "/lib64", "--symlink", "/nix/store/x-libs/libexec/nix-ld", LOADER, "--", "/t/terminal-browser", "open"]);
        assert_eq!(env, vec![("NIX_LD", OsString::from("/nix/store/x-libs/lib/ld-linux-x86-64.so.2")), ("NIX_LD_LIBRARY_PATH", OsString::from("/nix/store/x-libs/lib"))]);
    }

    #[test]
    fn the_electron_binary_is_found_under_the_root_a_launcher_script_names() {
        let dir = std::env::temp_dir().join(format!("zydra-compat-{}", std::process::id()));
        let app = dir.join("share/terminal-browser/app");
        std::fs::create_dir_all(app.join("electron")).unwrap();
        std::fs::create_dir_all(app.join("bin")).unwrap();
        std::fs::write(app.join("electron/pixel"), b"\x7fELF....").unwrap();
        let shim = dir.join("terminal-browser");
        std::fs::write(&shim, format!("#!/bin/sh\nexec \"{}/bin/terminal-browser\" \"$@\"\n", app.display())).unwrap();
        assert_eq!(electron_of(&shim), Some(app.join("electron/pixel")));
        // An ELF program is its own binary.
        assert_eq!(electron_of(&app.join("electron/pixel")), Some(app.join("electron/pixel")));
        // tode's vendored pixel.
        let tode = dir.join("lib/tode");
        std::fs::create_dir_all(tode.join("node_modules/@zenbu-labs/pixel/electron/dist")).unwrap();
        std::fs::write(tode.join("node_modules/@zenbu-labs/pixel/electron/dist/pixel"), b"\x7fELF").unwrap();
        let tode_shim = dir.join("tode");
        std::fs::write(&tode_shim, format!("#!/bin/sh\nAPP='{}'\nexec node \"$APP/dist/main.js\" \"$@\"\n", tode.display())).unwrap();
        assert_eq!(electron_of(&tode_shim), Some(tode.join("node_modules/@zenbu-labs/pixel/electron/dist/pixel")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn launcher_lines_and_window_commands_go_through_the_runner_only_on_nixos() {
        let line = shell_line("terminal-browser open 'https://a.b/'");
        let argv = command("terminal-browser".into(), vec!["open".into()]);
        if Loader::here() == Loader::Other {
            assert_eq!(line, "exec terminal-browser open 'https://a.b/'");
            assert_eq!(argv.1, vec![OsString::from("open")]);
        } else {
            assert!(line.starts_with("exec '") && line.ends_with(" compat-run terminal-browser open 'https://a.b/'"), "{line}");
            assert_eq!(argv.1, vec![OsString::from(SUBCOMMAND), "terminal-browser".into(), "open".into()]);
        }
    }
}

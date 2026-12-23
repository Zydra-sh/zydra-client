// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra --print-config`: the settings in effect from `config.toml`, the
//! file written on the first run, and what the file got wrong on stderr.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zydra-print-config-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `config.toml` for a home of `dir` (`Dirs`: `XDG_CONFIG_HOME` on Linux,
/// the home's Library on macOS).
fn config_path(dir: &Path) -> PathBuf {
    if cfg!(target_os = "macos") { dir.join("Library/Application Support/sh.zydra.zydra/config.toml") } else { dir.join("config/zydra/config.toml") }
}

fn print_config(dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zydra"))
        .arg("--print-config")
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("ZYDRA_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap()
}

#[test]
fn the_first_run_writes_the_commented_file_and_prints_the_defaults() {
    let dir = dir("first");
    let output = print_config(&dir);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in ["layout = \"tiling\"", "wallpaper = \"jacaranda\"", "scrollback = 10000", "update_check = true", "telemetry = true", "[keys]", "menu = [\"alt+m\", \"alt+shift+q\"]"] {
        assert!(stdout.lines().any(|printed| printed == line), "no {line:?} in\n{stdout}");
    }
    assert!(stdout.starts_with(&format!("# The settings in effect, from {}", config_path(&dir).display())), "{stdout}");
    assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
    let written = std::fs::read_to_string(config_path(&dir)).unwrap();
    assert!(written.starts_with("# Zydra's settings for the local desktop") && written.contains("\n# layout = \"tiling\"\n"), "{written}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_bad_line_is_reported_and_the_rest_still_print() {
    let dir = dir("bad");
    let path = config_path(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "layout = \"spiral\"\nscrollback = 300\n").unwrap();
    let output = print_config(&dir);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stdout.contains("\nlayout = \"tiling\"\n") && stdout.contains("\nscrollback = 300\n"), "{stdout}");
    assert_eq!(stderr, format!("zydra: {}: line 1: layout: \"spiral\" is not \"tiling\" or \"cosmoja\"; the default instead\n", path.display()));
    let _ = std::fs::remove_dir_all(&dir);
}

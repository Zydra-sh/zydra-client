<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# zydra

`zydra` is a desktop for your terminal. Shells and TUIs open as windows in full-width columns that scroll sideways, drawn with real pixels in Kitty, Ghostty and WezTerm and as text everywhere else. It runs on your machine with no account, and your sessions keep running when you close the terminal. If you need a machine that stays on (agents running overnight, a GPU, snapshots you can rewind), `zydra cloud` opens a Zydra cloud desktop.

The local desktop is a small server process (`zydra --local-server`) on a private Unix socket with no network port; the cloud desktop is reached over the `zydra` SSH subsystem, the same desktop as `ssh zydra.sh`. Both speak the Zydra client protocol (`zydra-proto`). The local desktop is a preview for now, and `zydra --version` says so.

License: AGPL-3.0-only.

## Usage

```text
zydra [OPTIONS]        open your local desktop in this terminal
zydra ssh [USER@]HOST [OPTIONS]
                       open the local desktop of another machine of yours, over your own ssh
zydra cloud [OPTIONS]  open your Zydra cloud desktop
zydra ls               list the local desktops running here, and the saved ones
zydra relay [-s NAME]  what zydra ssh runs on that machine: its desktop over stdin and stdout
zydra login [OPTIONS]  add this computer's key to an account made on the web
zydra update           update an install made by the zydra installer
zydra --version
zydra --licenses       the licences of the software built into zydra

-s, --session NAME     the local desktop called NAME; each name is a desktop of its own
--host [USER@]HOST     the Zydra host (zydra.sh); opens the cloud desktop
-p, --port PORT        the SSH port to start on (Port in ~/.ssh/config, else 22)
--fallback-port PORT   also tried when the first port sends no SSH banner within 2 s (443)
-i, --identity FILE    sign in with this key alone
--known-hosts FILE     trust the host keys FILE lists (never for zydra.sh)
--ssh-program PATH     speak through this OpenSSH client instead of the built-in one
--tier kitty|iterm|sixel|text
--plain                the focused pane alone, as plain text
--log FILE             write a log to FILE
--dump                 print the Welcome and a scene summary, then exit
```

Any of `--host`, `--port`, `--fallback-port`, `--identity`, `--known-hosts` and `--ssh-program` opens the cloud desktop, as `zydra cloud` does, except after `zydra ssh`, where `-p`, `-i`, `--known-hosts` and `--ssh-program` go to OpenSSH for that machine.

## Another machine: `zydra ssh`

`zydra ssh [USER@]HOST` (src/transport/own.rs) runs the user's OpenSSH (`ssh`, or `--ssh-program`), never the built-in client, so `~/.ssh/config`, the agent and `known_hosts` apply and none of the cloud's rules do (pinned host keys, the demo, `zydra login`). Before the terminal becomes the desktop it runs `ssh -G` (and adds `ServerAliveInterval=15`, `ServerAliveCountMax=3` when the config sets no keepalive) and a probe for a zydra of this version in `~/.local/bin` or on PATH there. Without one it asks, then copies this binary (a static Linux build of the host's architecture only) to `~/.local/bin/zydra` through a temporary name that takes the real one only once `sha256sum` there matches; otherwise it prints how to install zydra there. The protocol then runs over `ssh -T HOST sh -c '...' zydra-ssh ZYDRA relay -s NAME`. `zydra relay` (src/mux/relay.rs) connects to `NAME.sock` as the local client does (starting the server when nothing listens), then copies stdin to the socket and the socket to stdout; it exits when either ends, and the desktop keeps running. A desktop of another version makes the relay exit with status 98, and the client asks (attach anyway, or restart it) and runs the relay again with `--other-version attach|restart`. ssh's exit status 255 (no connection, no login) is retried with the usual backoff; any other failure stops with the relay's message. The client offers `LOCAL_PACING` there but neither `TILE_RGBA` nor `TILE_SHM`, so pixel windows come as PNG.

`packaging/docker/` is the same server in a container image (`ghcr.io/zydra-sh/zydra`, built by hand with ci/docker.yml): sshd on one port with keys from `AUTHORIZED_KEYS`, the user from `PUID`/`PGID` with its home in `/config`, a health check on sshd's banner, and `smoke.sh` for an image built locally.

## The local desktop

`zydra` connects to `NAME.sock` (`local.sock` without `-s`) in `$XDG_RUNTIME_DIR/zydra`, else in `$TMPDIR/zydra-UID`. If nothing listens there it starts `zydra --local-server` in its own process group, so the desktop and its shells outlive the terminal; the server's output goes to `$XDG_STATE_HOME/zydra/local-server.log` (`~/Library/Application Support/zydra/` on macOS), moved aside past 1 MiB. Alt+M, Detach ends the client and leaves the shells running; `zydra` attaches again. Alt+M, Quit Zydra closes every shell and the server. When the server runs another zydra version, the client asks whether to attach anyway or restart it.

Each session comes back after a reboot, a killed server or Quit: the next `zydra` (or `zydra -s NAME`) reopens its workspaces, Tiling or Cosmoja with every tile, float and size, the window titles, and each terminal in its folder (the one its shell reported with OSC 7, else its foreground process's). With "Reopen my commands" (on for a new settings file, as the cloud's "Resume agents after a restart") a known agent resumes as on the cloud desktop, `claude --continue` and `codex resume --last`, and a command the launcher ran runs again; off, they come back as shells in their folders. terminal-browser reopens at the page it showed (its control socket says which), tode in its folder, and a GUI app in its tile while GUI apps in tiles are on. Windows of your own screen, an app's second window, and windows that only show how a program ended do not come back. A notice says what came back and what did not, and `local-server.log` has the whole list. The server saves `NAME.json` in the state directory (version 2, mode 0600, written through a temporary file) at most every 2 s after a change, looks every 5 s for what no event reports (a `cd`, an agent started, a page), and saves when it quits; closing the last window by hand removes it. A file it cannot read is moved to `NAME.json.bad`, one a newer zydra wrote is kept whole as `NAME.json.vN`, and the desktop starts fresh and says so. "Keep terminal text" (off by default, since the text can hold secrets) also saves each terminal's last 1000 lines (at most 256 KiB) to `NAME.scrollback.json` and shows them above the new shell, under a dim "before the restart" rule. "Restore my windows after a restart" off keeps nothing and removes the saved files. `zydra ls` lists saved sessions that are not running.

Alt+M, Settings has the cloud desktop's look settings that apply here: Layout (Tiling or Cosmoja), Transparency, Frosted, Wallpaper and Reduced motion, plus "Restore my windows after a restart" with its two options, "Reopen my commands" and "Keep terminal text". Alt+J/K go down and up the focused stack first, then to the workspace below or above (a new one past the last row, when the row keeps a window); the status bar's middle shows the row's place among them, a filled mark where a workspace is that way and a hollow one where going there opens one. Alt+M, Keys (or Alt+/) lists every key; Enter there takes the next chord you press for the selected command, `a` adds one, Backspace removes them, `r` restores the command's defaults and `R` every command's. A chord another command holds asks before it moves. Chords hold Alt, Ctrl or Super, so typing never triggers one. Both pages save to `config.toml` in the config directory at once (see [config.toml](#configtoml)). Under Cosmoja the dock starts with the commands listed in that file's `pinned` (for example `pinned = ["htop", "lazygit"]`); a click on one with no window open runs it.

The Cloud item at the right of the status bar (and of Cosmoja's top bar) and Alt+M, Cloud desktop list what a cloud desktop adds and open the zydra.sh pages in your browser. Trying something only a cloud desktop does (the timeline keys, Ports, starting a GUI app from the launcher) shows a one-line pointer once per session.

A command the launcher runs (Web browser, Code, a command) that ends within 10 s, cannot run at all (status 126 or 127) or crashes, keeps its window: its output, how it ended and, for failures Zydra knows (a prebuilt program on NixOS without nix-ld, a missing library, a program not installed, no Emacs server), what fixes it. Enter or Esc closes it, Alt+Shift+R runs it again; `local-server.log` gets the program, its exit status and its last output lines.

GUI apps in tiles (a Linux preview: Alt+M, Settings, "GUI apps in tiles", or `ZYDRA_GUI=capture`; needs `Xvfb`) run on one private X display the desktop starts. The launcher lists the apps your desktop entries name, with their icons, the most used first; terminals opened after the switch get the display as `DISPLAY` (and lose `WAYLAND_DISPLAY`), so `firefox` typed in a pane opens as a tile too, as does a window an Emacs server or another program of yours opens there. An app that ends without a window leaves a note in its tile with its output.

When the cloud desktop refuses (no key, or no key reaches a desktop), `l` opens the local desktop instead.

`--dump` needs no terminal, which makes it a quick check that a key reaches a desktop:

```sh
zydra --dump --identity ~/.ssh/id_ed25519
```

## Ports

The client starts on the port that opened a desktop last time (22 at first), or on the port `--port` names. If that port sends no SSH banner within 2 seconds, it starts the other port as well (`--fallback-port`, 443 by default, where zydra.sh serves the same SSH front door). The first SSH banner wins; a port that answers with something else, such as an HTTPS server or a captive portal, drops out of the race. The other connection closes before key exchange, so only one connection ever signs in. Networks that block port 22 therefore pay the 2 seconds once, not on every launch.

## Which key signs

Zydra maps the first key a connection signs with to an account. So the client signs with exactly one key per connection, in this order:

1. `--identity FILE`, and nothing else.
2. The key that last opened a desktop. The client remembers its fingerprint.
3. The client's own key (`zydra login` makes it).
4. `IdentityFile` keys from the matching `~/.ssh/config` blocks.
5. Agent keys, in agent order, unless `IdentitiesOnly yes`. The agent is the one `IdentityAgent` names, else `SSH_AUTH_SOCK` (on Windows the OpenSSH agent pipe, then Pageant). `IdentityAgent none` turns it off.
6. `~/.ssh/id_ed25519`, `id_ecdsa` and `id_rsa`, asking for a passphrase when one is set.

When a key reaches no paid desktop, the server refuses the subsystem with a hint and the client tries the next key on a new connection, at most 6 keys per launch. A refusal creates nothing on the server. If no key opens a desktop, the client shows the server's hint and asks what to do. It never opens a terminal session on its own, because a terminal session with a new key starts a demo.

## Host keys

For `zydra.sh` the client checks the host key against keys built into the binary, on every port, behind any `HostName`, and also for a `Host` alias whose `HostName` is `zydra.sh`. A key that matches none of them stops the client with both fingerprints, whatever `known_hosts` says. If Zydra ever has to change its key, the message tells you to install the newest client from https://zydra.sh/download.

For any other host the client trusts a key listed in `--known-hosts FILE`, in `~/.ssh/known_hosts` (`host` on port 22, `[host]:port` otherwise, hashed entries included) or in its own `known_hosts`. For an unknown host it shows the fingerprint and connects only after you type `yes`; the key then goes into its own `known_hosts`. Without a terminal an unknown host is refused. A changed key is always refused, and so is a key of another type for a host whose keys are listed: the client asks for the listed types first, as OpenSSH does, so a server that still has its listed key shows that one.

## SSH config

The built-in client reads the `~/.ssh/config` blocks whose `Host` patterns match the host as you typed it, follows `Include`, and takes the first value of `HostName`, `Port`, `User`, `IdentityFile` (all of them, in order), `IdentitiesOnly` and `IdentityAgent`. It skips `Match` blocks and says so in the log.

For FIDO keys, certificates, `ProxyJump` and `Match`, run the system OpenSSH instead:

```sh
zydra --ssh-program ssh
```

The client then runs `ssh -T -s zydra.sh zydra` and speaks the protocol over its stdin and stdout. Host keys and key choice are OpenSSH's in that mode.

## Files

The config directory is `~/.config/zydra` on Linux and the BSDs, `~/Library/Application Support/sh.zydra.zydra` on macOS and `%APPDATA%\zydra\zydra\config` on Windows. It holds:

- `id_ed25519`: the client's own key, mode 0600.
- `known_hosts`: hosts you accepted at the prompt.
- `remembered`: per host, the port and the key fingerprint that last opened a desktop. A key whose public half the client cannot read has no fingerprint; its port is remembered anyway.
- `config.toml`: the local desktop's settings, mode 0600 (see below).
- `launcher-use.json`: how often and when the launcher opened each app.

## config.toml

`config.toml` in the config directory holds the local desktop's settings. The menu's Settings and Keys pages are still the main way to change them, and they write to this same file, so there is one place where settings live. The first run writes the file with every setting commented out at its default, next to a line on what it does. Remove the `#` in front of a setting to change it:

```toml
layout = "cosmoja"        # "tiling" or "cosmoja"
boxy = false              # Tiling's square tiles, edge to edge, one line between
wallpaper = "dusk"        # jacaranda, lavender, dunes, grid, dusk, contours or "none"
transparency = 30         # 0 to 100; 0 makes bars solid
frosted = true
reduced_motion = false
restore = true            # bring each desktop back after a reboot or a killed server
resume_commands = true    # with restore: claude and codex resume, launcher commands run again
keep_text = false         # with restore: each terminal's last 1000 lines come back
gui_apps = false          # GUI apps in tiles (Linux preview, needs Xvfb)
browser = ""              # the launcher's web browser, such as "carbonyl {url}"
pinned = ["htop"]         # Cosmoja's dock
scrollback = 10000        # history lines per window, 0 to 100000
update_check = true       # the daily look at zydra.sh/client/latest.json

[theme]                   # "#rrggbb" colours over the attached terminal's
background = "#1a1b26"
palette = ["", "#f7768e"] # the 16 ANSI colours; "" keeps the terminal's

[keys]                    # each command and the keys that run it
focus-left = ["alt+h", "alt+left"]
```

- A change made in the menu rewrites only that setting's line. Your comments, your order and every other line stay as you wrote them. A file that is not valid TOML is never written over; menu changes wait until it parses again.
- Edits apply when a terminal attaches: run `zydra` again, or Alt+M, Detach and come back. A setting you changed in the file wins over the session's. `scrollback` applies to windows opened after the change.
- A setting zydra does not know, or a value it cannot use, shows up as a notification on the desktop and in `local-server.log` with its line number. That setting keeps its default and the rest still apply.
- `zydra --print-config` prints every setting in effect (the wallpaper by name, every command's keys) and reports problems on stderr.
- Zydra sends no analytics, so there is no setting for that. The update check is the only request it makes on its own; `update_check = false` (or `ZYDRA_NO_UPDATE_CHECK=1`) stops it.
- `layout` is the layout every local desktop uses: a desktop restored after a restart takes it too, and switching in one desktop's menu reaches the others when a terminal next attaches to them.
- `local-settings.json` from earlier versions moves into `config.toml` on the first run, and its launcher counts into `launcher-use.json`.
- With `zydra ssh`, the settings are the other machine's: its `config.toml`.

## Licences

`zydra` is AGPL-3.0-only (`LICENSE`). `THIRD_PARTY.txt` lists the licences of the crates built into it. Every archive and package carries it, and `zydra --licenses` prints it.

## Reconnecting

The client reconnects the way the web app does. A server restart (`GOING_AWAY`) reconnects after 1 second. An unavailable or overloaded desktop, a timeout and a dropped connection back off 1, 2, 4, 8, 16 and then 30 seconds. When the workspace has no time left or the key was removed (`UNAUTHORIZED`), the client stops and shows the reason; Enter opens a terminal session, where the host explains what to do.

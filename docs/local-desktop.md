<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# The local desktop

`zydra` with no arguments opens a desktop in the terminal you already have open. It runs on your machine, with no account and nothing in the cloud. Shells and TUIs open as windows.

- **Two layouts.** Tiling puts windows in full-width columns that scroll sideways. Cosmoja floats them, with title bars, a top bar and a dock. Tiling's Boxy option drops the rounded corners and gaps: square windows edge to edge with one thin line between them. Alt+M, Settings switches between them, next to Transparency, Frosted, Wallpaper and Reduced motion.
- **Shells that outlive the terminal.** The desktop is a small server process, `zydra --local-server`, on a private Unix socket with no network port. Close the terminal and your shells keep running.
- **Detach and attach.** Alt+M, Detach leaves the shells running. `zydra` attaches again. Alt+M, Quit Zydra closes every shell and the server.
- **More than one desktop.** `zydra -s NAME` opens the desktop called NAME, and `zydra ls` lists the ones running here and the saved ones.
- **Moving around.** Alt+H and Alt+L go to the window left and right. Alt+J and Alt+K go down and up a stacked column first, then to the workspace below or above; past the last one they open a new workspace. The status bar's middle shows where you are (`2/3`), with a filled triangle where a workspace is above or below and a hollow one where going that way opens a new one.
- **Your keys.** Alt+/ lists every key, and any of them can be rebound.
- **An agent chat.** Alt+Shift+S opens a chat with Claude Code or Codex on the left, and Alt+Shift+A asks about the focused window from the status bar. [agent-chat.md](agent-chat.md) covers both.

Windows are drawn with real pixels in Kitty, Ghostty and WezTerm and as text everywhere else ([terminals.md](terminals.md) has the full list).

## Settings

Alt+M, Settings and the Keys page (Alt+/) are where you change things. They save to `config.toml`: `~/.config/zydra/config.toml` on Linux and the BSDs, `~/Library/Application Support/sh.zydra.zydra/config.toml` on a Mac. The first run writes that file with every setting commented out at its default and a line on what it does, so it doubles as the reference. Remove the `#` in front of one to set it:

```toml
layout = "cosmoja"
wallpaper = "dusk"
scrollback = 50000
update_check = false

[theme]
background = "#1a1b26"

[keys]
launcher = ["alt+p", "super+space"]
```

The file has the layout and Boxy tiles, wallpaper, transparency and frosted glass, reduced motion, bringing sessions back after a restart (with their agents, and their terminal text if you ask), GUI apps in tiles, the launcher's browser, the dock's pinned commands, scrollback, the update check, the usage report, the agent chat's agent, width and hot corner, your own colours over the terminal's and every key binding.

- A change made in the menu rewrites only its own line. Your comments and everything else stay put.
- Your edits apply when a terminal attaches: run `zydra` again, or detach and come back.
- A typo doesn't break anything. A setting zydra doesn't know, or a value it can't use, shows up as a notification with its line number, and the rest still apply.
- `zydra --print-config` prints every setting in effect.
- zydra makes two requests on its own, each once a day at most. `update_check = false` stops the update check, and `telemetry = false` stops [the usage report](../README.md#the-usage-report).

## Sessions after a restart

Your sessions survive the server stopping, a reboot or a crash included. The next `zydra` brings back the workspaces, the layout with every tile and size, the window titles and each terminal in its folder. Claude Code comes back with `claude --continue` and Codex with `codex resume --last`, and commands you started from the launcher run again. Turn that off with "Reopen my commands" in Settings and they come back as shells instead. terminal-browser reopens at the page it was on. A notice tells you what came back and what didn't.

Terminal text can come back too if you turn on "Keep terminal text". It's off by default, because scrollback can hold secrets. To start fresh every time, turn off "Restore my windows after a restart".

## How finished it is

It's a preview, and `zydra --version` says so. What holds up, in CI on six Linux distributions and four macOS terminals:

- Shells and TUIs as windows, in both layouts, with the launcher and the menu.
- Detach and attach, closing the terminal with shells still running, and named desktops with `-s`.

What's still experimental:

- GUI apps in tiles. Linux only, off until you turn on "GUI apps in tiles" in Settings, and it needs `Xvfb`.
- Web browser and Code in the launcher. They run [terminal-browser](https://github.com/zenbu-labs/terminal-browser) and [terminal-code](https://github.com/zenbu-labs/terminal-code), separate projects you install yourself. terminal-browser needs glibc, so it doesn't run on Alpine.
- Pixel windows through shared memory, new in 0.2 on Linux. In our Kitty test a browser window's animation went from about 35 fps to about 55. If a pixel window looks wrong, `ZYDRA_LOCAL_SHM=0 zydra` turns it off; please tell us too.
- Kitty on macOS. CI can't open it on GitHub's Mac VMs, so it hasn't been tested there.
- Windows has no local desktop yet. `zydra` opens the cloud desktop there.

It isn't a drop-in tmux replacement. Your tmux config, key tables and scripts don't carry over, and the local desktop is weeks old, not years.

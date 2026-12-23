<!-- SPDX-License-Identifier: AGPL-3.0-only -->

<!--
  Every picture is in docs/ twice, -dark and -light, and GitHub picks the one
  that matches the reader's theme (the org profile's look).
-->

<a href="https://zydra.sh">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.jpg">
    <img alt="zydra, the native Zydra client" src="docs/banner-light.jpg" width="100%">
  </picture>
</a>

<h3 align="center">Multiplexer locally. Desktop at <code>ssh zydra.sh</code>.</h3>

<p align="center">
  <a href="#install"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-install-dark.png"><img alt="Install zydra" src="docs/button-install-light.png" height="46"></picture></a>
  <a href="https://zydra.sh"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-ssh-dark.png"><img alt="ssh zydra.sh" src="docs/button-ssh-light.png" height="46"></picture></a>
  <a href="https://zydra.sh/view#try"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-try-dark.png"><img alt="Try it in the browser" src="docs/button-try-light.png" height="46"></picture></a>
</p>

<p align="center">
  <a href="https://github.com/zydra-sh/zydra-client/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/zydra-sh/zydra-client/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: AGPL-3.0-only" src="https://img.shields.io/badge/license-AGPL--3.0--only-blue"></a>
  <a href="https://zydra.sh/launch/zydra-sh/zydra-client/"><img alt="Launch with Zydra" src="docs/launch-badge.svg"></a>
</p>

Zydra is a desktop that shows your programs right in your terminal. It works like a terminal multiplexer that can also draw GUIs: shells, TUIs and apps open as windows, and they keep running after you close the terminal. It runs in the cloud, on your own VPS, or locally on your computer with no account.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/hero-local-dark.jpg">
  <img alt="zydra in Kitty, tiled: Claude Code has just built a bakery's site, open beside it in a browser window" src="docs/hero-local-light.jpg" width="100%">
</picture>

## Install

### Nix

Try it once, or keep it in your profile:

```sh
nix run github:zydra-sh/zydra-client
nix profile install github:zydra-sh/zydra-client
```

On NixOS or with home-manager, add the flake as an input. Its overlay gives you `pkgs.zydra`:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    zydra.url = "github:zydra-sh/zydra-client";
    zydra.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, zydra, ... }: {
    nixosConfigurations.my-machine = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ./configuration.nix
        ({ pkgs, ... }: {
          nixpkgs.overlays = [ zydra.overlays.default ];
          environment.systemPackages = [ pkgs.zydra ];  # or home.packages in home-manager
        })
      ];
    };
  };
}
```

The flake builds on Linux (x86_64 and aarch64) and Apple silicon Macs. Intel Macs take Homebrew or Cargo.

### Homebrew

On macOS and Linux:

```sh
brew install zydra-sh/tap/zydra
```

### Debian and Ubuntu

From the signed apt repository (Debian 12 or newer, Ubuntu 24.04 or newer, amd64 and arm64):

```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSLo /etc/apt/keyrings/zydra-archive-keyring.pgp https://zydra-sh.github.io/apt/zydra-archive-keyring.pgp
sudo curl -fsSLo /etc/apt/sources.list.d/zydra.sources https://zydra-sh.github.io/apt/zydra.sources
sudo apt update && sudo apt install zydra
```

### Arch Linux

From the signed pacman repository, the static binary as `zydra-bin` (x86_64 and aarch64):

```sh
curl -fsSLo zydra.asc https://zydra-sh.github.io/arch/zydra.asc
gpg --show-keys zydra.asc   # 6F2FCAAB171793E3F737256E97A285472A9D4822
sudo pacman-key --add zydra.asc
sudo pacman-key --lsign-key 6F2FCAAB171793E3F737256E97A285472A9D4822
printf '\n[zydra]\nServer = https://zydra-sh.github.io/arch/$arch\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu zydra-bin
```

### Windows

The MSI or zip from [Releases](https://github.com/zydra-sh/zydra-client/releases), or `choco install zydra`. On Windows `zydra` opens the cloud desktop; the local desktop is Linux and macOS for now.

### Cargo

With Rust 1.89 or newer:

```sh
cargo install --locked --git https://github.com/zydra-sh/zydra-client zydra-client
```

[Releases](https://github.com/zydra-sh/zydra-client/releases) also has static Linux, macOS and FreeBSD builds, `.deb`, `.rpm` and AppImages. [docs/install.md](docs/install.md) covers those, checksums, makepkg, the install script and updates.

## Docker

The image `ghcr.io/zydra-sh/zydra` runs zydra's desktop on a server of yours: sshd on one port, keys only. Save this as `compose.yaml`, put your public key in `AUTHORIZED_KEYS`, then run `docker compose up -d`:

```yaml
services:
  zydra:
    # For terminals alone: ghcr.io/zydra-sh/zydra:0.3.0-slim, and drop security_opt.
    image: ghcr.io/zydra-sh/zydra:0.3.0
    container_name: zydra
    restart: unless-stopped
    ports:
      - "2222:2222"
    environment:
      PUID: "1000"
      PGID: "1000"
      TZ: Etc/UTC
      AUTHORIZED_KEYS: "ssh-ed25519 AAAA... you@laptop"
    volumes:
      - ./config:/config
    shm_size: "1gb"
    # Lets terminal-browser's Chromium start, and turns off the container's syscall filter.
    security_opt:
      - seccomp=unconfined
```

Then, from your laptop:

```sh
zydra ssh -p 2222 zydra@your-server
```

The image isn't published yet. Until it is, build it from [`zydra-client/packaging/docker`](zydra-client/packaging/docker) as [docs/own-machine.md](docs/own-machine.md#in-a-container) explains, along with the `docker run` form and what a container doesn't give you.

## First run

```sh
zydra                # a desktop in this terminal, on your computer, no account
zydra ssh me@server  # the desktop on a machine of yours, over your own ssh
zydra cloud          # your Zydra cloud computer, drawn by this client
ssh zydra.sh         # the same cloud desktop, with nothing installed
```

The first `zydra` starts the local desktop and the next one attaches to it, shells and all. `zydra -s NAME` opens a second desktop called NAME. `zydra ssh` offers to copy itself to the other machine if that's a Linux box without it. With no cloud desktop yet, `zydra cloud` offers a free demo with no sign-up.

Run it in a plain terminal tab, not inside tmux or screen. There it falls back to text and draws pictures as coloured blocks. Kitty, Ghostty, WezTerm, Konsole, iTerm2 and Sixel terminals such as foot get real pixels; [docs/terminals.md](docs/terminals.md) has the full list. On Windows `zydra` opens the cloud desktop only, for now.

## Keys

| Key | What it does |
|---|---|
| Alt+M | The menu: Settings, Detach, Quit Zydra |
| Alt+P | The launcher |
| Alt+/ | Every key, each one rebindable |
| Alt+H, Alt+L | The window to the left or right |
| Alt+J, Alt+K | Down or up a stacked column, then the workspace below or above |
| Alt+Shift+H, J, K, L | Move the window |
| Alt+F, Alt+W | Fullscreen, close the window |
| Alt+Shift+C | Switch between Tiling and Cosmoja |
| Alt+Shift+S | The agent chat, docked on the left |
| Alt+Shift+A | Ask the agent about the focused window |
| Alt+Shift+F | Pin the agent chat beside the windows, or float it over them |
| A push into the top-left corner | The agent chat, floating over the windows |
| Alt+Shift+Z | zydra's own menu: detach, the plain text view, copy diagnostics, reconnect over a network |

On a Mac, Option is Alt for zydra's keys in WezTerm, Ghostty, iTerm2 and Kitty. Terminal.app needs [a few other chords](docs/terminals.md#the-option-key-on-a-mac).

## Agent chat

Alt+Shift+S opens a chat with your coding agent on the left, and the windows move over to make room. Ask it about your code, the desktop or the window you were just in. Tables, pictures and charts in its answers are drawn in the chat, so you read the answer and not its Markdown. Each window gets its own tab and its own session.

Alt+Shift+A, or a click on `❯ Ask` in the status bar, asks about the focused window without leaving it. The bar turns into a prompt box and the answer grows up from it. Esc folds it away.

A quick push of the pointer into the top-left corner floats the chat over your windows. Esc or a click outside closes it. Alt+Shift+F pins it beside the windows, or lets it float again.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/agent-chat-dark.jpg">
  <img alt="zydra in Kitty, tiled: the agent chat docked on the left with an answer that has a table, a bar plot and a chart, beside a Python script open in Neovim" src="docs/agent-chat-light.jpg" width="100%">
</picture>

The chat runs Claude Code through `claude-agent-acp`, signed in with your own Claude account. Put it on your PATH with `npm install -g @agentclientprotocol/claude-agent-acp` or `nix profile install github:numtide/llm-agents.nix#claude-agent-acp`. For Codex, install `codex-acp` and set `agent = "codex"` in config.toml. zydra never sees your login token.

zydra starts the agent in the mode where it asks first. Before it edits a file or runs a command, a card in the chat shows what it wants to do. Pick an answer with Tab or the arrow keys and press Enter.

It works the same on the local desktop, on your own server over `zydra ssh` and on a Zydra cloud desktop. [docs/agent-chat.md](docs/agent-chat.md) has the details.

## Layouts and settings

- **Tiling or Cosmoja.** Tiling puts windows in columns that scroll sideways; Cosmoja floats them under a top bar, with a dock.
- **Boxy** is Tiling with square windows edge to edge, no gaps, one thin line between them.
- **config.toml** holds every setting and key. Alt+M, Settings writes it to `~/.config/zydra/config.toml` (`~/Library/Application Support/sh.zydra.zydra/` on a Mac), and you can edit it by hand.

zydra makes two requests on its own, each once a day at most: an update check, which `update_check = false` turns off, and [the usage report](#the-usage-report). The local desktop is a preview; [docs/local-desktop.md](docs/local-desktop.md) says what holds up and what is still experimental.

## The usage report

Once a day at most, zydra sends a small usage report to zydra.sh, so I know how many people use it and how. It has no account, no ID and no names, and I can't tell that two reports came from the same person. This is all of it, for someone who had a local desktop open on 21 December:

```json
{
  "v": 1,
  "version": "0.3.0",
  "os": "linux",
  "arch": "x86_64",
  "channel": "homebrew",
  "install_age": "week",
  "new_week": false,
  "new_month": false,
  "report": {
    "day": "2026-12-21",
    "local": true,
    "cloud": false,
    "sessions": { "lt1m": 0, "1to10m": 2, "10to60m": 1, "1to4h": 1, "gt4h": 0 },
    "tiers": ["kitty"],
    "terminals": ["ghostty"],
    "programs": ["claude", "nvim", "lazygit"],
    "crashes": []
  }
}
```

`install_age` is how long ago zydra first ran on this computer, in five steps. `programs` only ever holds names from [a fixed list](zydra-client/README.md#the-usage-report), seen in a local desktop's windows. A program that isn't on the list isn't counted, not even as "other", and nothing in a cloud desktop is looked at. A crash is a line number in zydra's own source. File names, folders, commands, window titles and what you type never go.

The first time you run zydra it says so in one line, and it sends nothing that time. Every report it sends is also in `telemetry.jsonl`, next to config.toml, and `zydra telemetry status` prints the next one.

Any one of these turns it off:

- `zydra telemetry off`
- "Daily usage report" in the local desktop's Settings (Alt+M), or `telemetry = false` in config.toml, which is what both of these write
- `DO_NOT_TRACK=1` or `ZYDRA_NO_TELEMETRY=1` in your environment

It's off on CI servers, in debug builds and in anything run from cargo's `target/` directory. The code is [`telemetry.rs`](zydra-client/src/telemetry.rs), and the [Privacy Policy](https://zydra.sh/privacy-policy/) covers what happens to the numbers.

## More

- [The local desktop](docs/local-desktop.md): sessions that come back after a reboot, every setting, what is still a preview
- [Your own machine](docs/own-machine.md): `zydra ssh` in detail, and the Docker image
- [Zydra cloud](docs/cloud.md): rewind, GPU, public ports, and keypress latency against plain ssh
- [The agent chat](docs/agent-chat.md): every key, answers with pictures and charts, permission cards, setting up Claude Code or Codex
- [Terminals](docs/terminals.md): drawing tiers, tested terminals, the Mac Option key, troubleshooting
- [Building and what's open](docs/building.md)
- [zydra-client/README.md](zydra-client/README.md): flags, key order, host keys, ports, `~/.ssh/config`

## Contributing and licence

Bug reports and pull requests are welcome; [CONTRIBUTING.md](CONTRIBUTING.md) has the details, and pull requests need a one-time [CLA](CLA.md) signature. Security problems go to `security@zydra.sh` ([SECURITY.md](SECURITY.md)), not an issue.

AGPL-3.0-only, see [LICENSE](LICENSE). `zydra --licenses` lists everything built into the binary.

<br>

<p align="center">
  <a href="https://zydra.sh/articles/"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-read-dark.png"><img alt="Read the essays" src="docs/button-read-light.png" height="46"></picture></a>
  <a href="https://teledream.dev"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-about-dark.png"><img alt="More about me" src="docs/button-about-light.png" height="46"></picture></a>
  <br>
  <a href="https://discord.gg/FEpBjPhATz"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-discord-dark.png"><img alt="Zydra on Discord" src="docs/button-discord-light.png" height="46"></picture></a>
  <a href="https://x.com/zydrash"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-x-dark.png"><img alt="Zydra on X" src="docs/button-x-light.png" height="46"></picture></a>
  <a href="https://bsky.app/profile/zydrash.bsky.social"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-bluesky-dark.png"><img alt="Zydra on Bluesky" src="docs/button-bluesky-light.png" height="46"></picture></a>
</p>

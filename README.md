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

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/hero-local-dark.jpg">
  <img alt="zydra in Kitty, tiled: Claude Code has just built a bakery's site, open beside it in a browser window" src="docs/hero-local-light.jpg" width="100%">
</picture>

## Why

[I](https://teledream.dev) made Zydra after seeing a gap in cloud sandboxes: you either SSH in with no GUI, or you VNC in with no integration (clipboard, notifications, keys, theme). So I gave a third option a shot: bring the GUI to SSH, via the Kitty graphics protocol, and hook it up to a cloud VM with a custom compositor. Now with `zydra`, a native client that uses the same idea locally, as a multiplexer (free, no account).

## On your computer

`zydra` with no arguments opens a desktop in the terminal you already have open. It runs on your machine, with no account and nothing in the cloud. Shells and TUIs open as windows.

- **Two layouts.** Tiling puts windows in full-width columns that scroll sideways. Cosmoja floats them, with title bars, a top bar and a dock. Alt+M, Settings switches between them, next to Transparency, Frosted, Wallpaper and Reduced motion.
- **Shells that outlive the terminal.** The desktop is a small server process, `zydra --local-server`, on a private Unix socket with no network port. Close the terminal and your shells keep running.
- **Detach and attach.** Alt+M, Detach leaves the shells running. `zydra` attaches again. Alt+M, Quit Zydra closes every shell and the server.
- **More than one desktop.** `zydra -s NAME` opens the desktop called NAME, and `zydra ls` lists the ones running here.
- **Your keys.** Alt+/ lists every key, and any of them can be rebound. Settings and keys save to `local-settings.json` at once.

Windows are drawn with real pixels in Kitty, Ghostty and WezTerm and as text everywhere else ([Terminals](#terminals) has the full list). The local desktop is a preview for now, and `zydra --version` says so.

## And in the cloud

`zydra cloud` opens your [Zydra](https://zydra.sh) cloud desktop in the same terminal. It's the desktop `ssh zydra.sh` and the browser open too: a VM that stays on while your agents work overnight, with a GPU, a timeline you can rewind and ports with their own HTTPS links.

<table>
  <tr>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="docs/showcase-dark.jpg"><img alt="The Tiling layout over ssh zydra.sh: Claude Code next to the bakery site it built, and a Zydra desktop on a phone" src="docs/showcase-light.jpg" width="100%"></picture>
      <sub>Tiling over plain ssh, and a Zydra desktop on your phone.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="docs/web-dark.jpg"><img alt="The desktop in a browser tab at zydra.sh/view: Hermes Agent next to the page it made" src="docs/web-light.jpg" width="100%"></picture>
      <sub>Or in a browser tab. Hermes Agent next to the page it made.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="docs/tile-publish-dark.jpg"><img alt="The Ports panel asking to make port 5173 public, and the bakery site at its zydra.page address" src="docs/tile-publish-light.jpg" width="100%"></picture>
      <sub>Tick a port and it is on HTTPS at its own zydra.page address.</sub>
    </td>
  </tr>
  <tr>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="docs/tile-rewind-dark.jpg"><img alt="The timeline over the desktop: its branches, Back and Live" src="docs/tile-rewind-light.jpg" width="100%"></picture>
      <sub>Scrub back and restore the whole VM to before the agent broke something.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="docs/tile-gpu-dark.jpg"><img alt="Doom running on the desktop's GPU" src="docs/tile-gpu-light.jpg" width="100%"></picture>
      <sub>Every plan has a GPU. Yes, Doom runs.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="docs/tile-selfhost-dark.jpg"><img alt="A Minecraft world hosted on Zydra" src="docs/tile-selfhost-light.jpg" width="100%"></picture>
      <sub>A Minecraft server your friends join by name.</sub>
    </td>
  </tr>
</table>

Over `ssh zydra.sh` the server streams pictures of the screen. `zydra cloud` gets the desktop itself instead: windows, cells of text, pictures, the wallpaper. It draws all of that on your machine, so text stays real terminal text in your font, hover lights up without a round trip, and typing is quicker.

## Why `zydra cloud` when ssh already works

We measured keypress to echo in the same Kitty window, against the same zsh on the same desktop, 24 keys each:

| Layout | `zydra cloud`, median | `ssh zydra.sh`, median |
|---|---|---|
| Cosmoja, the floating windows | 31 ms | 94 ms |
| Tiling | 29 ms | 33 ms |

So about three times faster in Cosmoja. Over plain ssh the server paints every frame of Cosmoja's glass, title bars and dock and ships it as images. `zydra cloud` gets the scene and paints those itself with the same drawing code, so a keypress only has to bring back the new text. Tiling was already quick over ssh, and it stays a little quicker here.

Your numbers will depend on your connection. The gap comes from where the drawing happens.

## Install

### Nix

Run it once without installing anything:

```sh
nix run github:zydra-sh/zydra-client
```

Or keep it in your profile:

```sh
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

The flake builds on Linux (x86_64 and aarch64) and on Apple silicon Macs, from this repository's `Cargo.lock`. Intel Macs take Homebrew or Cargo, since nixpkgs no longer builds for them. `nix develop` gives you a shell with the toolchain.

### Cargo

With Rust 1.89 or newer:

```sh
cargo install --locked --git https://github.com/zydra-sh/zydra-client zydra-client
```

### Homebrew

On macOS (Apple silicon and Intel) and Linux:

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

The key only signs this repository, and [Zydra-sh/apt](https://github.com/zydra-sh/apt) has its fingerprint and what each file does.

### Arch Linux

From the signed pacman repository, the static binary as `zydra-bin`, for x86_64 and aarch64:

```sh
curl -fsSLo zydra.asc https://zydra-sh.github.io/arch/zydra.asc
gpg --show-keys zydra.asc   # 6F2FCAAB171793E3F737256E97A285472A9D4822
sudo pacman-key --add zydra.asc
sudo pacman-key --lsign-key 6F2FCAAB171793E3F737256E97A285472A9D4822
printf '\n[zydra]\nServer = https://zydra-sh.github.io/arch/$arch\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu zydra-bin
```

Or build it with makepkg. Every release has the PKGBUILDs filled in for it, `zydra.PKGBUILD` from source and `zydra-bin.PKGBUILD` with the static binary (templates in [`zydra-client/packaging/aur`](zydra-client/packaging/aur)):

```sh
mkdir zydra && cd zydra
curl -Lo PKGBUILD https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra.PKGBUILD
makepkg -si
```

The AUR packages come once AUR account registration opens again.

### Windows

[Releases](https://github.com/zydra-sh/zydra-client/releases) has an MSI and a zip for x86_64, and `zydra-client-installer.ps1` for PowerShell. On Windows `zydra` opens the cloud desktop; the local desktop is Linux and macOS for now. winget and Chocolatey packages follow once their reviewers accept them.

### Release binaries

[Releases](https://github.com/zydra-sh/zydra-client/releases) has static Linux builds for x86_64 and aarch64, macOS builds for Apple silicon and Intel, Windows on x86_64 as a zip and an MSI, FreeBSD on x86_64, `.deb` and `.rpm` packages, and Linux AppImages. Every release lists its files' SHA-256 sums in `SHA256SUMS`, so check the download before you run it:

```sh
curl -LO https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra-client-x86_64-unknown-linux-musl.tar.xz
curl -LO https://github.com/zydra-sh/zydra-client/releases/latest/download/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
```

Each file also has a GitHub build attestation, which `gh attestation verify FILE --repo zydra-sh/zydra-client` checks against this repository's release workflow.

The macOS and Windows builds aren't signed yet. On a Mac, Homebrew, curl and the install script leave the file unmarked, so Gatekeeper lets it run; a copy your browser saved needs `xattr -d com.apple.quarantine zydra` first. On Windows, SmartScreen asks about the MSI once: More info, then Run anyway.

### AppImage

If the tarball is somehow awkward on your system, there's an AppImage for x86_64 and aarch64. It's the same static binary in a file you can make executable and run, or double-click: with no terminal around it opens one (`$TERMINAL`, then `x-terminal-emulator`, kitty, Ghostty, GNOME Terminal, Konsole or xterm) and runs `zydra` in it.

```sh
curl -LO https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra-x86_64.AppImage
chmod +x zydra-x86_64.AppImage
./zydra-x86_64.AppImage
```

AppImages mount themselves with FUSE, so the system needs `fusermount` (the `fuse3` package on Debian and Ubuntu; libfuse2 is not needed). Where there's no FUSE, such as in a container, run it with `--appimage-extract-and-run` before zydra's own options, or set `APPIMAGE_EXTRACT_AND_RUN=1`: it then unpacks to `/tmp` for that run.

```sh
./zydra-x86_64.AppImage --appimage-extract-and-run --version
```

### The install script, if nothing above fits

Here's everything it does: it works out your OS and CPU, downloads the matching archive from the latest release, puts `zydra` in `~/.cargo/bin`, adds that directory to your `PATH` in your shell's profile if it isn't there yet (`ZYDRA_CLIENT_NO_MODIFY_PATH=1` skips that), and writes an install receipt to `~/.config/zydra-client/` so `zydra update` knows how it got there. Read it before you run it:

```sh
curl --proto '=https' --tlsv1.2 -LsSf -o zydra-installer.sh https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra-client-installer.sh
less zydra-installer.sh
sh zydra-installer.sh
```

### Updates

Installed with the script or the MSI? `zydra update` updates it. An AppImage you replace with the newer file, or update with AppImageUpdate, which reads the update information inside it. Anything else updates the way that package manager does. Once a day `zydra` reads one small static file, `https://zydra.sh/client/latest.json`, and tells you when a newer version is out. It never updates on its own and sends nothing back (`ZYDRA_NO_UPDATE_CHECK=1` turns the check off).

## First run

```sh
zydra          # the desktop on your computer, no account
zydra cloud    # your Zydra cloud desktop
```

The first `zydra` starts the local desktop. The next one attaches to it, shells and all.

If none of your SSH keys opens a cloud desktop yet, `zydra cloud` asks what you want to do. Start a free demo, sign in with an account you made on the web, open the local desktop, or quit. The demo needs no sign-up. `zydra` makes a key of its own for it, so your other keys stay out of it.

Already have a cloud desktop? `zydra cloud` signs in with the key that opened it last time and you're in. It signs with exactly one key per connection, on purpose, because Zydra ties the first key you sign with to an account. `zydra login` adds this computer's key to an account you made on the web.

And `ssh zydra.sh` still works from anywhere, no install needed. It's the same cloud desktop either way.

Alt+Shift+Z opens `zydra`'s own menu: detach, reconnect, switch to the classic ssh session, or copy diagnostics for a bug report. Every other key goes to the desktop, Ctrl+C included.

## Terminals

On start `zydra` asks the terminal what it can draw, then picks the best way it knows:

| Tier | Pictures drawn with | Terminals |
|---|---|---|
| Kitty | Kitty graphics and Unicode placeholders | Kitty, Ghostty, WezTerm, Konsole |
| iTerm2 | inline images | iTerm2 |
| Sixel | Sixel | foot, xterm, Windows Terminal, any terminal that reports Sixel |
| Text | half blocks and box drawing | everything else, and anything inside tmux or screen |

Text is real terminal text in every tier. `--tier kitty|iterm|sixel|text` picks a tier yourself. `--plain` shows the focused window alone as plain text, with no pictures or animation, which is what screen readers want.

Kitty's default `repaint_delay` (10 ms) caps it near 100 fps. On a 120 Hz monitor, `repaint_delay 8` in `kitty.conf` lets it keep up (optional).

Every terminal above runs in CI on each platform it ships for ([platforms.yml](.github/workflows/platforms.yml)): Kitty, WezTerm, Ghostty, Konsole, foot, xterm, Alacritty and GNOME Terminal on Arch, Ubuntu, Debian, Fedora, openSUSE and Alpine; Terminal.app, iTerm2, WezTerm and Ghostty on macOS; conhost and Windows Terminal on Windows, where `zydra cloud` runs and the local desktop doesn't yet. Kitty before 0.28 (Debian 12 ships 0.26) gets the text tier.

On a Mac, Option types characters unless your terminal sends it as Alt. WezTerm and Ghostty send Option as Alt out of the box, so every Option key is the Alt key there. In iTerm2 and Kitty, `zydra` reads Option through the Kitty keyboard protocol: Option plus a key Zydra binds is that Alt key (Option+P the launcher, Option+Shift+C the layout, Option+Q kills a window), and any other Option character, like ç from Option+C, types as usual. The letters whose Option is a dead key and that Zydra binds (E, I, N and the backquote) are Alt keys too, so é and friends come from press-and-hold there. Terminal.app has no such protocol, so there Option+Shift+P (launcher), Option+Shift+Q (menu) and Option+Space (overview) work, and everything else is in the menu, Alt+Shift+Q: Settings, Layout switches Tiling and Cosmoja. Or turn on "Use Option as Meta key" in Terminal's profile settings.

`zydra --help` lists the rest, and [zydra-client/README.md](zydra-client/README.md) explains key order, host keys, ports and `~/.ssh/config` support.

## What's open and what isn't

Open, in this repository, under AGPL-3.0-only:

- `zydra-client`, the `zydra` binary.
- `zydra-proto`, the client protocol: message types, framing, validation and the streaming deflate. It's `no_std`.
- `desktop-paint`, the compositor's pixel drawing, meaning Cosmoja's bar, dock, window chrome and glass. The web player uses it too.
- `timeline-format`, the format of Zydra's timeline recordings.
- `proto-web`, the web app's protocol core, built to wasm.

The service stays closed. The front door, the VM keeper, the guest compositor and the recipes engine are private. So you can read every line that runs on your machine and how it talks to the server, and you can write your own client against `zydra-proto`. You can't host your own Zydra from this repository.

## Building

```sh
cargo build --release    # target/release/zydra
cargo test               # zydra's tests
cargo test -p zydra-proto --all-features
cargo test -p zydra-desktop-paint
cargo test -p zydra-timeline-format
```

The tests run `zydra` in a pseudo-terminal against a fake SSH server on 127.0.0.1 that replays recorded server streams. They need no account and reach nothing outside your machine.

`proto-web` is a workspace of its own: `cd proto-web && cargo build --release --target wasm32-unknown-unknown`.

## Launch with Zydra

<p>
  <a href="https://zydra.sh/launch/zydra-sh/zydra-client/"><img alt="Launch with Zydra" src="docs/launch-badge.svg"></a>
</p>

The badge opens this repository cloned into a Zydra desktop, so you can read and build `zydra` there without setting anything up on your machine. Got a repo that runs well on Zydra? Put the same badge in its README:

```md
[![Launch with Zydra](https://zydra.sh/badge/launch.svg)](https://zydra.sh/launch/OWNER/REPO/)
```

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) has the details. Pull requests need a one-time signature of the [contributor licence agreement](CLA.md), and a bot asks for it on your first one. Found a security problem? Please read [SECURITY.md](SECURITY.md) and email `security@zydra.sh` rather than opening an issue.

## License

AGPL-3.0-only, see [LICENSE](LICENSE). `zydra --licenses` prints the licences of everything built into the binary, and [zydra-client/THIRD_PARTY.txt](zydra-client/THIRD_PARTY.txt) holds the same text.

<br>

<p align="center">
  <a href="https://zydra.sh/articles/"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-read-dark.png"><img alt="Read the essays" src="docs/button-read-light.png" height="46"></picture></a>
  <a href="https://teledream.dev"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-about-dark.png"><img alt="More about me" src="docs/button-about-light.png" height="46"></picture></a>
  <br>
  <a href="https://discord.gg/FEpBjPhATz"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-discord-dark.png"><img alt="Zydra on Discord" src="docs/button-discord-light.png" height="46"></picture></a>
  <a href="https://x.com/zydrash"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-x-dark.png"><img alt="Zydra on X" src="docs/button-x-light.png" height="46"></picture></a>
  <a href="https://bsky.app/profile/zydrash.bsky.social"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/button-bluesky-dark.png"><img alt="Zydra on Bluesky" src="docs/button-bluesky-light.png" height="46"></picture></a>
</p>

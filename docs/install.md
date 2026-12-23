<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Installing zydra

Every way to install `zydra`, in full. The [README](../README.md#install) has the one-liners.

## Nix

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

## Cargo

With Rust 1.89 or newer:

```sh
cargo install --locked --git https://github.com/zydra-sh/zydra-client zydra-client
```

## Homebrew

On macOS (Apple silicon and Intel) and Linux:

```sh
brew install zydra-sh/tap/zydra
```

## Debian and Ubuntu

From the signed apt repository (Debian 12 or newer, Ubuntu 24.04 or newer, amd64 and arm64):

```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSLo /etc/apt/keyrings/zydra-archive-keyring.pgp https://zydra-sh.github.io/apt/zydra-archive-keyring.pgp
sudo curl -fsSLo /etc/apt/sources.list.d/zydra.sources https://zydra-sh.github.io/apt/zydra.sources
sudo apt update && sudo apt install zydra
```

The key only signs this repository, and [Zydra-sh/apt](https://github.com/zydra-sh/apt) has its fingerprint and what each file does.

## Arch Linux

From the signed pacman repository, the static binary as `zydra-bin`, for x86_64 and aarch64:

```sh
curl -fsSLo zydra.asc https://zydra-sh.github.io/arch/zydra.asc
gpg --show-keys zydra.asc   # 6F2FCAAB171793E3F737256E97A285472A9D4822
sudo pacman-key --add zydra.asc
sudo pacman-key --lsign-key 6F2FCAAB171793E3F737256E97A285472A9D4822
printf '\n[zydra]\nServer = https://zydra-sh.github.io/arch/$arch\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu zydra-bin
```

Or build it with makepkg. Every release has the PKGBUILDs filled in for it, `zydra.PKGBUILD` from source and `zydra-bin.PKGBUILD` with the static binary (templates in [`zydra-client/packaging/aur`](../zydra-client/packaging/aur)):

```sh
mkdir zydra && cd zydra
curl -Lo PKGBUILD https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra.PKGBUILD
makepkg -si
```

The AUR packages come once AUR account registration opens again.

## Windows

[Releases](https://github.com/zydra-sh/zydra-client/releases) has an MSI and a zip for x86_64, and `zydra-client-installer.ps1` for PowerShell. On Windows `zydra` opens the cloud desktop; the local desktop is Linux and macOS for now. Chocolatey has it too (`choco install zydra`); the winget package follows once its reviewers accept it.

## Release binaries

[Releases](https://github.com/zydra-sh/zydra-client/releases) has static Linux builds for x86_64 and aarch64, macOS builds for Apple silicon and Intel, Windows on x86_64 as a zip and an MSI, FreeBSD on x86_64, `.deb` and `.rpm` packages, and Linux AppImages. Every release lists its files' SHA-256 sums in `SHA256SUMS`, so check the download before you run it:

```sh
curl -LO https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra-client-x86_64-unknown-linux-musl.tar.xz
curl -LO https://github.com/zydra-sh/zydra-client/releases/latest/download/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
```

Each file also has a GitHub build attestation, which `gh attestation verify FILE --repo zydra-sh/zydra-client` checks against this repository's release workflow.

The macOS and Windows builds aren't signed yet. On a Mac, Homebrew, curl and the install script leave the file unmarked, so Gatekeeper lets it run; a copy your browser saved needs `xattr -d com.apple.quarantine zydra` first. On Windows, SmartScreen asks about the MSI once: More info, then Run anyway.

## AppImage

If the tarball is awkward on your system, there's an AppImage for x86_64 and aarch64. It's the same static binary in a file you can make executable and run, or double-click. With no terminal around it opens one (`$TERMINAL`, then `x-terminal-emulator`, kitty, Ghostty, GNOME Terminal, Konsole or xterm) and runs `zydra` in it.

```sh
curl -LO https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra-x86_64.AppImage
chmod +x zydra-x86_64.AppImage
./zydra-x86_64.AppImage
```

AppImages mount themselves with FUSE, so the system needs `fusermount` (the `fuse3` package on Debian and Ubuntu; libfuse2 is not needed). Where there's no FUSE, such as in a container, run it with `--appimage-extract-and-run` before zydra's own options, or set `APPIMAGE_EXTRACT_AND_RUN=1`. It then unpacks to `/tmp` for that run.

```sh
./zydra-x86_64.AppImage --appimage-extract-and-run --version
```

## The install script, if nothing above fits

Here's everything it does. It works out your OS and CPU, downloads the matching archive from the latest release, puts `zydra` in `~/.cargo/bin`, adds that directory to your `PATH` in your shell's profile if it isn't there yet (`ZYDRA_CLIENT_NO_MODIFY_PATH=1` skips that), and writes an install receipt to `~/.config/zydra-client/` so `zydra update` knows how it got there. Read it before you run it:

```sh
curl --proto '=https' --tlsv1.2 -LsSf -o zydra-installer.sh https://github.com/zydra-sh/zydra-client/releases/latest/download/zydra-client-installer.sh
less zydra-installer.sh
sh zydra-installer.sh
```

## Updates

Installed with the script? `zydra update` updates it. The MSI can't update itself: download the newer one from [Releases](https://github.com/zydra-sh/zydra-client/releases) and run it. An AppImage you replace with the newer file, or update with AppImageUpdate, which reads the update information inside it. Anything else updates the way that package manager does.

Once a day `zydra` reads one small static file, `https://zydra.sh/client/latest.json`, and tells you when a newer version is out. It never updates on its own, and that request sends nothing about you. `update_check = false` in [config.toml](local-desktop.md#settings) or `ZYDRA_NO_UPDATE_CHECK=1` turns the check off. Separately, and also once a day at most, it sends [a small usage report](../README.md#the-usage-report) with no account and no ID, which `zydra telemetry off` stops.

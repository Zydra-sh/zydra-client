# SPDX-License-Identifier: AGPL-3.0-only
# zydra, the native Zydra client, as a Nix flake.
#
#   nix run github:zydra-sh/zydra-client
#   nix profile install github:zydra-sh/zydra-client
#
# packages.<system>.default builds zydra from this repository's Cargo.lock
# with rustPlatform.buildRustPackage (every crate fetched by its checksum in
# the lock, so the build itself is offline); overlays.default adds
# pkgs.zydra for NixOS and home-manager configurations; devShells.default
# has the toolchain for working on it.
{
  description = "Multiplexer locally. Desktop at ssh zydra.sh.";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      # nixpkgs 26.11 dropped x86_64-darwin; Intel Macs use the release
      # binary.
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      version = (lib.importTOML ./zydra-client/Cargo.toml).package.version;
      # The workspace's sources alone, so an edit to the README, docs/ or
      # proto-web/ (a workspace of its own) rebuilds nothing.
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./Cargo.toml
          ./Cargo.lock
          ./zydra-client
          ./zydra-proto
          ./desktop-paint
          ./timeline-format
          ./zydra-layout
          ./zydra-term-input
          ./zydra-ui
          ./zydra-agent-ui
          ./zydra-agentd
          ./zydra-brain
          ./ui
        ];
      };
      zydraFor =
        pkgs:
        pkgs.callPackage ./zydra-client/packaging/nix/package.nix {
          inherit src version;
          cargoRoot = ".";
          lockFile = ./Cargo.lock;
        };
    in
    {
      overlays.default = final: _prev: { zydra = zydraFor final; };

      packages = forAllSystems (pkgs: rec {
        zydra = zydraFor pkgs;
        default = zydra;
      });

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.default;
          meta.description = "Multiplexer locally. Desktop at ssh zydra.sh.";
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = with pkgs; [
            clippy
            rustfmt
            rust-analyzer
            cargo-about
          ];
        };
      });

      checks = forAllSystems (pkgs: {
        zydra = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      });
    };
}

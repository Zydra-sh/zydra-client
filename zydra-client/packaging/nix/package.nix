# SPDX-License-Identifier: AGPL-3.0-only
# zydra, the Zydra native client. `src` holds zydra-client/ beside the crates
# it uses by path (zydra-proto/, zydra-layout/, zydra-term-input/,
# zydra-ui/, zydra-agent-ui/, zydra-agentd/,
# desktop-paint/, timeline-format/ and ui/):
# backend/ in the private repository, the root of the public one.
# Callers: the public repository's flake.nix (packages.default and
# overlays.default), the private repository's flake.nix (packages.zydra-client,
# through pkgsStatic for a static musl binary) and
# packaging/nur/pkgs/zydra/default.nix.
{
  lib,
  rustPlatform,
  cargo-about,
  pkg-config,
  zstd,
  src,
  # The crate's version (zydra-client/Cargo.toml); every caller passes it.
  version,
  # The Cargo workspace that builds zydra, relative to src: zydra-client/ is
  # one of its own in the private repository; in the public one the root is.
  cargoRoot ? "zydra-client",
  # Defaults to that workspace's Cargo.lock. NUR passes its copy instead,
  # because reading a file out of a fetched source would be import from
  # derivation.
  lockFile ? "${src}/${cargoRoot}/Cargo.lock",
  # Cargo features beyond the defaults: `window` (the native window spike)
  # links libxkbcommon, which the caller passes in `extraBuildInputs`.
  features ? [ ],
  extraBuildInputs ? [ ],
}:
rustPlatform.buildRustPackage {
  pname = "zydra";
  inherit version src cargoRoot;
  cargoLock = { inherit lockFile; };
  buildAndTestSubdir = "zydra-client";
  # nixpkgs' cargo setup hook sets ZSTD_SYS_USE_PKG_CONFIG, so zstd-sys
  # (TILE_ZSTD tiles) links nixpkgs' libzstd through pkg-config instead of
  # building its own copy; without these the build stops in zstd-sys.
  nativeBuildInputs = [ cargo-about pkg-config ];
  buildFeatures = features;
  buildInputs = [ zstd ] ++ extraBuildInputs;
  # The tests run in CI and through cargo: the fake-server tests bind
  # 127.0.0.1 and the screen tests open PTYs, which some build sandboxes
  # (Darwin's among them) refuse.
  doCheck = false;
  # The binary embeds THIRD_PARTY.txt (`zydra --licenses`): written from
  # this lock before the build, then installed beside it.
  preBuild = ''
    ZYDRA_FEATURES="${lib.concatStringsSep " " features}" sh zydra-client/packaging/third-party.sh > zydra-client/THIRD_PARTY.txt
  '';
  postInstall = ''
    install -Dm644 zydra-client/LICENSE "$out/share/licenses/zydra/LICENSE"
    install -Dm644 zydra-client/THIRD_PARTY.txt "$out/share/doc/zydra/THIRD_PARTY.txt"
  '';
  meta = {
    description = "Multiplexer locally. Desktop at ssh zydra.sh.";
    homepage = "https://zydra.sh";
    license = lib.licenses.agpl3Only;
    mainProgram = "zydra";
    # Windows: the private flake's zydra-client-windows (mingw, for Wine).
    platforms = lib.platforms.unix ++ lib.platforms.windows;
  };
}

# SPDX-License-Identifier: AGPL-3.0-only
# The NUR entry. packaging/render.sh writes it with package.nix (from
# packaging/nix/) and the release's workspace Cargo.lock beside it, and
# fills the @...@ fields. The lock is a file of this repository, so
# evaluation reads nothing out of the fetched source (NUR allows no import
# from derivation).
{ callPackage, fetchzip }:
callPackage ./package.nix rec {
  version = "@VERSION@";
  src = fetchzip {
    url = "https://github.com/@REPO@/releases/download/v${version}/source.tar.gz";
    hash = "@NARHASH:source.tar.gz@";
  };
  # The public repository's root is the Cargo workspace.
  cargoRoot = ".";
  lockFile = ./Cargo.lock;
}

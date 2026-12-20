#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Fills the package templates for one release.
#
#   packaging/render.sh VERSION OWNER/REPO ASSETS OUT [aur]
#
# ASSETS holds the release's files under their release names: dist's
# archives and source.tar.gz, and THIRD_PARTY.txt. Each template field
# becomes:
#   @VERSION@             VERSION
#   @REPO@                OWNER/REPO, the GitHub repository of the release
#   @SHA256:<asset>@      the SHA-256 of ASSETS/<asset>, lower-case hex
#   @NARHASH:<asset>@     the SRI hash fetchzip checks for ASSETS/<asset>
#                         unpacked (needs nix)
# A field naming a missing asset fails the run, so nothing ships with a
# placeholder. OUT gets aur/zydra/ and aur/zydra-bin/ (PKGBUILD and
# .SRCINFO, one AUR repository each), void/, winget/, chocolatey/, nur/ and
# homebrew/Formula/zydra.rb, laid out as each registry's repository expects.
# With `aur` it writes only aur/ (no nix needed): the release job attaches
# those two PKGBUILDs to the release for `makepkg -si`.
set -eu
[ $# -eq 4 ] || { [ $# -eq 5 ] && [ "$5" = aur ]; } || { echo "usage: $0 VERSION OWNER/REPO ASSETS OUT [aur]" >&2; exit 2; }
version=$1 repo=$2 assets=$3 out=$4
here=$(cd "$(dirname "$0")" && pwd)

field() {
    case $1 in
    VERSION) printf '%s' "$version" ;;
    REPO) printf '%s' "$repo" ;;
    SHA256:*)
        file=$assets/${1#SHA256:}
        [ -f "$file" ] || { echo "render: no asset $file" >&2; return 1; }
        sha256sum "$file" | cut -d' ' -f1 ;;
    NARHASH:*)
        file=$assets/${1#NARHASH:}
        [ -f "$file" ] || { echo "render: no asset $file" >&2; return 1; }
        unpacked=$(mktemp -d)
        tar -xzf "$file" -C "$unpacked"
        # fetchzip hashes the archive's single top directory.
        nix hash path --type sha256 --sri "$unpacked"/*
        rm -rf "$unpacked" ;;
    *) echo "render: unknown field @$1@" >&2; return 1 ;;
    esac
}

# render TEMPLATE DEST
render() {
    mkdir -p "$(dirname "$2")"
    text=$(cat "$1")
    for name in $(grep -o '@[A-Z0-9]*\(:[^@ ]*\)\{0,1\}@' "$1" | sort -u | tr -d @); do
        value=$(field "$name")
        text=$(printf '%s\n' "$text" | sed "s#@$name@#$value#g")
    done
    printf '%s\n' "$text" > "$2"
}

for pkg in zydra zydra-bin; do
    render "$here/aur/$pkg/PKGBUILD" "$out/aur/$pkg/PKGBUILD"
    render "$here/aur/$pkg/.SRCINFO" "$out/aur/$pkg/.SRCINFO"
done
[ "${5:-}" = aur ] && exit 0
render "$here/void/srcpkgs/zydra/template" "$out/void/srcpkgs/zydra/template"
for manifest in "$here"/winget/*.yaml; do
    render "$manifest" "$out/winget/manifests/z/Zydra/Zydra/$version/$(basename "$manifest")"
done
render "$here/chocolatey/zydra.nuspec" "$out/chocolatey/zydra.nuspec"
render "$here/chocolatey/tools/chocolateyinstall.ps1" "$out/chocolatey/tools/chocolateyinstall.ps1"
render "$here/nur/pkgs/zydra/default.nix" "$out/nur/pkgs/zydra/default.nix"
cp "$here/nix/package.nix" "$out/nur/pkgs/zydra/package.nix"
render "$here/homebrew/zydra.rb" "$out/homebrew/Formula/zydra.rb"
# The public repository's workspace lock (render.sh runs there, in the
# release job).
cp "$here/../../Cargo.lock" "$out/nur/pkgs/zydra/Cargo.lock"

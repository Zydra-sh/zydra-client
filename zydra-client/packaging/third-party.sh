#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Writes THIRD_PARTY.txt to stdout: the licences of the crates zydra links
# (cargo-about, from Cargo.lock, offline), then the notices of what the
# binary embeds besides code: JetBrains Mono (src/paint.rs sets window
# titles and dock letters in it), the fallback faces when the client
# builds desktop-paint with its `embedded-font` feature, and the built-in
# wallpapers' sources and licences (src/wallpaper.rs). Every package and
# installer ships its output, and the binary embeds the crate's
# THIRD_PARTY.txt for `zydra --licenses`, so after any change to
# Cargo.lock, the features or the embedded files run, from the crate:
#   sh packaging/third-party.sh > THIRD_PARTY.txt
# The release job and the nix package write it again before they build.
# Needs cargo and cargo-about. Run from anywhere; the crates beside
# zydra-client (zydra-proto, desktop-paint, timeline-format, ui/) must be
# in their places.
set -eu
crate=$(cd "$(dirname "$0")/.." && pwd)
cargo about generate --offline --locked \
    --manifest-path "$crate/Cargo.toml" \
    -c "$crate/packaging/about.toml" "$crate/packaging/about.hbs"
notice() {
    printf '%s\n%s\n\n' \
        '--------------------------------------------------------------------------------' \
        "$1 ($2):"
    cat "$3"
}
notice "The font built into zydra" ui/JetBrainsMono-OFL.txt "$crate/../ui/JetBrainsMono-OFL.txt"
if cargo tree --offline --locked --edges features --invert zydra-desktop-paint \
    --manifest-path "$crate/Cargo.toml" 2>/dev/null | grep -q 'zydra-desktop-paint feature "embedded-font"'; then
    notice "Fonts built into zydra" ui/fallback/LICENSES.txt "$crate/../ui/fallback/LICENSES.txt"
fi
notice "The wallpapers built into zydra" assets/wallpapers/CREDITS "$crate/assets/wallpapers/CREDITS"

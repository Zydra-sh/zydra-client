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
# ZYDRA_FEATURES (space-separated cargo features beyond the defaults, as the
# nix package passes them) adds those features' crates, and with `window`
# the UI fonts the native window embeds (src/native/fonts) and the licence
# of libxkbcommon, which it links (copied from 1.13.1's source).
# Needs cargo and cargo-about. Run from anywhere; the crates beside
# zydra-client (zydra-proto, desktop-paint, timeline-format, ui/) must be
# in their places.
set -eu
crate=$(cd "$(dirname "$0")/.." && pwd)
features=${ZYDRA_FEATURES:-}
cargo about generate --offline --locked ${features:+--features "$features"} \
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
case " $features " in
*" window "*)
    notice "The UI fonts built into the native window (Source Sans 3; JetBrains Mono Bold under ui/JetBrainsMono-OFL.txt)" src/native/fonts/SourceSans3-OFL.md "$crate/src/native/fonts/SourceSans3-OFL.md"
    notice "The C library libxkbcommon, which the native window links" src/native/libxkbcommon-LICENSE.txt "$crate/src/native/libxkbcommon-LICENSE.txt"
    ;;
esac
notice "The wallpapers built into zydra" assets/wallpapers/CREDITS "$crate/assets/wallpapers/CREDITS"

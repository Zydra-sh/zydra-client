#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Builds zydra-ARCH.AppImage from an unpacked musl archive (zydra, LICENSE,
# THIRD_PARTY.txt, as dist packs them), with its .sha256 in dist's format.
#
#   packaging/appimage/build.sh ARCHIVE_DIR ARCH OUT TOOLS [REPO]
#
# ARCH is x86_64 or aarch64; TOOLS is the directory fetch-tools.sh filled.
# With REPO (owner/name) the AppImage carries update information for that
# repository's latest GitHub release, and OUT also gets
# zydra-ARCH.AppImage.zsync, which AppImageUpdate reads.
# appimagetool is an AppImage too; it runs extracted, so no FUSE is needed.
set -eu
[ $# -eq 4 ] || [ $# -eq 5 ] || { echo "usage: $0 ARCHIVE_DIR ARCH OUT TOOLS [REPO]" >&2; exit 2; }
archive=$1
arch=$2
out=$3
tools=$(cd "$4" && pwd)
repo=${5:-}
here=$(cd "$(dirname "$0")" && pwd)
name=zydra-$arch.AppImage

appdir=$(mktemp -d)
trap 'rm -rf "$appdir"' EXIT
install -D -m 0755 "$here/AppRun" "$appdir/AppRun"
install -D -m 0755 "$archive/zydra" "$appdir/usr/bin/zydra"
install -D -m 0644 "$archive/LICENSE" "$appdir/usr/share/doc/zydra/LICENSE"
install -D -m 0644 "$archive/THIRD_PARTY.txt" "$appdir/usr/share/doc/zydra/THIRD_PARTY.txt"
install -D -m 0644 "$here/zydra.desktop" "$appdir/zydra.desktop"
install -D -m 0644 "$here/zydra.desktop" "$appdir/usr/share/applications/zydra.desktop"
install -D -m 0644 "$here/zydra.png" "$appdir/zydra.png"
install -D -m 0644 "$here/zydra.png" "$appdir/usr/share/icons/hicolor/256x256/apps/zydra.png"
ln -s zydra.png "$appdir/.DirIcon"

mkdir -p "$out"
set -- --no-appstream --runtime-file "$tools/runtime-$arch"
if [ -n "$repo" ]; then
    set -- "$@" --updateinformation "gh-releases-zsync|${repo%%/*}|${repo#*/}|latest|$name.zsync"
fi
# appimagetool writes the .zsync into its working directory.
(cd "$out" && ARCH=$arch APPIMAGE_EXTRACT_AND_RUN=1 "$tools/appimagetool" "$@" "$appdir" "$name")
if [ -n "$repo" ]; then
    [ -s "$out/$name.zsync" ] || { echo "appimagetool wrote no $name.zsync" >&2; exit 1; }
fi
(cd "$out" && sha256sum "$name" | sed 's/  / */' > "$name.sha256")
cat "$out/$name.sha256"

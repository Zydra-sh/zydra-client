#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Downloads the pinned appimagetool for this machine and the pinned type 2
# AppImage runtime for ARCH into DIR, and checks their SHA-256.
#
#   packaging/appimage/fetch-tools.sh ARCH DIR
#
# ARCH is x86_64 or aarch64. Writes DIR/appimagetool and DIR/runtime-ARCH.
# Bump a pin by changing its version and hash together.
set -eu
[ $# -eq 2 ] || { echo "usage: $0 ARCH DIR" >&2; exit 2; }
arch=$1
dir=$2
host=$(uname -m)
tool_version=1.9.1
runtime_version=20251108
sum() {
    case $1 in
        appimagetool-x86_64.AppImage) echo ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 ;;
        appimagetool-aarch64.AppImage) echo f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158 ;;
        runtime-x86_64) echo 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
        runtime-aarch64) echo 00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
        *) echo "no pinned hash for $1" >&2; exit 2 ;;
    esac
}
fetch() {
    curl --proto '=https' --tlsv1.2 -fsSL -o "$dir/$2" "$1"
    echo "$(sum "$2")  $dir/$2" | sha256sum --check --strict
}
mkdir -p "$dir"
fetch "https://github.com/AppImage/appimagetool/releases/download/$tool_version/appimagetool-$host.AppImage" "appimagetool-$host.AppImage"
fetch "https://github.com/AppImage/type2-runtime/releases/download/$runtime_version/runtime-$arch" "runtime-$arch"
mv "$dir/appimagetool-$host.AppImage" "$dir/appimagetool"
chmod 0755 "$dir/appimagetool"

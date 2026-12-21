#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Runs an AppImage in clean Ubuntu 24.04 and Debian 12 containers and checks
# that it prints `zydra VERSION`:
#   - `--appimage-extract-and-run --version`, the way to run an AppImage
#     without FUSE (containers have none);
#   - with no terminal and a display set, as a double-click starts it: the
#     AppRun opens $TERMINAL, then a kitty or gnome-terminal found on PATH
#     (stand-ins that check their arguments and run the command with
#     --version), so each way of passing the command is covered.
#
#   packaging/appimage/test.sh APPIMAGE VERSION
set -eu
[ $# -eq 2 ] || { echo "usage: $0 APPIMAGE VERSION" >&2; exit 2; }
dir=$(cd "$(dirname "$1")" && pwd)
file=$(basename "$1")
version=$2
for image in ubuntu:24.04 debian:12; do
    echo "== $image"
    docker run --rm -v "$dir:/in:ro" -e "FILE=$file" -e "VERSION=$version" "$image" sh -ec '
        cp "/in/$FILE" /tmp/zydra.AppImage
        chmod +x /tmp/zydra.AppImage
        printed=$(/tmp/zydra.AppImage --appimage-extract-and-run --version)
        echo "--appimage-extract-and-run --version: $printed"
        case $printed in "zydra $VERSION" | "zydra $VERSION "*) ;; *) false ;; esac

        # Stand-in terminals: check the flag each one needs, then run the
        # command with --version (zydra with no arguments would connect).
        mkdir -p /tmp/terms
        stand_in() {
            printf "#!/bin/sh\nexpect=\"%s\"\nif [ -n \"\$expect\" ]; then [ \"\$1\" = \"\$expect\" ] || { echo \"\$0: first argument \$1, not \$expect\" >&2; exit 9; }; shift; fi\necho \"\$0 \$*\" >&2\nexec \"\$@\" --version\n" "$2" > "$1"
            chmod +x "$1"
        }
        stand_in /tmp/terms/my-terminal -e
        stand_in /tmp/terms/kitty ""
        stand_in /tmp/terms/gnome-terminal --
        export APPIMAGE_EXTRACT_AND_RUN=1 DISPLAY=:0
        printed=$(TERMINAL=/tmp/terms/my-terminal /tmp/zydra.AppImage < /dev/null)
        echo "double-click, \$TERMINAL: $printed"
        case $printed in "zydra $VERSION" | "zydra $VERSION "*) ;; *) false ;; esac
        printed=$(PATH=/tmp/terms:$PATH /tmp/zydra.AppImage < /dev/null)
        echo "double-click, kitty on PATH: $printed"
        case $printed in "zydra $VERSION" | "zydra $VERSION "*) ;; *) false ;; esac
        rm /tmp/terms/kitty
        printed=$(PATH=/tmp/terms:$PATH /tmp/zydra.AppImage < /dev/null)
        echo "double-click, gnome-terminal on PATH: $printed"
        case $printed in "zydra $VERSION" | "zydra $VERSION "*) ;; *) false ;; esac
        rm /tmp/terms/gnome-terminal
        if PATH=/tmp/terms:$PATH /tmp/zydra.AppImage < /dev/null > /dev/null 2> /tmp/none.txt; then
            echo "no terminal: should have failed" >&2; exit 1
        fi
        echo "no terminal: $(cat /tmp/none.txt)"
        grep -q "none was found" /tmp/none.txt'
done

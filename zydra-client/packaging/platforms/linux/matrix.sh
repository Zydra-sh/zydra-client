#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# The Linux matrix, one container at a time (run.sh): every terminal Arch and
# Ubuntu package, desktop and cloud scenarios; the other distributions with
# xterm and Kitty, plus the GUI tile with and without Xvfb on one terminal of
# each distribution.
#   ZYDRA=... REPLAY=... matrix.sh OUT [DISTRO:TERMINAL[:SCENARIO,...]...]
set -uo pipefail
OUT=$1
shift
here=$(cd "$(dirname "$0")" && pwd)
runs=("$@")
if [ ${#runs[@]} -eq 0 ]; then
    for terminal in xterm xterm-sixel kitty wezterm ghostty alacritty foot gnome-terminal konsole; do
        runs+=("arch:$terminal")
    done
    for terminal in xterm xterm-sixel kitty wezterm alacritty foot gnome-terminal konsole; do
        runs+=("ubuntu:$terminal")
    done
    for distro in debian fedora alpine opensuse; do
        runs+=("$distro:xterm" "$distro:kitty")
    done
    for distro in arch ubuntu debian fedora alpine opensuse; do
        runs+=("$distro:xterm:gui,noxvfb")
    done
fi
for run in "${runs[@]}"; do
    IFS=: read -r distro terminal scenarios <<<"$run"
    dir=$OUT/$distro-$terminal${scenarios:+-${scenarios//,/-}}
    rm -rf "$dir"
    # The perf agents' timing window (MEASURE.md): no container starts while it is held.
    while [ -d /tmp/zydra-measure.lockd ]; do sleep 30; done
    printf '%s %s\n' "$(date +%T)" "$run"
    # shellcheck disable=SC2086
    timeout 1800 "$here/run.sh" "$distro" "$terminal" "$dir" ${scenarios//,/ }
done

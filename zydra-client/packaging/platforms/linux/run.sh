#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# zydra in a real terminal in a Linux distribution's container (images.sh
# builds them), screenshots as PNG in OUT:
#   run.sh DISTRO TERMINAL OUT [SCENARIO...]
# ZYDRA: the zydra binary (static musl). The recorded desktops for the
# `cloud` scenario come from one of:
# - REPLAY_DIR: a directory with tiling/ and cosmoja/ that replay servers on
#   this host write (tests/platforms_replay.rs); the container shares the
#   host's network (ci/platforms.yml's linux job);
# - REPLAY: the platforms_replay test binary, a Nix build, run inside the
#   container with /nix/store mounted read-only (a workstation whose rootless
#   Docker cannot reach the host's loopback).
# CLOUD_KEY: a test account's key for the `cloud-account` scenario.
set -euo pipefail
DISTRO=$1 TERMINAL=$2 OUT=$3
shift 3
here=$(cd "$(dirname "$0")" && pwd)
streams=$(cd "$here/../../../tests/streams" && pwd)
: "${ZYDRA:?the zydra binary}"
[ -n "${REPLAY_DIR:-}" ] || [ -n "${REPLAY:-}" ] || { echo "run.sh: set REPLAY_DIR or REPLAY" >&2; exit 2; }
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
inner='
set -e
mkdir -p /replay/tiling /replay/cosmoja
if [ -d /replay-host ]; then
    cp -r /replay-host/. /replay/
else
    for layout in tiling cosmoja; do
        stream=desktop; [ $layout = cosmoja ] && stream=cosmoja
        ZYDRA_REPLAY_DIR=/replay/$layout ZYDRA_REPLAY_STREAM=$stream ZYDRA_REPLAY_SECONDS=3600 \
            /replay-server --ignored --nocapture >/out/replay-$layout.log 2>&1 &
    done
    for _ in $(seq 100); do [ -s /replay/tiling/port ] && [ -s /replay/cosmoja/port ] && break; sleep 0.2; done
fi
[ -f /account-key ] && install -m 600 /account-key /replay/account-key
chown -R u /replay
exec /drive.sh "$@"
'
# Chromium (terminal-browser) sandboxes itself with user namespaces, which
# the runner's AppArmor and Docker's seccomp profile refuse.
mounts=(--security-opt seccomp=unconfined --security-opt apparmor=unconfined -v "$ZYDRA:/usr/local/bin/zydra:ro" -v "$here/drive.sh:/drive.sh:ro" -v "$OUT:/out")
if [ -n "${REPLAY_DIR:-}" ]; then
    mounts+=(-v "$REPLAY_DIR:/replay-host:ro" --network host)
else
    mounts+=(-v /nix/store:/nix/store:ro -v "$REPLAY:/replay-server:ro" -v "$streams:$streams:ro")
fi
[ -z "${CLOUD_KEY:-}" ] || mounts+=(-v "$CLOUD_KEY:/account-key:ro")
docker run --rm --shm-size=1g --name "zydra-plat-$DISTRO-$TERMINAL-$$" "${mounts[@]}" \
    "zydra-plat-$DISTRO" bash -c "$inner" drive "$TERMINAL" "$@" >"$OUT/run.log" 2>&1 || echo "container exit $?" >>"$OUT/run.log"
for xwd in "$OUT"/*.xwd; do
    [ -e "$xwd" ] || continue
    "$(command -v magick || command -v convert)" "xwd:$xwd" -define png:compression-level=1 "${xwd%.xwd}.png" && rm "$xwd"
done

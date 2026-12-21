#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Smoke test of an image built from this directory: it turns healthy, a key
# in AUTHORIZED_KEYS logs in as zydra, `zydra relay` starts the desktop,
# which outlives that connection (`zydra ls` lists it afterwards), and a
# password or root login is refused. `full` also checks Xvfb and Firefox.
# Usage: smoke.sh IMAGE slim|full [DOCKER_RUN_OPTION...]
set -eu
image=$1
kind=$2
shift 2
work=$(mktemp -d)
name=zydra-smoke-$$
cleanup() {
    docker rm -fv "$name" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT
ssh-keygen -q -t ed25519 -N '' -f "$work/key"
docker run -d --name "$name" -p 127.0.0.1::2222 -e AUTHORIZED_KEYS="$(cat "$work/key.pub")" "$@" "$image" >/dev/null
health=starting
for _ in $(seq 90); do
    health=$(docker inspect -f '{{.State.Health.Status}}' "$name")
    [ "$health" = starting ] || break
    sleep 1
done
if [ "$health" != healthy ]; then
    docker logs "$name"
    echo "smoke: $image is $health" >&2
    exit 1
fi
port=$(docker port "$name" 2222/tcp | head -n 1 | sed 's/.*://')
run() {
    ssh -i "$work/key" -o IdentitiesOnly=yes -o IdentityAgent=none -o StrictHostKeyChecking=accept-new \
        -o UserKnownHostsFile="$work/known_hosts" -o BatchMode=yes -p "$port" "$@"
}
run zydra@127.0.0.1 zydra --version
run zydra@127.0.0.1 zydra relay </dev/null
run zydra@127.0.0.1 zydra ls | grep '^local '
if run root@127.0.0.1 true 2>/dev/null; then
    echo "smoke: root logged in" >&2
    exit 1
fi
if ssh -o PubkeyAuthentication=no -o PreferredAuthentications=password -o BatchMode=yes \
    -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -p "$port" zydra@127.0.0.1 true 2>/dev/null; then
    echo "smoke: a password login got in" >&2
    exit 1
fi
if [ "$kind" = full ]; then
    run zydra@127.0.0.1 'command -v Xvfb && command -v firefox-esr && echo "ZYDRA_GUI=$ZYDRA_GUI"' | grep -q '^ZYDRA_GUI=capture$'
fi
echo "smoke: $image ($kind) ok"

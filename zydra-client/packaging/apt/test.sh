#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Installs zydra from the apt repository repo.sh wrote in clean Ubuntu 24.04
# and Debian 12 containers, the way a user does (the key in
# /etc/apt/keyrings, the repository's zydra.sources, signature checked),
# and checks that `zydra --version` prints VERSION.
#
#   packaging/apt/test.sh REPO VERSION
#
# REPO is mounted as file:/repo, and apt reads only zydra.sources, so the
# test needs docker but no network.
set -eu
[ $# -eq 2 ] || { echo "usage: $0 REPO VERSION" >&2; exit 2; }
repo=$(cd "$1" && pwd)
version=$2
for image in ubuntu:24.04 debian:12; do
    echo "== $image"
    docker run --rm -v "$repo:/repo:ro" -e "VERSION=$version" "$image" sh -ec '
        install -d /etc/apt/keyrings /tmp/sources
        cp /repo/zydra-archive-keyring.pgp /etc/apt/keyrings/zydra-archive-keyring.pgp
        chmod 0644 /etc/apt/keyrings/zydra-archive-keyring.pgp
        sed "s#^URIs: .*#URIs: file:/repo#" /repo/zydra.sources > /tmp/sources/zydra.sources
        only="-o Dir::Etc::SourceList=/dev/null -o Dir::Etc::SourceParts=/tmp/sources"
        apt-get $only update
        apt-get $only install -y --no-install-recommends zydra
        apt-cache $only policy zydra
        printed=$(zydra --version)
        echo "$printed"
        case $printed in "zydra $VERSION" | "zydra $VERSION "*) ;; *) false ;; esac
        dpkg -L zydra'
done

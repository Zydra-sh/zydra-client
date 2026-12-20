#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Installs zydra-bin from a pacman repository written by repo.sh, the way a
# user does (key added and locally signed with pacman-key, the [zydra]
# section with pacman's default SigLevel, so the database and the package
# must carry good signatures), in a clean archlinux container, and checks
# `zydra --version`. Then checks that a database changed after signing is
# refused.
#
#   packaging/arch/test.sh REPO VERSION
set -eu
[ $# -eq 2 ] || { echo "usage: $0 REPO VERSION" >&2; exit 2; }
repo=$(cd "$1" && pwd)
version=$2
docker run --rm -v "$repo:/repo:ro" -e "VERSION=$version" archlinux:latest sh -ec '
    pacman-key --init > /dev/null 2>&1
    fpr=$(gpg --batch --with-colons --show-keys /repo/zydra.asc | awk -F: "\$1 == \"fpr\" { print \$10; exit }")
    pacman-key --add /repo/zydra.asc
    pacman-key --lsign-key "$fpr"
    printf "\n[zydra]\nServer = file:///repo/\$arch\n" >> /etc/pacman.conf
    pacman -Syu --noconfirm zydra-bin
    pacman -Qi zydra-bin
    printed=$(/usr/bin/zydra --version)
    echo "$printed"
    case $printed in "zydra $VERSION" | "zydra $VERSION "*) ;; *) false ;; esac
    pacman -Rns --noconfirm zydra-bin > /dev/null

    # A tampered database fails its signature.
    cp -r /repo /tmp/bad
    printf x >> /tmp/bad/x86_64/zydra.db
    sed -i "s#file:///repo/#file:///tmp/bad/#" /etc/pacman.conf
    rm -rf /var/lib/pacman/sync/zydra.db*
    if pacman -Sy --noconfirm > /tmp/bad.log 2>&1; then cat /tmp/bad.log; echo "tampered database accepted"; exit 1; fi
    grep -i "signature\|invalid\|corrupt" /tmp/bad.log
    echo "tampered database refused"'

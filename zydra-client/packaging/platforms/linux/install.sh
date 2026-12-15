#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# The release's Linux packages, made from a local static musl zydra the way
# ci/release.yml makes them, installed with each distribution's own tool in
# its zydra-plat-DISTRO container (images.sh), then `zydra --version`,
# `zydra ls` and the uninstall:
#   install.sh DISTRO ZYDRA OUT
# ubuntu, debian: the .deb with apt; fedora: the .rpm with dnf; opensuse:
# the .rpm with zypper; alpine: an .apk with apk (nfpm, unsigned: no apk is
# published yet); arch: the zydra-bin PKGBUILD with makepkg and pacman, its
# source the release archive's file name on a file:// URL. Needs nfpm and
# docker; run from the crate root. OUT gets the packages and install.txt.
set -euo pipefail
DISTRO=$1 ZYDRA=$2 OUT=$3
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
mkdir -p packaging/staging
cp "$ZYDRA" packaging/staging/zydra
cp THIRD_PARTY.txt packaging/staging/THIRD_PARTY.txt
case $DISTRO in
    ubuntu | debian) format=deb ;;
    fedora | opensuse) format=rpm ;;
    alpine) format=apk ;;
    arch) format=pkgbuild ;;
esac
if [ "$format" = pkgbuild ]; then
    archive=zydra-client-x86_64-unknown-linux-musl
    mkdir -p "$OUT/$archive"
    cp packaging/staging/zydra LICENSE THIRD_PARTY.txt "$OUT/$archive/"
    tar -C "$OUT" -cJf "$OUT/$archive.tar.xz" "$archive"
    sum=$(sha256sum "$OUT/$archive.tar.xz" | cut -d' ' -f1)
    sed -e "s|@VERSION@|$version|g" -e "s|https://github.com/@REPO@/releases/download/v\${pkgver}/$archive.tar.xz|file:///pkgs/$archive.tar.xz|" \
        -e "s|@SHA256:$archive.tar.xz@|$sum|" packaging/aur/zydra-bin/PKGBUILD >"$OUT/PKGBUILD"
    script='pacman -Sy --noconfirm --needed fakeroot >/dev/null && mkdir /build && cp /pkgs/PKGBUILD /build/ && chown -R u /build &&
        su u -c "cd /build && makepkg --nodeps" && pacman -U --noconfirm /build/zydra-bin-*.pkg.tar.* && pacman -Qi zydra-bin | head -n 3 &&
        zydra --version && su u -c "zydra ls" && pacman -R --noconfirm zydra-bin && ! test -e /usr/bin/zydra'
else
    NFPM_ARCH=amd64 VERSION=$version nfpm package -f packaging/nfpm.yaml -p "$format" -t "$OUT/"
    case $DISTRO in
        ubuntu | debian) script='apt-get install -y /pkgs/*.deb && dpkg -s zydra | head -n 8 && zydra --version && su u -c "zydra ls" && apt-get remove -y zydra && ! test -e /usr/bin/zydra' ;;
        fedora) script='dnf install -y /pkgs/*.rpm && rpm -qi zydra | head -n 6 && zydra --version && su u -c "zydra ls" && dnf remove -y zydra && ! test -e /usr/bin/zydra' ;;
        opensuse) script='zypper -n install --allow-unsigned-rpm /pkgs/*.rpm && rpm -qi zydra | head -n 6 && zydra --version && su u -c "zydra ls" && zypper -n remove zydra && ! test -e /usr/bin/zydra' ;;
        alpine) script='apk add --allow-untrusted /pkgs/*.apk && apk info -a zydra | head -n 6 && zydra --version && su u -c "zydra ls" && apk del zydra && ! test -e /usr/bin/zydra' ;;
    esac
fi
rm -rf packaging/staging
docker run --rm -v "$OUT:/pkgs:ro" "zydra-plat-$DISTRO" bash -c "set -x; $script" >"$OUT/install.txt" 2>&1 &&
    echo "install: ok" >>"$OUT/install.txt" || echo "install: FAILED ($?)" >>"$OUT/install.txt"
tail -n 12 "$OUT/install.txt"

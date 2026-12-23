#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Adds a release's .deb files to the signed apt repository and signs it again.
#
#   packaging/apt/repo.sh DEBS REPO URL
#
# REPO is the repository as it is served from URL (the checkout of the
# Pages repository, kept between releases). The .deb files in DEBS join
# pool/main/z/zydra/ beside the earlier releases', then dists/stable/ is
# written again: Packages and Packages.gz for amd64 and arm64, Release,
# InRelease (clear-signed) and Release.gpg (detached). REPO also gets the
# public key twice, zydra-archive-keyring.pgp (binary, the name Debian's
# third-party guide asks for) and zydra.asc,
# and zydra.sources, the deb822 entry that names URL and the key.
#
# The signing key is the secret key in gpg's keyring; APT_KEY_ID picks one
# when there are several, and APT_KEY_PASSPHRASE unlocks it. Needs
# apt-ftparchive (Debian's apt-utils), gpg and gzip.
#
# Users add the repository with:
#   sudo curl -fsSLo /etc/apt/keyrings/zydra-archive-keyring.pgp URL/zydra-archive-keyring.pgp
#   sudo curl -fsSLo /etc/apt/sources.list.d/zydra.sources URL/zydra.sources
#   sudo apt update && sudo apt install zydra
set -eu
[ $# -eq 3 ] || { echo "usage: $0 DEBS REPO URL" >&2; exit 2; }
debs=$(cd "$1" && pwd)
mkdir -p "$2"
repo=$(cd "$2" && pwd)
url=$3
suite=stable
component=main
architectures="amd64 arm64"

set -- "$debs"/*.deb
[ -f "$1" ] || { echo "repo: no .deb in $debs" >&2; exit 1; }
mkdir -p "$repo/pool/$component/z/zydra"
cp -- "$@" "$repo/pool/$component/z/zydra/"

cd "$repo"
for arch in $architectures; do
    dir=dists/$suite/$component/binary-$arch
    mkdir -p "$dir"
    apt-ftparchive --arch "$arch" packages pool > "$dir/Packages"
    gzip -9nkf "$dir/Packages"
done

# The Release file lists every index's hashes; written beside dists/ so
# it does not list itself.
apt-ftparchive \
    -o APT::FTPArchive::Release::Origin=Zydra \
    -o APT::FTPArchive::Release::Label=Zydra \
    -o APT::FTPArchive::Release::Suite="$suite" \
    -o APT::FTPArchive::Release::Codename="$suite" \
    -o APT::FTPArchive::Release::Architectures="$architectures" \
    -o APT::FTPArchive::Release::Components="$component" \
    -o APT::FTPArchive::Release::Description="zydra: Multiplexer locally. Desktop at ssh zydra.sh." \
    release "dists/$suite" > Release.new
mv Release.new "dists/$suite/Release"

sign() {
    if [ -n "${APT_KEY_PASSPHRASE:-}" ]; then
        printf '%s\n' "$APT_KEY_PASSPHRASE" | gpg --batch --yes --pinentry-mode loopback --passphrase-fd 0 \
            ${APT_KEY_ID:+--local-user "$APT_KEY_ID"} --digest-algo SHA512 "$@"
    else
        gpg --batch --yes ${APT_KEY_ID:+--local-user "$APT_KEY_ID"} --digest-algo SHA512 "$@"
    fi
}
sign --clearsign -o "dists/$suite/InRelease" "dists/$suite/Release"
sign --armor --detach-sign -o "dists/$suite/Release.gpg" "dists/$suite/Release"

gpg --batch --yes --export ${APT_KEY_ID:+"$APT_KEY_ID"} > zydra-archive-keyring.pgp
gpg --batch --yes --armor --export ${APT_KEY_ID:+"$APT_KEY_ID"} > zydra.asc
# The served tree is static files only: no Jekyll on GitHub Pages.
: > .nojekyll

cat > zydra.sources <<EOF
Types: deb
URIs: $url
Suites: $suite
Components: $component
Signed-By: /etc/apt/keyrings/zydra-archive-keyring.pgp
EOF
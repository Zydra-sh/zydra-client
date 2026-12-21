#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Builds zydra-bin for x86_64 and aarch64 and adds it to the signed pacman
# repository.
#
#   packaging/arch/repo.sh PKGBUILD ASSETS REPO
#
# Runs as root in Arch Linux (the release job: the archlinux container).
# PKGBUILD is the rendered packaging/aur/zydra-bin/PKGBUILD; ASSETS holds the
# release's zydra-client-{x86_64,aarch64}-unknown-linux-musl.tar.xz, so
# makepkg downloads nothing. The package only repacks the static binary, so
# the aarch64 one is built here too (CARCH=aarch64 in a copy of
# makepkg.conf).
#
# REPO is the repository as it is served (the checkout of the Pages
# repository, kept between releases): REPO/<arch>/ gets the package and its
# detached signature, and repo-add updates zydra.db there (--remove drops the
# older version's files). Pages serves no symlinks, so zydra.db and
# zydra.files are copies of the .tar.gz files repo-add writes. The database
# and every package are signed. REPO also gets zydra.asc, the public key.
#
# The signing key is ARCH_SIGNING_KEY (armored secret key) unlocked with
# ARCH_KEY_PASSPHRASE; it must be the key in packaging/arch/zydra.asc.
#
# Users add the repository with:
#   curl -fsSLo zydra.asc URL/zydra.asc
#   sudo pacman-key --add zydra.asc && sudo pacman-key --lsign-key FINGERPRINT
#   printf '[zydra]\nServer = URL/$arch\n' | sudo tee -a /etc/pacman.conf
#   sudo pacman -Syu zydra-bin
set -eu
[ $# -eq 3 ] || { echo "usage: $0 PKGBUILD ASSETS REPO" >&2; exit 2; }
[ -n "${ARCH_SIGNING_KEY:-}" ] || { echo "repo: ARCH_SIGNING_KEY is empty" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
pkgbuild=$(realpath "$1")
assets=$(realpath "$2")
mkdir -p "$3"
repo=$(realpath "$3")
architectures="x86_64 aarch64"

pacman -Syu --noconfirm --needed base-devel gnupg > /dev/null

GNUPGHOME=$(mktemp -d)
export GNUPGHOME
printf '%s\n' "$ARCH_SIGNING_KEY" | gpg --batch --import 2> /dev/null
key=$(gpg --batch --with-colons --show-keys "$here/zydra.asc" | awk -F: '$1 == "fpr" { print $10; exit }')
sign() { # FILE -> FILE.sig (binary, as pacman fetches it)
    printf '%s\n' "${ARCH_KEY_PASSPHRASE:-}" | gpg --batch --yes --pinentry-mode loopback --passphrase-fd 0 \
        --local-user "$key" --digest-algo SHA512 --detach-sign --no-armor -o "$1.sig" "$1"
}

id builder > /dev/null 2>&1 || useradd -m builder
build=$(mktemp -d)
for arch in $architectures; do
    dir=$build/$arch
    mkdir -p "$dir"
    cp "$pkgbuild" "$dir/PKGBUILD"
    cp "$assets/zydra-client-$arch-unknown-linux-musl.tar.xz" "$dir/"
    { sed "s/^CARCH=.*/CARCH=\"$arch\"/" /etc/makepkg.conf; echo "PACKAGER=\"Zydra <hello@zydra.sh>\""; } > "$build/makepkg-$arch.conf"
    chown -R builder "$build"
    su builder -c "cd '$dir' && makepkg --config '$build/makepkg-$arch.conf' --noconfirm --nodeps -f"

    mkdir -p "$repo/$arch"
    for pkg in "$dir"/*.pkg.tar.zst; do
        cp "$pkg" "$repo/$arch/"
        sign "$repo/$arch/${pkg##*/}"
        # Without --sign: repo-add signs through the agent with no
        # passphrase; the database is signed below instead.
        repo-add --remove "$repo/$arch/zydra.db.tar.gz" "$repo/$arch/${pkg##*/}"
    done
    for db in db files; do
        rm -f "$repo/$arch/zydra.$db" "$repo/$arch/zydra.$db.sig" "$repo/$arch/zydra.$db.tar.gz.sig"
        cp "$repo/$arch/zydra.$db.tar.gz" "$repo/$arch/zydra.$db"
        sign "$repo/$arch/zydra.$db"
        sign "$repo/$arch/zydra.$db.tar.gz"
    done
done
rm -rf "$build" "$GNUPGHOME"

cp "$here/zydra.asc" "$repo/zydra.asc"
# The served tree is static files only: no Jekyll on GitHub Pages.
: > "$repo/.nojekyll"

# Tested apart: set -e does not apply in a subshell that && or || tests.
status=$?
set -e
#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# The tap's formula (packaging/homebrew/zydra.rb) installed on this Mac from
# a release archive made of a local build, as `brew install zydra-sh/tap/zydra`
# installs the published one: the archive at the formula's file name on a
# file:// URL with its sha256, in a scratch tap; then brew test, zydra
# --version, brew uninstall.
#   packaging/platforms/brew.sh ZYDRA OUT   (from the crate root)
set -euo pipefail
ZYDRA=$1 OUT=$2
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
export HOMEBREW_NO_AUTO_UPDATE=1
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
case $(uname -m) in arm64) triple=aarch64-apple-darwin ;; *) triple=x86_64-apple-darwin ;; esac
archive=zydra-client-$triple
mkdir -p "$OUT/$archive"
cp "$ZYDRA" LICENSE README.md THIRD_PARTY.txt "$OUT/$archive/"
tar -C "$OUT" -cJf "$OUT/$archive.tar.xz" "$archive"
sum=$(shasum -a 256 "$OUT/$archive.tar.xz" | cut -d' ' -f1)
brew tap-new --no-git zydra-sh/local >/dev/null
# Homebrew refuses formulae from taps nobody trusted (2026: `brew trust`).
brew trust zydra-sh/local 2>/dev/null || true
formula="$(brew --repository)/Library/Taps/zydra-sh/homebrew-local/Formula/zydra.rb"
sed -E -e "s|@VERSION@|$version|g" -e "s|url \"https://github.com/@REPO@/releases/download/v$version/zydra-client-[a-z0-9_-]+\.tar\.xz\"|url \"file://$OUT/$archive.tar.xz\"|" \
    -e "s|@SHA256:[^@]+@|$sum|" packaging/homebrew/zydra.rb >"$formula"
# A file:// URL carries no version for Homebrew to read: say it.
perl -pi -e 's/^  homepage /  version "'"$version"'"\n  homepage /' "$formula"
cp "$formula" "$OUT/zydra.rb"
# The steps stop at the first failure (set -e, which a subshell that && or ||
# tests would ignore), and the status is read after.
set +e
(
    set -e
    brew install zydra-sh/local/zydra
    brew test zydra-sh/local/zydra
    command -v zydra
    zydra --version
    brew uninstall zydra-sh/local/zydra
    test ! -e "$(brew --prefix)/bin/zydra"
) >"$OUT/brew.txt" 2>&1
status=$?
set -e
if [ "$status" = 0 ]; then echo "brew: ok"; else echo "brew: FAILED ($status)"; fi >>"$OUT/brew.txt"
tail -n 15 "$OUT/brew.txt"

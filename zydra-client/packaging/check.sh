#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Checks the files render.sh wrote with each registry's own tools.
#
#   packaging/check.sh winget RENDERED
#   packaging/check.sh homebrew RENDERED ASSETS
#   packaging/check.sh chocolatey RENDERED
#
# winget: each manifest against the JSON schema its first line names
#   (check-jsonschema, which fetches the schema).
# homebrew: brew style and brew audit --strict on the formula in a scratch
#   tap, then brew install and brew test of a copy whose urls point at ASSETS
#   (the release's files, as render.sh took them) through file:// paths of
#   the same shape, so the check works before the release is public and
#   still checks every url's file name and sha256. (HOMEBREW_ARTIFACT_DOMAIN
#   rewrites only ghcr.io bottle URLs, not a formula's own url.)
# chocolatey: choco pack (in the chocolatey/choco image when choco is not
#   installed), then the package's files and its install script's fields.
set -eu
[ $# -ge 2 ] || { echo "usage: $0 winget|homebrew|chocolatey RENDERED [ASSETS]" >&2; exit 2; }
what=$1
rendered=$(cd "$2" && pwd)

case $what in
winget)
    for manifest in "$rendered"/winget/manifests/z/Zydra/Zydra/*/*.yaml; do
        schema=$(sed -n 's/^# yaml-language-server: \$schema=//p' "$manifest")
        [ -n "$schema" ] || { echo "check: $manifest names no schema" >&2; exit 1; }
        check-jsonschema --schemafile "$schema" "$manifest"
    done
    ;;

homebrew)
    [ $# -eq 3 ] || { echo "usage: $0 homebrew RENDERED ASSETS" >&2; exit 2; }
    assets=$(cd "$3" && pwd)
    formula=$rendered/homebrew/Formula/zydra.rb
    scratch=$(mktemp -d)
    tap=zydra-check/local
    cleanup() {
        brew uninstall --formula --force "$tap/zydra" >/dev/null 2>&1 || true
        brew untap "$tap" >/dev/null 2>&1 || true
        rm -rf "$scratch"
    }
    trap cleanup EXIT
    # The mirror: each url's path under MIRROR, holding the asset it names.
    prefix=https://github.com/
    for url in $(sed -n 's/^ *url "\(https:\/\/github\.com\/[^"]*\)"$/\1/p' "$formula"); do
        path=${url#"$prefix"}
        mkdir -p "$scratch/mirror/$(dirname "$path")"
        cp "$assets/$(basename "$path")" "$scratch/mirror/$path"
    done
    brew tap-new --no-git "$tap" > /dev/null
    # Homebrew 6+ loads formulae from other taps only once trusted.
    brew trust "$tap"
    tapped=$(brew --repository "$tap")/Formula/zydra.rb
    cp "$formula" "$tapped"
    brew style "$tap/zydra"
    brew audit --strict --formula "$tap/zydra"
    # The copy names the version Homebrew scans from the real urls: its own
    # file:// paths would scan as something else.
    version=$(brew info --json=v2 "$tap/zydra" | sed -n 's/.*"stable": *"\([^"]*\)".*/\1/p' | head -n 1)
    [ -n "$version" ] || { echo "check: no version for $tap/zydra" >&2; exit 1; }
    sed -e "s#\"$prefix#\"file://$scratch/mirror/#" -e "s#^  homepage .*#&\n  version \"$version\"#" "$formula" > "$tapped"
    HOMEBREW_NO_AUTO_UPDATE=1 brew install --formula "$tap/zydra"
    brew test "$tap/zydra"
    brew list --formula "$tap/zydra"
    ;;

chocolatey)
    dir=$rendered/chocolatey
    version=$(sed -n 's:.*<version>\(.*\)</version>.*:\1:p' "$dir/zydra.nuspec")
    out=$(mktemp -d)
    trap 'rm -rf "$out"' EXIT
    if command -v choco > /dev/null; then
        (cd "$dir" && choco pack zydra.nuspec --outputdirectory "$out")
    else
        docker run --rm -v "$dir:/package:ro" -v "$out:/out" -w /package chocolatey/choco:v2.8.0-linux \
            choco pack zydra.nuspec --outputdirectory /out
    fi
    nupkg=$out/zydra.$version.nupkg
    [ -f "$nupkg" ] || { echo "check: choco pack wrote no $nupkg" >&2; exit 1; }
    unzip -l "$nupkg"
    unzip -p "$nupkg" tools/chocolateyinstall.ps1 | grep -E "checksum64 += '[0-9a-f]{64}'"
    ;;

*)
    echo "check: unknown registry $what" >&2
    exit 2
    ;;
esac

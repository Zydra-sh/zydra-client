# SPDX-License-Identifier: AGPL-3.0-only
# The Chocolatey package (packaging/chocolatey) installed on this machine
# from a release zip made of a local build, as `choco install zydra` installs
# the published one: the zip on a local path with its checksum, `choco
# pack`, `choco install` from the folder, zydra --version through the shim,
# `choco uninstall`; then the winget manifests rendered and checked with
# `winget validate` where winget is present.
#   packaging/platforms/choco.ps1 -Zydra PATH -Out DIR   (from the crate root)
param([Parameter(Mandatory)] [string] $Zydra, [Parameter(Mandatory)] [string] $Out)
$ErrorActionPreference = "Continue"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches.Groups[1].Value
$stage = "$Out\stage"
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item $Zydra, LICENSE, THIRD_PARTY.txt $stage
$zip = "$Out\zydra-client-x86_64-pc-windows-msvc.zip"
Compress-Archive -Path "$stage\*" -DestinationPath $zip -Force
$sum = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
$package = "$Out\chocolatey"
Copy-Item -Recurse packaging\chocolatey $package
$nuspec = "$package\zydra.nuspec"
(Get-Content $nuspec -Raw).Replace("@VERSION@", $version).Replace("@REPO@", "Zydra-sh/zydra-client") | Set-Content $nuspec
$install = "$package\tools\chocolateyinstall.ps1"
$text = (Get-Content $install -Raw) -replace "url64bit\s*=\s*'[^']*'", "url64bit       = '$zip'" -replace "@SHA256:[^@]+@", $sum
$text.Replace("@VERSION@", $version).Replace("@REPO@", "Zydra-sh/zydra-client") | Set-Content $install
$log = "$Out\choco.txt"
& {
    choco pack $nuspec --outputdirectory $package
    choco install zydra --source $package -y --no-progress
    Get-Command zydra | Format-List Source
    zydra --version
    choco uninstall zydra -y --no-progress
    if (Get-Command zydra -ErrorAction SilentlyContinue) { "zydra still on PATH" } else { "zydra removed" }
} *> $log
$winget = "$Out\winget"
New-Item -ItemType Directory -Force -Path $winget | Out-Null
foreach ($manifest in Get-ChildItem packaging\winget\*.yaml) {
    (Get-Content $manifest.FullName -Raw).Replace("@VERSION@", $version).Replace("@REPO@", "Zydra-sh/zydra-client") -replace "@SHA256:[^@]+@", ("0" * 64) |
        Set-Content "$winget\$($manifest.Name)"
}
if (Get-Command winget -ErrorAction SilentlyContinue) { winget validate --manifest $winget *> "$Out\winget.txt" } else { "no winget on this runner" | Set-Content "$Out\winget.txt" }
Get-Content $log -Tail 15
Get-Content "$Out\winget.txt"
exit 0

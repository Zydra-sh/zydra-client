# SPDX-License-Identifier: AGPL-3.0-only
# Unpacks the signed release zip (zydra.exe, LICENSE, THIRD_PARTY.txt) into
# the package's tools directory; Chocolatey shims zydra.exe onto PATH.
$ErrorActionPreference = 'Stop'
$toolsDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
$packageArgs = @{
  packageName    = 'zydra'
  unzipLocation  = $toolsDir
  url64bit       = 'https://github.com/@REPO@/releases/download/v@VERSION@/zydra-client-x86_64-pc-windows-msvc.zip'
  checksum64     = '@SHA256:zydra-client-x86_64-pc-windows-msvc.zip@'
  checksumType64 = 'sha256'
}
Install-ChocolateyZipPackage @packageArgs

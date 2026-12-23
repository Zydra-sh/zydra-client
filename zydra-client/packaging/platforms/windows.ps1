# SPDX-License-Identifier: AGPL-3.0-only
# zydra in real Windows terminals, screenshots and logs (ci/platforms.yml's
# windows job, on a GitHub runner's desktop session):
#
#   packaging/platforms/windows.ps1 -Zydra PATH -Out DIR -Replay DIR [-WindowsTerminal EXE] [-WezTerm EXE]
#
# For conhost (the console a new process gets), Windows Terminal and WezTerm
# when given: `zydra` (the local desktop) and `zydra cloud` against the
# recorded desktops tests/platforms_replay.rs serves from -Replay (Tiling)
# and -Replay-cosmoja (Cosmoja), the menu
# (Alt+Shift+Q) and the launcher (Alt+P) through SendKeys, so the keys pass
# through the terminal's own encoding over ConPTY.
param(
    [Parameter(Mandatory)] [string] $Zydra,
    [Parameter(Mandatory)] [string] $Out,
    [Parameter(Mandatory)] [string] $Replay,
    [string] $WindowsTerminal = "",
    [string] $WezTerm = ""
)
$ErrorActionPreference = "Continue"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$env:ZYDRA_NO_UPDATE_CHECK = "1"
$env:ZYDRA_NO_TELEMETRY = "1"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Win {
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
}
"@

function Note([string] $text) {
    $line = "$(Get-Date -Format HH:mm:ss) $text"
    Write-Host $line
    Add-Content -Path "$Out\steps.txt" -Value $line
}

function Shot([string] $name) {
    try {
        $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
        $bitmap = New-Object System.Drawing.Bitmap $bounds.Width, $bounds.Height
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
        $bitmap.Save("$Out\$name.png", [System.Drawing.Imaging.ImageFormat]::Png)
        $graphics.Dispose(); $bitmap.Dispose()
    } catch {
        Note "screenshot $name failed: $_"
    }
}

function Front([System.Diagnostics.Process] $process) {
    # A console window's handle is not its process's MainWindowHandle and
    # SetForegroundWindow is refused to a background process: a click on
    # the newest window (centred on the screen) focuses it as a user would.
    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    [Win]::SetCursorPos([int]($bounds.Width / 2), [int]($bounds.Height / 3)) | Out-Null
    [Win]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
    [Win]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 500
}

function Keys([string] $keys) {
    try { [System.Windows.Forms.SendKeys]::SendWait($keys) } catch { Note "SendKeys $keys failed: $_" }
}

function Run-In([string] $terminal, [string] $step, [string[]] $zydraArgs) {
    $log = "$Out\$terminal-$step.log"
    $all = @($zydraArgs) + @("--log", $log)
    switch ($terminal) {
        "conhost" { $process = Start-Process -FilePath "$env:windir\System32\conhost.exe" -ArgumentList (@($Zydra) + $all) -PassThru }
        "windows-terminal" { $process = Start-Process -FilePath $WindowsTerminal -ArgumentList (@("-w", "new", "--size", "160,45", "--", $Zydra) + $all) -PassThru }
        "wezterm" { $process = Start-Process -FilePath $WezTerm -ArgumentList (@("--config", "initial_cols=160", "--config", "initial_rows=45", "--config", "front_end='Software'", "start", "--always-new-process", "--", $Zydra) + $all) -PassThru }
    }
    Start-Sleep -Seconds 8
    Front $process
    Start-Sleep -Seconds 1
    return $process
}

function Stop-Terminal([System.Diagnostics.Process] $process) {
    if ($null -ne $process -and -not $process.HasExited) { Stop-Process -Id $process.Id -Force }
    Get-Process -Name zydra, WindowsTerminal, OpenConsole, wezterm-gui -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Seconds 2
}

& $Zydra --version *> "$Out\version.txt"
& $Zydra *> "$Out\local-direct.txt"
Add-Content -Path "$Out\local-direct.txt" -Value "exit $LASTEXITCODE"
& $Zydra ls *> "$Out\ls.txt"
Add-Content -Path "$Out\ls.txt" -Value "exit $LASTEXITCODE"
Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version, BuildNumber | Format-List | Out-File "$Out\os.txt"

# The recorded desktops: -Replay in Tiling, -Replay-cosmoja in Cosmoja.
$replays = @(@{ Layout = "tiling"; Dir = $Replay }, @{ Layout = "cosmoja"; Dir = "$Replay-cosmoja" })

$terminals = @("conhost")
if ($WindowsTerminal -ne "") { $terminals += "windows-terminal" }
if ($WezTerm -ne "") { $terminals += "wezterm" }
foreach ($terminal in $terminals) {
    Note "${terminal}: zydra (local)"
    $process = Run-In $terminal "local" @()
    Shot "$terminal-local"
    Stop-Terminal $process
    foreach ($entry in $replays) {
        $dir = $entry.Dir
        $layout = $entry.Layout
        $port = (Get-Content "$dir\port" -ErrorAction SilentlyContinue)
        if (-not $port) { Note "no recorded desktop in $dir"; continue }
        Note "${terminal}: zydra cloud, $layout (recorded desktop on port $port)"
        $cloud = @("cloud", "--host", "127.0.0.1", "--port", "$port", "--identity", "$dir\key", "--known-hosts", "$dir\known_hosts")
        $process = Run-In $terminal "cloud-$layout" $cloud
        Shot "$terminal-cloud-$layout-1-desktop"
        # The client's own menu: the recorded desktop answers no keys.
        Keys "%+z"
        Start-Sleep -Seconds 2
        Shot "$terminal-cloud-$layout-2-client-menu"
        Keys "{ESC}"
        Start-Sleep -Seconds 1
        Keys "%p"
        Start-Sleep -Seconds 2
        Shot "$terminal-cloud-$layout-3-launcher"
        Keys "{ESC}"
        Stop-Terminal $process
    }
}
foreach ($log in Get-ChildItem "$Out\*.log") {
    $tier = Select-String -Path $log.FullName -Pattern "tier [a-z]+" | Select-Object -First 1
    Add-Content -Path "$Out\tier.txt" -Value "$($log.Name): $($tier.Matches.Value)"
}
exit 0

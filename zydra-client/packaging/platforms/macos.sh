#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# zydra in real macOS terminals, screenshots and logs (ci/platforms.yml's
# macos job, on a GitHub runner's logged-in GUI session):
#
#   packaging/platforms/macos.sh ZYDRA OUT REPLAY_DIR [TERMINAL...]
#
# TERMINAL: terminal iterm kitty wezterm ghostty (default: all installed).
# For each, in a new window of that terminal: the local desktop in Tiling,
# Option+Shift+P (the launcher), Return (its first row), a typed command,
# Option+Shift+Q (the menu), Escape, Option+P, the layout chord
# Option+Shift+C; the terminal is killed as a closed window would be,
# `zydra ls` must still list the desktop, a second window attaches again;
# the same steps in Cosmoja (config.toml, a new server); then
# `zydra cloud` against the recorded desktops tests/platforms_replay.rs
# serves from REPLAY_DIR (Tiling) and REPLAY_DIR-cosmoja. Keys go through
# System Events (key codes), so each terminal's own Option handling decides
# what zydra receives, as on a user's Mac with default settings.
# OUT gets NAME-LAYOUT-STEP.png, the client logs, ls-NAME.txt, tier.txt
# (the tier each client chose, whether the terminal took the probe's shared
# memory pixel, and how many frames' tiles went by shared memory) and the
# local server's log.
set -uo pipefail

ZYDRA=$1 OUT=$2 REPLAY=$3
shift 3
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
export ZYDRA_NO_UPDATE_CHECK=1 ZYDRA_NO_TELEMETRY=1
RUN=$(mktemp -d)

note() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$OUT/steps.txt"; }
# bounded CMD...: CMD killed after 20 s (macOS has no timeout(1)); on the
# first Platforms runs one call into iTerm2 hung for 45 minutes.
bounded() { perl -e 'alarm 20; exec @ARGV or die' "$@"; }
shot() { bounded screencapture -x "$OUT/$1.png" 2>>"$OUT/errors.txt" || note "screencapture $1 failed"; }
# key CODE [MODIFIER...]: P 35, Q 12, M 46, Return 36, Escape 53.
key() {
    local code=$1 using=""
    shift
    if [ $# -gt 0 ]; then
        using=" using {$(printf '%s down, ' "$@" | sed 's/, $//')}"
    fi
    bounded osascript -e "tell application \"System Events\" to key code $code$using" 2>>"$OUT/errors.txt" ||
        note "key code $code $* failed"
}
type_text() {
    bounded osascript -e "tell application \"System Events\" to keystroke \"$1\"" 2>>"$OUT/errors.txt" || note "keystroke failed"
}

app_of() {
    case $1 in
        terminal) echo Terminal ;;
        iterm) echo iTerm ;;
        kitty) echo kitty ;;
        wezterm) echo WezTerm ;;
        ghostty) echo Ghostty ;;
    esac
}
process_of() {
    case $1 in
        terminal) echo Terminal ;;
        iterm) echo iTerm2 ;;
        kitty) echo kitty ;;
        wezterm) echo wezterm-gui ;;
        ghostty) echo ghostty ;;
    esac
}
installed() {
    case $1 in
        terminal) true ;;
        *) [ -d "/Applications/$(app_of "$1").app" ] ;;
    esac
}

# open_in NAME SCRIPT: a new window of NAME running SCRIPT, about 160x45.
# No AppleEvents to the terminals themselves: the runner's automation
# consent is not given, so each one waited out a 2-minute timeout. Terminal
# and iTerm2 size their window from the script's resize request instead.
open_in() {
    local name=$1 script=$2
    case $name in
        terminal) bounded open -a Terminal "$script" ;;
        # iTerm2 asks before it runs a script it is handed ("OK to run?") and
        # before a session resizes its window: a dynamic profile, the default,
        # runs the script at 160x45 in the window iTerm2 opens at start.
        iterm)
            mkdir -p "$HOME/Library/Application Support/iTerm2/DynamicProfiles"
            printf '{"Profiles":[{"Name":"zydra","Guid":"zydra-platforms","Custom Command":"Yes","Command":"%s","Columns":160,"Rows":45}]}\n' \
                "$script" >"$HOME/Library/Application Support/iTerm2/DynamicProfiles/zydra.json"
            defaults write com.googlecode.iterm2 "Default Bookmark Guid" -string zydra-platforms
            sleep 2
            bounded open -a iTerm
            ;;
        kitty)
            /Applications/kitty.app/Contents/MacOS/kitty -o initial_window_width=160c -o initial_window_height=45c \
                -o confirm_os_window_close=0 "$script" >>"$OUT/kitty-stderr.txt" 2>&1 &
            ;;
        wezterm)
            # WebGpu (Metal): the runner VMs give OpenGL no pixel format.
            /Applications/WezTerm.app/Contents/MacOS/wezterm --config initial_cols=160 --config initial_rows=45 --config "front_end='WebGpu'" \
                start --always-new-process -- "$script" >>"$OUT/wezterm-stderr.txt" 2>&1 &
            ;;
        ghostty)
            bounded open -na Ghostty.app --args --window-width=160 --window-height=45 --confirm-close-surface=false \
                --quit-after-last-window-closed=true -e "$script"
            ;;
    esac
    sleep 8
    bounded osascript -e "tell application \"System Events\" to set frontmost of process \"$(process_of "$name")\" to true" \
        2>>"$OUT/errors.txt"
    sleep 1
}

close_all() {
    pkill -x "$(process_of "$1")" 2>/dev/null
    sleep 3
}

script_for() {
    local file=$RUN/$1.command
    shift
    {
        echo '#!/bin/bash'
        # Resize to 160x45 (XTWINOPS 8), as Terminal allows (iTerm2 takes its
        # size from its profile).
        case $file in */iterm-*) ;; *) echo "printf '\\033[8;45;160t'; sleep 1" ;; esac
        printf 'exec'
        printf ' %q' "$@"
        echo
    } >"$file"
    chmod +x "$file"
    echo "$file"
}

terminals=("$@")
[ ${#terminals[@]} -gt 0 ] || terminals=(terminal kitty wezterm ghostty iterm)

# System Events needs Accessibility, screencapture Screen Recording.
osascript -e 'tell application "System Events" to get name of first process' >"$OUT/accessibility.txt" 2>&1 ||
    note "System Events refused: $(cat "$OUT/accessibility.txt")"
sw_vers >"$OUT/sw_vers.txt"
system_profiler SPDisplaysDataType >"$OUT/displays.txt" 2>&1

SETTINGS="$HOME/Library/Application Support/sh.zydra.zydra/config.toml"

# desktop_steps NAME PREFIX: the launcher, a pane with a typed command, the
# menu and Option+P, each shot as NAME-PREFIX-STEP.
desktop_steps() {
    local name=$1 prefix=$2
    shot "$name-$prefix-1-desktop"
    key 35 option shift
    sleep 2
    shot "$name-$prefix-2-launcher"
    key 36
    sleep 3
    type_text "echo zydra-on-$name-$prefix"
    key 36
    sleep 2
    shot "$name-$prefix-3-pane"
    key 12 option shift
    sleep 2
    shot "$name-$prefix-4-menu"
    key 53
    sleep 1
    # Option+P: π in Terminal.app (no chord there), the launcher where the
    # terminal speaks the Kitty keyboard protocol or sends Option as Alt.
    key 35 option
    sleep 1
    shot "$name-$prefix-5-option-p"
    key 53
    sleep 1
    # Option+C composes ç, no chord: it must type in the pane.
    type_text "echo option-"
    key 8 option
    key 36
    sleep 1
    shot "$name-$prefix-6-option-c-types"
    # Option+Q (œ): Alt+Q kills the focused window (the pane opened above).
    key 12 option
    sleep 2
    shot "$name-$prefix-7-option-q-kill"
}

# cloud_steps NAME PREFIX DIR: zydra cloud against the recorded desktop DIR
# serves, and its menu.
cloud_steps() {
    local name=$1 prefix=$2 dir=$3
    [ -s "$dir/port" ] || { note "$name: no recorded desktop in $dir"; return; }
    note "$name: zydra cloud ($prefix, recorded desktop)"
    local script
    script=$(script_for "$name-$prefix" "$ZYDRA" cloud --host 127.0.0.1 --port "$(cat "$dir/port")" \
        --identity "$dir/key" --known-hosts "$dir/known_hosts" --log "$OUT/$name-$prefix.log")
    open_in "$name" "$script"
    shot "$name-$prefix-1-desktop"
    # The client's own menu, Option+Shift+Z (¸ where Option types
    # characters): the recorded desktop answers no keys.
    key 6 option shift
    sleep 2
    shot "$name-$prefix-2-client-menu"
    key 53
    close_all "$name"
}

for name in "${terminals[@]}"; do
    installed "$name" || { note "$name: not installed"; continue; }
    rm -f "$SETTINGS"
    note "$name: local desktop, Tiling"
    local_script=$(script_for "$name-local" "$ZYDRA" -s "$name" --log "$OUT/$name-client.log")
    open_in "$name" "$local_script"
    desktop_steps "$name" tiling
    # The layout chord, Option+Shift+C: Ç where Option types characters.
    key 8 option shift
    sleep 3
    shot "$name-tiling-6-layout-chord"
    close_all "$name"
    "$ZYDRA" ls >"$OUT/ls-$name.txt" 2>&1
    note "$name: zydra ls after the window closed: $(tr '\n' ' ' <"$OUT/ls-$name.txt")"
    open_in "$name" "$local_script"
    shot "$name-tiling-7-reattached"
    close_all "$name"
    # Cosmoja from the settings file, whatever the chord did, on a new
    # desktop: a desktop restores the layout mode it saved.
    mkdir -p "$(dirname "$SETTINGS")"
    printf 'layout = "cosmoja"\n' >"$SETTINGS"
    note "$name: local desktop, Cosmoja"
    open_in "$name" "$(script_for "$name-cosmoja" "$ZYDRA" -s "$name-cosmoja" --log "$OUT/$name-cosmoja-client.log")"
    desktop_steps "$name" cosmoja
    close_all "$name"
    pkill -f -- "$name-cosmoja.sock" 2>/dev/null
    rm -f "$SETTINGS"
    cloud_steps "$name" cloud-tiling "$REPLAY"
    cloud_steps "$name" cloud-cosmoja "$REPLAY-cosmoja"
done

for log in "$OUT"/*.log; do
    [ -f "$log" ] || continue
    printf '%s: %s, %s, %s frames of tiles by shared memory\n' "$(basename "$log")" "$(grep -m1 -o 'tier [a-z]*' "$log")" \
        "$(grep -m1 -o 'shm: [a-z]*' "$log")" "$(grep -c 'by shared memory in' "$log")" >>"$OUT/tier.txt"
done
cp -R "$HOME/Library/Application Support/zydra" "$OUT/state" 2>/dev/null
"$ZYDRA" ls >"$OUT/ls-end.txt" 2>&1
pkill -f -- '--local-server' 2>/dev/null
exit 0

#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Inside a zydra-plat-DISTRO container (run.sh starts it): zydra in one real
# terminal on a display of the container's own, driven by real key events.
#   drive.sh TERMINAL [SCENARIO...]
# TERMINAL: xterm xterm-sixel kitty wezterm ghostty alacritty foot
# gnome-terminal konsole. X11 terminals run on Xvfb :9 and get keys from
# xdotool (XTEST) and shots from xwd; foot runs on a headless sway with wtype
# and grim. SCENARIO (default: desktop cloud):
#   desktop  local desktop in Tiling: launcher, a pane with a typed command,
#            the menu, the layout chord into Cosmoja (launcher, pane, menu
#            there), the window closed, `zydra ls`, a second window attaching
#   cloud    `zydra cloud` against the recorded desktops (Tiling, Cosmoja)
#            the replay server in /replay serves
#   gui      ZYDRA_GUI=capture: xeyes typed in a pane opens as a tile
#   noxvfb   the same with no Xvfb on PATH for zydra (the outer one stays)
#   browser  terminal-browser installed by its script, then Alt+P, Web browser
#   cloud-account  `zydra cloud` to the real host with CLOUD_KEY (run.sh)
# Writes /out/NN-STEP.xwd (or .png), /out/*.log, /out/steps.txt.
set -uo pipefail
TERMINAL=$1
shift
SCENARIOS=("$@")
[ ${#SCENARIOS[@]} -gt 0 ] || SCENARIOS=(desktop cloud)

if [ "$(id -u)" = 0 ]; then
    mkdir -p /out
    # sway carries file capabilities (cap_sys_nice) a container without
    # them refuses to exec (EPERM); a copy has none.
    [ "$TERMINAL" != foot ] || cp "$(command -v sway)" /usr/local/bin/sway-nocaps
    if [ "$TERMINAL" != foot ]; then
        Xvfb :9 -screen 0 1920x1080x24 -ac -nolisten tcp >/out/outer-xvfb.log 2>&1 &
        for _ in $(seq 50); do [ -e /tmp/.X11-unix/X9 ] && break; sleep 0.2; done
    fi
    for scenario in "${SCENARIOS[@]}"; do
        [ "$scenario" = noxvfb ] && for xvfb in /usr/bin/Xvfb /usr/sbin/Xvfb /usr/libexec/Xvfb; do
            [ -e "$xvfb" ] && mv "$xvfb" "$xvfb.hidden"
        done
    done
    chmod 777 /out
    # GNOME Terminal's session bus wants a machine id, which images lack.
    [ -s /etc/machine-id ] || dbus-uuidgen >/etc/machine-id 2>/dev/null || true
    su u -s /bin/bash -c "$(printf '%q ' "$0" "$TERMINAL" "${SCENARIOS[@]}")"
    status=$?
    chmod -R a+rwX /out
    exit $status
fi

export HOME=/home/u USER=u SHELL=/bin/bash LIBGL_ALWAYS_SOFTWARE=1 ZYDRA_NO_UPDATE_CHECK=1 ZYDRA_NO_TELEMETRY=1
export XDG_RUNTIME_DIR=/tmp/rt-u
mkdir -p -m 700 "$XDG_RUNTIME_DIR"
cd "$HOME"
step=0
note() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a /out/steps.txt; }

if [ "$TERMINAL" = foot ]; then
    mkdir -p "$HOME/.config/sway"
    printf 'output HEADLESS-1 resolution 1920x1080\ndefault_border none\n' >"$HOME/.config/sway/config"
    WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway-nocaps >/out/sway.log 2>&1 &
    for _ in $(seq 50); do ls "$XDG_RUNTIME_DIR"/wayland-* >/dev/null 2>&1 && break; sleep 0.2; done
    WAYLAND_DISPLAY=$(basename "$(ls "$XDG_RUNTIME_DIR"/wayland-? | head -1)")
    export WAYLAND_DISPLAY
    unset DISPLAY
else
    export DISPLAY=:9
fi

shot() {
    step=$((step + 1))
    local name
    name=$(printf '%02d-%s' "$step" "$1")
    if [ "$TERMINAL" = foot ]; then
        grim "/out/$name.png" 2>>/out/errors.txt || note "grim $name failed"
    else
        xwd -root -silent >"/out/$name.xwd" 2>>/out/errors.txt || note "xwd $name failed"
    fi
}
# key CHORD: xdotool's names (alt+shift+p, Return, Escape).
key() {
    if [ "$TERMINAL" = foot ]; then
        local chord=$1 mods=() last
        IFS=+ read -ra parts <<<"$chord"
        last=${parts[-1]}
        for mod in "${parts[@]:0:${#parts[@]}-1}"; do mods+=(-M "$mod"); done
        case $last in
            Return) wtype "${mods[@]}" -k Return ;;
            Escape) wtype "${mods[@]}" -k Escape ;;
            *) wtype "${mods[@]}" "$last" ;;
        esac
    else
        # No window manager: Alacritty takes keys only once focused (the default
        # PointerRoot focus is enough for the others; GNOME Terminal stops taking
        # them when focused this way).
        xdotool mousemove 700 400
        [ "$TERMINAL" != alacritty ] || xdotool windowfocus "$(xdotool getmouselocation --shell | sed -n 's/^WINDOW=//p')" 2>/dev/null
        xdotool key --clearmodifiers "$1"
    fi
    sleep "${2:-1.5}"
}
type_text() {
    if [ "$TERMINAL" = foot ]; then wtype "$1"; else xdotool type --delay 30 "$1"; fi
    sleep 0.5
}

# open_terminal ARGS...: TERMINAL running `zydra ARGS`, about 160x45.
open_terminal() {
    local zydra=(zydra "$@")
    case $TERMINAL in
        xterm) xterm -fa 'DejaVu Sans Mono' -fs 11 -geometry 160x45 -e "${zydra[@]}" ;;
        xterm-sixel) xterm -ti vt340 -fa 'DejaVu Sans Mono' -fs 11 -geometry 160x45 -e "${zydra[@]}" ;;
        kitty) kitty -o initial_window_width=160c -o initial_window_height=45c -o font_size=11 "${zydra[@]}" ;;
        # WezTerm 20240203's OpenGL over llvmpipe drew black (Mesa could not
        # attach X11 shm in the container): its software renderer instead.
        wezterm) wezterm --config initial_cols=160 --config initial_rows=45 --config "front_end='Software'" start --always-new-process -- "${zydra[@]}" ;;
        ghostty) ghostty --gtk-single-instance=false --window-width=160 --window-height=45 -e "${zydra[@]}" ;;
        alacritty) alacritty -o window.dimensions.columns=160 -o window.dimensions.lines=45 -e "${zydra[@]}" ;;
        foot) foot -W 160x45 "${zydra[@]}" ;;
        gnome-terminal) dbus-run-session -- gnome-terminal --wait --geometry=160x45 -- "${zydra[@]}" ;;
        konsole) konsole --separate --nofork -p TerminalColumns=160 -p TerminalRows=45 -e "${zydra[@]}" ;;
    esac >>"/out/$TERMINAL-stderr.txt" 2>&1 &
    TERMINAL_PID=$!
    # The terminal is up once zydra writes its --log (llvmpipe terminals took over a
    # minute at load 27), then WAIT more for the first frame.
    local log="" previous=""
    for arg in "$@"; do [ "$previous" = --log ] && log=$arg; previous=$arg; done
    for _ in $(seq 360); do [ -z "$log" ] || [ -s "$log" ] && break; sleep 0.5; done
    [ -z "$log" ] || [ -s "$log" ] || note "$TERMINAL: zydra did not start within 180 s"
    sleep "${WAIT:-5}"
}
close_terminal() {
    kill "$TERMINAL_PID" 2>/dev/null
    pkill -f -- "geometry.160x45\|initial_cols=160\|initial_window_width=160c\|window-width=160\|columns=160\|foot -W\|TerminalColumns=160" 2>/dev/null
    pkill -x gnome-terminal-server 2>/dev/null
    sleep 2
    # A client the terminal's end did not stop would hold the desktop.
    pkill -f "zydra -s t " 2>/dev/null
    pkill -f "zydra cloud" 2>/dev/null
    sleep 1
}

desktop_steps() {
    local layout=$1
    shot "$layout-desktop"
    key alt+p 2
    shot "$layout-launcher"
    key Return 3
    type_text "echo zydra-on-$TERMINAL-$layout"
    key Return
    shot "$layout-pane"
    key alt+m 2
    shot "$layout-menu"
    key Escape
}

for scenario in "${SCENARIOS[@]}"; do
    case $scenario in
        desktop)
            note "$TERMINAL: local desktop"
            open_terminal -s t --log /out/client.log
            desktop_steps tiling
            key alt+shift+c 3
            desktop_steps cosmoja
            key alt+shift+c 3
            close_terminal
            zydra ls >/out/ls-after-close.txt 2>&1
            note "zydra ls after the window closed: $(tr '\n' ' ' </out/ls-after-close.txt)"
            open_terminal -s t --log /out/client-reattach.log
            shot reattached
            close_terminal
            ;;
        cloud)
            for layout in tiling cosmoja; do
                dir=/replay/$layout
                [ -s "$dir/port" ] || { note "no replay server in $dir"; continue; }
                note "$TERMINAL: zydra cloud, $layout"
                WAIT=12 open_terminal cloud --host 127.0.0.1 --port "$(cat "$dir/port")" --identity "$dir/key" \
                    --known-hosts "$dir/known_hosts" --log "/out/cloud-$layout.log"
                shot "cloud-$layout"
                # The client's own menu: the recorded desktop answers no keys.
                key alt+shift+z 2
                shot "cloud-$layout-client-menu"
                key Escape
                close_terminal
            done
            ;;
        cloud-account)
            # `zydra cloud` to the real host with a test account's key
            # (run.sh's CLOUD_KEY); the caller holds that account's lock.
            [ -s /replay/account-key ] || { note "no account key"; continue; }
            note "$TERMINAL: zydra cloud (account)"
            WAIT=20 open_terminal cloud --identity /replay/account-key --log /out/cloud-account.log
            shot cloud-account
            key alt+m 2
            shot cloud-account-menu
            key Escape
            key alt+shift+c 4
            shot cloud-account-layout-chord
            key alt+shift+c 4
            close_terminal
            ;;
        gui | noxvfb)
            note "$TERMINAL: GUI app tile ($scenario)"
            export ZYDRA_GUI=capture
            open_terminal -s gui --log "/out/client-$scenario.log"
            key alt+p 2
            key Return 3
            type_text "xeyes"
            key Return 6
            shot "$scenario-xeyes"
            key alt+p 2
            type_text "xeyes"
            sleep 1
            shot "$scenario-launcher-search"
            key Escape
            close_terminal
            pkill -f -- "gui.sock" 2>/dev/null
            unset ZYDRA_GUI
            ;;
        browser)
            note "$TERMINAL: terminal-browser"
            curl -fsSL https://terminal-browser.sh/install | bash >/out/tb-install.log 2>&1
            note "install exit $? ($(tail -n 1 /out/tb-install.log))"
            export PATH=$HOME/.local/bin:$HOME/.terminal-browser/bin:$PATH
            terminal-browser --version >/out/tb-version.txt 2>&1
            pkill -f -- "t.sock" 2>/dev/null
            open_terminal -s tb --log /out/client-browser.log
            key alt+p 2
            type_text "web"
            sleep 1
            shot browser-launcher
            key Return 3
            shot browser-address
            key Return 25
            shot browser-page
            close_terminal
            ;;
    esac
done
cp -r "$HOME/.local/state/zydra" /out/state 2>/dev/null
zydra ls >/out/ls-end.txt 2>&1
pkill -f -- --local-server 2>/dev/null
exit 0

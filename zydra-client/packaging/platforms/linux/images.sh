#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Builds the Linux distribution images packaging/platforms/linux/run.sh
# drives zydra in: each distribution's own packages of Xvfb, xdotool, xwd and
# the terminals it ships. Arch and Ubuntu get every terminal they package
# (the terminal matrix); the others get xterm and Kitty (the distribution
# matrix: what differs between them is the userland, not the terminal).
#   packaging/platforms/linux/images.sh [DISTRO...]
# DISTRO: arch ubuntu debian fedora alpine opensuse (default: all).
# Images are tagged zydra-plat-DISTRO. A user `u` (uid 1000) runs everything.
set -euo pipefail

user='RUN (id -nu 1000 >/dev/null 2>&1 && userdel -r "$(id -nu 1000)" || true) && (getent group 1000 >/dev/null || groupadd -g 1000 u) && useradd -m -u 1000 -g 1000 -s /bin/bash u'
common_env='ENV LANG=C.UTF-8 LC_ALL=C.UTF-8'

dockerfile() {
    case $1 in
        arch) cat <<EOF
FROM archlinux:latest
RUN pacman -Syu --noconfirm --needed xorg-server-xvfb xdotool xorg-xwd xorg-xdpyinfo dbus ttf-dejavu mesa openssh \
    curl procps-ng which bash xterm kitty wezterm ghostty alacritty foot sway wtype grim gnome-terminal konsole \
    xorg-xeyes nss gtk3 alsa-lib libcups && pacman -Scc --noconfirm
$user
$common_env
EOF
        ;;
        ubuntu) cat <<EOF
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends xvfb xdotool x11-apps x11-utils dbus dbus-x11 \
    fonts-dejavu-core libgl1-mesa-dri libegl1 openssh-client curl ca-certificates gnupg procps bash xterm kitty \
    alacritty foot sway wtype grim gnome-terminal konsole libnss3 libgtk-3-0t64 libgbm1 libasound2t64 libcups2t64 && \
    curl -fsSL https://apt.fury.io/wez/gpg.key | gpg --dearmor -o /usr/share/keyrings/wezterm-fury.gpg && \
    echo 'deb [signed-by=/usr/share/keyrings/wezterm-fury.gpg] https://apt.fury.io/wez/ * *' >/etc/apt/sources.list.d/wezterm.list && \
    apt-get update && apt-get install -y --no-install-recommends wezterm && rm -rf /var/lib/apt/lists/*
$user
$common_env
EOF
        ;;
        debian) cat <<EOF
FROM debian:12
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends xvfb xdotool x11-apps x11-utils dbus fonts-dejavu-core \
    libgl1-mesa-dri openssh-client curl ca-certificates procps bash xterm kitty && rm -rf /var/lib/apt/lists/*
$user
$common_env
EOF
        ;;
        fedora) cat <<EOF
FROM fedora:41
RUN dnf install -y --setopt=install_weak_deps=False xorg-x11-server-Xvfb xdotool xwd xdpyinfo xeyes dbus-daemon \
    dejavu-sans-mono-fonts mesa-dri-drivers openssh-clients curl procps-ng which bash xterm kitty shadow-utils \
    nss gtk3 mesa-libgbm alsa-lib cups-libs \
    && dnf clean all
$user
$common_env
EOF
        ;;
        alpine) cat <<EOF
FROM alpine:3.21
RUN apk add --no-cache xvfb xdotool xwd xdpyinfo xeyes dbus font-dejavu mesa-dri-gallium openssh-client curl procps \
    bash shadow xterm kitty kitty-x11
$user
$common_env
EOF
        ;;
        opensuse) cat <<EOF
FROM opensuse/tumbleweed:latest
RUN zypper -n install --no-recommends xorg-x11-server-Xvfb xdotool xwd xdpyinfo xeyes dbus-1 dejavu-fonts Mesa-dri \
    openssh-clients curl procps which bash xterm kitty shadow && zypper clean -a
$user
$common_env
EOF
        ;;
        *) echo "unknown distro $1" >&2; return 1 ;;
    esac
}

distros=("$@")
[ ${#distros[@]} -gt 0 ] || distros=(arch ubuntu debian fedora alpine opensuse)
for distro in "${distros[@]}"; do
    dockerfile "$distro" | docker build --progress=plain -t "zydra-plat-$distro" -
done

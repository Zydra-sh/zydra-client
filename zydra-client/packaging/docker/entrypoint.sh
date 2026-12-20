#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# The image's start, in linuxserver.io's conventions:
#   PUID, PGID       the user `zydra` runs as (1000:1000); never root.
#   /config          that user's home: the desktop's state, its shells'
#                    files, and the SSH host key (ssh_host_keys/, made on
#                    the first start), owned by PUID.
#   AUTHORIZED_KEYS  the public keys that may log in, one per line; written
#                    to /config/.ssh/authorized_keys on every start. Without
#                    it, the keys already in that file.
#   SSH_PORT         sshd's port inside the container (2222).
#   TZ               the shells' time zone.
# sshd takes keys only (no passwords, no root) and lets in `zydra` alone.
# Each login gets XDG_RUNTIME_DIR=/run/user/PUID, which outlives the login,
# so the desktop's socket is found again by the next `zydra ssh`.
# `zydra-entrypoint health` is the health check: sshd sends its banner.
set -euo pipefail

if [[ ${1:-} == health ]]; then
    exec 3<>"/dev/tcp/127.0.0.1/${SSH_PORT}"
    IFS= read -r -t 3 banner <&3
    [[ $banner == SSH-* ]]
    exit
fi

die() {
    echo "zydra-entrypoint: $*" >&2
    exit 1
}

[[ $PUID =~ ^[0-9]+$ ]] || die "PUID=$PUID is not a number"
[[ $PGID =~ ^[0-9]+$ ]] || die "PGID=$PGID is not a number"
[[ $PUID != 0 ]] || die "PUID=0: the desktop does not run as root"
[[ $SSH_PORT =~ ^[0-9]+$ ]] || die "SSH_PORT=$SSH_PORT is not a port"

# The user, again on every start (a changed PUID or PGID takes effect).
getent group "$PGID" >/dev/null || groupadd -g "$PGID" zydra
if id zydra >/dev/null 2>&1; then
    usermod -o -u "$PUID" -g "$PGID" zydra
else
    useradd -o -u "$PUID" -g "$PGID" -d /config -M -s /bin/bash zydra
fi
# No password, but not a locked account either: keys log in.
usermod -p '*' zydra

mkdir -p /config/.ssh /config/ssh_host_keys
chown "$PUID:$PGID" /config
# sshd refuses a home others can write to.
chmod go-w /config
chmod 700 /config/ssh_host_keys
[[ -f /config/ssh_host_keys/ssh_host_ed25519_key ]] || ssh-keygen -q -t ed25519 -N '' -C 'zydra container' -f /config/ssh_host_keys/ssh_host_ed25519_key
if [[ -n ${AUTHORIZED_KEYS:-} ]]; then
    printf '%s\n' "$AUTHORIZED_KEYS" >/config/.ssh/authorized_keys
fi
[[ -s /config/.ssh/authorized_keys ]] || die "no key may log in: set AUTHORIZED_KEYS (public keys, one per line) or put them in /config/.ssh/authorized_keys"
chown -R "$PUID:$PGID" /config/.ssh
chmod 700 /config/.ssh
chmod 600 /config/.ssh/authorized_keys

# The desktop's socket directory, for every login of this user.
mkdir -p "/run/user/$PUID"
chown "$PUID:$PGID" "/run/user/$PUID"
chmod 700 "/run/user/$PUID"
# Xvfb (the full image's GUI apps) wants this owned by root.
mkdir -p /tmp/.X11-unix
chown root:root /tmp/.X11-unix
chmod 1777 /tmp/.X11-unix
mkdir -p /run/sshd

env=("XDG_RUNTIME_DIR=/run/user/$PUID" "LANG=C.UTF-8" "TZ=$TZ")
[[ -n ${ZYDRA_GUI:-} ]] && env+=("ZYDRA_GUI=$ZYDRA_GUI")
# Debian's sshd_config reads sshd_config.d/ first, so these win.
cat >/etc/ssh/sshd_config.d/zydra.conf <<CONF
Port $SSH_PORT
HostKey /config/ssh_host_keys/ssh_host_ed25519_key
AuthorizedKeysFile /config/.ssh/authorized_keys
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers zydra
X11Forwarding no
SetEnv ${env[*]}
CONF
echo "zydra-entrypoint: $(/usr/local/bin/zydra --version), sshd on port $SSH_PORT for user zydra (uid $PUID)" >&2
exec /usr/sbin/sshd -D -e

<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Run it on your own machine

`zydra ssh [user@]host` opens the local desktop of another machine you own: a home server, a VPS, the box under your desk. It logs in with your own `ssh`, so your keys, your agent, `~/.ssh/config`, ProxyJump and Tailscale SSH work the way they do for `ssh host`. Then it runs `zydra relay` there, which starts that machine's desktop (or attaches to the one already running) and passes the protocol over the SSH connection. The `zydra` on your laptop draws it.

```sh
zydra ssh me@homeserver             # its desktop, started if none runs
zydra ssh -p 2222 me@vps -s work    # another port, and the desktop called work
```

- Nothing new listens on the network. SSH does the login and the encryption, and the desktop's socket on that machine stays a private Unix socket that only your user can open, same as on your own computer.
- The desktop and its shells keep running when the connection drops or the laptop sleeps. `zydra` reconnects by running ssh again, and you're back where you left off.
- On a machine with systemd, run `loginctl enable-linger` there once. Without it systemd deletes `/run/user/UID`, and the desktop's socket in it, when your last login ends, so the next `zydra ssh` can't find that desktop and starts a new one. `zydra ssh` warns you when that applies.
- The other machine needs the same version of `zydra`. If it has none, or another version, `zydra ssh` asks first. Say yes and it copies itself to `~/.local/bin/zydra` there and checks the copy's SHA-256 on that machine before using it. It can only copy a static Linux build (the release archives, the .deb and the .rpm are static) to a Linux machine with the same CPU architecture. Anything else, it tells you how to install zydra there.
- Pictures from GUI apps travel as PNG over the network, not as the raw pixels the local desktop uses on your own computer.

## In a container

The image `ghcr.io/zydra-sh/zydra` is that other machine in Docker: sshd on one port, keys only, and zydra inside, for `amd64` and `arm64`. Each version has two tags. `0.3.0` comes with Xvfb, Firefox and the libraries terminal-browser needs, so GUI apps open as windows. `0.3.0-slim` is terminals and TUIs only.

The image isn't published yet. Until it is, build it yourself: put the release's static `zydra` for your architecture at `zydra-client/packaging/docker/bin/amd64/zydra` (or `arm64`), then run `docker build -t ghcr.io/zydra-sh/zydra:0.3.0 zydra-client/packaging/docker` and the command below works as written.

```sh
docker run -d --name zydra -p 2222:2222 \
  -e PUID=$(id -u) -e PGID=$(id -g) -e AUTHORIZED_KEYS="$(cat ~/.ssh/id_ed25519.pub)" \
  -v ./zydra-config:/config --shm-size=1g --security-opt seccomp=unconfined \
  ghcr.io/zydra-sh/zydra:0.3.0
zydra ssh -p 2222 zydra@localhost
```

There's a [`compose.yaml`](../zydra-client/packaging/docker/compose.yaml) that does the same. `/config` is the home directory inside: the desktop's state, your files and the container's SSH host key, owned by `PUID`:`PGID`. Plain `ssh -t -p 2222 zydra@server zydra` works too, from any terminal.

`--security-opt seccomp=unconfined` is there for terminal-browser. Chromium builds its sandbox out of user namespaces, and Docker's default seccomp profile refuses those, so the browser won't start without it. It also turns off the container's whole system call filter. Leave it out if you use the slim image or don't run terminal-browser.

A container is not Zydra Cloud. A cloud desktop is a microVM with its own kernel; a container shares your server's kernel, and with `seccomp=unconfined` less stands between the two. Rewind, the GPU and publishing ports on their own HTTPS links need Zydra's host, so they stay cloud features, with `zydra ssh` and in the container alike. And the local desktop is still a preview. A container makes it easy to run somewhere else; it doesn't make it more finished.

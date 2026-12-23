<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Building, and what's open

## What's open and what isn't

Open, in this repository, under AGPL-3.0-only:

- `zydra-client`, the `zydra` binary.
- `zydra-proto`, the client protocol: message types, framing, validation and the streaming deflate. It's `no_std`.
- `desktop-paint`, the compositor's pixel drawing, meaning Cosmoja's bar, dock, window chrome and glass. The web player uses it too.
- `zydra-layout`, the two layouts, Tiling and Cosmoja, as geometry.
- `zydra-term-input`, keys, mouse and paste encoded for the programs in the windows, and the key chords.
- `zydra-ui`, the widgets the menus and the agent chat are made of, painted into terminal cells.
- `zydra-agent-ui` and `zydra-agentd`, the agent chat: how it looks, and the process that runs Claude Code or Codex behind it.
- `zydra-brain`, a small 3D graph renderer that draws with Kitty graphics.
- `timeline-format`, the format of Zydra's timeline recordings.
- `proto-web`, the web app's protocol core, built to wasm.

The service stays closed. The front door, the VM keeper, the guest compositor and the recipes engine are private. So you can read every line that runs on your machine and how it talks to the server, and you can write your own client against `zydra-proto`. You can't host your own Zydra from this repository.

## Building

```sh
cargo build --release    # target/release/zydra
cargo test               # zydra's tests
cargo test -p zydra-proto --all-features
cargo test -p zydra-desktop-paint
cargo test -p zydra-timeline-format
```

The tests run `zydra` in a pseudo-terminal against a fake SSH server on 127.0.0.1 that replays recorded server streams. They need no account and reach nothing outside your machine.

`proto-web` is a workspace of its own: `cd proto-web && cargo build --release --target wasm32-unknown-unknown`.

## Licences

`zydra --licenses` prints the licences of everything built into the binary, and [zydra-client/THIRD_PARTY.txt](../zydra-client/THIRD_PARTY.txt) holds the same text.

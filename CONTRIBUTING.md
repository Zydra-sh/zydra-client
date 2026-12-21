<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Contributing

Thanks for looking. Bug reports, terminal quirks and pull requests all help, and terminal quirks most of all, because I can only test on the terminals I have.

## Reporting a bug

Open an issue with your OS, your terminal and its version, the tier `zydra` picked, and what you expected to see. Alt+Shift+Z, then "Copy diagnostics", puts most of that on your clipboard. A log from `zydra --log zydra.log` helps a lot too. Read it before you attach it, since it names your host and your key fingerprints.

Security problems go to `security@zydra.sh` instead, see [SECURITY.md](SECURITY.md).

## Building and testing

You need Rust 1.89 or newer. From the repository root:

```sh
cargo build                     # zydra, in target/debug
cargo test                      # zydra's tests
cargo test -p zydra-proto --all-features
cargo test -p zydra-desktop-paint
cargo test -p zydra-timeline-format
```

Run the crates one at a time like that. A workspace-wide `cargo test --workspace` turns on every member's features together, so the client would build against features it doesn't ship with.

The client's tests start a fake SSH server on 127.0.0.1 that replays recorded server streams from `zydra-client/tests/streams/`, and run `zydra` in a pseudo-terminal to read what it draws. They need no account and no network.

`proto-web` is a workspace of its own with its own lock, so build and test it from its directory:

```sh
cd proto-web
cargo test --locked
cargo build --locked --release --target wasm32-unknown-unknown
```

## Pull requests

- Keep a pull request to one change, with a test that fails without it when that's possible.
- Every source file starts with an `SPDX-License-Identifier: AGPL-3.0-only` line, in whatever comment syntax the file uses.
- Run `cargo fmt` and the tests above before you push. CI runs the tests on Linux, macOS and Windows, and builds and runs the unit tests on FreeBSD.
- A new dependency needs a reason in the pull request. Its licence has to be one `zydra-client/packaging/about.toml` accepts, and `zydra-client/THIRD_PARTY.txt` gets regenerated with `sh zydra-client/packaging/third-party.sh > zydra-client/THIRD_PARTY.txt`.
- Text the server sends ends up in your terminal, so anything that writes server text has to strip control characters. The tests in `zydra-client/tests/local.rs` show how that's checked.

This repository is exported from Zydra's private repository, which also holds the server. A merged pull request is applied there first and comes back here with the next export.

## The contributor licence agreement

Before your first pull request is merged, you sign the [CLA](CLA.md) once. The CLA bot comments on your pull request and you sign by replying with the sentence it quotes.

Why a CLA on an AGPL project? The server that runs Zydra is private, and contributed client code may end up in it, for example a fix in `zydra-proto` that the server uses too. The CLA lets me use and relicense contributions for that, while the code here stays AGPL-3.0-only. You keep the copyright to what you wrote.

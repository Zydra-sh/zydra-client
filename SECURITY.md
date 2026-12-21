<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Security

Email `security@zydra.sh` to report a security problem in `zydra`, the protocol crates or the Zydra service. Please don't open a public issue for it.

Say what you found, how to reproduce it and what it lets someone do. I'll reply, work on it with you and keep it private until a fix is out. Then I'll credit you if you want that. I won't pursue anyone over a report made in good faith.

Things I especially want to hear about:

- Server output that escapes into your terminal. `zydra` writes text it got from the server, and a title, a notification or a link that smuggles in a control sequence is a bug.
- Host key checks. For zydra.sh the client accepts only the keys built into it, on every port and behind any `HostName` alias.
- The client's own key in its config directory, and which of your keys it signs with.
- `zydra update` and the daily version check.
- Anything in `zydra-proto` that a malicious server or client could use to crash the other side or make it allocate without limit.

Only the latest release gets fixes. There's no bug bounty.

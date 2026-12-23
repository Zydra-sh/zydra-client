<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# The agent chat

zydra's desktop has a chat with your coding agent. It sits on the left of the screen, it can read the window you ask about, and it draws its answers properly: tables as tables, pictures as pictures, charts as bars. It runs Claude Code or Codex with your own login.

## Opening it

| Key | What it does |
|---|---|
| Alt+Shift+S | Opens the chat docked on the left. The windows move over to make room. Pressed again while the chat has the keys, it closes. |
| Alt+Shift+A | Asks about the focused window without opening the chat. The status bar becomes a prompt box and the answer grows up from it. Clicking `❯ Ask` on the bar does the same. |
| Alt+Shift+F | Pins the chat beside the windows, or lets it float over them again. |
| A push into the top-left corner | Opens the chat floating over the windows. Esc or a click outside closes it. |
| Esc | Gives the keys back to the windows and leaves the chat open. |

The corner reacts to a quick push of the pointer, the way GNOME's activities corner does. A pointer that drifts in slowly or rests there does nothing. `hot_corner = false` in config.toml turns it off, and `side_chat_overlay = true` makes Alt+Shift+S float the chat too. Drag the chat's right edge to make it wider or narrower; zydra keeps the width.

## Tabs

General is a session about the whole desktop. Each window you ask about gets its own tab with its own session, and the prompt box on that window (Alt+Shift+A) continues the same conversation. Your first message on a window takes the window's text along once, so the agent sees what you see.

A window's tab starts with the agent it runs on, such as `Runs on Claude Code ▾`. Click it to move that session to the other agent.

## Answers

Answers are Markdown, and the chat draws it. Tables get columns and icons, code gets highlighting, and a picture the answer links to, such as a plot the agent just saved, shows inline. Click a picture to open it. A `chart` code block becomes a bar chart:

````markdown
```chart
Saturday: 198
Sunday: 155
```
````

Tool calls fold into one line each, with a mark for running, done or failed. Click one to open it. Under the message box you see how much of the agent's context the session has used and what it has cost so far.

## Keys in the chat

| Key | What it does |
|---|---|
| Enter | Send |
| Shift+Enter, Ctrl+J | A new line in the message |
| PageUp, PageDown | Scroll the conversation |
| Ctrl+PageUp, Ctrl+PageDown | The tab to the left or right |
| Ctrl+C | Stop the agent's turn, on an empty message |

## Asking before changes

zydra starts the agent in the mode where it asks first. Before it edits a file or runs a command, a card in the chat shows the command or the change and the agent's choices, usually "Yes", "Yes, and don't ask again" for that kind of command, and "No, and tell Claude what to do differently". With nothing typed in the message box, Tab or the arrow keys pick a choice and Enter answers. You can also click one.

## Setting it up

The chat talks to the agent over ACP, through the agent's adapter on your PATH.

- Claude Code: `npm install -g @agentclientprotocol/claude-agent-acp`, or on Nix `nix profile install github:numtide/llm-agents.nix#claude-agent-acp`. Sign in once with `claude auth login`.
- Codex: `npm install -g @zed-industries/codex-acp`, or on Nix `nix profile install github:numtide/llm-agents.nix#codex-acp`. Sign in with `codex login`, then set `agent = "codex"` in config.toml to make it the default.

The adapter uses the agent's own login. zydra never sees your token. If the adapter isn't installed, the chat says so and shows the install line. `ZYDRA_CLAUDE_ACP` or `ZYDRA_CODEX_ACP` points zydra at an adapter somewhere else.

## Where it works

The chat is part of the desktop, so it works the same everywhere the desktop runs: the local desktop (`zydra`), your own server (`zydra ssh me@server`) and a Zydra cloud desktop (`zydra cloud` or `ssh zydra.sh`). The agent runs on the machine the desktop runs on. For `zydra ssh`, install the adapter and sign in on that server.

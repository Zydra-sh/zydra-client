<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Terminals

On start `zydra` asks the terminal what it can draw, then picks the best way it knows:

| Tier | Pictures drawn with | Terminals |
|---|---|---|
| Kitty | Kitty graphics and Unicode placeholders | Kitty, Ghostty, WezTerm, Konsole |
| iTerm2 | inline images | iTerm2 |
| Sixel | Sixel | foot, xterm, Windows Terminal, any terminal that reports Sixel |
| Text | half blocks and box drawing | everything else, and anything inside tmux or screen |

Text is real terminal text in every tier. `--tier kitty|iterm|sixel|text` picks a tier yourself. `--plain` shows the focused window alone as plain text, with no pictures or animation, which is what screen readers want.

Kitty's default `repaint_delay` (10 ms) caps it near 100 fps. On a 120 Hz monitor, `repaint_delay 8` in `kitty.conf` lets it keep up (optional).

Every terminal above runs in CI on each platform it ships for ([platforms.yml](../.github/workflows/platforms.yml)): Kitty, WezTerm, Ghostty, Konsole, foot, xterm, Alacritty and GNOME Terminal on Arch, Ubuntu, Debian, Fedora, openSUSE and Alpine; Terminal.app, iTerm2, WezTerm and Ghostty on macOS; conhost and Windows Terminal on Windows, where `zydra cloud` runs and the local desktop doesn't yet. Kitty before 0.28 (Debian 12 ships 0.26) gets the text tier.

`zydra --help` lists the rest, and [zydra-client/README.md](../zydra-client/README.md) explains key order, host keys, ports and `~/.ssh/config` support.

## The Option key on a Mac

Option types characters unless your terminal sends it as Alt. WezTerm and Ghostty send Option as Alt out of the box, so every Option key is the Alt key there.

In iTerm2 and Kitty, `zydra` reads Option through the Kitty keyboard protocol. Option plus a key Zydra binds is that Alt key (Option+P the launcher, Option+Shift+C the layout, Option+Q kills a window), and any other Option character, like ç from Option+C, types as usual. The letters whose Option is a dead key and that Zydra binds (E, I, N and the backquote) are Alt keys too, so é and friends come from press-and-hold there.

Terminal.app has no such protocol, so there Option+Shift+P (launcher), Option+Shift+Q (menu) and Option+Space (overview) work, and everything else is in the menu, Alt+Shift+Q: Settings, Layout switches Tiling and Cosmoja. Or turn on "Use Option as Meta key" in Terminal's profile settings.

## Troubleshooting

**Everything is coloured blocks or plain text.** That's the text tier. Inside tmux or screen you always get it, since the graphics protocols don't reliably make it through a multiplexer to your terminal. Start `zydra` in a plain terminal tab instead. Outside tmux, check your terminal in the table above: Alacritty, GNOME Terminal and Kitty before 0.28 get text too. `zydra --log FILE` writes the tier it picked (`tier kitty`) and what the terminal answered.

**Option types characters on a Mac.** [The Option key on a Mac](#the-option-key-on-a-mac) says what each terminal does. In Terminal.app, Option+Shift+Q opens the menu, and everything a chord does is in there.

**A window from the launcher shows an error.** A program that fails keeps its window with its output and what usually fixes it, like a missing library or a program that isn't installed. Alt+Shift+R runs it again. The local server writes the same to `local-server.log` (`~/.local/state/zydra/` on Linux, `~/Library/Application Support/zydra/` on a Mac).

**Something else.** Run it with `--log FILE` and open an issue with the file. In `zydra cloud`, Alt+Shift+Z, Copy diagnostics puts what we need on your clipboard.

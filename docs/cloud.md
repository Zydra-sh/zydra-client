<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# zydra in the cloud

## Why Zydra

[I](https://teledream.dev) made Zydra after seeing a gap in cloud sandboxes: you either SSH in with no GUI, or you VNC in with no integration (clipboard, notifications, keys, theme). So I gave a third option a shot: bring the GUI to SSH, via the Kitty graphics protocol, and hook it up to a cloud VM with a custom compositor. Now with `zydra`, a native client that uses the same idea locally, as a multiplexer (free, no account).

## What the cloud desktop adds

`zydra cloud` opens your [Zydra](https://zydra.sh) cloud desktop in the same terminal. It's the desktop `ssh zydra.sh` and the browser open too: a VM that stays on while your agents work overnight, with a GPU, a timeline you can rewind and ports with their own HTTPS links.

<table>
  <tr>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="showcase-dark.jpg"><img alt="The Tiling layout over ssh zydra.sh: Claude Code next to the bakery site it built, and a Zydra desktop on a phone" src="showcase-light.jpg" width="100%"></picture>
      <sub>Tiling over plain ssh, and a Zydra desktop on your phone.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="web-dark.jpg"><img alt="The desktop in a browser tab at zydra.sh/view: Hermes Agent next to the page it made" src="web-light.jpg" width="100%"></picture>
      <sub>Or in a browser tab. Hermes Agent next to the page it made.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="tile-publish-dark.jpg"><img alt="The Ports panel asking to make port 5173 public, and the bakery site at its zydra.page address" src="tile-publish-light.jpg" width="100%"></picture>
      <sub>Tick a port and it is on HTTPS at its own zydra.page address.</sub>
    </td>
  </tr>
  <tr>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="tile-rewind-dark.jpg"><img alt="The timeline over the desktop: its branches, Back and Live" src="tile-rewind-light.jpg" width="100%"></picture>
      <sub>Scrub back and restore the whole VM to before the agent broke something.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="tile-gpu-dark.jpg"><img alt="Doom running on the desktop's GPU" src="tile-gpu-light.jpg" width="100%"></picture>
      <sub>Every plan has a GPU. Yes, Doom runs.</sub>
    </td>
    <td width="33%" valign="top">
      <picture><source media="(prefers-color-scheme: dark)" srcset="tile-selfhost-dark.jpg"><img alt="A Minecraft world hosted on Zydra" src="tile-selfhost-light.jpg" width="100%"></picture>
      <sub>A Minecraft server your friends join by name.</sub>
    </td>
  </tr>
</table>

## First run

If none of your SSH keys opens a cloud desktop yet, `zydra cloud` asks what you want to do. Start a free demo, sign in with an account you made on the web, open the local desktop, or quit. The demo needs no sign-up. `zydra` makes a key of its own for it, so your other keys stay out of it.

Already have a cloud desktop? `zydra cloud` signs in with the key that opened it last time and you're in. It signs with exactly one key per connection, on purpose, because Zydra ties the first key you sign with to an account. `zydra login` adds this computer's key to an account you made on the web.

And `ssh zydra.sh` still works from anywhere, no install needed. It's the same cloud desktop either way.

Alt+Shift+Z opens `zydra`'s own menu: detach, reconnect, switch to the classic ssh session, or copy diagnostics for a bug report. Every other key goes to the desktop, Ctrl+C included.

## Why `zydra cloud` when ssh already works

Over `ssh zydra.sh` the server streams pictures of the screen. `zydra cloud` gets the desktop itself instead: windows, cells of text, pictures, the wallpaper. It draws all of that on your machine, so text stays real terminal text in your font, hover lights up without a round trip, and typing is quicker.

We measured keypress to echo in the same Kitty window, against the same zsh on the same desktop, 24 keys each:

| Layout | `zydra cloud`, median | `ssh zydra.sh`, median |
|---|---|---|
| Cosmoja, the floating windows | 31 ms | 94 ms |
| Tiling | 29 ms | 33 ms |

So about three times faster in Cosmoja. Over plain ssh the server paints every frame of Cosmoja's glass, title bars and dock and ships it as images. `zydra cloud` gets the scene and paints those itself with the same drawing code, so a keypress only has to bring back the new text. Tiling was already quick over ssh, and it stays a little quicker here.

Your numbers will depend on your connection. The gap comes from where the drawing happens.

## Launch with Zydra

<p>
  <a href="https://zydra.sh/launch/zydra-sh/zydra-client/"><img alt="Launch with Zydra" src="launch-badge.svg"></a>
</p>

The badge opens this repository cloned into a Zydra desktop, so you can read and build `zydra` there without setting anything up on your machine. Got a repo that runs well on Zydra? Put the same badge in its README:

```md
[![Launch with Zydra](https://zydra.sh/badge/launch.svg)](https://zydra.sh/launch/OWNER/REPO/)
```

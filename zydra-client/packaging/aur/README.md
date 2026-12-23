# AUR packages

Two packages, one AUR repository each:

- `zydra/` builds the release's `source.tar.gz` with cargo (`makedepends=cargo`). Neither package is on the AUR yet: until they are, install from the signed pacman repository, never with `yay`.
- `zydra-bin/` installs the static musl binary from the release archives for x86_64 and aarch64. It conflicts with `zydra`.

Both `PKGBUILD` and `.SRCINFO` files here are templates. `packaging/render.sh` fills the `@...@` fields from a release's assets (version, repository, SHA-256 of each download) and writes them to `OUT/aur/zydra/` and `OUT/aur/zydra-bin/`. The release workflow does that in its `render-packages` job on every `v*` tag, and its `aur` job pushes both to the AUR once the repository variable `PUBLISH_PACKAGES` is `true`.

## Setting up the AUR side (once)

1. Make an account at https://aur.archlinux.org/register and add an SSH public key under My Account. Use a key made for this, since the release workflow will hold the private half:
   ```sh
   ssh-keygen -t ed25519 -f ~/.ssh/aur-zydra -C "zydra AUR"
   ```
2. Add the private key `~/.ssh/aur-zydra` to this repository's secrets as `AUR_SSH_PRIVATE_KEY`.
3. The first push of a package name creates it on the AUR. By hand, for the first release (after the `v*` tag's release has its assets):
   ```sh
   sh zydra-client/packaging/render.sh 0.3.0 zydra-sh/zydra-client ASSETS OUT
   git clone ssh://aur@aur.archlinux.org/zydra.git aur-zydra
   cp OUT/aur/zydra/PKGBUILD OUT/aur/zydra/.SRCINFO aur-zydra/
   cd aur-zydra && git add PKGBUILD .SRCINFO && git commit -m "zydra 0.3.0" && git push
   ```
   Then the same for `zydra-bin`. Cloning a name nobody owns yet gives an empty repository, and the push claims it. Pushes need `GIT_SSH_COMMAND="ssh -i ~/.ssh/aur-zydra"` or a `Host aur.archlinux.org` entry in `~/.ssh/config`.
4. Set the repository variable `PUBLISH_PACKAGES` to `true`. From then on each release updates both packages.

## Checking a change by hand

On Arch, in a directory holding a rendered `PKGBUILD` and the release's `source.tar.gz` saved as `zydra-VERSION.tar.gz`:

```sh
makepkg --printsrcinfo | diff - .SRCINFO
namcap PKGBUILD
makepkg -f && namcap zydra-*.pkg.tar.zst
```

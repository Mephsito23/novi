# novi-bin for Arch Linux

[Install from this checkout](../README.md#arch-linux-aur-recipe) with `makepkg -si`. The recipe packages the latest **published release**, not your working tree. `x86_64` uses the `linux-x86_64` archive and `aarch64` uses `linux-arm64`. AUR helpers can only find `novi-bin` after it is published in the AUR.

## Verify a release

The release workflow updates both the recipe and `.SRCINFO` in the default branch after checking the GitHub release archives against `SHA256SUMS`. Pull that commit first. For packaging-only changes, increment `pkgrel` and regenerate `.SRCINFO` with `makepkg --printsrcinfo > .SRCINFO`.

To run the same offline regression checks as CI, use `bash scripts/arch.sh test` from the project root with Docker (the first run pulls the pinned Arch image), or `bash scripts/test-aur.sh` on Arch. The tests use temporary recipes and simulated checksums. Release updates generate `.SRCINFO` with `makepkg` and validate both architectures before copying the files back.

To install and verify the actual release on Arch, run as a regular user from `aur/novi-bin`:

```sh
makepkg --printsrcinfo | diff -u .SRCINFO -
makepkg --verifysource
makepkg -Csi
pacman -Ql novi-bin
/usr/bin/novi --version
```

## Publish to the AUR

The GitHub workflow does **not** write to the AUR. Before the first upload, check the [submission guidelines](https://wiki.archlinux.org/title/AUR_submission_guidelines), confirm the name is available and configure your AUR account and SSH key. Confirm the upstream licensing terms: the two bundled MIT notices cover third-party code, not a license grant for novi itself. The recipe currently uses `LicenseRef-unknown` rather than claiming MIT for novi.

From the project root, copy only the two packaging files into a separate AUR checkout:

```sh
git clone ssh://aur@aur.archlinux.org/novi-bin.git ../novi-bin-aur
cp aur/novi-bin/{PKGBUILD,.SRCINFO} ../novi-bin-aur/
cd ../novi-bin-aur
git add PKGBUILD .SRCINFO
git diff --cached
```

After review, commit the version update in the AUR checkout and push its `master` branch to the AUR. For subsequent releases, use `git -C ../novi-bin-aur pull --ff-only` instead of cloning again. Do not upload the release archives, built packages or the application repository.

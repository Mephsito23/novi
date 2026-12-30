#!/usr/bin/env bash
# Offline regression checks. Run as a regular user on Arch from the project root.
set -euo pipefail
root=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir -p aur/novi-bin dist
cp "$root"/aur/novi-bin/{PKGBUILD,.SRCINFO} aur/novi-bin/
recipe=aur/novi-bin
update() { bash "$root/scripts/update-aur.sh" "$1"; }
check() { (cd "$recipe" && makepkg --printsrcinfo | diff -u .SRCINFO -); }
reject() {
  cp -r "$recipe" before
  if update "$1"; then echo "Unexpected success: $1" >&2; exit 1; fi
  diff -ru before "$recipe"
  rm -r before
}

check
printf -v x86 '%064d' 1
printf -v arm '%064d' 2
tag=v999.0.0
printf '%s  novi-%s-linux-x86_64.tar.gz\n' "$x86" "$tag" > dist/SHA256SUMS
reject "$tag"
printf '%s  novi-%s-linux-arm64.tar.gz\n' "$arm" "$tag" > dist/SHA256SUMS
reject "$tag"
printf '%s  novi-%s-linux-x86_64.tar.gz\n' "$x86" "$tag" >> dist/SHA256SUMS
cp "$recipe/PKGBUILD" original
sed -i '/^sha256sums_aarch64=/d' "$recipe/PKGBUILD"
reject "$tag"
sed '/^sha256sums_x86_64=/p' original > "$recipe/PKGBUILD"
reject "$tag"
sed 's/linux-arm64/linux-aarch64/' original > "$recipe/PKGBUILD"
reject "$tag"
sed 's/^pkgrel=.*/pkgrel=2/' original > "$recipe/PKGBUILD"
update "$tag"
check
(
  source "$recipe/PKGBUILD"
  [[ v$pkgver == "$tag" && $pkgrel == 1 ]]
  [[ $sha256sums_x86_64 == "$x86" && $sha256sums_aarch64 == "$arm" ]]
)
sed -i 's/^pkgrel=.*/pkgrel=2/' "$recipe/PKGBUILD"
(cd "$recipe" && makepkg --printsrcinfo > .SRCINFO)
cp -r "$recipe" rerun
update "$tag"
diff -ru rerun "$recipe"
sed -i 's/v999\.0\.0/v998.0.0/g' dist/SHA256SUMS
reject v998.0.0

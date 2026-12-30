#!/usr/bin/env bash
# Called after the release job verifies every archive against SHA256SUMS.
set -euo pipefail

tag=${1:?Expected vX.Y.Z}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || exit 2
version=${tag#v}
recipe=aur/novi-bin
current=$(awk -F= '/^pkgver=/ {print $2}' "$recipe/PKGBUILD")
if [[ ! $current =~ ^[0-9]+\.[0-9]+\.[0-9]+$ || $(printf '%s\n' "$current" "$version" | sort -V | tail -1) != "$version" ]]; then
  echo "Refusing to replace novi-bin $current with $version" >&2
  exit 1
fi

checksum() {
  awk -v file="novi-$tag-linux-$1.tar.gz" '$2 == file {print $1}' dist/SHA256SUMS
}
x86=$(checksum x86_64)
arm=$(checksum arm64)
[[ $x86 =~ ^[a-f0-9]{64}$ && $arm =~ ^[a-f0-9]{64}$ ]] || { echo 'Invalid Linux checksums' >&2; exit 1; }

# Validate a candidate before replacing either file. Never patch .SRCINFO by hand.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for field in pkgver pkgrel source_x86_64 source_aarch64 sha256sums_x86_64 sha256sums_aarch64; do
  [[ $(grep -c "^$field=" "$recipe/PKGBUILD") == 1 ]] || { echo "Expected one $field" >&2; exit 1; }
done
rel=$(awk -F= '/^pkgrel=/ {print $2}' "$recipe/PKGBUILD")
[[ $current == "$version" ]] || rel=1
sed -e "s/^pkgver=.*/pkgver=$version/" -e "s/^pkgrel=.*/pkgrel=$rel/" \
    -e "s/^sha256sums_x86_64=.*/sha256sums_x86_64=('$x86')/" \
    -e "s/^sha256sums_aarch64=.*/sha256sums_aarch64=('$arm')/" \
    "$recipe/PKGBUILD" > "$work/PKGBUILD"
(cd "$work" && makepkg --printsrcinfo > .SRCINFO)
base="https://github.com/Mephsito23/novi/releases/download/$tag/novi-$tag-linux"
expect() {
  [[ $(awk -v key="$1" '$1 == key {print $3}' "$work/.SRCINFO") == "$2" ]] || {
    echo "Unexpected $1 in generated .SRCINFO" >&2; exit 1;
  }
}
expect pkgname novi-bin
expect arch $'x86_64\naarch64'
expect pkgver "$version"
expect pkgrel "$rel"
expect provides "novi=$version"
expect source_x86_64 "$base-x86_64.tar.gz"
expect source_aarch64 "$base-arm64.tar.gz"
expect sha256sums_x86_64 "$x86"
expect sha256sums_aarch64 "$arm"
cp "$work"/{PKGBUILD,.SRCINFO} "$recipe/"

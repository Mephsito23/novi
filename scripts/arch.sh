#!/usr/bin/env bash
# Run makepkg without repository credentials, network access or root privileges.
set -euo pipefail
image=archlinux@sha256:b24d40a3edadc14246e3a45f250e92e4f3b64a2ba56d0ba9af91e22e3f5f9dd8 # base-devel
mounts=(-v "$PWD/scripts:/project/scripts:ro")
case ${1:-} in
  test) mounts+=(-v "$PWD/aur:/project/aur:ro") ;;
  update) mounts+=(-v "$PWD/aur/novi-bin:/project/aur/novi-bin" -v "$PWD/dist/SHA256SUMS:/project/dist/SHA256SUMS:ro") ;;
  *) echo 'Expected test or update' >&2; exit 2 ;;
esac
docker run --rm --platform linux/amd64 --network none --user "$(id -u):$(id -g)" -e HOME=/tmp -w /project \
  "${mounts[@]}" "$image" bash "scripts/$1-aur.sh" "${@:2}"

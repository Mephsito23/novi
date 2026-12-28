#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# act doesn't automatically follow Docker's active context (e.g. OrbStack).
if [[ -z ${DOCKER_HOST:-} ]]; then
  DOCKER_HOST=$(docker context inspect --format '{{.Endpoints.docker.Host}}')
  export DOCKER_HOST
fi
arch=$(docker version --format '{{.Server.Arch}}')

# Keep Linux toolchains and dependencies separate from the host's Cargo home.
act push -W .github/workflows/ci.yml -j linux \
  --container-architecture "linux/$arch" \
  --container-daemon-socket - --rm \
  --container-options "-v novi-rustup-$arch:/root/.rustup -v novi-cargo-$arch:/root/.cargo" \
  --env-file /dev/null --secret-file /dev/null \
  --pull=false --action-offline-mode \
  2>&1 | tee -a act.log

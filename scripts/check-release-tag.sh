#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

if (( $# != 1 )); then
  echo 'Usage: bash scripts/check-release-tag.sh vX.Y.Z' >&2
  exit 2
fi
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.packages[] | select(.name == "novi") | .version')
if [[ ! $1 =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ || $1 != "v$version" ]]; then
  echo "::error::Release tag '$1' does not match Cargo.toml (expected v$version). Update Cargo.toml and Cargo.lock before tagging." >&2
  exit 1
fi
echo "Release tag $1 matches Cargo.toml"

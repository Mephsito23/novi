#!/bin/bash
set -euo pipefail

plugin=$(cd "$(dirname "$0")/../integrations/magpie" && pwd)/novi.agent.js
# The macOS app includes the CLI even when it isn't linked into PATH.
export PATH="$PATH:$HOME/.local/bin:/Applications/magpie.app/Contents/MacOS:$HOME/Applications/magpie.app/Contents/MacOS"
if ! command -v magpie >/dev/null; then
    if [[ $OSTYPE != darwin* ]] || ! command -v brew >/dev/null; then
        echo 'Install Magpie from https://usemagpie.ai/ and rerun this script.' >&2
        exit 1
    fi
    brew install --cask magpie
fi

mkdir -p -m 700 "$HOME/.novi"
export MAGPIE_NO_ACCOUNTS=1 MAGPIE_NO_KEYCHAIN=1
magpie plugin add "$plugin"
magpie novi

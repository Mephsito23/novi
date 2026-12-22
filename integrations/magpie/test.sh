#!/bin/sh
# Run the installed Magpie CLI with a disposable home, catalog and settings.
set -eu
plugin=$(cd "$(dirname "$0")" && pwd)/novi.agent.js
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
mp() {
  env -i HOME="$home" XDG_CONFIG_HOME="$home/.config" MAGPIE_NO_ACCOUNTS=1 PATH="$PATH" magpie "$@"
}
mkdir -p "$home/.novi"
config="$home/.novi/config.json"
echo '{"model":"original","context_window":1234,"reasoning_effort":"high"}' > "$config"
cp "$config" "$home/before.json"
mp plugin add "$plugin"
mp provider add novitest url=http://127.0.0.1:1/v1 key=fake models=gpt-5-mini,gpt-5,unknown
mp novi novitest/gpt-5-mini
mp novi effort low
mp novi | grep 'magpie/novitest/gpt-5-mini.*effort low'
mp novi novitest/gpt-5
python3 - "$config" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    cfg = json.load(f)
assert cfg['provider'] == 'openai-responses'
assert cfg['model'] == 'novitest/gpt-5'
assert cfg['gateway'] == {'api_base':'http://127.0.0.1:3425/v1', 'api_key_env':'NOVI_MAGPIE_KEY'}
assert cfg['reasoning_effort'] == 'high'
assert cfg['context_window'] > 1234
PY
mp novi novitest/unknown
python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["context_window"] is None' "$config"
mp novi disconnect
python3 - "$config" "$home/before.json" <<'PY'
import json, sys
with open(sys.argv[1]) as after, open(sys.argv[2]) as before:
    assert json.load(after) == json.load(before)
PY

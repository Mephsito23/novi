#!/bin/sh
# Run the installed Magpie CLI with a disposable home, catalog and settings.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
isolated() {
  env -i HOME="$home" XDG_CONFIG_HOME="$home/.config" MAGPIE_NO_ACCOUNTS=1 MAGPIE_NO_KEYCHAIN=1 PATH="$PATH" "$@"
}
mp() {
  isolated magpie "$@"
}
novi() {
  (cd "$home" && isolated "$root/target/debug/novi" "$@")
}
# Require an existing CLI: tests must never install a system package.
mp --version
(cd "$home" && isolated "$root/scripts/magpie-install.sh")
[ -d "$home/.novi" ]
mkdir -p "$home/.novi/skills/demo"
printf '%s\n' --- 'name: demo' 'description: library test' --- 'demo body' > "$home/.novi/skills/demo/SKILL.md"
config="$home/.novi/config.json"
echo '{"model":"original","context_window":1234,"reasoning_effort":"high","mcp_servers":{"local":{"command":"keep"}}}' > "$config"
cp "$config" "$home/before.json"
isolated "$root/scripts/magpie-install.sh"
cmp "$home/before.json" "$config"
mp library skill take-over demo
mp library skill agents demo none
[ ! -e "$home/.novi/skills/demo" ]
mp library skill agents demo novi
[ -L "$home/.novi/skills/demo" ]
novi skills | grep '^/demo .*library test'
mp library skill how copy novi
[ ! -L "$home/.novi/skills/demo" ]
novi skills | grep '^/demo .*library test'
mp library mcp router off
mp library mcp add sample /bin/echo test agents=novi
mp library mcp add docs https://example.invalid/mcp agents=novi
novi mcp list | grep 'docs'
novi mcp list | grep 'sample'
mp library mcp router on
novi mcp list | grep 'magpie'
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
novi mcp list | grep 'magpie'
mp library mcp agents docs none
mp library mcp agents sample none
novi mcp list | grep 'local'
python3 - "$config" "$home/before.json" <<'PY'
import json, sys
with open(sys.argv[1]) as after, open(sys.argv[2]) as before:
    cfg = json.load(after)
    assert cfg.pop('mcpServers', {}) == {}
    assert cfg == json.load(before)
PY

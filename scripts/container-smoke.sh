#!/usr/bin/env bash
# Runs the image the way it is deployed (read-only root, not root, no capabilities, with a vault
# on a mounted volume) and checks it end to end with invented notes: the page and its assets,
# the probes, saves that keep every byte, revision conflicts, the write guard, MCP with its
# excludes and its write tools, the files left on disk, a restart, the trash, another user id,
# a read-only instance and a graceful stop.
set -euo pipefail
image_ref=${1:?usage: container-smoke.sh IMAGE}
command -v docker >/dev/null || { echo "docker is required" >&2; exit 1; }
command -v curl >/dev/null || { echo "curl is required" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }

smoke_dir=$(mktemp -d "${TMPDIR:-/tmp}/notebook-smoke.XXXXXX")
smoke_suffix=$(basename "$smoke_dir" | tr -cd '[:alnum:]' | tr '[:upper:]' '[:lower:]')
server_name="notebook-smoke-$smoke_suffix"
cleanup() {
  docker rm -f "$server_name" >/dev/null 2>&1 || true
  # Files the container made may not be removable by the host user.
  rm -rf "$smoke_dir" 2>/dev/null || sudo rm -rf -- "$smoke_dir" 2>/dev/null || true
}
trap cleanup EXIT

[[ $(docker image inspect "$image_ref" --format '{{.Config.User}}') == 65532:65532 ]]

# The volume: a vault with a note that has a byte order mark and CRLF line endings, and a
# folder that is hidden from MCP, all writable by whichever user the container runs as.
vault="$smoke_dir/vault"
mkdir -p "$vault/private" "$smoke_dir/work"
python3 - "$vault" <<'PY'
import pathlib, sys
root = pathlib.Path(sys.argv[1])
(root / 'Welcome.md').write_bytes(b'\xef\xbb\xbf---\r\ntags: [demo]\r\n---\r\n# Welcome\r\n\r\nNotebook synthetic fixture.\r\n')
(root / 'private/Hidden.md').write_text('ExcludedSmokeSentinel\n')
PY
chmod -R a+rwX "$smoke_dir"

listen_port=$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')
base="http://127.0.0.1:$listen_port"
# start_server [docker run options...]: the image, as it is deployed, over the vault.
start_server() {
  docker run -d --name "$server_name" --read-only --cap-drop ALL --security-opt no-new-privileges \
    -p "127.0.0.1:$listen_port:8080" -v "$vault:/vaults/notes" \
    -e NOTEBOOK_VAULTS=notes=/vaults/notes -e NOTEBOOK_MCP_EXCLUDE=notes:private \
    "$@" "$image_ref" >/dev/null
  for _ in {1..100}; do
    if [[ $(curl --silent "$base/readyz" 2>/dev/null) == ok ]]; then return; fi
    sleep .2
  done
  docker logs "$server_name" >&2
  echo "the container did not become ready" >&2
  return 1
}
# stop_server: a stop is graceful, and the server says so with its exit code.
stop_server() {
  docker stop -t 20 "$server_name" >/dev/null
  local code
  code=$(docker inspect "$server_name" --format '{{.State.ExitCode}}')
  if [[ $code != 0 ]]; then docker logs "$server_name" >&2; echo "the server exited with $code" >&2; return 1; fi
  docker rm "$server_name" >/dev/null
}

status() { curl --silent -o /dev/null -w '%{http_code}' "$@"; }
field() { python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }
mode() { python3 -c 'import os,sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777))' "$1"; }
owner() { python3 -c 'import os,sys; print(os.stat(sys.argv[1]).st_uid)' "$1"; }
api() { curl --fail --silent --show-error "$@"; }
change() { api -H 'Content-Type: application/json' -H 'X-Notebook: 1' "$@"; }
note_url() { printf '%s/api/vaults/notes/note?path=%s' "$base" "$1"; }
# mcp TOOL ARGUMENTS-JSON [HOST]: calls a tool and prints the text of its answer; fails when the
# tool does.
mcp() {
  python3 - "$base/mcp" "$1" "$2" "${3:-localhost}" <<'PY'
import json, sys, urllib.request
url, tool, arguments, host = sys.argv[1:5]
body = json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': tool, 'arguments': json.loads(arguments)}}).encode()
request = urllib.request.Request(url, body, {'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream', 'Host': host})
answer = json.load(urllib.request.urlopen(request))
if 'error' in answer:
    sys.exit(f"{tool}: {answer['error']}")
result = answer['result']
text = result['content'][0]['text']
if result.get('isError'):
    sys.exit(f'{tool} failed: {text}')
assert json.loads(text) == result['structuredContent'], 'the text and the structured content differ'
print(text)
PY
}

start_server -e NOTEBOOK_MCP_WRITE=true

# The probes and the page answer on any host: a probe arrives by address.
[[ $(api "$base/healthz") == ok ]]
[[ $(api -H 'Host: 192.0.2.10:8080' "$base/healthz") == ok ]]
[[ $(api -H 'Host: 192.0.2.10:8080' "$base/readyz") == ok ]]
api "$base/" > "$smoke_dir/work/index.html"
python3 - "$smoke_dir/work/index.html" > "$smoke_dir/work/asset" <<'PY'
import re, sys
html = open(sys.argv[1]).read()
assert '<title>Notebook</title>' in html
# The saved color scheme is set before the page shows.
assert '<script>' in html.split('<meta name="viewport"')[0], 'the preferences script is missing'
asset = re.search(r'src="(/build/assets/[^"]+\.js)"', html)
assert asset, 'the built script is missing'
print(asset.group(1))
PY
asset=$(cat "$smoke_dir/work/asset")
api -D "$smoke_dir/work/asset-headers" -o /dev/null "$base$asset"
grep -qi '^cache-control: public, max-age=31536000, immutable' "$smoke_dir/work/asset-headers"
[[ $(api "$base/api/vaults") == '{"readOnly":false,"vaults":[{"name":"notes"}]}' ]]
# The generated API documentation is gone, and nothing answers other sites.
[[ $(status "$base/api/docs") == 404 ]]
[[ -z $(curl --silent -D - -o /dev/null -H 'Origin: https://other.example.com' "$base/api/vaults" | grep -i '^access-control-' || true) ]]

# Saving a note without edits keeps every byte, the byte order mark and the CRLF included.
cp "$vault/Welcome.md" "$smoke_dir/work/expected.bin"
api "$(note_url Welcome.md)" > "$smoke_dir/work/loaded.json"
python3 - "$smoke_dir/work" <<'PY'
import json, pathlib, sys
work = pathlib.Path(sys.argv[1])
note = json.loads((work / 'loaded.json').read_text())
assert note['content'].encode() == (work / 'expected.bin').read_bytes()
(work / 'save.json').write_text(json.dumps({key: note[key] for key in ('content', 'revision')}))
PY
change -X PUT --data-binary "@$smoke_dir/work/save.json" "$(note_url Welcome.md)" >/dev/null
cmp "$smoke_dir/work/expected.bin" "$vault/Welcome.md"

# A new note is exactly what was sent, as a file the container's user owns.
change -d '{"path":"Folder/Smoke.md","content":"Created smoke note\r\nwithout an end"}' "$base/api/vaults/notes/notes" > "$smoke_dir/work/created.json"
[[ $(cat "$vault/Folder/Smoke.md") == $'Created smoke note\r\nwithout an end' ]]
[[ $(wc -c < "$vault/Folder/Smoke.md" | tr -d ' ') == 34 ]]
[[ $(mode "$vault/Folder/Smoke.md") == 0o644 && $(mode "$vault/Folder") == 0o755 ]]
if [[ $(uname -s) == Linux ]]; then [[ $(owner "$vault/Folder/Smoke.md") == 65532 ]]; fi
revision=$(field revision < "$smoke_dir/work/created.json")
printf '{"content":"Updated smoke note\\n","revision":"%s"}' "$revision" > "$smoke_dir/work/update.json"
change -X PUT --data-binary "@$smoke_dir/work/update.json" "$(note_url Folder/Smoke.md)" > "$smoke_dir/work/updated.json"
[[ $(cat "$vault/Folder/Smoke.md") == 'Updated smoke note' ]]
# A stale revision does not overwrite the update, and no temp file is left by either save.
[[ $(status -X PUT -H 'Content-Type: application/json' -H 'X-Notebook: 1' --data-binary "@$smoke_dir/work/update.json" "$(note_url Folder/Smoke.md)") == 409 ]]
[[ $(cat "$vault/Folder/Smoke.md") == 'Updated smoke note' ]]
[[ $(ls -A "$vault/Folder") == Smoke.md ]]

# What a page of another site could send is refused, and so is a path that leaves the vault.
[[ $(status -X PUT -H 'Content-Type: application/json' --data-binary "@$smoke_dir/work/update.json" "$(note_url Folder/Smoke.md)") == 403 ]]
[[ $(status -X PUT -H 'Content-Type: application/json' -H 'X-Notebook: 1' -H 'Origin: https://other.example.com' --data-binary "@$smoke_dir/work/update.json" "$(note_url Folder/Smoke.md)") == 403 ]]
[[ $(status -X PUT -H 'Content-Type: text/plain' -H 'X-Notebook: 1' --data-binary "@$smoke_dir/work/update.json" "$(note_url Folder/Smoke.md)") == 415 ]]
[[ $(status "$(note_url ../Welcome.md)") == 400 ]]
[[ $(status -H 'Content-Type: application/json' -H 'X-Notebook: 1' -d '{"path":"../Escape.md","content":"x"}' "$base/api/vaults/notes/notes") == 400 ]]
[[ ! -e "$smoke_dir/Escape.md" ]]

# MCP reads the notes, without what is excluded, and writes when it is told it may.
[[ $(mcp list_vaults '{}') == '{"vaults":[{"name":"notes","notes":2}]}' ]]
mcp search_notes '{"query":"Notebook synthetic fixture"}' | grep -q '"path":"Welcome.md"'
[[ $(mcp search_notes '{"query":"ExcludedSmokeSentinel"}') == '{"hits":[],"next_offset":null,"total":0}' ]]
if mcp get_note '{"vault":"notes","path":"private/Hidden.md"}' 2>/dev/null; then echo "an excluded note was read" >&2; exit 1; fi
mcp create_note '{"vault":"notes","path":"Agent/Made.md","content":"Made by an agent"}' >/dev/null
mcp append_to_note '{"vault":"notes","path":"Agent/Made.md","text":"and appended to\n"}' >/dev/null
[[ $(cat "$vault/Agent/Made.md") == $'Made by an agent\nand appended to' ]]
if mcp create_note '{"vault":"notes","path":"private/Made.md","content":"x"}' 2>/dev/null; then echo "an excluded note was made" >&2; exit 1; fi
[[ ! -e "$vault/private/Made.md" ]]
# MCP only answers on localhost unless a host is allowed.
[[ $(status -X POST -H 'Host: notes.example.com' -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' -d '{"jsonrpc":"2.0","id":1,"method":"ping"}' "$base/mcp") == 403 ]]

# A restart keeps the notes, and a delete moves a note to the trash of its vault.
stop_server
start_server
api "$(note_url Folder/Smoke.md)" > "$smoke_dir/work/restarted.json"
cmp "$smoke_dir/work/updated.json" "$smoke_dir/work/restarted.json"
# Without the setting, MCP has no write tools.
if mcp create_note '{"vault":"notes","path":"Agent/Other.md","content":"x"}' 2>/dev/null; then echo "MCP wrote without the setting" >&2; exit 1; fi
[[ $(status -X DELETE -H 'X-Notebook: 1' "$base/api/vaults/notes/entry?path=Folder/Smoke.md") == 204 ]]
[[ ! -e "$vault/Folder/Smoke.md" ]]
python3 - "$vault" <<'PY'
import pathlib, sys
trashed = list((pathlib.Path(sys.argv[1]) / '.trash').glob('*-Smoke.md'))
assert len(trashed) == 1, trashed
assert trashed[0].read_bytes() == b'Updated smoke note\n'
PY
stop_server

# Another user id, as a cluster may give it, reads and writes the same vault.
start_server --user 1000:1000
change -d '{"path":"Other user.md","content":"Written as another user\n"}' "$base/api/vaults/notes/notes" >/dev/null
[[ $(cat "$vault/Other user.md") == 'Written as another user' ]]
if [[ $(uname -s) == Linux ]]; then [[ $(owner "$vault/Other user.md") == 1000 ]]; fi
stop_server

# A read-only instance refuses every change, and the vault stays as it was.
start_server -e NOTEBOOK_READONLY=true -e NOTEBOOK_MCP_WRITE=true
[[ $(api "$base/api/vaults") == '{"readOnly":true,"vaults":[{"name":"notes"}]}' ]]
[[ $(status -X PUT -H 'Content-Type: application/json' -H 'X-Notebook: 1' --data-binary "@$smoke_dir/work/save.json" "$(note_url Welcome.md)") == 405 ]]
[[ $(status -X DELETE -H 'X-Notebook: 1' "$base/api/vaults/notes/entry?path=Welcome.md") == 405 ]]
if mcp create_note '{"vault":"notes","path":"Agent/Other.md","content":"x"}' 2>/dev/null; then echo "a read-only instance wrote" >&2; exit 1; fi
cmp "$smoke_dir/work/expected.bin" "$vault/Welcome.md"
stop_server

# A vault that is not there stops the start, and the reason names the variable.
if docker run --rm --read-only -e NOTEBOOK_VAULTS=notes=/vaults/missing "$image_ref" > "$smoke_dir/work/missing.log" 2>&1; then
  echo "the app started without its vault" >&2; exit 1
fi
grep -q 'NOTEBOOK_VAULTS' "$smoke_dir/work/missing.log"

printf 'Container verified: page and assets, probes by address, exact bytes, revision conflicts, the write guard, MCP excludes and write tools, files on disk, restart, trash, another user id, read-only, graceful stop.\n'

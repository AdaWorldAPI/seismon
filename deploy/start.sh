#!/bin/sh
# Ends as soon as either ends, so that both are started again.
set -eu
: "${SEISMON_KEY:?needs a key, the server is open to everybody otherwise}"
serve /game/id1 "${SEISMON_MAP:-lqdm1}" 127.0.0.1:8200 &
server=$!
caddy run --config /etc/caddy/Caddyfile --adapter caddyfile &
page=$!
trap 'kill "$server" "$page" 2>/dev/null' INT TERM
while kill -0 "$server" 2>/dev/null && kill -0 "$page" 2>/dev/null; do sleep 1; done
kill "$server" "$page" 2>/dev/null || true
exit 1

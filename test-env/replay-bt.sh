#!/bin/sh
# Replay wrapper for the separate `bt-cases/` recording root. The recorded
# config lives one directory deeper than `rust/app-cases/`, so resolve the
# front door from this script's real location. The common arguments from the
# recording command are injected here: `--build` replaces the whole run line,
# so the Rust process would otherwise miss `--enable-dht=false` and fall back
# to an original invocation with DHT enabled.
set -eu
repo="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
export HOME="$repo/test-env/home"
mkdir -p "$HOME"
exec "${ARIA2RS_BIN:-$repo/rust/app/target/debug/aria2c}" \
  --no-conf --dir=downloads --allow-overwrite=true --auto-file-renaming=false \
  --all-proxy=http://127.0.0.1:9 --no-proxy=127.0.0.1,localhost \
  --max-tries=1 --retry-wait=0 --ca-certificate="$repo/test-env/certs/ca.crt" \
  --enable-dht=false --seed-time=0 --summary-interval=0 --console-log-level=notice \
  "$@"

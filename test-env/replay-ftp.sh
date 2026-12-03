#!/bin/sh
# Replay wrapper for the phase-6 `ftp-cases/` recording root. `--build`
# replaces the whole run line, so the front door must receive the loopback
# proxy fence, CA and empty HOME that the recorded command used.
set -eu
repo="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
export HOME="$repo/test-env/home"
mkdir -p "$HOME"
exec "${ARIA2RS_BIN:-$repo/rust/app/target/debug/aria2c}" \
  --no-conf --dir=downloads --allow-overwrite=true --auto-file-renaming=false \
  --all-proxy=http://127.0.0.1:9 --no-proxy=127.0.0.1,localhost \
  --max-tries=1 --retry-wait=0 --ca-certificate="$repo/test-env/certs/ca.crt" \
  "$@"

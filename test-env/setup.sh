#!/usr/bin/env bash
# Generate the deterministic local test world: certificates, fixtures, manifest.
# Idempotent: re-running changes nothing that is committed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mkdir -p test-env/certs test-env/fixtures/http test-env/fixtures/ftp/secret \
         test-env/home test-env/run downloads

# --- Deterministic empty DHT routing table so the DHT case has no platform-
# specific "failed to load dht.dat" noise (aria2@1.37.0 header v3, zero nodes). ---
mkdir -p test-env/home/.cache/aria2
python3 - <<'PY'
from pathlib import Path

table = bytearray(56)
table[0] = 0xA1
table[1] = 0xA2
table[2] = 0x02
table[7] = 0x03
Path("test-env/home/.cache/aria2/dht.dat").write_bytes(bytes(table))
PY

# --- Deterministic certificates: identical bytes on every fresh checkout. ---
python3 test-env/gen_certs.py
# --- Deterministic loopback SSH host key (run/ is not snapshotted by --fresh). ---
python3 - <<'PY'
import hashlib
from pathlib import Path

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

seed = hashlib.sha256(b"aria2-rs/loopback-sftp-host-key/v1").digest()
key = Ed25519PrivateKey.from_private_bytes(seed)
Path("test-env/run/ssh_host_key").write_bytes(
    key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.OpenSSH,
        serialization.NoEncryption(),
    )
)
Path("test-env/run/ssh_host_key").chmod(0o600)
PY

# --- Deterministic BitTorrent metainfo and peer swarm fixtures (stage 4). ---
python3 test-env/gen_bt_fixtures.py >/dev/null

# --- Deterministic Metalink XML fixtures for the stage-5 app-replay cases. ---
python3 test-env/gen_metalink_fixtures.py

# --- Deterministic fixtures: 256-byte cycle repeated to the requested size. ---
python3 - <<'PY'
import hashlib
import json
from pathlib import Path

root = Path("test-env/fixtures")
pattern = bytes(range(256))


def write(path, size):
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes((pattern * (size // 256 + 1))[:size])


for name, size in (
    ("http/empty.bin", 0),
    ("http/1kib.bin", 1024),
    ("http/1mib.bin", 1024 * 1024),
    ("http/20mib-plus1.bin", 20 * 1024 * 1024 + 1),
    ("http/21mib.bin", 21 * 1024 * 1024),
    ("ftp/1kib.bin", 1024),
    ("ftp/1mib.bin", 1024 * 1024),
    ("ftp/secret/1kib.bin", 1024),
):
    write(name, size)


# Deterministic 64 KiB prefix for the resume cases, part of the --fresh
# downloads snapshot so every case starts from the same state.
Path("downloads/1mib.bin").write_bytes(pattern * 256)
manifest = {}
for path in sorted(p for p in root.rglob("*") if p.is_file()):
    data = path.read_bytes()
    manifest[str(path.relative_to(root))] = {
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
    }
Path("test-env/manifest.json").write_text(
    json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
)
PY

# Idempotence gate: committed manifest must describe exactly these bytes.
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git diff --exit-code -- test-env/manifest.json || {
    echo "FAIL: fixture manifest drift (test-env/manifest.json)" >&2
    exit 1
  }
fi

echo "test-env ready: fixtures + certs deterministic"

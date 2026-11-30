#!/usr/bin/env python3
"""Deterministic BitTorrent fixtures for the stage-4 app-replay cases.

All bytes come from a fixed pattern; no real torrent or user download is used
(TEST-ENV section 1.2). Web-seed torrents use the loopback HTTP fixture server
as their only source, so a case cannot reach a public tracker or peer.
"""

import hashlib
import json
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BT = ROOT / "test-env/fixtures/bt"
HTTP = ROOT / "test-env/fixtures/http"
PIECE = 16 * 1024
HTTP_TRACKER = "http://127.0.0.1:18082/announce"
UDP_TRACKER = "udp://127.0.0.1:18083/announce"


def bencode(value):
    if isinstance(value, int):
        return f"i{value}e".encode()
    if isinstance(value, str):
        return bencode(value.encode())
    if isinstance(value, bytes):
        return str(len(value)).encode() + b":" + value
    if isinstance(value, list):
        return b"l" + b"".join(bencode(item) for item in value) + b"e"
    if isinstance(value, dict):
        return b"d" + b"".join(bencode(k) + bencode(v) for k, v in sorted(value.items())) + b"e"
    raise TypeError(type(value))


def pattern(size):
    return (bytes(range(256)) * ((size // 256) + 1))[:size]


def pieces(data):
    return b"".join(hashlib.sha1(data[i : i + PIECE]).digest() for i in range(0, len(data), PIECE))


def write_torrent(filename, name, files, urls, trackers=()):
    """files: [(relative path, bytes)]; a single file uses a bare name."""
    single = len(files) == 1 and files[0][0] == name
    info = {"name": name, "piece length": PIECE, "pieces": pieces(b"".join(d for _, d in files))}
    if single:
        info["length"] = len(files[0][1])
    else:
        info["files"] = [{"length": len(d), "path": p.split("/")} for p, d in files]
    torrent = {"created by": "aria2-rs test fixture", "info": info}
    if trackers:
        torrent["announce"] = trackers[0]
        torrent["announce-list"] = [[tracker] for tracker in trackers]
    if urls:
        torrent["url-list"] = urls
    raw_info = bencode(info)
    raw = bencode(torrent)
    (BT / filename).write_bytes(raw)
    (HTTP / filename).write_bytes(raw)
    return hashlib.sha1(raw_info).hexdigest()


def main():
    if BT.exists():
        shutil.rmtree(BT)
    BT.mkdir(parents=True)
    HTTP.mkdir(parents=True, exist_ok=True)

    # Earlier generator revisions left these names in the shared HTTP fixture
    # root. Remove them before regenerating so the committed manifest matches
    # a fresh checkout as well as a local re-run.
    for stale in (
        "a.bin", "b.bin", "url.bin", "single.torrent", "udp.torrent",
        "url.torrent", "multi.torrent", "single-http.torrent",
    ):
        (HTTP / stale).unlink(missing_ok=True)
    if (HTTP / "multi").exists():
        shutil.rmtree(HTTP / "multi")

    single = pattern(64 * 1024)
    a = pattern(32 * 1024)
    b = pattern(16 * 1024)
    (HTTP / "single.bin").write_bytes(single)
    (BT / "multi").mkdir()
    (HTTP / "multi").mkdir(exist_ok=True)
    for name, data in (("a.bin", a), ("b.bin", b)):
        (BT / "multi" / name).write_bytes(data)
        (HTTP / "multi" / name).write_bytes(data)

    web = ["http://127.0.0.1:18080/"]
    catalogue = {}
    catalogue["web.torrent"] = {
        "info_hash": write_torrent("web.torrent", "single.bin", [("single.bin", single)], web),
        "files": ["single.bin"],
    }
    catalogue["web-http.torrent"] = {
        "info_hash": write_torrent(
            "web-http.torrent", "single.bin", [("single.bin", single)], web, [HTTP_TRACKER]
        ),
        "files": ["single.bin"],
    }
    catalogue["web-udp.torrent"] = {
        "info_hash": write_torrent(
            "web-udp.torrent", "single.bin", [("single.bin", single)], web, [UDP_TRACKER]
        ),
        "files": ["single.bin"],
    }
    catalogue["multi-web.torrent"] = {
        "info_hash": write_torrent(
            "multi-web.torrent",
            "multi",
            [("a.bin", a), ("b.bin", b)],
            web,
        ),
        "files": ["multi/a.bin", "multi/b.bin"],
    }
    (BT / "bad.torrent").write_bytes(b"d4:infod6:lengthi1ee")
    (HTTP / "bad.torrent").write_bytes(b"d4:infod6:lengthi1ee")

    (BT / "catalogue.json").write_text(json.dumps(catalogue, indent=2, sort_keys=True) + "\n")
    manifest = {}
    for path in sorted(p for p in BT.rglob("*") if p.is_file()):
        manifest["bt/" + str(path.relative_to(BT))] = {
            "size": path.stat().st_size,
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        }
    for name in ("single.bin", "bad.torrent", "multi/a.bin", "multi/b.bin"):
        manifest["http/" + name] = {
            "size": path.stat().st_size,
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        }
    print(json.dumps(manifest, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Loopback-only BitTorrent tracker (HTTP + UDP) and peer seeder.

This is test infrastructure, not part of the Rust implementation: it gives the
recorded aria2 1.37.0 binary a deterministic peer swarm on 127.0.0.1, so no
case can reach a public tracker or peer (TEST-ENV sections 1.2 and 6).
"""

import json
import logging
import socket
import socketserver
import struct
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ROOT = Path(__file__).resolve().parent.parent
CATALOGUE = ROOT / "test-env/fixtures/bt/catalogue.json"
LOG = ROOT / "test-env/run/tracker.log"
BT_DIR = ROOT / "test-env/fixtures/bt"
HTTP_PORT = 18082
UDP_PORT = 18083
PEER_PORT = 18085
CONNECTION_ID = struct.pack(">Q", 0x41524941324C4F43)

logging.basicConfig(filename=LOG, level=logging.INFO, format="%(asctime)s %(message)s")


def load_catalogue():
    if not CATALOGUE.exists():
        return {}
    return {
        bytes.fromhex(entry["info_hash"]): entry
        for entry in json.loads(CATALOGUE.read_text()).values()
    }


CATALOGUE_BY_HASH = load_catalogue()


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


def compact_peer():
    return socket.inet_aton("127.0.0.1") + struct.pack(">H", PEER_PORT)


class TrackerHTTP(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        url = urlparse(self.path)
        query = parse_qs(url.query, encoding="latin-1", keep_blank_values=True)
        logging.info("http %s %s", url.path, json.dumps(query, sort_keys=True))
        info_hash = query.get("info_hash", [""])[0].encode("latin-1")
        if url.path == "/scrape":
            body = bencode({"files": {info_hash: {"complete": 1, "downloaded": 0, "incomplete": 0}}})
        elif url.path == "/announce":
            body = bencode(
                {
                    "complete": 1,
                    "incomplete": 0,
                    "interval": 60,
                    "min interval": 5,
                    "peers": b"",
                }
            )
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        logging.info("http: " + fmt, *args)


class TrackerUDP(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        if len(data) < 16:
            return
        if data[:8] == struct.pack(">Q", 0x41727101980):
            # BEP-15 connect: protocol_id(8) + action(4) + transaction_id(4)
            action, txid = struct.unpack(">II", data[8:16])
            if action != 0:
                logging.warning("udp connect action=%d", action)
                return
            logging.info("udp connect txid=%d", txid)
            response = struct.pack(
                ">IIQ", action, txid, int.from_bytes(CONNECTION_ID, "big")
            )
        else:
            # announce/scrape: connection_id(8) + action(4) + transaction_id(4)
            if data[:8] != CONNECTION_ID:
                logging.warning("udp bad connection id %s", data[:8].hex())
                return
            action, txid = struct.unpack(">II", data[8:16])
            logging.info("udp action=%d txid=%d len=%d", action, txid, len(data))
            info_hash = data[16:36]
            logging.info("udp info_hash=%s", info_hash.hex())
            if action == 1:
                response = struct.pack(">IIIII", action, txid, 60, 0, 1)
            elif action == 2:
                response = struct.pack(">IIIII", action, txid, 1, 0, 0)
            else:
                return
        sock.sendto(response, self.client_address)


class UDPServer(socketserver.ThreadingUDPServer):
    allow_reuse_address = True
    daemon_threads = True


class Seeder(socketserver.BaseRequestHandler):
    """Minimal peer-wire seeder: handshake, bitfield, unchoke, request/piece."""

    def handle(self):
        sock = self.request
        sock.settimeout(30)
        try:
            # aria2 advertises MSE support; its first bytes may be an
            # obfuscated handshake before it falls back to the legacy one.
            # Scan the stream for the legacy pstr instead of closing early.
            buffer = b""
            handshake = None
            for _ in range(200):
                marker = buffer.find(b"\x13BitTorrent protocol")
                if marker >= 0 and len(buffer) >= marker + 68:
                    handshake = buffer[marker : marker + 68]
                    break
                chunk = sock.recv(4096)
                if not chunk:
                    return
                buffer = (buffer + chunk)[-4096:]
            if handshake is None:
                logging.warning("peer never sent a legacy handshake")
                return
            if handshake[0] != 19 or handshake[1:20] != b"BitTorrent protocol":
                logging.warning("peer bad handshake %s", handshake[:20].hex())
                return
            info_hash = handshake[28:48]
            entry = CATALOGUE_BY_HASH.get(info_hash)
            if not entry:
                return
            payload = [(name, (BT_DIR / name).read_bytes()) for name in entry["files"]]
            joined = b"".join(data for _, data in payload)
            piece_count = (len(joined) + 16 * 1024 - 1) // (16 * 1024)
            sock.sendall(b"\x13BitTorrent protocol" + b"\x00" * 8 + info_hash + b"seed-local-000000000")
            bitfield = bytearray((piece_count + 7) // 8)
            for index in range(piece_count):
                bitfield[index // 8] |= 0x80 >> (index % 8)
            sock.sendall(self.message(5, bytes(bitfield)))
            sock.sendall(self.message(1, b""))
            while True:
                header = self.read_exactly(sock, 4, allow_eof=True)
                if header is None:
                    return
                length = struct.unpack(">I", header)[0]
                if length == 0:
                    continue
                body = self.read_exactly(sock, length)
                if not body:
                    return
                kind = body[0]
                if kind == 2:  # interested
                    sock.sendall(self.message(1, b""))
                elif kind == 6 and len(body) == 13:  # request
                    index, begin, requested = struct.unpack(">III", body[1:])
                    start = index * 16 * 1024 + begin
                    chunk = joined[start : start + requested]
                    if len(chunk) != requested:
                        logging.warning("peer bad request %d %d %d", index, begin, requested)
                        return
                    sock.sendall(self.message(7, struct.pack(">II", index, begin) + chunk))
                else:
                    logging.info("peer message kind=%d", kind)
        except (socket.timeout, ConnectionError, OSError):
            return

    @staticmethod
    def message(kind, payload):
        return struct.pack(">IB", len(payload) + 1, kind) + payload

    @staticmethod
    def read_exactly(sock, count, allow_eof=False):
        chunks = []
        remaining = count
        while remaining:
            chunk = sock.recv(remaining)
            if not chunk:
                return None if allow_eof else b""
            chunks.append(chunk)
            remaining -= len(chunk)
        return b"".join(chunks)


class TCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main():
    LOG.parent.mkdir(parents=True, exist_ok=True)
    CATALOGUE_BY_HASH.clear()
    CATALOGUE_BY_HASH.update(load_catalogue())
    http = ThreadingHTTPServer(("127.0.0.1", HTTP_PORT), TrackerHTTP)
    udp = UDPServer(("127.0.0.1", UDP_PORT), TrackerUDP)
    peer = TCPServer(("127.0.0.1", PEER_PORT), Seeder)
    for name, server in (("http", http), ("udp", udp), ("peer", peer)):
        threading.Thread(target=server.serve_forever, name=name, daemon=True).start()
        logging.info("listening %s", name)
    threading.Event().wait()


if __name__ == "__main__":
    main()

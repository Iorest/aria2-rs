"""Loopback-only explicit-TLS FTP fixture server (TEST-ENV §3, port 1822).

Uses pyftpdlib's TLS_FTPHandler with the same test-only certificate as the
HTTPS fixture. No real host, no real credential, no write permission.
"""

import os

from pyftpdlib.authorizers import DummyAuthorizer
from pyftpdlib.handlers import TLS_FTPHandler
from pyftpdlib.servers import ThreadedFTPServer

ROOT = os.path.dirname(os.path.abspath(__file__))
PORT = int(os.environ.get("FTPS_PORT", "1822"))
USER = os.environ.get("FTP_USER", "aria2test")
PASS = os.environ.get("FTP_PASS", "test-only")
DIRECTORY = os.path.join(ROOT, "fixtures", "ftp")

authorizer = DummyAuthorizer()
authorizer.add_user(USER, PASS, DIRECTORY, perm="elr")
TLS_FTPHandler.authorizer = authorizer
TLS_FTPHandler.banner = "aria2-rs loopback test FTPS server"
TLS_FTPHandler.certfile = os.path.join(ROOT, "certs", "server.crt")
TLS_FTPHandler.keyfile = os.path.join(ROOT, "certs", "server.key")

server = ThreadedFTPServer(("127.0.0.1", PORT), TLS_FTPHandler)
print(f"FTPS server on 127.0.0.1:{PORT} (explicit TLS, read-only)", flush=True)
try:
    server.serve_forever()
except KeyboardInterrupt:
    server.close_all()

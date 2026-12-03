"""Loopback-only SFTP fixture server for phase 6 recording/replay.

Accepts the approved synthetic constants from test-env/ports.env only, serves
the deterministic `fixtures/ftp` tree read-only, and never touches a real
user's SSH configuration or credentials. The host key is generated into the
gitignored `run/` directory by setup.sh, outside the replay `--fresh` snapshot.
"""

import os
import socket
import threading

import paramiko

ROOT = os.path.dirname(os.path.abspath(__file__))
HOST_KEY = os.path.join(ROOT, "run", "ssh_host_key")
FIXTURES = os.path.join(ROOT, "fixtures", "ftp")
PORT = int(os.environ.get("SFTP_PORT", "1823"))
USER = os.environ.get("FTP_USER", "aria2test")
PASS = os.environ.get("FTP_PASS", "test-only")


class Handle(paramiko.SFTPHandle):
    def stat(self):
        return paramiko.SFTPAttributes.from_stat(os.fstat(self.readfile.fileno()))

    def read(self, offset, length):
        self.readfile.seek(offset)
        return self.readfile.read(length)

    def close(self):
        self.readfile.close()
        return paramiko.SFTP_OK


class Filesystem(paramiko.SFTPServerInterface):
    def _real(self, path):
        candidate = os.path.normpath(os.path.join(FIXTURES, path.lstrip("/")))
        if not os.path.abspath(candidate).startswith(os.path.abspath(FIXTURES) + os.sep):
            return None
        return candidate

    def open(self, path, flags, attr):
        real = self._real(path)
        if real is None or flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_APPEND | os.O_TRUNC):
            return paramiko.SFTP_PERMISSION_DENIED
        try:
            source = open(real, "rb")
        except OSError:
            return paramiko.SFTP_NO_SUCH_FILE
        handle = Handle(flags)
        handle.readfile = source
        return handle

    def stat(self, path):
        real = self._real(path)
        if real is None:
            return paramiko.SFTP_NO_SUCH_FILE
        try:
            return paramiko.SFTPAttributes.from_stat(os.stat(real))
        except OSError:
            return paramiko.SFTP_NO_SUCH_FILE

    lstat = stat

    def listdir(self, path):
        real = self._real(path)
        if real is None:
            return paramiko.SFTP_NO_SUCH_FILE
        try:
            return [
                paramiko.SFTPAttributes.from_stat(os.stat(os.path.join(real, name)))
                for name in os.listdir(real)
            ]
        except OSError:
            return paramiko.SFTP_NO_SUCH_FILE

    def canonicalize(self, path):
        return path


class Server(paramiko.ServerInterface):
    def check_auth_password(self, username, password):
        if username == USER and password == PASS:
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def check_auth_none(self, username):
        return paramiko.AUTH_FAILED

    def check_channel_request(self, kind, chanid):
        return paramiko.OPEN_SUCCEEDED if kind == "session" else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def get_allowed_auths(self, username):
        return "password"


def main():
    key = paramiko.Ed25519Key.from_private_key_file(HOST_KEY)
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", PORT))
    listener.listen(16)
    print(f"SFTP server on 127.0.0.1:{PORT} (read-only)", flush=True)
    try:
        while True:
            client, _ = listener.accept()
            def serve(connection=client):
                try:
                    transport = paramiko.Transport(connection)
                    transport.add_server_key(key)
                    transport.set_subsystem_handler("sftp", paramiko.SFTPServer, Filesystem)
                    transport.start_server(server=Server())
                    while transport.is_active():
                        transport.join(1)
                except Exception as exc:  # fixture server: log and drop the client
                    print(f"sftp session error: {exc}", flush=True)
            threading.Thread(target=serve, daemon=True).start()
    except KeyboardInterrupt:
        listener.close()


if __name__ == "__main__":
    main()

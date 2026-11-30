"""Loopback HTTPS fixture delegating the smart Git protocol to real git-http-backend."""
import base64
import http.server
import json
import os
from pathlib import Path
import ssl
import socketserver
import subprocess
import sys
import threading
import time
import urllib.parse

root, certificate, key, policy, ready, events = map(Path, sys.argv[1:])
event_lock = threading.Lock()


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_GET(self):
        self.serve_git()

    def do_POST(self):
        self.serve_git()

    def serve_git(self):
        current = json.loads(policy.read_text())
        auth = self.headers.get("Authorization", "")
        expected = "Basic " + base64.b64encode(
            (current["username"] + ":" + current["token"]).encode()
        ).decode()
        reason = ("challenge" if not auth else
                  "expired" if time.time() >= current["expires_at"] else
                  "accepted" if auth == expected else "rejected")
        with event_lock, events.open("a") as log:
            log.write(json.dumps({"method": self.command, "auth": reason}) + "\n")
        if reason != "accepted":
            self.send_response(401)
            self.send_header("WWW-Authenticate", 'Basic realm="Corfedo fixture"')
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if self.command == "POST" and current.get("pause_upload"):
            Path(current["upload_started"]).touch()
            until = time.monotonic() + 10
            while Path(current["pause_upload"]).exists() and time.monotonic() < until:
                time.sleep(0.01)
        parsed = urllib.parse.urlsplit(self.path)
        length = int(self.headers.get("Content-Length", "0"))
        if not parsed.path.startswith("/private.git/") or not 0 <= length <= 1024 * 1024:
            self.send_error(400)
            return
        env = {
            "PATH": os.environ["PATH"],
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_PROJECT_ROOT": str(root),
            "GIT_HTTP_EXPORT_ALL": "1",
            "PATH_INFO": parsed.path,
            "QUERY_STRING": parsed.query,
            "REQUEST_METHOD": self.command,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "CONTENT_LENGTH": str(length),
            "HTTP_CONTENT_ENCODING": self.headers.get("Content-Encoding", ""),
            "HTTP_GIT_PROTOCOL": self.headers.get("Git-Protocol", ""),
            "REMOTE_USER": "fixture",
        }
        result = subprocess.run(
            ["git", "http-backend"], env=env, input=self.rfile.read(length),
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=10, check=True,
        )
        header, separator, body = result.stdout.partition(b"\r\n\r\n")
        if not separator:
            raise RuntimeError("invalid CGI response")
        headers = [line.decode().split(":", 1) for line in header.split(b"\r\n")]
        status = next((int(value.strip().split()[0]) for name, value in headers
                       if name.lower() == "status"), 200)
        self.send_response(status)
        for name, value in headers:
            if name.lower() != "status":
                self.send_header(name, value.strip())
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
            pass


class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # A loopback fixture needs no reverse DNS lookup on the host network.
        socketserver.TCPServer.server_bind(self)
        self.server_name = "localhost"
        self.server_port = self.server_address[1]


server = Server(("127.0.0.1", 0), Handler)
server.daemon_threads = True
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(certificate, key)
server.socket = context.wrap_socket(server.socket, server_side=True)
# The test polls for this file, so it appears only with its whole content.
staged = ready.with_name(ready.name + ".tmp")
staged.write_text(str(server.server_port))
os.replace(staged, ready)
server.serve_forever()

#!/usr/bin/env python3
"""Run the local Bitbucket Cloud fixture with Python 3, Git and OpenSSL."""

import argparse
import base64
import hmac
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import tempfile
from email.parser import BytesParser
from email.policy import default
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

from api import CloudAPI


REPO = "perch/demo"
MAX_BODY = 64 * 1024 * 1024


def seed_git(state):
    bare = state / f"{REPO}.git"
    if not bare.exists():
        bare.parent.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=state) as tmp:
            work = Path(tmp) / "work"

            def git(*args):
                subprocess.run(["git", "-c", "user.name=Perch", "-c", "user.email=perch@localhost",
                                "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null",
                                *args], cwd=work, check=True)

            work.mkdir()
            git("init", "-q", "-b", "main")
            (work / "perch.txt").write_text("base\n")
            git("add", "perch.txt")
            git("commit", "-qm", "Add base")
            git("switch", "-qc", "feature")
            (work / "perch.txt").write_text("base\nfeature\n")
            git("commit", "-qam", "Add feature")
            git("switch", "-q", "main")
            staged = Path(tmp) / "demo.git"
            git("clone", "-q", "--bare", "--no-local", ".", str(staged))
            git("--git-dir", str(staged), "config", "http.receivepack", "true")
            staged.rename(bare)
    return bare


def tls_context(state):
    # Use a private CA so both Git and Perch can verify the loopback endpoint.
    tls = state / "tls"
    if not tls.exists():
        with tempfile.TemporaryDirectory(dir=state) as tmp:
            out = Path(tmp) / "tls"
            out.mkdir()

            def openssl(*args):
                subprocess.run(["openssl", *args], cwd=out, check=True,
                               stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

            openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "3650",
                    "-subj", "/CN=Perch fixture CA", "-keyout", "ca.key", "-out", "ca.pem",
                    "-addext", "basicConstraints=critical,CA:true",
                    "-addext", "keyUsage=critical,keyCertSign,cRLSign")
            openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=127.0.0.1",
                    "-keyout", "server.key", "-out", "server.csr")
            (out / "extensions").write_text("subjectAltName=IP:127.0.0.1,DNS:localhost\n"
                                            "basicConstraints=critical,CA:false\n"
                                            "extendedKeyUsage=serverAuth\n")
            openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
                    "-CAcreateserial", "-days", "365", "-extfile", "extensions", "-out", "server.pem")
            (out / "ca.key").unlink()
            out.rename(tls)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(tls / "server.pem", tls / "server.key")
    return context


class Server(ThreadingHTTPServer):
    daemon_threads = True


class Handler(BaseHTTPRequestHandler):
    def log_request(self, code="-", size="-"):
        if not self.server.quiet:
            super().log_request(code, size)

    def send_bytes(self, status, payload=b"", headers=()):
        self.send_response(status)
        for key, value in headers:
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def read_body(self):
        encodings = [t.strip().lower() for t in self.headers.get("Transfer-Encoding", "").split(",")]
        if "chunked" in encodings:
            body = bytearray()
            while True:
                line = self.rfile.readline(128)
                if not line.endswith(b"\r\n"):
                    raise ValueError("invalid chunk header")
                size = int(line.split(b";", 1)[0], 16)
                if size < 0 or len(body) + size > MAX_BODY:
                    raise ValueError("invalid chunk size")
                chunk = self.rfile.read(size)
                if len(chunk) != size or self.rfile.read(2) != b"\r\n":
                    raise ValueError("invalid chunk")
                body.extend(chunk)
                if size == 0:
                    return bytes(body)
        size = int(self.headers.get("Content-Length", 0))
        if not 0 <= size <= MAX_BODY:
            raise ValueError("invalid content length")
        data = self.rfile.read(size)
        if len(data) != size:
            raise ValueError("truncated request body")
        return data

    def serve(self):
        auth = self.headers.get("Authorization", "").encode()
        if not any(hmac.compare_digest(auth, valid) for valid in self.server.credentials):
            self.send_bytes(401, headers=[("WWW-Authenticate", 'Basic realm="Perch fixture"')])
            return
        url = urlsplit(self.path)
        try:
            body = self.read_body()
            if url.path.startswith("/2.0/"):
                if self.headers.get_content_type() == "multipart/form-data":
                    content_type = self.headers["Content-Type"]
                    parts = BytesParser(policy=default).parsebytes(
                        f"Content-Type: {content_type}\r\n\r\n".encode() + body
                    )
                    data = {}
                    for part in parts.iter_parts():
                        name = part.get_param("name", header="content-disposition")
                        if name:
                            data[name] = part.get_payload(decode=True).decode("utf-8")
                            if name.startswith("/"):
                                data["_file_attributes"] = (
                                    part.get_param("x-attributes", header="content-disposition") or ""
                                )
                else:
                    data = json.loads(body) if body else {}
                if not isinstance(data, dict):
                    raise ValueError("expected a JSON object")
                api = self.server.api
                for name, repo in api.repos.items():
                    if url.path == "/2.0/repositories/" + name or url.path.startswith(
                        "/2.0/repositories/" + name + "/"
                    ):
                        api = repo
                        break
                status, payload = api.request(self.command, self.path, data, self.server.origin)
                if status == 201 and url.path.endswith("/src") and isinstance(payload, dict) and payload.get("hash"):
                    location = self.server.origin + url.path[:-3] + "commit/" + payload["hash"]
                    self.send_bytes(201, headers=[("Location", location)])
                    return
                if isinstance(payload, bytes):
                    media_type = "text/html" if url.path.endswith(".html") else "application/octet-stream"
                    self.send_bytes(status, payload, [("Content-Type", media_type)])
                    return
                self.send_bytes(status, json.dumps(payload).encode() if payload is not None else b"",
                                [("Content-Type", "application/json")])
                return
        except (ValueError, UnicodeError) as error:
            self.send_error(400, str(error))
            return

        prefix = next(
            (f"/{name}.git/" for name in self.server.api.repos if url.path.startswith(f"/{name}.git/")), ""
        )
        endpoints = {"info/refs": "GET", "git-upload-pack": "POST", "git-receive-pack": "POST"}
        if not prefix or endpoints.get(url.path[len(prefix) :]) != self.command:
            self.send_error(404)
            return
        env = {
            **os.environ,
            "GIT_PROJECT_ROOT": str(self.server.state),
            "GIT_HTTP_EXPORT_ALL": "1",
            "PATH_INFO": url.path,
            "QUERY_STRING": url.query,
            "REQUEST_METHOD": self.command,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "CONTENT_LENGTH": str(len(body)),
            "HTTP_CONTENT_ENCODING": self.headers.get("Content-Encoding", ""),
            "HTTP_GIT_PROTOCOL": self.headers.get("Git-Protocol", ""),
            "REMOTE_USER": "perch",
        }
        result = subprocess.run(["git", "http-backend"], input=body, stdout=subprocess.PIPE, env=env)
        header, sep, pack = result.stdout.partition(b"\r\n\r\n")
        # Upload-pack can return a Git protocol error packet after its HTTP
        # headers. Forward it so clients can distinguish an absent fork object.
        if not sep:
            self.send_error(500, "git http-backend failed")
            return
        status = 200
        headers = []
        for line in header.decode("latin1").split("\r\n"):
            if ":" not in line:
                continue
            key, value = line.split(":", 1)
            key = key.strip()
            value = value.strip()
            if key.lower() == "status":
                status = int(value.split()[0])
            else:
                headers.append((key, value))
        self.send_bytes(status, pack, headers)

    do_GET = do_POST = do_PUT = do_DELETE = serve


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quiet", action="store_true", help="suppress the HTTP access log")
    parser.add_argument("--port", type=int, default=18443)
    parser.add_argument("--state", type=Path, default=Path(__file__).resolve().parent / ".state")
    args = parser.parse_args()
    os.umask(0o077)
    state = args.state.resolve()
    state.mkdir(parents=True, exist_ok=True)
    with Server(("127.0.0.1", args.port), Handler) as server:
        server.quiet = args.quiet
        server.state = state
        server.origin = f"https://127.0.0.1:{server.server_port}"
        bare = seed_git(state)
        server.api = CloudAPI(state / "api.sqlite", bare, *REPO.split("/"))
        fork_path = state / "perch/demo-fork.git"
        if not fork_path.exists():
            subprocess.run(
                ["git", "clone", "--quiet", "--bare", "--no-local", str(bare), str(fork_path)], check=True
            )
        fork = CloudAPI(state / "fork.sqlite", fork_path, "perch", "demo-fork")
        fork.repository["parent"] = server.api.repository
        server.api.repos["perch/demo-fork"] = fork
        fork.repos = server.api.repos
        for api in server.api.repos.values():
            for user in api.members:
                user["links"] = {"avatar": {"href": server.origin + "/avatar/" + user["account_id"]}}
        server.api.seed()
        token_file = state / "token"
        if not token_file.exists():
            token_file.write_text(secrets.token_urlsafe(32) + "\n")
        token = token_file.read_text().strip().encode()
        server.credentials = [b"Bearer " + token,
                              b"Basic " + base64.b64encode(b"x-token-auth:" + token)]
        server.socket = tls_context(state).wrap_socket(server.socket, server_side=True)
        print(f"{server.origin}/{REPO}.git\nFixture state: {state}", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()

"""Loopback mTLS and access-header gateway for the live GitLab engine tests."""
import http.client
import os
import ssl
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

upstream = urlsplit(os.environ["GITLAB_TEST_URL"])
os.chdir(sys.argv[1])
os.umask(0o077)


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL)


openssl("req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        "-subj", "/CN=Perch fixture CA", "-keyout", "ca.key", "-out", "ca.pem")
for name, usage in [("server", "serverAuth"), ("client", "clientAuth")]:
    openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={name}",
            "-keyout", name + ".key", "-out", name + ".csr")
    Path("extensions").write_text(f"subjectAltName=IP:127.0.0.1\nextendedKeyUsage={usage}\n")
    openssl("x509", "-req", "-in", name + ".csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "1", "-extfile", "extensions", "-out", name + ".pem")

hop = {"host", "connection", "keep-alive", "transfer-encoding", "content-length",
       "proxy-connection", "upgrade", "trailer", "te", "x-perch-live"}


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def forward(self):
        if self.headers.get("X-Perch-Live") != "fixture-access":
            self.send_error(403)
            return
        if self.headers.get("Transfer-Encoding"):
            self.send_error(501)
            return
        connection = (http.client.HTTPSConnection if upstream.scheme == "https"
                      else http.client.HTTPConnection)(upstream.hostname, upstream.port, timeout=45)
        try:
            length = int(self.headers.get("Content-Length", 0))
            body = self.rfile.read(length) if length else None
            headers = {k: v for k, v in self.headers.items() if k.lower() not in hop}
            connection.request(self.command, self.path, body=body, headers=headers)
            response = connection.getresponse()
            data = response.read()
            self.send_response_only(response.status)
            for k, v in response.getheaders():
                if k.lower() not in hop:
                    self.send_header(k, v)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        finally:
            connection.close()

    do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = forward


server = ThreadingHTTPServer(("127.0.0.1", 0), Gateway)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.verify_mode = ssl.CERT_REQUIRED
tls.load_verify_locations("ca.pem")
tls.load_cert_chain("server.pem", "server.key")
server.socket = tls.wrap_socket(server.socket, server_side=True)
threading.Thread(target=server.serve_forever, daemon=True).start()
print(f"https://127.0.0.1:{server.server_port}{upstream.path.rstrip('/')}", flush=True)
# The parent holds stdin open until its engine subprocess exits.
sys.stdin.buffer.read()
server.shutdown()
server.server_close()

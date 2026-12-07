"""Check the Git and REST views of a PR across pushes and a server restart."""

import json
import os
import ssl
import subprocess
import sys
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from urllib.request import Request, urlopen


@contextmanager
def serve(state):
    with subprocess.Popen(
        [sys.executable, str(Path(__file__).with_name("server.py")),
         "--port", "0", "--state", str(state)], stdout=subprocess.PIPE, text=True,
    ) as server:
        try:
            clone_url = server.stdout.readline().strip()
            if not clone_url.startswith("https://127.0.0.1:"):
                raise RuntimeError("fixture failed to start")
            yield clone_url
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()


class GitIntegration(unittest.TestCase):
    def test_pull_tracks_pushed_commit_and_persists(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / "state"
            work = Path(tmp) / "work"
            with serve(state) as url:
                ca = state / "tls/ca.pem"
                ctx = ssl.create_default_context(cafile=str(ca))
                auth = "Bearer " + (state / "token").read_text().strip()
                env = {
                    **os.environ, "GIT_SSL_CAINFO": str(ca), "GIT_TERMINAL_PROMPT": "0",
                    "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "http.extraHeader",
                    "GIT_CONFIG_VALUE_0": "Authorization: " + auth,
                }

                def git(*args):
                    return subprocess.check_output(
                        ["git", "-c", "user.name=Perch", "-c", "user.email=perch@localhost",
                         "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
                        cwd=work, env=env, text=True,
                    ).strip()

                def pulls(clone_url, suffix="", body=None):
                    api_url = clone_url.removesuffix("/perch/demo.git") + "/2.0/repositories/perch/demo/pullrequests"
                    req = Request(api_url + suffix, data=json.dumps(body).encode() if body is not None else None,
                                  headers={"Authorization": auth, "Content-Type": "application/json"})
                    with urlopen(req, context=ctx, timeout=10) as resp:
                        return json.load(resp)

                work.mkdir()
                git("clone", "-q", url, ".")
                git("switch", "-qc", "topic", "origin/feature")
                git("push", "-q", "origin", "topic")
                pr = pulls(url, body={"title": "Test Git transport", "source": {"branch": {"name": "topic"}},
                                      "destination": {"branch": {"name": "main"}}})
                resource = f"/{pr['id']}"
                self.assertEqual(pr["source"]["commit"]["hash"], git("rev-parse", "HEAD")[:12])
                (work / "perch.txt").write_text("new content\n")
                git("commit", "-qam", "Update the branch after opening its PR")
                git("-c", "http.postBuffer=256", "push", "-q", "origin", "topic")
                head = git("rev-parse", "HEAD")
                self.assertEqual(pulls(url, resource)["source"]["commit"]["hash"], head[:12])
                pulls(url, resource + "/decline", {})
            with serve(state) as url:
                persisted = pulls(url, resource)
                self.assertEqual(persisted["state"], "DECLINED")
                self.assertEqual(persisted["source"]["commit"]["hash"], head[:12])


if __name__ == "__main__":
    unittest.main()

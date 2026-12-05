#!/usr/bin/env python3
"""Seed PERCH/demo on the local Bitbucket DC container. Safe to rerun."""
import base64
import json
import os
import ssl
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

STATE = Path(__file__).resolve().parent / ".state"
BASE = "https://127.0.0.1:7990"
PROJECT = "/rest/api/1.0/projects/PERCH"
REPO = PROJECT + "/repos/demo"
GIT = BASE + "/scm/perch/demo.git"
TLS = None
auth = None


def api(method, path, data=None, missing_ok=False, authorization=None):
    if authorization is None:
        authorization = auth
    req = urllib.request.Request(
        BASE + path, method=method,
        data=json.dumps(data).encode() if data is not None else None,
        headers={"Authorization": authorization, "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, context=TLS, timeout=15) as res:
            body = res.read()
            return json.loads(body) if body else None
    except urllib.error.HTTPError as error:
        if missing_ok and error.code == 404:
            return None
        raise


def wait_ready():
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(BASE + "/status", context=TLS, timeout=4) as res:
                if json.load(res).get("state") == "RUNNING":
                    return
        except (urllib.error.URLError, ConnectionError, TimeoutError):
            pass
        time.sleep(2)
    raise SystemExit("Bitbucket did not become ready in five minutes. Check the compose logs.")


def seed_branches():
    env = {**os.environ, "GIT_TERMINAL_PROMPT": "0", "GIT_SSL_CAINFO": str(STATE / "ca.pem"),
           "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "http.extraHeader",
           "GIT_CONFIG_VALUE_0": "Authorization: " + auth}
    with tempfile.TemporaryDirectory() as tmp:
        def git(*args):
            return subprocess.check_output(
                ["git", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
                cwd=tmp, env=env, text=True,
            ).strip()

        git("init", "-q", "-b", "main")
        git("config", "user.name", "Perch Developer")
        git("config", "user.email", "perch@example.invalid")
        git("remote", "add", "origin", GIT)
        if not git("ls-remote", "--heads", "origin", "main"):
            (Path(tmp) / "README.md").write_text("# Perch fixture\n")
            git("add", "README.md")
            git("commit", "-qm", "Initialize fixture")
            git("push", "origin", "main")
        if not git("ls-remote", "--heads", "origin", "perch-feature"):
            git("fetch", "origin", "main")
            git("checkout", "-qb", "perch-feature", "FETCH_HEAD")
            (Path(tmp) / "perch.txt").write_text("A change to review\n")
            git("add", "perch.txt")
            git("commit", "-qm", "Add a change to review")
            git("push", "origin", "perch-feature")
        return git("ls-remote", "origin", "refs/heads/perch-feature").split()[0]


def ensure_token():
    path = STATE / "token"
    if path.exists():
        try:
            api("GET", REPO, authorization="Bearer " + path.read_text().strip())
            return
        except urllib.error.HTTPError as error:
            if error.code not in (401, 403, 404):
                raise
    token = api("PUT", "/rest/access-tokens/1.0/users/perch", {
        "name": f"Perch local fixture {time.time_ns()}", "permissions": ["PROJECT_READ", "REPO_WRITE"],
    })
    with tempfile.NamedTemporaryFile("w", dir=STATE, delete=False) as tmp:
        tmp.write(token["token"] + "\n")
    os.replace(tmp.name, path)


def main():
    global TLS, auth
    os.umask(0o077)
    ca = STATE / "ca.pem"
    password_path = STATE / "password"
    if not ca.exists() or not password_path.exists():
        raise SystemExit("Run ./prepare.sh in dev/bitbucket-dc before seeding.")
    TLS = ssl.create_default_context(cafile=str(ca))
    password = password_path.read_text().strip()
    auth = "Basic " + base64.b64encode(f"perch:{password}".encode()).decode()
    wait_ready()
    if api("GET", PROJECT, missing_ok=True) is None:
        api("POST", "/rest/api/1.0/projects", {"key": "PERCH", "name": "Perch"})
    if api("GET", REPO, missing_ok=True) is None:
        api("POST", PROJECT + "/repos", {"name": "demo", "scmId": "git",
                                         "defaultBranch": "main"})
    sha = seed_branches()
    if api("GET", REPO + "/pull-requests/1", missing_ok=True) is None:
        repo = {"slug": "demo", "project": {"key": "PERCH"}}
        api("POST", REPO + "/pull-requests", {
            "title": "Review the Perch fixture", "description": "A local Data Center pull request.",
            "fromRef": {"id": "refs/heads/perch-feature", "repository": repo},
            "toRef": {"id": "refs/heads/main", "repository": repo},
        })
    api("POST", "/rest/build-status/1.0/commits/" + sha, {
        "state": "SUCCESSFUL", "key": "perch-tests", "name": "Fixture tests",
        "url": BASE + "/projects/PERCH/repos/demo/pull-requests/1",
    })

    ensure_token()
    print(f"PR: {BASE}/projects/PERCH/repos/demo/pull-requests/1")
    print(f"Token: {STATE / 'token'}\nCA: {STATE / 'ca.pem'}")


if __name__ == "__main__":
    try:
        main()
    except urllib.error.HTTPError as error:
        raise SystemExit(f"{error.url}: {error.code} {error.read().decode()}") from error

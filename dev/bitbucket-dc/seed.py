#!/usr/bin/env python3
"""Seed PERCH/demo on the local Bitbucket DC container. Safe to rerun."""
import base64
import json
import os
import ssl
import secrets
import sys
import urllib.parse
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


def ensure_token(user="perch", filename="token", authorization=None):
    path = STATE / filename
    if path.exists():
        try:
            api("GET", REPO, authorization="Bearer " + path.read_text().strip())
            return
        except urllib.error.HTTPError as error:
            if error.code not in (401, 403, 404):
                raise
    token = api("PUT", "/rest/access-tokens/1.0/users/" + user, {
        "name": f"Perch local fixture {time.time_ns()}", "permissions": ["PROJECT_READ", "REPO_WRITE"],
    }, authorization=authorization)
    with tempfile.NamedTemporaryFile("w", dir=STATE, delete=False) as tmp:
        tmp.write(token["token"] + "\n")
    os.replace(tmp.name, path)


def disposable_review():
    """Two scratch branches and a reviewer account for destructive lifecycle tests."""
    reviewer = "perch.reviewer@fixture.invalid"
    password_file = STATE / "named-reviewer-password"
    if not password_file.exists():
        password_file.write_text(secrets.token_hex(24))
    password = password_file.read_text().strip()
    directory = "/rest/api/1.0/users?" + urllib.parse.urlencode({"filter": reviewer})
    if not api("GET", directory)["values"]:
        query = urllib.parse.urlencode({
            "name": reviewer, "password": password, "emailAddress": "reviewer@example.invalid",
            "displayName": "Perch Reviewer", "addToDefaultGroup": "true",
        })
        api("POST", "/rest/api/1.0/admin/users?" + query)
    slug = next(u["slug"] for u in api("GET", directory)["values"] if u["name"] == reviewer)
    assert slug != reviewer
    api("PUT", REPO + "/permissions/users?name=" + reviewer + "&permission=REPO_WRITE")
    reviewer_auth = "Basic " + base64.b64encode(f"{reviewer}:{password}".encode()).decode()
    name = "parity-" + str(time.time_ns())
    ensure_token(slug, "named-reviewer-token", reviewer_auth)
    private = "/rest/api/1.0/projects/PRIVATE"
    if api("GET", private, missing_ok=True) is None:
        api("POST", "/rest/api/1.0/projects", {"key": "PRIVATE", "name": "Private fixture"})
    if api("GET", private + "/repos/restricted", missing_ok=True) is None:
        api("POST", private + "/repos", {"name": "restricted", "scmId": "git"})
    for suffix, start in [("base", "main"), ("head", "perch-feature")]:
        api("POST", REPO + "/branches", {"name": name + "-" + suffix, "startPoint": "refs/heads/" + start})
    # A fork with a required approval lets the live contract queue an auto-merge
    # without changing repository-wide policy on the main fixture.
    fork = api("POST", REPO, {"name": "My Service " + name, "project": {"key": "PERCH"}})
    assert fork["slug"] != fork["name"]
    fork_path = PROJECT + "/repos/" + fork["slug"]
    deadline = time.monotonic() + 30
    while api("GET", fork_path)["state"] != "AVAILABLE":
        if time.monotonic() > deadline:
            raise RuntimeError("fixture fork did not become available")
        time.sleep(0.2)
    api("PUT", fork_path + "/permissions/users?name=" + reviewer + "&permission=REPO_WRITE")
    api("PUT", fork_path + "/settings/auto-merge", {"enabled": True})
    hook = "com.atlassian.bitbucket.server.bitbucket-bundled-hooks:requiredApproversMergeHook"
    api("PUT", fork_path + "/settings/hooks/" + hook + "/enabled", {"requiredCount": 1})
    print(json.dumps({"head": name + "-head", "base": name + "-base",
                      "reviewer": slug, "username": reviewer, "fork": "PERCH/" + fork["slug"]}))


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
    if sys.argv[1:] == ["--disposable-review"]:
        disposable_review()
        return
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
    status_path = "/rest/build-status/1.0/commits/" + sha
    api("POST", status_path, {
        "state": "SUCCESSFUL", "key": "perch-tests", "name": "Fixture tests",
        "url": BASE + "/projects/PERCH/repos/demo/pull-requests/1",
    })

    deadline = time.monotonic() + 30
    while not any(s["key"] == "perch-tests" and s["state"] == "SUCCESSFUL"
                  for s in api("GET", status_path)["values"]):
        if time.monotonic() >= deadline:
            raise RuntimeError("fixture build status did not become visible")
        time.sleep(0.25)
    ensure_token()
    print(f"PR: {BASE}/projects/PERCH/repos/demo/pull-requests/1")
    print(f"Token: {STATE / 'token'}\nCA: {STATE / 'ca.pem'}")


if __name__ == "__main__":
    try:
        main()
    except urllib.error.HTTPError as error:
        raise SystemExit(f"{error.url}: {error.code} {error.read().decode()}") from error

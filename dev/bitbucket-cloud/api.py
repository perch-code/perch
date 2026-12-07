"""The Bitbucket Cloud REST 2.0 surface used by perch-forge-bitbucket."""

from contextlib import closing
from copy import deepcopy
from datetime import datetime, timezone
import json
import os
import tempfile
import re
import sqlite3
import subprocess
from urllib.parse import parse_qs, unquote, urlencode, urlsplit


def now():
    return datetime.now(timezone.utc).isoformat(timespec="microseconds")


class ApiError(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


def integer(value, label):
    if not re.fullmatch(r"[1-9][0-9]{0,17}", str(value)):
        raise ApiError(400, f"Expected a positive integer for {label}")
    return int(value)


def object_field(value, field):
    obj = value.get(field)
    if not isinstance(obj, dict):
        raise ApiError(400, f"Expected an object for {field}")
    return obj


def string_field(value, field):
    s = value.get(field)
    if not isinstance(s, str):
        raise ApiError(400, f"Expected a string for {field}")
    return s


def paginate(rows, url, query):
    page = integer(query.get("page", [1])[0], "page")
    size = min(integer(query.get("pagelen", [10])[0], "pagelen"), 100)
    if url.split("?")[0].endswith(("/pullrequests", "/activity")) and int(query.get("pagelen", [10])[0]) > 50:
        raise ApiError(400, "Invalid pagelen for pull requests")
    start = (page - 1) * size
    result = {"size": len(rows), "page": page, "pagelen": size, "values": rows[start:start + size]}
    if start + size < len(rows):
        result["next"] = url + "?" + urlencode({**query, "page": page + 1}, doseq=True)
    return result


def pull_response(pr, *, listing=False):
    # Cloud embeds abbreviated hashes in PRs; commit resources return full hashes.
    result = deepcopy(pr)
    for side in ("source", "destination"):
        commit = (result.get(side) or {}).get("commit")
        if commit:
            commit["hash"] = commit["hash"][:12]
    if listing:
        result.pop("participants", None)
        result.pop("reviewers", None)
    return result


class CloudAPI:
    def __init__(self, db_path, repo_path, workspace, slug, username="perch"):
        self.merge_polls = {}
        self.db_path = db_path
        self.repo_path = repo_path
        self.prefix = ["2.0", "repositories", workspace, slug]
        self.repository = {
            "type": "repository",
            "full_name": f"{workspace}/{slug}",
            "slug": slug,
            "name": "Fixture " + slug.title(),
            "size": sum(p.stat().st_size for p in repo_path.rglob("*") if p.is_file()),
            "description": "Perch integration fixture",
            "is_private": True,
            "language": "Text",
        }
        self.repos = {self.repository["full_name"]: self}
        self.viewer = {
            "type": "user", "account_id": "mock-account-1", "nickname": username,
            "display_name": username, "uuid": "{a5559fb6-0788-4278-87c7-bac7a6b30b1d}",
        }
        self.reviewer = {
            "type": "user",
            "account_id": "mock-account-2",
            "nickname": "reviewer",
            "display_name": "Fixture Reviewer",
            "uuid": "{178db06e-0788-4278-87c7-bac7a6b30b1d}",
        }
        self.members = [
            self.viewer,
            *[
                {"type": "user", "account_id": f"fixture-account-{i}", "nickname": f"member-{i}",
                 "display_name": f"Fixture Member {i}", "uuid": f"{{00000000-0000-4000-a000-{i:012d}}}"}
                for i in range(100)
            ],
            self.reviewer,
            {
                "type": "user",
                "account_id": "mock-account-3",
                "nickname": username,
                "display_name": "Another Perch",
                "uuid": "{24659e75-1aa5-491d-9431-fcad43c73ac9}",
            },
        ]
        with closing(sqlite3.connect(db_path, timeout=15.0)) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.executescript("""
                CREATE TABLE IF NOT EXISTS pulls (id INTEGER PRIMARY KEY, doc TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS comments (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, pull INTEGER NOT NULL, doc TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS comments_pull ON comments (pull, id);
                CREATE TABLE IF NOT EXISTS builds (
                    sha TEXT NOT NULL, key TEXT NOT NULL, doc TEXT NOT NULL, PRIMARY KEY (sha, key)
                );
            """)

    def git(self, *args, input_text=None, env=None):
        return subprocess.run(
            [
                "git",
                "-c",
                "user.name=Perch",
                "-c",
                "user.email=perch@localhost",
                "--git-dir",
                self.repo_path,
                *args,
            ],
            input=input_text,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def branch(self, name):
        ref = f"refs/heads/{name}"
        if "\0" in ref or self.git("check-ref-format", ref).returncode:
            raise ApiError(400, f"Invalid branch name: {name!r}")
        proc = self.git("show-ref", "--hash", "--verify", ref)
        if proc.returncode:
            raise ApiError(404, f"Unknown branch: {name}")
        return {
            "branch": {"name": name},
            "commit": {"hash": proc.stdout.strip()},
            "repository": self.repository,
        }

    def create_pull(self, db, source, destination, title, description, draft, head_repo=None):
        head_repo = head_repo or self
        if not title.strip() or (source == destination and head_repo is self):
            raise ApiError(400, "Provide a title and two distinct branches")
        if not isinstance(draft, bool):
            raise ApiError(400, "Expected a boolean for draft")
        stamp = now()
        doc = {
            "type": "pullrequest",
            "title": title,
            "description": description,
            "draft": draft,
            "close_source_branch": True,
            "source": head_repo.branch(source),
            "destination": self.branch(destination),
            "state": "OPEN",
            "created_on": stamp,
            "updated_on": stamp,
            "author": self.viewer,
            "participants": [],
            "comment_count": 0,
            "reviewers": [],
            "activities": [{"update": {"date": stamp, "author": self.viewer, "state": "OPEN"}}],
        }
        existing = db.execute(
            """
            SELECT id FROM pulls WHERE json_extract(doc, '$.state') = 'OPEN'
              AND json_extract(doc, '$.source.branch.name') = ?
              AND json_extract(doc, '$.destination.branch.name') = ?
              AND json_extract(doc, '$.source.repository.full_name') = ?
        """,
            (source, destination, head_repo.repository["full_name"]),
        ).fetchone()
        if existing:
            raise ApiError(409, f"Pull request {existing[0]} already uses these branches")
        doc["id"] = db.execute("INSERT INTO pulls(doc) VALUES (?)", (json.dumps(doc),)).lastrowid
        return doc

    def seed(self, source="feature", destination="main"):
        with closing(sqlite3.connect(self.db_path, timeout=15.0)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            if db.execute("SELECT id FROM pulls LIMIT 1").fetchone():
                return
            pr = self.create_pull(db, source, destination, "Update perch.txt",
                                  "A local pull request for testing Perch.", False)
            self.create_comment(db, pr["id"], {
                "content": {"raw": "Please review this change."}, "inline": {"path": "perch.txt", "to": 2},
            })
            build = {"key": "smoke", "name": "Smoke test", "state": "SUCCESSFUL"}
            db.execute("INSERT INTO builds VALUES (?, ?, ?)",
                       (pr["source"]["commit"]["hash"], build["key"], json.dumps(build)))

    def request(self, method, path, body, origin):
        try:
            url = urlsplit(path)
            parts = [unquote(part) for part in url.path.strip("/").split("/")]
            if parts == ["2.0", "user"] and method == "GET":
                return 200, self.viewer
            query = parse_qs(url.query)
            page_url = origin.rstrip("/") + url.path
            users = self.members
            for user in users:
                user["links"] = {"avatar": {"href": origin + "/avatar/" + user["account_id"]}}
            if method == "GET" and parts == ["2.0", "user", "workspaces"]:
                return 200, paginate([{"workspace": {"slug": self.prefix[2]}}], page_url, query)
            if method == "GET" and parts == [
                "2.0",
                "user",
                "workspaces",
                self.prefix[2],
                "permissions",
                "repositories",
            ]:
                repos = [r.repository for r in self.repos.values()]
                if "q" in query:
                    match = re.fullmatch(r'repository\.name = ("(?:[^"\\]|\\.)*")', query["q"][0])
                    if not match:
                        raise ApiError(400, "Expected a repository.name filter")
                    repos = [r for r in repos if r["name"] == json.loads(match[1])]
                return 200, paginate([{"repository": r, "permission": "write"} for r in repos], page_url, query)
            if method == "GET" and parts == ["2.0", "workspaces", self.prefix[2], "members"]:
                if "q" in query:
                    raise ApiError(400, "Unsupported workspace membership filter")
                return 200, paginate([{"user": u} for u in users], page_url, query)
            if method == "GET" and parts[:2] == ["2.0", "users"] and len(parts) == 3:
                for user in users:
                    if parts[2] in (user["account_id"], user["uuid"]):
                        if user["account_id"] == "fixture-account-99":
                            raise ApiError(403, "Profile is private")
                        return 200, user
                raise ApiError(404, "Unknown user")
            if parts[:4] != self.prefix:
                raise ApiError(404, "Unknown route or repository")
            if body is None:
                body = {}
            if not isinstance(body, dict):
                raise ApiError(400, "Expected a JSON object")
            query = parse_qs(url.query)
            page_url = origin.rstrip("/") + url.path
            with closing(sqlite3.connect(self.db_path, timeout=15.0)) as db, db:
                db.execute("BEGIN" if method == "GET" else "BEGIN IMMEDIATE")
                status, result = self.route(db, method, parts[4:], body, page_url, query)
                if isinstance(result, dict) and result.get("type") == "pullrequest":
                    result = pull_response(result)
                return status, result
        except ApiError as exc:
            return exc.status, {"type": "error", "error": {"message": str(exc)}}

    def read_pull(self, db, number, doc):
        if doc["state"] == "OPEN":
            # Resolve against the same bare repo served by Smart HTTP; pushed
            # commits become visible without restarting the fixture.
            for side in ("source", "destination"):
                try:
                    reference = doc.get(side)
                    if not reference or not reference.get("repository"):
                        continue
                    repo = self.repos.get(reference["repository"]["full_name"])
                    if repo is None:
                        doc[side]["repository"] = None
                        doc[side]["commit"] = None
                        continue
                    doc[side] = repo.branch(doc[side]["branch"]["name"])
                except ApiError as exc:
                    if exc.status != 404:
                        raise
        doc["id"] = number
        doc["comment_count"] = db.execute("""
            SELECT COUNT(*) FROM comments WHERE pull = ? AND json_extract(doc, '$.deleted') = 0
        """, (number,)).fetchone()[0]
        return doc

    def route(self, db, method, parts, body, url, query):
        if not parts and method == "GET":
            return 200, self.repository
        if len(parts) == 2 and parts[0] == "refs" and parts[1] in ("branches", "tags") and method == "GET":
            match = re.fullmatch(r'name = (".*")', query.get("q", [""])[0])
            if not match:
                raise ApiError(400, "Expected an exact name filter")
            name = json.loads(match[1])
            prefix = "refs/heads/" if parts[1] == "branches" else "refs/tags/"
            result = self.git("show-ref", "--verify", "--hash", prefix + name)
            return 200, paginate([] if result.returncode else [{
                "name": name, "target": {"hash": result.stdout.strip()},
                "merge_strategies": ["merge_commit", "squash", "fast_forward"],
            }], url, query)
        if parts[:2] == ["refs", "branches"] and len(parts) == 3 and method == "GET" and "/" not in parts[2]:
            return 200, {"name": parts[2], "target": self.branch(parts[2])["commit"]}
        if method == "GET" and len(parts) == 2 and parts[0] == "diffstat":
            match = re.fullmatch(r"([0-9a-f]{4,64})\.\.([0-9a-f]{4,64})", parts[1])
            if not match:
                raise ApiError(400, "Invalid comparison revisions")
            head, base = match.groups()
            env = {
                **os.environ,
                "GIT_ALTERNATE_OBJECT_DIRECTORIES": os.pathsep.join(
                    str(r.repo_path / "objects") for r in self.repos.values() if r is not self
                ),
            }
            result = self.git("diff", "--numstat", base + "..." + head, env=env)
            if result.returncode:
                raise ApiError(404, "Unknown comparison")
            changes = [line.split("\t", 2) for line in result.stdout.splitlines()]
            return 200, paginate(
                [
                    {
                        "lines_added": int(a) if a.isdecimal() else None,
                        "lines_removed": int(d) if d.isdecimal() else None,
                    }
                    for a, d, _ in changes
                ],
                url,
                query,
            )
        if parts[:1] == ["src"]:
            if method == "POST" and len(parts) == 1:
                return self.commit_file(body)
            if method == "GET" and len(parts) > 2:
                rev = parts[1]
                if "/" in rev:
                    raise ApiError(404, "Unknown revision")
                if not re.fullmatch(r"[a-fA-F0-9]{40}", rev):
                    rev = self.branch(rev)["commit"]["hash"]
                if query.get("format") == ["meta"]:
                    entry = self.git("ls-tree", rev, "--", "/".join(parts[2:])).stdout
                    if not entry:
                        raise ApiError(404, "File does not exist")
                    attrs = {"100755": ["executable"], "120000": ["link"], "160000": ["subrepository"]}
                    return 200, {"type": "commit_file" if entry.split()[1] == "blob" else "commit_directory", "attributes": attrs.get(entry.split()[0], [])}
                result = subprocess.run(
                    ["git", "--git-dir", self.repo_path, "cat-file", "blob", rev + ":" + "/".join(parts[2:])],
                    capture_output=True,
                )
                if result.returncode:
                    raise ApiError(404, "File does not exist")
                return 200, result.stdout
        if parts[:1] == ["commit"] and len(parts) >= 2:
            return self.commit(db, method, parts[1:], url, query)
        if parts[:1] != ["pullrequests"]:
            raise ApiError(404, "Unknown repository route")
        if len(parts) == 1:
            if method == "GET":
                states = query.get("state", ["OPEN"])
                sort = query.get("sort", ["-created_on"])[0]
                field = sort.removeprefix("-")
                if field not in ("created_on", "updated_on"):
                    raise ApiError(400, "Unsupported sort field")
                # Paginate before looking up branch tips. A browse can span many
                # PRs that share branches.
                rows = [(number, json.loads(raw)) for number, raw in db.execute("SELECT id, doc FROM pulls")]
                if "q" in query:
                    expr = query["q"][0]

                    def matches(doc):
                        states = re.findall(r'\bstate = "(OPEN|MERGED|DECLINED|SUPERSEDED)"', expr)
                        if states and doc["state"] not in states:
                            return False
                        if "updated_on >=" in expr:
                            match = re.search(r'updated_on >= ([0-9][^ ]*) AND ', expr)
                            if not match:
                                raise ApiError(400, "Expected an unquoted ISO-8601 datetime")
                            if datetime.fromisoformat(doc["updated_on"]) < datetime.fromisoformat(match[1].replace("Z", "+00:00")):
                                return False
                        # Respect the exact JSON-quoted string literals sent by the adapter.
                        for field, raw in re.findall(
                            r'(source\.branch\.name|source\.repository\.full_name|author\.account_id|reviewers\.account_id) = ("(?:[^"\\]|\\.)*")',
                            expr,
                        ):
                            value = json.loads(raw)
                            if field.startswith("reviewers."):
                                if not any(u.get("account_id") == value for u in doc.get("reviewers", [])):
                                    return False
                            else:
                                current = doc
                                for part in field.split("."):
                                    current = current.get(part, {}) if isinstance(current, dict) else None
                                if current != value:
                                    return False
                        text = re.search(r'title ~ ("(?:[^"\\]|\\.)*")', expr)
                        if text:
                            value = json.loads(text[1]).casefold()
                            return any(value in doc[k].casefold() for k in ("title", "description"))
                        return True

                    rows = [(n, d) for n, d in rows if matches(d)]
                else:
                    rows = [(n, d) for n, d in rows if d["state"] in states]
                rows.sort(key=lambda row: (row[1][field], row[0]), reverse=sort.startswith("-"))
                page = paginate(rows, url, query)
                page["values"] = [pull_response(self.read_pull(db, n, d), listing=True) for n, d in page["values"]]
                return 200, page
            if method == "POST":
                branches = []
                head_repo = self
                for side in ("source", "destination"):
                    spec = object_field(body, side)
                    if "repository" in spec:
                        repo = self.repos.get(object_field(spec, "repository").get("full_name"))
                        if repo is None or (side == "destination" and repo is not self):
                            raise ApiError(400, "Unknown source or destination repository")
                        if side == "source":
                            head_repo = repo
                    branches.append(string_field(object_field(spec, "branch"), "name"))
                return 201, self.create_pull(
                    db,
                    *branches,
                    string_field(body, "title"),
                    string_field(body, "description") if "description" in body else "",
                    body.get("draft", False),
                    head_repo,
                )
            raise ApiError(405, "Unsupported pull request collection method")
        number = integer(parts[1], "pull request ID")
        row = db.execute("SELECT doc FROM pulls WHERE id = ?", (number,)).fetchone()
        if not row:
            raise ApiError(404, "Unknown pull request")
        pr = self.read_pull(db, number, json.loads(row[0]))
        rest = parts[2:]
        if rest[:1] == ["comments"]:
            result = self.comment_route(db, number, method, rest[1:], body, url, query)
            if method != "GET":
                self.save_pull(db, pr)
            return result
        if method == "GET" and not rest:
            return 200, pr
        if method == "GET" and rest == ["commits"]:
            source_commit = pr["source"].get("commit")
            source_repo = pr["source"].get("repository")
            if not source_commit or not source_repo or source_repo["full_name"] not in self.repos:
                raise ApiError(404, "Missing pull request commits")
            span = pr["destination"]["commit"]["hash"] + ".." + source_commit["hash"]
            source = self.repos[source_repo["full_name"]]
            result = source.git("rev-list", span, env={
                **os.environ,
                "GIT_ALTERNATE_OBJECT_DIRECTORIES": str(self.repo_path / "objects"),
            })
            if result.returncode:
                raise ApiError(404, "Missing pull request commits")
            return 200, paginate([{"hash": sha} for sha in result.stdout.splitlines()], url, query)
        if method == "GET" and rest == ["statuses"]:
            source_commit = pr["source"].get("commit")
            source_repo = pr["source"].get("repository")
            if not source_commit or not source_repo or source_repo["full_name"] not in self.repos:
                raise ApiError(404, "Missing pull request source commit")
            source = self.repos[source_repo["full_name"]]
            with closing(sqlite3.connect(source.db_path)) as source_db:
                return source.commit(source_db, method, [source_commit["hash"], "statuses"], url, query)
        if method == "GET" and rest == ["merge", "task-status", str(number)] and pr["state"] == "MERGED":
            polls = self.merge_polls.get(number, 2)
            if polls < 2:
                self.merge_polls[number] = polls + 1
                return 200, {"task_status": ("UNSTARTED", "IN_PROGRESS")[polls]}
            return 200, {"task_status": "SUCCESS", "merge_result": pr}
        if method == "GET" and rest == ["activity"]:
            return 200, paginate(list(reversed(pr.get("activities", []))), url, query)
        changes_requested = any(p.get("state") == "changes_requested" for p in pr["participants"])
        if method == "GET" and rest == ["mergeability", "checks"]:
            return 200, {
                "values": [
                    {"type": kind, "status": "PASSED", "blocking": True}
                    for kind in ("current_user_permission_check", "git_mergeability_check")
                ] + [{
                    "type": "standard_merge_check",
                    "status": "FAILED" if changes_requested else "PASSED",
                    "blocking": True,
                }]
            }
        if pr["state"] != "OPEN":
            raise ApiError(409, "Pull request is closed")
        if method == "PUT" and not rest:
            if not string_field(body, "title").strip():
                raise ApiError(400, "title is required")
            pr["close_source_branch"] = body.get("close_source_branch", False)
            pr["reviewers"] = []
            if "reviewers" in body:
                result = []
                for candidate in body["reviewers"]:
                    user = next(
                        (u for u in self.members if any(candidate.get(k) == u[k] for k in ("account_id", "uuid"))),
                        None,
                    )
                    if user is None:
                        raise ApiError(400, "Unknown reviewer")
                    result.append(user)
                pr["reviewers"] = result
            for key in ("title", "description"):
                if key in body:
                    pr[key] = string_field(body, key)
            if "draft" in body:
                if not isinstance(body["draft"], bool):
                    raise ApiError(400, "Expected a boolean for draft")
                pr["draft"] = body["draft"]
        elif method == "POST" and rest == ["merge"]:
            if changes_requested:
                raise ApiError(409, "A reviewer requested changes")
            source_commit = pr["source"].get("commit")
            source_repo = pr["source"].get("repository")
            if not source_commit or not source_repo or source_repo["full_name"] not in self.repos:
                raise ApiError(409, "Source repository or commit is unavailable")
            base = pr["destination"]["commit"]["hash"]
            head = source_commit["hash"]
            source = self.repos[source_repo["full_name"]]
            if source is not self:
                if self.git("fetch", "--no-tags", str(source.repo_path), head).returncode:
                    raise ApiError(409, "Cannot read fork head")
            dest = pr["destination"]["branch"]["name"]
            strategy = body.get("merge_strategy", "merge_commit")
            if strategy == "fast_forward":
                if self.git("merge-base", "--is-ancestor", base, head).returncode:
                    raise ApiError(409, "Cannot fast-forward")
                sha = head
            else:
                result = self.git("merge-tree", "--write-tree", base, head)
                if result.returncode:
                    raise ApiError(409, "Merge conflicts")
                parents = ["-p", base] if strategy == "squash" else ["-p", base, "-p", head]
                sha = self.git(
                    "commit-tree", result.stdout.strip(), *parents, "-m", body.get("message", pr["title"])
                ).stdout.strip()
            if self.git("update-ref", "refs/heads/" + dest, sha, base).returncode:
                raise ApiError(409, "Destination changed")
            pr["state"] = "MERGED"
            pr["merge_commit"] = {"hash": sha[:12]}
            if body.get("close_source_branch"):
                source.git("update-ref", "-d", "refs/heads/" + pr["source"]["branch"]["name"], head)
        elif method == "POST" and rest == ["decline"]:
            pr["state"] = "DECLINED"
        elif method == "POST" and rest in (["approve"], ["request-changes"]):
            approve = rest == ["approve"]
            participant = {"user": self.viewer, "role": "REVIEWER", "approved": approve,
                           "state": "approved" if approve else "changes_requested", "participated_on": now()}
            pr["participants"] = [participant]
            pr.setdefault("activities", []).append(
                {("approval" if approve else "changes_requested"): {"date": now(), "user": self.viewer}}
            )
            self.save_pull(db, pr)
            return 200, participant
        else:
            raise ApiError(404, "Unknown pull request route")
        pr.setdefault("activities", []).append(
            {"update": {"date": now(), "author": self.viewer, "state": pr["state"]}}
        )
        self.save_pull(db, pr)
        if rest == ["merge"] and body.get("merge_strategy") == "merge_commit":
            self.merge_polls[number] = 0
            return 202, {
                "task_status": "PENDING",
                "links": {"self": {"href": url + "/task-status/" + str(number)}},
            }
        return 200, pr

    @staticmethod
    def save_pull(db, pr):
        pr["updated_on"] = now()
        db.execute("UPDATE pulls SET doc = ? WHERE id = ?", (json.dumps(pr), pr["id"]))

    def commit(self, db, method, parts, url, query):
        if method != "GET" or not re.fullmatch(r"[0-9a-fA-F]{4,40}", parts[0]):
            raise ApiError(404, "Unknown commit route")
        result = self.git("rev-parse", "--verify", parts[0] + "^{commit}")
        if result.returncode:
            raise ApiError(404, "Unknown commit")
        sha = result.stdout.strip()
        if len(parts) == 1:
            message = self.git("show", "-s", "--format=%B", sha).stdout
            parents = self.git("show", "-s", "--format=%P", sha).stdout.split()
            date = self.git("show", "-s", "--format=%cI", sha).stdout.strip()
            return 200, {
                "type": "commit",
                "hash": sha,
                "message": message,
                "date": date,
                "parents": [{"hash": p} for p in parents],
                "author": {"user": self.viewer},
            }
        if parts[1:] == ["statuses"]:
            rows = db.execute("SELECT doc FROM builds WHERE sha = ? ORDER BY key", (sha,))
            return 200, paginate([json.loads(row[0]) for row in rows], url, query)
        raise ApiError(404, "Unknown commit route")

    def commit_file(self, body):
        branch = string_field(body, "branch")
        parent = self.branch(branch)["commit"]["hash"]
        if parent != string_field(body, "parents"):
            raise ApiError(409, "Branch head has changed")
        paths = [k[1:] for k in body if k.startswith("/")]
        if len(paths) != 1 or any(s in ("", ".", "..", ".git") for s in paths[0].split("/")):
            raise ApiError(400, "Expected one repository file")
        path = paths[0]
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "GIT_INDEX_FILE": os.path.join(tmp, "index")}
            if self.git("read-tree", parent, env=env).returncode:
                raise ApiError(400, "Cannot read parent")
            blob = self.git("hash-object", "-w", "--stdin", input_text=body["/" + path]).stdout.strip()
            mode = {"executable": "100755", "link": "120000", "": "100644"}.get(body.get("_file_attributes", ""))
            if not mode or self.git("update-index", "--add", "--cacheinfo", mode, blob, path, env=env).returncode:
                raise ApiError(400, "Invalid file")
            tree = self.git("write-tree", env=env).stdout.strip()
            sha = self.git("commit-tree", tree, "-p", parent, "-m", string_field(body, "message")).stdout.strip()
            if not sha or self.git("update-ref", "refs/heads/" + branch, sha, parent).returncode:
                raise ApiError(409, "Branch changed during commit")
        return 201, {"type": "commit", "hash": sha}

    def create_comment(self, db, number, body):
        stamp = now()
        doc = {"type": "pullrequest_comment", "created_on": stamp, "updated_on": stamp,
               "user": self.viewer, "deleted": False,
               "content": {"raw": string_field(object_field(body, "content"), "raw")}}
        if "inline" in body:
            anchor = object_field(body, "inline")
            doc["inline"] = {"path": string_field(anchor, "path")}
            for side in ("from", "to", "start_from", "start_to"):
                if anchor.get(side) is not None:
                    doc["inline"][side] = integer(anchor[side], side)
        if "parent" in body:
            parent = integer(object_field(body, "parent").get("id"), "parent ID")
            self.read_comment(db, number, parent)
            doc["parent"] = {"id": parent}
        doc["id"] = db.execute("INSERT INTO comments(pull, doc) VALUES (?, ?)",
                               (number, json.dumps(doc))).lastrowid
        return doc

    @staticmethod
    def read_comment(db, number, cid):
        row = db.execute("SELECT doc FROM comments WHERE pull = ? AND id = ?", (number, cid)).fetchone()
        if row is None:
            raise ApiError(404, "Unknown comment")
        return {**json.loads(row[0]), "id": cid}

    def comment_route(self, db, number, method, rest, body, url, query):
        if not rest:
            if method == "GET":
                rows = db.execute("SELECT id, doc FROM comments WHERE pull = ? ORDER BY id", (number,))
                values = [{**json.loads(raw), "id": cid} for cid, raw in rows]
                return 200, paginate(values, url, query)
            if method == "POST":
                return 201, self.create_comment(db, number, body)
            raise ApiError(405, "Unsupported comments collection method")
        cid = integer(rest[0], "comment ID")
        comment = self.read_comment(db, number, cid)
        if method == "GET" and len(rest) == 1:
            return 200, comment
        if comment["deleted"]:
            raise ApiError(404, "Comment was deleted")
        if rest[1:] == ["resolve"] and method in ("POST", "DELETE"):
            if "parent" in comment or "inline" not in comment:
                raise ApiError(400, "Expected an inline thread root")
            if method == "POST":
                comment["resolution"] = {"type": "comment_resolution", "user": self.viewer}
            else:
                comment.pop("resolution", None)
        elif len(rest) == 1 and method == "PUT":
            comment["content"]["raw"] = string_field(object_field(body, "content"), "raw")
        elif len(rest) == 1 and method == "DELETE":
            # Retain deleted roots so that their replies keep their diff anchor.
            comment["content"]["raw"] = ""
            comment["deleted"] = True
        else:
            raise ApiError(404, "Unknown comment route")
        comment["updated_on"] = now()
        db.execute("UPDATE comments SET doc = ? WHERE id = ?", (json.dumps(comment), cid))
        return (204, None) if method == "DELETE" else (200, comment)

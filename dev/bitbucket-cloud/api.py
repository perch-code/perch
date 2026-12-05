"""The Bitbucket Cloud REST 2.0 surface used by perch-forge-bitbucket."""

from contextlib import closing
from datetime import datetime, timezone
import json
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
    start = (page - 1) * size
    result = {"size": len(rows), "page": page, "pagelen": size, "values": rows[start:start + size]}
    if start + size < len(rows):
        result["next"] = url + "?" + urlencode({**query, "page": page + 1}, doseq=True)
    return result


class CloudAPI:
    def __init__(self, db_path, repo_path, workspace, slug, username="perch"):
        self.db_path = db_path
        self.repo_path = repo_path
        self.prefix = ["2.0", "repositories", workspace, slug]
        self.repository = {"type": "repository", "full_name": f"{workspace}/{slug}", "slug": slug}
        self.viewer = {
            "type": "user", "account_id": "mock-account-1", "nickname": username,
            "display_name": username, "uuid": "{a5559fb6-0788-4278-87c7-bac7a6b30b1d}",
        }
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

    def git(self, *args):
        return subprocess.run(
            ["git", "--git-dir", self.repo_path, *args],
            stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False,
        )

    def branch(self, name):
        ref = f"refs/heads/{name}"
        if "\0" in ref or self.git("check-ref-format", ref).returncode:
            raise ApiError(400, f"Invalid branch name: {name!r}")
        proc = self.git("show-ref", "--hash", "--verify", ref)
        if proc.returncode:
            raise ApiError(404, f"Unknown branch: {name}")
        return {"branch": {"name": name}, "commit": {"hash": proc.stdout.strip()},
                "repository": self.repository}

    def create_pull(self, db, source, destination, title, description, draft):
        if not title.strip() or source == destination:
            raise ApiError(400, "Provide a title and two distinct branches")
        if not isinstance(draft, bool):
            raise ApiError(400, "Expected a boolean for draft")
        stamp = now()
        doc = {
            "type": "pullrequest", "title": title, "description": description, "draft": draft,
            "source": self.branch(source), "destination": self.branch(destination), "state": "OPEN",
            "created_on": stamp, "updated_on": stamp, "author": self.viewer, "participants": [],
            "comment_count": 0,
        }
        existing = db.execute("""
            SELECT id FROM pulls WHERE json_extract(doc, '$.state') = 'OPEN'
              AND json_extract(doc, '$.source.branch.name') = ?
              AND json_extract(doc, '$.destination.branch.name') = ?
        """, (source, destination)).fetchone()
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
                return self.route(db, method, parts[4:], body, page_url, query)
        except ApiError as exc:
            return exc.status, {"type": "error", "error": {"message": str(exc)}}

    def read_pull(self, db, number, doc):
        if doc["state"] == "OPEN":
            # Resolve against the same bare repo served by Smart HTTP; pushed
            # commits become visible without restarting the fixture.
            for side in ("source", "destination"):
                try:
                    doc[side] = self.branch(doc[side]["branch"]["name"])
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
                rows = [(n, d) for n, d in rows if d["state"] in states]
                rows.sort(key=lambda row: (row[1][field], row[0]), reverse=sort.startswith("-"))
                page = paginate(rows, url, query)
                page["values"] = [self.read_pull(db, n, d) for n, d in page["values"]]
                return 200, page
            if method == "POST":
                branches = []
                for side in ("source", "destination"):
                    spec = object_field(body, side)
                    if "repository" in spec and object_field(spec, "repository").get("full_name") != self.repository["full_name"]:
                        raise ApiError(400, "This fixture supports same-repository pull requests")
                    branches.append(string_field(object_field(spec, "branch"), "name"))
                return 201, self.create_pull(db, *branches, string_field(body, "title"),
                                             string_field(body, "description") if "description" in body else "",
                                             body.get("draft", False))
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
            span = pr["destination"]["commit"]["hash"] + ".." + pr["source"]["commit"]["hash"]
            result = self.git("rev-list", span)
            if result.returncode:
                raise ApiError(404, "Missing pull request commits")
            return 200, paginate([{"hash": sha} for sha in result.stdout.splitlines()], url, query)
        if pr["state"] != "OPEN":
            raise ApiError(409, "Pull request is closed")
        if method == "PUT" and not rest:
            for key in ("title", "description"):
                if key in body:
                    pr[key] = string_field(body, key)
            if "draft" in body:
                if not isinstance(body["draft"], bool):
                    raise ApiError(400, "Expected a boolean for draft")
                pr["draft"] = body["draft"]
        elif method == "POST" and rest == ["decline"]:
            pr["state"] = "DECLINED"
        elif method == "POST" and rest in (["approve"], ["request-changes"]):
            approve = rest == ["approve"]
            participant = {"user": self.viewer, "role": "REVIEWER", "approved": approve,
                           "state": "approved" if approve else "changes_requested", "participated_on": now()}
            pr["participants"] = [participant]
            self.save_pull(db, pr)
            return 200, participant
        else:
            raise ApiError(404, "Unknown pull request route")
        self.save_pull(db, pr)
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
            return 200, {"type": "commit", "hash": sha}
        if parts[1:] == ["statuses"]:
            rows = db.execute("SELECT doc FROM builds WHERE sha = ? ORDER BY key", (sha,))
            return 200, paginate([json.loads(row[0]) for row in rows], url, query)
        raise ApiError(404, "Unknown commit route")

    def create_comment(self, db, number, body):
        stamp = now()
        doc = {"type": "pullrequest_comment", "created_on": stamp, "updated_on": stamp,
               "user": self.viewer, "deleted": False,
               "content": {"raw": string_field(object_field(body, "content"), "raw")}}
        if "inline" in body:
            anchor = object_field(body, "inline")
            doc["inline"] = {"path": string_field(anchor, "path")}
            for side in ("from", "to"):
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

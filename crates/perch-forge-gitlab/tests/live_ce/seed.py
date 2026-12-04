"""Seed a private GitLab CE fixture for live_ce.rs. Uses only the Python standard library.

Set GITLAB_TEST_URL (including any instance subpath), GITLAB_TEST_TOKEN_FILE,
and optionally GITLAB_TEST_REVIEWER (an existing second user) and
GITLAB_TEST_REVIEWER_TOKEN_FILE (that user's private api-scoped token). Use a
dedicated fixture account with permission to create a group and a runner
available for untagged jobs. Re-running resumes this script's marked project.
Run the live tests when the parent and child pipelines on MR 1 have succeeded.
"""
import json
import os
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

BASE = os.environ["GITLAB_TEST_URL"].rstrip("/") + "/api/v4"
TOKEN = Path(os.environ["GITLAB_TEST_TOKEN_FILE"]).read_text().strip()
MARKER = "Perch live CE integration fixture"


def api(path, data=None, method=None, missing=False):
    request = Request(
        BASE + path,
        data=json.dumps(data).encode() if data is not None else None,
        headers={"Content-Type": "application/json"},
        method=method,
    )
    request.add_unredirected_header("PRIVATE-TOKEN", TOKEN)
    try:
        with urlopen(request, timeout=60) as response:
            return json.load(response)
    except HTTPError as exc:
        if missing and exc.code == 404:
            return None
        # Avoid printing request data, authorization headers, and server echoes.
        raise RuntimeError(f"{request.get_method()} {path}: HTTP {exc.code}") from None


def all_pages(path):
    page = 1
    while True:
        rows = api(f"{path}?per_page=100&page={page}")
        yield from rows
        if len(rows) < 100:
            return
        page += 1


def group(path, parent=None):
    slug = path.rsplit("/", 1)[-1]
    found = api("/groups/" + quote(path, safe=""), missing=True)
    if found:
        if found["description"] != MARKER:
            raise ValueError(f"unrelated namespace already exists at {path}")
        return found
    data = {"name": slug, "path": slug, "description": MARKER, "visibility": "private"}
    if parent:
        data["parent_id"] = parent["id"]
    return api("/groups", data)


def main():
    login = api("/user")["username"]
    root = group("perch-live-" + login)
    team = group(root["full_path"] + "/subgroup", root)
    slug = team["full_path"] + "/adapter"
    project = api("/projects/" + quote(slug, safe=""), missing=True)
    if project is None:
        project = api("/projects", {
            "name": "adapter", "namespace_id": team["id"], "visibility": "private",
            "description": MARKER, "initialize_with_readme": True, "default_branch": "main",
        })
    if project["description"] != MARKER or project["visibility"] != "private":
        raise ValueError(f"unrelated project already exists at {slug}")
    path = f"/projects/{project['id']}"
    reviewer = os.environ.get("GITLAB_TEST_REVIEWER")
    reviewers = []
    if reviewer:
        users = api("/users?username=" + quote(reviewer))
        if not users:
            raise ValueError("the configured reviewer must already exist")
        uid = users[0]["id"]
        if not api(f"{path}/members/all/{uid}", missing=True):
            api(path + "/members", {"user_id": uid, "access_level": 30})
        reviewers.append(uid)

    def create_subject(collection, iid, data):
        existing = api(f"{path}/{collection}/{iid}", missing=True)
        if existing and existing["title"] != data["title"]:
            raise ValueError(f"unexpected {collection}/{iid} in the fixture")
        row = existing or api(f"{path}/{collection}", data)
        assert row["iid"] == iid
        return row

    issue = create_subject("issues", 1, {"title": "Perch fixture issue", "description": "Issue conversation"})
    for _ in range(30):
        if api(path + "/repository/branches/main", missing=True):
            break
        time.sleep(1)
    if not api(path + "/repository/branches/perch-feature", missing=True):
        files = {
            "perch.txt": "read contract\n",
            ".gitlab-ci.yml": """workflow:
  rules:
    - if: '$CI_PIPELINE_SOURCE == "merge_request_event"'
perch-allowed-failure:
  stage: test
  script: exit 1
  allow_failure: true
perch-bridge:
  stage: test
  trigger:
    include: .perch-child.yml
""",
            ".perch-child.yml": """perch-child-job:
  script: echo child
  rules:
    - when: always
""",
        }
        api(path + "/repository/commits", {
            "branch": "perch-feature", "start_branch": "main", "commit_message": "Seed CE fixture",
            "actions": [{"action": "create", "file_path": file, "content": content}
                        for file, content in files.items()],
        })
    mr = create_subject("merge_requests", 1, {
        "title": "Perch fixture MR", "description": "Merge request conversation",
        "source_branch": "perch-feature", "target_branch": "main", "reviewer_ids": reviewers,
    })
    for collection, iid, prefix, count in [
        ("merge_requests", mr["iid"], "perch MR note", 1),
        ("issues", issue["iid"], "perch issue note", 102),
    ]:
        endpoint = f"{path}/{collection}/{iid}/discussions"
        existing = {note["body"] for discussion in all_pages(endpoint) for note in discussion["notes"]}
        for number in range(1, count + 1):
            body = f"{prefix} {number}"
            if body not in existing:
                api(endpoint, {"body": body})
    # Manual parallel jobs fill two pages without consuming runner slots.
    if not api(path + "/repository/branches/perch-paged", missing=True):
        api(path + "/repository/commits", {
            "branch": "perch-paged", "start_branch": "main", "commit_message": "Seed paged checks",
            "actions": [{"action": "create", "file_path": ".gitlab-ci.yml", "content": """workflow:
  rules:
    - if: '$CI_PIPELINE_SOURCE == "merge_request_event"'
perch-paged:
  script: echo manual
  parallel: 101
  when: manual
  allow_failure: true
perch-enabled:
  script: echo ready
"""}],
        })
    paged = create_subject("merge_requests", 2, {
        "title": "Perch fixture paged checks", "source_branch": "perch-paged", "target_branch": "main",
        "reviewer_ids": reviewers,
    })
    reviewer_token = os.environ.get("GITLAB_TEST_REVIEWER_TOKEN_FILE")
    if reviewer_token:
        if not reviewer:
            raise ValueError("set GITLAB_TEST_REVIEWER when providing the reviewer's token")
        endpoint = f"{path}/merge_requests/{paged['iid']}/reviewers"
        if not any(r.get("state") == "requested_changes" for r in api(endpoint)):
            mutation = """mutation($project: ID!, $iid: String!) {
              mergeRequestRequestChanges(input: {projectPath: $project, iid: $iid}) { errors }
            }"""
            request = Request(
                BASE.removesuffix("/api/v4") + "/api/graphql",
                data=json.dumps({"query": mutation, "variables": {
                    "project": slug, "iid": str(paged["iid"]),
                }}).encode(),
                headers={"Content-Type": "application/json"},
            )
            request.add_unredirected_header("PRIVATE-TOKEN", Path(reviewer_token).read_text().strip())
            with urlopen(request, timeout=60) as response:
                result = json.load(response)
            payload = (result.get("data") or {}).get("mergeRequestRequestChanges")
            if result.get("errors") or not payload or payload.get("errors"):
                raise RuntimeError("GitLab did not accept the reviewer's request for changes")

    for change in (mr, paged):
        pipelines = f"{path}/merge_requests/{change['iid']}/pipelines"
        for _ in range(60):
            if api(pipelines):
                break
            time.sleep(1)
        else:
            raise RuntimeError(f"GitLab did not create a merge request pipeline at {pipelines}")
    print(f"GITLAB_TEST_PROJECT={slug}")


if __name__ == "__main__":
    main()

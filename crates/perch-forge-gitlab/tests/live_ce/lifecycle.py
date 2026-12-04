"""Prepare isolated target and fork branches, or verify GitLab's merge receipts."""
import json
import os
import sys
import time
import uuid
from urllib.parse import quote

sys.dont_write_bytecode = True
from seed import MARKER, api


def marked_project():
    project = api("/projects/" + quote(os.environ["GITLAB_TEST_PROJECT"], safe=""))
    if project["visibility"] != "private" or project["description"] != MARKER:
        raise ValueError("lifecycle tests require the private, marked Perch CE project")
    return project


def prepare(project):
    path = f"/projects/{project['id']}"
    namespace = project["namespace"]["full_path"]
    fork_slug = namespace + "/perch-lifecycle-fork"
    fork_path = "/projects/" + quote(fork_slug, safe="")
    fork = api(fork_path, missing=True)
    if not fork:
        fork = api(path + "/fork", {
            "name": "perch-lifecycle-fork", "path": "perch-lifecycle-fork",
            "namespace_id": project["namespace"]["id"], "visibility": "private",
            "description": MARKER,
        })
    for _ in range(60):
        fork = api(fork_path)
        if fork.get("import_status") in ("finished", "none"):
            break
        time.sleep(1)
    if fork["visibility"] != "private" or fork["forked_from_project"]["id"] != project["id"]:
        raise ValueError("unexpected project in the lifecycle fork namespace")
    suffix = uuid.uuid4().hex
    target = "perch-base-" + suffix
    head = "perch-head-" + suffix
    # The two equally named source branches must never be conflated.
    base = api(path + "/repository/branches", {"branch": target, "ref": "main"})["commit"]["id"]
    api(fork_path + "/repository/branches", {"branch": head, "ref": base})
    api(path + "/repository/commits", {
        "branch": head, "start_branch": target, "commit_message": "Local upstream change",
        "actions": [{"action": "create", "file_path": "upstream-only.txt", "content": suffix}],
    })
    shadow = api(path + "/merge_requests", {
        "source_branch": head, "target_branch": target, "title": "Upstream only " + suffix,
    })
    return {"fork": fork_slug, "base": target, "head": head, "sha": base, "shadow": shadow["iid"]}


def prepare_engine(project):
    path = f"/projects/{project['id']}"
    suffix = uuid.uuid4().hex
    target = "perch-engine-base-" + suffix
    source = "perch-engine-head-" + suffix
    api(path + "/repository/branches", {"branch": target, "ref": "main"})
    file = api(path + "/repository/files/perch.txt?ref=" + target, missing=True)
    api(path + "/repository/commits", {
        "branch": source, "start_branch": target, "commit_message": "Engine lifecycle " + suffix,
        "actions": [{"action": "update" if file else "create", "file_path": "perch.txt",
                     "content": "Engine lifecycle " + suffix + "\n"}],
    })
    mr = api(path + "/merge_requests", {
        "source_branch": source, "target_branch": target, "title": "Perch engine lifecycle " + suffix,
    })
    wait_mergeable(project, mr["iid"])
    return mr["iid"]


def isolated_project(project, name, **settings):
    # Merge method and required pipelines are project-wide. Each fixture
    # has a marked private sibling and never changes the shared project's policy.
    slug = project["namespace"]["full_path"] + "/" + name
    subject = api("/projects/" + quote(slug, safe=""), missing=True)
    if subject is None:
        subject = api("/projects", {
            "name": name, "path": name, "namespace_id": project["namespace"]["id"],
            "description": MARKER, "visibility": "private", "initialize_with_readme": True,
            "default_branch": "main", **settings,
        })
    if subject["description"] != MARKER or subject["visibility"] != "private" or any(subject[k] != v for k, v in settings.items()):
        raise ValueError("unexpected project at " + slug)
    path = f"/projects/{subject['id']}"
    for _ in range(60):
        if api(path + "/repository/branches/main", missing=True):
            break
        time.sleep(0.5)
    return subject


def prepare_ff(project):
    subject = isolated_project(project, "perch-ff", merge_method="ff")
    path = f"/projects/{subject['id']}"
    subjects = []
    for _ in range(2):
        iid = prepare_engine(subject)
        mr = api(f"{path}/merge_requests/{iid}")
        subjects.append({"iid": iid, "head": mr["sha"], "target": mr["target_branch"]})
    return {"repo": subject["path_with_namespace"], "requests": subjects}


def prepare_queue(project):
    subject = isolated_project(project, "perch-auto", only_allow_merge_if_pipeline_succeeds=True)
    path = f"/projects/{subject['id']}"
    suffix = uuid.uuid4().hex
    source, target = "perch-head-" + suffix, "perch-base-" + suffix
    api(path + "/repository/branches", {"branch": target, "ref": "main"})
    # This runner tag deliberately has no runner. The pending pipeline keeps
    # the MR open until the test confirms and cancels its auto-merge request.
    config = "pending:\n  tags: [perch-fixture-no-runner]\n  script: echo pending\n  rules:\n    - if: '$CI_PIPELINE_SOURCE == \"merge_request_event\"'\n"
    commit = api(path + "/repository/commits", {
        "branch": source, "start_branch": target, "commit_message": "Pending pipeline",
        "actions": [{"action": "create", "file_path": ".gitlab-ci.yml", "content": config}],
    })
    row = api(path + "/merge_requests", {"source_branch": source, "target_branch": target, "title": "Auto-merge " + suffix})
    mr = f"{path}/merge_requests/{row['iid']}"
    for _ in range(60):
        state = api(mr)
        if (state.get("head_pipeline") or {}).get("status") in ("pending", "running") and state["detailed_merge_status"] == "ci_still_running":
            return {"repo": subject["path_with_namespace"], "iid": row["iid"], "sha": commit["id"]}
        time.sleep(0.5)
    raise ValueError("test pipeline did not enter the expected pending state")


def finish_queue(project, iid):
    subject = isolated_project(project, "perch-auto", only_allow_merge_if_pipeline_succeeds=True)
    path = f"/projects/{subject['id']}"
    mr = f"{path}/merge_requests/{int(iid)}"
    row = api(mr)
    queued = row["state"] == "opened" and row["merge_when_pipeline_succeeds"]
    api(path + f"/pipelines/{row['head_pipeline']['id']}/cancel", {})
    api(mr, {"state_event": "close"}, method="PUT")
    assert queued


def check_ff(project, iid, sha):
    slug = project["namespace"]["full_path"] + "/perch-ff"
    target = "/projects/" + quote(slug, safe="")
    mr = api(f"{target}/merge_requests/{int(iid)}")
    assert mr["state"] == "merged"
    assert api(target + "/repository/branches/" + quote(mr["target_branch"], safe=""))["commit"]["id"] == sha


def wait_mergeable(project, iid):
    path = f"/projects/{project['id']}/merge_requests/{int(iid)}"
    for _ in range(60):
        mr = api(path + "?with_merge_status_recheck=true")
        if mr["detailed_merge_status"] == "mergeable":
            return
        time.sleep(0.5)
    raise ValueError("fixture MR did not become mergeable: " + mr["detailed_merge_status"])


def verify(project, iid, sha, message):
    path = f"/projects/{project['id']}"
    mr = api(f"{path}/merge_requests/{int(iid)}")
    assert mr["state"] == "merged" and mr["merge_commit_sha"] == sha
    assert api(path + "/repository/commits/" + mr["squash_commit_sha"])["message"].strip() == message


if __name__ == "__main__":
    project = marked_project()
    if sys.argv[1] == "prepare":
        print(json.dumps(prepare(project)))
    elif sys.argv[1] == "prepare-queued":
        print(json.dumps(prepare_queue(project)))
    elif sys.argv[1] == "finish-queued":
        finish_queue(project,*sys.argv[2:])
    elif sys.argv[1] == "prepare-ff":
        print(json.dumps(prepare_ff(project)))
    elif sys.argv[1] == "check-ff":
        check_ff(project,*sys.argv[2:])
    elif sys.argv[1] == "prepare-issue":
        path = f"/projects/{project['id']}/issues"
        issue = api(path, {"title": "Perch inbox " + uuid.uuid4().hex, "description": "Perch CE issue workflow"})
        todo = api(f"{path}/{issue['iid']}/todo", {})
        print(issue["iid"], todo["id"])
    elif sys.argv[1] == "check-todo":
        state = sys.argv[2]
        assert state in ("pending", "done")
        target = int(sys.argv[3])
        for _ in range(40):
            rows = api(f"/todos?state={state}&project_id={project['id']}&per_page=100")
            if any(row["id"] == target for row in rows):
                break
            time.sleep(0.25)
        else:
            raise ValueError(f"the fixture To-Do was not {state}")
    elif sys.argv[1] == "prepare-engine":
        print(prepare_engine(project))
    elif sys.argv[1] == "wait":
        wait_mergeable(project, *sys.argv[2:])
    elif sys.argv[1] == "verify":
        verify(project, *sys.argv[2:])
    else:
        raise ValueError("unknown lifecycle test command")

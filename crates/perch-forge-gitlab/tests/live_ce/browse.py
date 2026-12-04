"""Prepare unique Browse and To-Do subjects in verified private fixture projects."""
import json
import os
import uuid

from lifecycle import isolated_project, marked_project
from seed import api

project = marked_project()
sibling = isolated_project(project, "perch-browse")
tag = "perchbrowse" + uuid.uuid4().hex
path = "/projects/" + str(project["id"])
reviewer = os.environ["GITLAB_TEST_REVIEWER"]
issue = api(path + "/issues", {"title": tag + " issue", "description": "Hello @" + reviewer})
branch = "perch-browse-" + uuid.uuid4().hex
api(path + "/repository/commits", {
    "branch": branch, "start_branch": "main", "commit_message": "Browse fixture",
    "actions": [{"action": "create", "file_path": tag + ".txt", "content": "fixture"}],
})
users = api("/users?username=" + reviewer)
assert len(users) == 1 and users[0]["username"] == reviewer
mr = api(path + "/merge_requests", {
    "source_branch": branch, "target_branch": "main", "title": tag + " MR",
    "reviewer_ids": [users[0]["id"]],
})
second = api("/projects/" + str(sibling["id"]) + "/issues", {"title": tag + " sibling"})
api(path + "/issues/" + str(issue["iid"]) + "/notes", {"body": "@" + reviewer + " could you review this?"})
print(json.dumps({"tag": tag, "project": project["id"], "issue": issue["iid"], "mr": mr["iid"],
                  "sibling": sibling["path_with_namespace"], "second": second["iid"]}))

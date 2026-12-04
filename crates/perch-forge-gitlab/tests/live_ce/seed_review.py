"""Create isolated, reusable targets for the GitLab comment and review write tests.

Source the same environment as seed.py, including GITLAB_TEST_PROJECT and the
reviewer's username and token file. The target branch has a text file which the
feature branch renames and edits, preserving context on both sides.
"""
from seed import api, MARKER
import os
from urllib.parse import quote

project = api("/projects/" + quote(os.environ["GITLAB_TEST_PROJECT"], safe=""))
if project["description"] != MARKER or project["visibility"] != "private":
    raise ValueError("refusing to seed an unrelated project")
path = f"/projects/{project['id']}"
reviewer = api("/users?username=" + quote(os.environ["GITLAB_TEST_REVIEWER"]))[0]
base = "perch-review-base"
feature = "perch-review-feature"
old = "review/original.txt"
new = "review/renamed.txt"
contents = "".join(f"unchanged line {i}\n" for i in range(1, 15))
if not api(f"{path}/repository/branches/{base}", missing=True):
    api(path + "/repository/commits", {"branch": base, "start_branch": "main", "commit_message": "Seed review base",
        "actions": [{"action": "create", "file_path": old, "content": contents}]})
if not api(f"{path}/repository/branches/{feature}", missing=True):
    api(path + "/repository/commits", {"branch": feature, "start_branch": base, "commit_message": "Rename and edit",
        "actions": [{"action": "move", "previous_path": old, "file_path": new,
                     "content": contents.replace("unchanged line 6", "new line 6\ninserted line 7")}]})
mrs = api(f"{path}/merge_requests?source_branch={feature}&target_branch={base}&state=opened")
mr = mrs[0] if mrs else api(path + "/merge_requests", {"title": "Perch review writes", "source_branch": feature,
    "target_branch": base, "reviewer_ids": [reviewer["id"]]})
title = "Perch issue comment writes"
issues = api(f"{path}/issues?search={quote(title)}")
issue = next((row for row in issues if row["title"] == title), None) or api(path + "/issues", {"title":title})
print(f"GITLAB_TEST_REVIEW_MR={mr['iid']}\nGITLAB_TEST_REVIEW_ISSUE={issue['iid']}")

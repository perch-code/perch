"""Seed three equally searchable finished subjects in a private, disposable project."""
import json
import uuid

from lifecycle import isolated_project, marked_project, prepare_engine
from seed import api

project = isolated_project(marked_project(), "perch-browse")
path = "/projects/" + str(project["id"])
tag = "perchfinished" + uuid.uuid4().hex
issue = api(path + "/issues", {"title": tag})
api(path + f"/issues/{issue['iid']}", {"state_event": "close"}, method="PUT")
merged = prepare_engine(project)
api(path + f"/merge_requests/{merged}", {"title": tag}, method="PUT")
receipt = api(path + f"/merge_requests/{merged}/merge", {}, method="PUT")
assert receipt["state"] == "merged"
closed = prepare_engine(project)
api(path + f"/merge_requests/{closed}", {"title": tag, "state_event": "close"}, method="PUT")
print(json.dumps({"repo": project["path_with_namespace"], "tag": tag,
                  "issue": issue["iid"], "merged": merged, "closed": closed}))

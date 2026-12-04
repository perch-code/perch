#!/usr/bin/env python3
"""Claude Code stream-json fixture for the live GitLab description rewrite."""
import json
import os
import sys
from pathlib import Path

if sys.argv[1:] == ["--version"]:
    print("2.1.0 (Claude Code)")
    sys.exit(0)

assert sys.argv[sys.argv.index("--model") + 1] == "ce-summary"
assert os.environ.get("PERCH_CE_SUMMARY_FIXTURE") == "fixture-cli"
initialize = json.loads(sys.stdin.readline())
assert initialize["type"] == "control_request" and initialize["request"]["subtype"] == "initialize"
print(json.dumps({"type": "control_response", "response": {
    "subtype": "success", "request_id": initialize["request_id"], "response": {},
}}), flush=True)
message = json.loads(sys.stdin.readline())
assert message["type"] == "user"
prompt = message["message"]["content"]
for expected in ("<description>", "Commit", "Seed CE fixture", "perch.txt", "+read contract"):
    assert expected in prompt, f"Missing merge request data: {expected}"

home = Path(os.environ["PERCH_HOME"])
try:
    (home / "cli-summary-requested").touch(exist_ok=False)
except FileExistsError:
    (home / "duplicate-cli-summary").touch()
    raise

text = "## Summary\n\nReviewed the CE fixture diff."
print(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}))
print(json.dumps({"type": "result", "subtype": "success", "result": text}))

//! Claude Code can run /code-review as a forked command. It reports
//! task_started immediately but buffers even the stream-json init and the
//! entire assistant/user transcript until the command returns. The SDK's
//! tool callbacks arrive while it works, over the same pipes.

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::interactive::{claude_user, Reply};
use crate::parse::{parse_value, str_of, summarize_error, tool_call_events};
use crate::RunEvent;

const CALLBACK: &str = "perch-review-tool";

pub(crate) struct ClaudeReview {
    prompt: String,
    cwd: PathBuf,
    calls: HashSet<String>,
    results: HashSet<String>,
    finished_tasks: HashSet<String>,
    /// Only during replay, hold the words until we know which already
    /// displayed call follows them, or the parent repeats them as its answer.
    pending: Vec<(String, String)>,
}

impl ClaudeReview {
    pub fn new(prompt: String, cwd: PathBuf) -> Self {
        Self {
            prompt,
            cwd,
            calls: HashSet::new(),
            results: HashSet::new(),
            finished_tasks: HashSet::new(),
            pending: Vec::new(),
        }
    }

    pub fn opening(&self) -> Vec<String> {
        let observer = json!([{"hookCallbackIds": [CALLBACK]}]);
        vec![
            json!({
                "type": "control_request",
                "request_id": "perch-initialize",
                "request": {
                    "subtype": "initialize",
                    "hooks": {
                        "PreToolUse": observer,
                        "PostToolUse": observer,
                        "PostToolUseFailure": observer,
                    }
                }
            })
            .to_string(),
            claude_user(&self.prompt),
        ]
    }

    pub fn after_line(&mut self, v: &Value) -> Reply {
        match v["type"].as_str() {
            Some("control_request") => {
                let request = &v["request"];
                let mut reply = Reply::default();
                let response = if request["subtype"] == "hook_callback"
                    && request["callback_id"] == CALLBACK
                {
                    reply.events = self.tool_events(&request["input"]);
                    // An empty hook response observes the call without
                    // changing its arguments or deciding its permissions.
                    json!({"subtype":"success", "request_id":v["request_id"], "response":{}})
                } else {
                    json!({"subtype":"error", "request_id":v["request_id"],
                           "error":"Perch does not handle this request"})
                };
                reply
                    .writes
                    .push(json!({"type":"control_response","response":response}).to_string());
                reply
            }
            Some("result") => Reply {
                close: true,
                ..Reply::default()
            },
            _ => Reply::default(),
        }
    }

    fn tool_events(&mut self, input: &Value) -> Vec<RunEvent> {
        let id = str_of(input, "tool_use_id");
        let name = str_of(input, "tool_name");
        if id.is_empty() || name.is_empty() {
            return Vec::new();
        }
        match input["hook_event_name"].as_str() {
            Some("PreToolUse") if self.calls.insert(id.clone()) => tool_call_events(
                id,
                name,
                &input["tool_input"],
                input["agent_id"].as_str().map(str::to_owned),
                Some(&self.cwd),
            ),
            Some(kind @ ("PostToolUse" | "PostToolUseFailure"))
                if self.results.insert(id.clone()) =>
            {
                let ok = kind == "PostToolUse";
                vec![RunEvent::ToolResult {
                    id,
                    ok,
                    summary: if ok {
                        String::new()
                    } else {
                        summarize_error(input["error"].as_str().unwrap_or_default())
                    },
                }]
            }
            _ => Vec::new(),
        }
    }

    pub fn parse(&mut self, v: &Value) -> Vec<RunEvent> {
        if v["type"] == "system" {
            match v["subtype"].as_str() {
                Some("task_started") => {
                    let task = v["description"].as_str().unwrap_or("review task");
                    return vec![progress(format!("Started {task}"))];
                }
                Some("task_progress" | "task_notification") => {
                    if v["subtype"] == "task_notification" {
                        if let Some(id) = v["task_id"].as_str() {
                            self.finished_tasks.insert(id.into());
                        }
                    }
                    let summary = v["summary"].as_str().or_else(|| v["description"].as_str());
                    return summary
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| {
                            let text = match v["status"].as_str() {
                                Some(status) => format!("{s} {status}"),
                                None => s.to_string(),
                            };
                            progress(text)
                        })
                        .into_iter()
                        .collect();
                }
                _ => {}
            }
        }
        let agent = v["agent_id"].as_str().unwrap_or_default();
        let mut events = Vec::new();
        for event in parse_value(v, Some(&self.cwd)) {
            match &event {
                RunEvent::Progress {
                    before_tool_id: Some(id),
                    ..
                } if self.calls.contains(id) => {
                    continue;
                }
                RunEvent::Progress {
                    text,
                    before_tool_id: None,
                } if self.finished_tasks.contains(agent) => {
                    self.pending.push((agent.to_owned(), text.clone()));
                    continue;
                }
                RunEvent::ToolCall { id, .. } => {
                    self.flush(&mut events, Some((agent, id)));
                    if !id.is_empty() && !self.calls.insert(id.clone()) {
                        continue;
                    }
                }
                RunEvent::ToolResult { id, .. } => {
                    if !id.is_empty() && !self.results.insert(id.clone()) {
                        continue;
                    }
                }
                RunEvent::Text(text) => {
                    if self
                        .pending
                        .last()
                        .is_some_and(|(_, last)| last.trim() == text.trim())
                    {
                        self.pending.pop();
                    }
                    self.flush(&mut events, None);
                }
                RunEvent::Finished { .. } | RunEvent::Failed { .. } => {
                    self.flush(&mut events, None)
                }
                // In particular, still deliver ReportFindings data when
                // the matching tool call has already arrived by callback.
                _ => {}
            }
            events.push(event);
        }
        events
    }

    fn flush(&mut self, events: &mut Vec<RunEvent>, call: Option<(&str, &str)>) {
        for (_, text) in self.pending.extract_if(.., |(agent, _)| {
            call.is_none_or(|(owner, _)| agent == owner)
        }) {
            events.push(RunEvent::Progress {
                text,
                before_tool_id: call.map(|(_, id)| id.to_owned()),
            });
        }
    }
}

fn progress(text: String) -> RunEvent {
    RunEvent::Progress {
        text,
        before_tool_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review() -> ClaudeReview {
        ClaudeReview::new("/code-review high a...b".into(), "/review".into())
    }

    #[test]
    fn callbacks_show_commands_and_failures_but_never_grant_permissions() {
        let mut review = review();
        let command = format!("git diff {}\ngit status", "a".repeat(150));
        let mut request = json!({
            "type":"control_request", "request_id":"r1",
            "request":{"subtype":"hook_callback","callback_id":CALLBACK,
                "input":{"hook_event_name":"PreToolUse","agent_id":"reviewer",
                    "tool_name":"Bash", "tool_use_id":"b",
                    "tool_input":{"command":command,"description":"Compare the branches"}}}
        });
        let reply = review.after_line(&request);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.writes[0]).unwrap(),
            json!({"type":"control_response","response":{
                "subtype":"success","request_id":"r1","response":{}
            }})
        );
        assert_eq!(
            reply.events,
            [
                RunEvent::Progress {
                    text: "Compare the branches".into(),
                    before_tool_id: Some("b".into()),
                },
                RunEvent::ToolCall {
                    name: "Bash".into(),
                    id: "b".into(),
                    parent_id: Some("reviewer".into()),
                    summary: format!("Ran {command}")
                }
            ]
        );
        assert!(review
            .parse(&json!({
                "type":"assistant","message":{"content":[{
                    "type":"tool_use","id":"b","name":"Bash",
                    "input":request["request"]["input"]["tool_input"]
                }]}
            }))
            .is_empty());
        request["request"]["input"]["hook_event_name"] = json!("PostToolUseFailure");
        request["request"]["input"]["error"] = json!("Bad revision");
        assert_eq!(
            review.after_line(&request).events,
            [RunEvent::ToolResult {
                id: "b".into(),
                ok: false,
                summary: "Bad revision".into(),
            }]
        );
        request["request"]["subtype"] = json!("can_use_tool");
        let rejected = review.after_line(&request);
        assert!(rejected.events.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&rejected.writes[0]).unwrap()["response"]["subtype"],
            "error"
        );
    }

    #[test]
    fn streamed_blocks_keep_delegated_prose_out_of_the_answer_and_preserve_reports() {
        let mut review = review();
        let input = json!({"findings":[]});
        let callback = json!({"hook_event_name":"PreToolUse","tool_use_id":"f",
            "tool_name":"ReportFindings","tool_input":input});
        assert!(matches!(
            review.tool_events(&callback).as_slice(),
            [RunEvent::ToolCall { .. }]
        ));
        let events = review.parse(&json!({
            "type":"assistant","parent_tool_use_id":"task",
            "message":{"content":[
                {"type":"thinking","thinking":"hidden"},
                {"type":"text","text":"Reading the caller."},
                {"type":"tool_use","id":"r","name":"Read","input":{"file_path":"/review/packages/foo/src/lib.rs","offset":130,"limit":50}},
                {"type":"tool_use","id":"f","name":"ReportFindings","input":input}
            ]}
        }));
        assert_eq!(
            events,
            [
                progress("Reading the caller.".into()),
                RunEvent::ToolCall {
                    id: "r".into(),
                    name: "Read".into(),
                    summary: "Read packages/foo/src/lib.rs · offset 130 · limit 50".into(),
                    parent_id: Some("task".into())
                },
                RunEvent::Report {
                    tool: "ReportFindings".into(),
                    input,
                    parent_id: Some("task".into())
                },
            ]
        );
    }
}

//! `assert_discussion_write_contract` against a stateful GitLab mock that
//! keeps one merge request's discussions, notes and award emoji. GitLab names
//! a thread by its discussion's hash and a comment by its note number, and the
//! two never stand in for each other: the mock, like GitLab, answers any other
//! name with a 404, so the contract passes only when the adapter acts on each
//! row by the handle a read gave it.

use std::sync::{Arc, Mutex};

use perch_core::{
    CommentKind, CommentRef, DiffRefs, ItemKind, RemoteHandle, RemoteId, RepoKey, Side, SubjectKey,
    ThreadRef,
};
use perch_forge::{DiffAnchor, Forge, ForgeError};
use perch_forge_gitlab::GitLabForge;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

use super::{gitlab_config, read_request};

/// The merge request every route below hangs off.
const MR: &str = "/api/v4/projects/org%2Freview%2Fproj/merge_requests/9";
const FIRST_PAGE: &str = "per_page=100&page=1";
const BASE: &str = "2222222222222222222222222222222222222222";
const START: &str = "3333333333333333333333333333333333333333";
const HEAD: &str = "1111111111111111111111111111111111111111";
/// The SHA-1 of the anchored file's new path, which GitLab line codes start with.
const PATH_HASH: &str = "f11e6bd163858060657775a4481a22879647a0f4";
/// The renamed file's patch: new line 6 is added, new line 7 is old line 6.
const PATCH: &str = "@@ -4,3 +4,4 @@\n alpha\n-beta\n+beta two\n+inserted\n gamma\n";

fn key() -> SubjectKey {
    SubjectKey::new(
        RepoKey::new("gitlab.internal.example", "org/review/proj").unwrap(),
        ItemKind::PullRequest,
        9,
    )
}

/// A range from an added line to an unchanged one in a renamed file, named
/// by its new side alone, so the adapter must read the diff version for the
/// old path and for both cursors of each end.
fn anchor() -> DiffAnchor {
    DiffAnchor {
        path: "review/renamed.txt".into(),
        old_path: None,
        side: Side::Right,
        start_line: Some(6),
        line: Some(7),
        start_side: Some(Side::Right),
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: HEAD.into(),
        diff_refs: Some(DiffRefs {
            base_sha: BASE.into(),
            start_sha: START.into(),
            head_sha: HEAD.into(),
        }),
    }
}

/// The only position the mock places a note at: `anchor()` on the diff
/// version it serves. GitLab refuses a position that names no line of the
/// diff, and the mock refuses any other.
fn anchored_position() -> Value {
    let code = |old: u32, new: u32| format!("{PATH_HASH}_{old}_{new}");
    json!({
        "base_sha": BASE, "start_sha": START, "head_sha": HEAD,
        "old_path": "review/original.txt", "new_path": "review/renamed.txt",
        "position_type": "text", "old_line": 6, "new_line": 7,
        "line_range": {
            "start": {"line_code": code(6, 6), "type": "new", "new_line": 6},
            "end": {"line_code": code(6, 7), "type": null, "old_line": 6, "new_line": 7},
        },
    })
}

fn hash(n: u64) -> String {
    format!("d15c{n:036x}")
}

type Answer = (u16, Value);

fn not_found(what: &str) -> Answer {
    (404, json!({"message": format!("404 {what} Not Found")}))
}

fn bad_request(why: &str) -> Answer {
    (400, json!({"message": format!("400 Bad request - {why}")}))
}

fn body_of(data: &Value) -> Option<String> {
    data["body"]
        .as_str()
        .filter(|body| !body.trim().is_empty())
        .map(str::to_owned)
}

struct MockNote {
    id: u64,
    /// GitLab's class for the note, which its GraphQL global ID names.
    class: &'static str,
    body: String,
    position: Option<Value>,
    resolvable: bool,
    resolved: bool,
    edited: bool,
    /// Each award's ID and emoji name, all the viewer's.
    awards: Vec<(u64, String)>,
}

impl MockNote {
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "type": (self.class != "Note").then_some(self.class),
            "body": self.body,
            "author": {"id": 7, "username": "alice", "name": "Alice", "avatar_url": ""},
            "created_at": "2026-10-01T10:00:00Z",
            "updated_at": if self.edited { "2026-10-01T11:00:00Z" } else { "2026-10-01T10:00:00Z" },
            "system": false,
            "noteable_type": "MergeRequest",
            "noteable_iid": 9,
            "resolvable": self.resolvable,
            "resolved": self.resolved,
            "position": self.position,
        })
    }
}

fn award_json(id: u64, name: &str) -> Value {
    json!({"id": id, "name": name, "user": {"id": 7, "username": "alice"}})
}

struct MockDiscussion {
    hash: String,
    individual_note: bool,
    notes: Vec<MockNote>,
}

impl MockDiscussion {
    fn json(&self) -> Value {
        json!({
            "id": self.hash,
            "individual_note": self.individual_note,
            "notes": self.notes.iter().map(MockNote::json).collect::<Vec<_>>(),
        })
    }
}

struct MockDraftNote {
    id: u64,
    note: String,
    position: Value,
}

impl MockDraftNote {
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "author_id": 7,
            "note": self.note,
            "position": self.position,
        })
    }
}

#[derive(Default)]
struct State {
    discussions: Vec<MockDiscussion>,
    draft_notes: Vec<MockDraftNote>,
    opened: u64,
    last_note: u64,
    last_draft: u64,
    last_award: u64,
    /// Every write to the merge request, as its method and its path under it.
    writes: Vec<String>,
    /// Requests GitLab has no answer for here.
    unexpected: Vec<String>,
}

impl State {
    fn answer(&mut self, method: &str, path: &str, body: &str) -> Answer {
        let data: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        match (method, path) {
            ("GET", "/api/v4/user") => {
                return (
                    200,
                    json!({"id": 7, "username": "alice", "name": "Alice", "avatar_url": ""}),
                )
            }
            ("POST", "/api/graphql") => return self.graphql(&data),
            _ => {}
        }
        let Some(rest) = path
            .strip_prefix(MR)
            .filter(|rest| rest.is_empty() || rest.starts_with(['/', '?']))
        else {
            return self.unexpected(method, path);
        };
        if method != "GET" {
            self.writes.push(format!("{method} {rest}"));
        }
        let (route, query) = rest.split_once('?').unwrap_or((rest, ""));
        let parts: Vec<&str> = route.split('/').skip(1).collect();
        match (method, parts.as_slice(), query) {
            ("GET", [], "") => (
                200,
                json!({
                    "iid": 9, "title": "Rename the review file", "description": "contract description",
                    "state": "opened", "draft": false, "created_at": "2026-10-01T09:00:00Z",
                    "web_url": "https://gitlab.internal.example/org/review/proj/-/merge_requests/9",
                    "sha": HEAD, "source_branch": "rename", "target_branch": "main",
                    "diff_refs": {"base_sha": BASE, "start_sha": START, "head_sha": HEAD},
                    "author": {"id": 7, "username": "alice", "avatar_url": ""},
                }),
            ),
            ("GET", ["award_emoji"], FIRST_PAGE) => (200, json!([])),
            ("GET", ["versions"], FIRST_PAGE) => (
                200,
                json!([{"id": 7, "base_commit_sha": BASE, "start_commit_sha": START, "head_commit_sha": HEAD}]),
            ),
            ("GET", ["versions", "7"], "") => (
                200,
                json!({"id": 7, "base_commit_sha": BASE, "start_commit_sha": START, "head_commit_sha": HEAD,
                    "diffs": [{"old_path": "review/original.txt", "new_path": "review/renamed.txt",
                        "renamed_file": true, "diff": PATCH}]}),
            ),
            ("GET", ["discussions"], FIRST_PAGE) => (
                200,
                Value::Array(self.discussions.iter().map(MockDiscussion::json).collect()),
            ),
            ("GET", ["draft_notes"], "") => (
                200,
                Value::Array(self.draft_notes.iter().map(MockDraftNote::json).collect()),
            ),
            ("POST", ["draft_notes"], "") => self.create_draft_note(&data),
            ("DELETE", ["draft_notes", id], "") => self.delete_draft_note(id),
            ("POST", ["draft_notes", "bulk_publish"], "") => self.bulk_publish_draft_notes(),
            ("POST", ["discussions"], "") => self.start_diff_thread(&data),
            ("POST", ["notes"], "") => match body_of(&data) {
                Some(body) => self.open(true, "Note", body, None),
                None => bad_request("body is missing"),
            },
            ("GET", ["discussions", hash], "") => match self.discussion(hash) {
                Some(discussion) => (200, discussion.json()),
                None => not_found("Discussion"),
            },
            ("PUT", ["discussions", hash], "") => self.resolve(hash, &data),
            ("POST", ["discussions", hash, "notes"], "") => self.reply(hash, &data),
            ("PUT", ["notes", id], "") => self.edit(id, &data),
            ("DELETE", ["notes", id], "") => self.delete(id),
            ("GET", ["notes", id, "award_emoji"], FIRST_PAGE) => match self.note(id) {
                Some(note) => (
                    200,
                    note.awards
                        .iter()
                        .map(|(award, name)| award_json(*award, name))
                        .collect(),
                ),
                None => not_found("Note"),
            },
            ("POST", ["notes", id, "award_emoji"], "") => self.award(id, &data),
            ("DELETE", ["notes", id, "award_emoji", award], "") => self.unaward(id, award),
            _ => self.unexpected(method, path),
        }
    }

    fn unexpected(&mut self, method: &str, path: &str) -> Answer {
        self.unexpected.push(format!("{method} {path}"));
        not_found("Route")
    }

    fn discussion(&mut self, hash: &str) -> Option<&mut MockDiscussion> {
        self.discussions.iter_mut().find(|d| d.hash == hash)
    }

    /// The note a path segment numbers. GitLab reads a note number alone,
    /// so a `RemoteId`, a discussion hash or a deleted note is not found.
    fn note(&mut self, raw: &str) -> Option<&mut MockNote> {
        let id = raw.parse::<u64>().ok().filter(|id| id.to_string() == raw)?;
        self.discussions
            .iter_mut()
            .flat_map(|d| d.notes.iter_mut())
            .find(|n| n.id == id)
    }

    fn new_note(
        &mut self,
        class: &'static str,
        body: String,
        position: Option<Value>,
        resolvable: bool,
    ) -> MockNote {
        self.last_note += 1;
        MockNote {
            id: self.last_note,
            class,
            body,
            position,
            resolvable,
            resolved: false,
            edited: false,
            awards: Vec::new(),
        }
    }

    /// Open a discussion with one note. GitLab answers a merge request note
    /// with the note and a new discussion with the discussion.
    fn open(
        &mut self,
        individual_note: bool,
        class: &'static str,
        body: String,
        position: Option<Value>,
    ) -> Answer {
        self.opened += 1;
        let note = self.new_note(class, body, position, !individual_note);
        let discussion = MockDiscussion {
            hash: hash(self.opened),
            individual_note,
            notes: vec![note],
        };
        let answer = if individual_note {
            discussion.notes[0].json()
        } else {
            discussion.json()
        };
        self.discussions.push(discussion);
        (201, answer)
    }

    fn create_draft_note(&mut self, data: &Value) -> Answer {
        let Some(body) = data["note"]
            .as_str()
            .filter(|body| !body.trim().is_empty())
            .map(str::to_owned)
        else {
            return bad_request("note is missing");
        };
        let Some(position) = data.get("position") else {
            return self.unexpected("POST", "a draft note without a position");
        };
        if *position != anchored_position() {
            return bad_request(&format!(
                "DraftNote {{:line_code=>[\"can't be blank\"]}} at {position}"
            ));
        }
        self.last_draft += 1;
        let draft = MockDraftNote {
            id: self.last_draft,
            note: body,
            position: position.clone(),
        };
        let answer = draft.json();
        self.draft_notes.push(draft);
        (201, answer)
    }

    fn delete_draft_note(&mut self, raw: &str) -> Answer {
        let Some(id) = raw.parse::<u64>().ok().filter(|id| id.to_string() == raw) else {
            return not_found("Draft Note");
        };
        let before = self.draft_notes.len();
        self.draft_notes.retain(|d| d.id != id);
        if self.draft_notes.len() == before {
            return not_found("Draft Note");
        }
        (204, Value::Null)
    }

    fn bulk_publish_draft_notes(&mut self) -> Answer {
        let drafts = std::mem::take(&mut self.draft_notes);
        for draft in drafts {
            let _ = self.open(false, "DiffNote", draft.note, Some(draft.position));
        }
        (204, Value::Null)
    }

    fn start_diff_thread(&mut self, data: &Value) -> Answer {
        let Some(body) = body_of(data) else {
            return bad_request("body is missing");
        };
        // The adapter writes a merge request's conversation as notes, so a
        // discussion it opens is always on the diff.
        let Some(position) = data.get("position") else {
            return self.unexpected("POST", "a merge request discussion without a position");
        };
        if *position != anchored_position() {
            return bad_request(&format!(
                "Note {{:line_code=>[\"can't be blank\"]}} at {position}"
            ));
        }
        self.open(false, "DiffNote", body, Some(position.clone()))
    }

    fn reply(&mut self, hash: &str, data: &Value) -> Answer {
        let Some(body) = body_of(data) else {
            return bad_request("body is missing");
        };
        let Some(index) = self.discussions.iter().position(|d| d.hash == hash) else {
            return not_found("Discussion");
        };
        if self.discussions[index].individual_note {
            return self.unexpected("POST", "a reply to an individual note");
        }
        // A reply on a diff thread is a note of the root's class at its position.
        let root = &self.discussions[index].notes[0];
        let (class, position, resolvable) = (root.class, root.position.clone(), root.resolvable);
        let note = self.new_note(class, body, position, resolvable);
        let answer = note.json();
        self.discussions[index].notes.push(note);
        (201, answer)
    }

    fn resolve(&mut self, hash: &str, data: &Value) -> Answer {
        let Some(resolved) = data["resolved"].as_bool() else {
            return bad_request("resolved is missing");
        };
        let Some(discussion) = self.discussion(hash) else {
            return not_found("Discussion");
        };
        if !discussion.notes.iter().any(|n| n.resolvable) {
            return (403, json!({"message": "403 Forbidden"}));
        }
        for note in discussion.notes.iter_mut().filter(|n| n.resolvable) {
            note.resolved = resolved;
        }
        (200, discussion.json())
    }

    fn edit(&mut self, id: &str, data: &Value) -> Answer {
        let Some(body) = body_of(data) else {
            return bad_request("body is missing");
        };
        let Some(note) = self.note(id) else {
            return not_found("Note");
        };
        note.body = body;
        note.edited = true;
        (200, note.json())
    }

    /// Delete a note, and with its last note the discussion, as GitLab does.
    fn delete(&mut self, id: &str) -> Answer {
        let Some(id) = self.note(id).map(|n| n.id) else {
            return not_found("Note");
        };
        for discussion in &mut self.discussions {
            discussion.notes.retain(|n| n.id != id);
        }
        self.discussions.retain(|d| !d.notes.is_empty());
        (204, Value::Null)
    }

    fn award(&mut self, id: &str, data: &Value) -> Answer {
        let Some(name) = data["name"].as_str().map(str::to_owned) else {
            return bad_request("name is missing");
        };
        let award = self.last_award + 1;
        let Some(note) = self.note(id) else {
            return not_found("Note");
        };
        if note.awards.iter().any(|(_, held)| *held == name) {
            return not_found("Award Emoji Name has already been taken");
        }
        note.awards.push((award, name.clone()));
        self.last_award = award;
        (201, award_json(award, &name))
    }

    fn unaward(&mut self, id: &str, award: &str) -> Answer {
        let Some(note) = self.note(id) else {
            return not_found("Note");
        };
        let before = note.awards.len();
        note.awards.retain(|(held, _)| held.to_string() != award);
        if note.awards.len() == before {
            return not_found("Award Emoji");
        }
        (204, Value::Null)
    }

    fn graphql(&mut self, data: &Value) -> Answer {
        let query = data["query"].as_str().unwrap_or_default();
        let vars = &data["variables"];
        let answer = if query.contains("query PerchNotePermissions")
            && vars["path"] == "org/review/proj"
            && vars["iid"] == "9"
            && vars["cursor"].is_null()
        {
            let notes: Vec<Value> = self
                .discussions
                .iter()
                .flat_map(|d| &d.notes)
                .map(|n| {
                    let first: Vec<Value> = n
                        .awards
                        .iter()
                        .take(1)
                        .map(|(_, name)| json!({"name": name, "user": {"username": "alice"}}))
                        .collect();
                    json!({
                        "id": format!("gid://gitlab/{}/{}", n.class, n.id),
                        "system": false,
                        "userPermissions": {"adminNote": true, "resolveNote": n.resolvable},
                        "awardEmoji": {"nodes": first, "pageInfo": {"hasNextPage": n.awards.len() > 1}},
                    })
                })
                .collect();
            let mut subject = json!({"userPermissions": {"update": true}});
            if vars["includeNotes"] == true {
                subject["notes"] = json!({
                    "nodes": notes,
                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                });
            }
            json!({"currentUser": {"username": "alice"}, "project": {"subject": subject}})
        } else if query.contains("query PerchEditedNoteRights") {
            let note = vars["id"]
                .as_str()
                .and_then(|gid| gid.strip_prefix("gid://gitlab/Note/"))
                .and_then(|id| self.note(id));
            json!({"note": note.map(|_| json!({"userPermissions": {"adminNote": true}}))})
        } else {
            return self.unexpected("POST", &format!("/api/graphql {data}"));
        };
        (200, json!({"data": answer}))
    }
}

struct MockGitLab {
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockGitLab {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start() -> (GitLabForge, MockGitLab) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Notes are numbered from 1001, so no note number is also an award's.
    let state = Arc::new(Mutex::new(State {
        last_note: 1000,
        ..State::default()
    }));
    let shared = state.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let state = shared.clone();
            tokio::spawn(async move {
                let request = read_request(&mut socket).await;
                if request.is_empty() {
                    return;
                }
                let (head, body) = request
                    .split_once("\r\n\r\n")
                    .unwrap_or((request.as_str(), ""));
                let mut line = head.lines().next().unwrap_or_default().split_whitespace();
                let (method, path) = (
                    line.next().unwrap_or_default(),
                    line.next().unwrap_or_default(),
                );
                let authorized = head
                    .lines()
                    .any(|h| h.eq_ignore_ascii_case("private-token: glpat-test"));
                let (status, reply) = if authorized {
                    state.lock().unwrap().answer(method, path, body)
                } else {
                    (401, json!({"message": "401 Unauthorized"}))
                };
                let reply = if reply.is_null() {
                    String::new()
                } else {
                    reply.to_string()
                };
                let wire = format!(
                    "HTTP/1.1 {status} mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = socket.write_all(wire.as_bytes()).await;
            });
        }
    });
    let mut config = gitlab_config(format!("http://{addr}/api/v4"));
    config.connection.access = None;
    (
        GitLabForge::from_config(&config).unwrap(),
        MockGitLab { state, task },
    )
}

#[tokio::test]
async fn gitlab_satisfies_the_discussion_write_contract() {
    let (forge, mock) = start().await;
    perch_forge_conformance::assert_discussion_write_contract(&forge, &key(), anchor()).await;
    {
        let state = mock.state.lock().unwrap();
        assert!(
            state.unexpected.is_empty(),
            "requests the mock has no GitLab answer for: {:?}",
            state.unexpected
        );
        // Every write the contract makes reached GitLab by the name GitLab
        // gives it: the thread by its discussion hash, each note by its number.
        // The contract never reads back what a delete removed, so this and
        // the notes left below are what pin a delete to the reply, not its root.
        let thread = hash(1);
        assert_eq!(
            state.writes,
            [
                "POST /discussions".to_owned(),
                format!("POST /discussions/{thread}/notes"),
                format!("PUT /discussions/{thread}"),
                format!("PUT /discussions/{thread}"),
                "PUT /notes/1002".to_owned(),
                "POST /notes/1002/award_emoji".to_owned(),
                "DELETE /notes/1002/award_emoji/1".to_owned(),
                "DELETE /notes/1002".to_owned(),
                "POST /notes".to_owned(),
                "PUT /notes/1003".to_owned(),
                "POST /notes/1003/award_emoji".to_owned(),
                "DELETE /notes/1003/award_emoji/2".to_owned(),
                "DELETE /notes/1003".to_owned(),
                "POST /draft_notes".to_owned(),
                "POST /draft_notes/bulk_publish".to_owned(),
                "POST /notes".to_owned(),
            ]
        );
        assert!(
            state.draft_notes.is_empty(),
            "bulk_publish must leave no pending draft notes"
        );
        let left: Vec<_> = state
            .discussions
            .iter()
            .flat_map(|d| d.notes.iter().map(move |n| (d.hash.clone(), n.id)))
            .collect();
        assert_eq!(left, [(hash(1), 1001), (hash(3), 1004), (hash(4), 1005)]);
        let root = &state.discussions[0].notes[0];
        assert_eq!(root.body, "contract thread");
        assert!(!root.resolved, "the contract reopens what it resolved");
        assert!(state
            .discussions
            .iter()
            .flat_map(|d| &d.notes)
            .all(|n| n.awards.is_empty()));
    }

    // The mock finds nothing by a name GitLab does not know: a discussion
    // hash no discussion has, or a note that is gone.
    let stale = ThreadRef {
        subject: key(),
        id: RemoteId::new("gl:note:1001"),
        handle: RemoteHandle::new(format!("gl:disc:{}", "e".repeat(40))),
    };
    let outcome = forge.reply_to_discussion(&stale, "lost").await;
    assert!(
        matches!(outcome, Err(ForgeError::NotFound(_))),
        "{outcome:?}"
    );
    let deleted = CommentRef {
        subject: key(),
        kind: CommentKind::Conversation,
        id: RemoteId::new("gl:note:1003"),
        handle: RemoteHandle::new("gl:note:1003"),
        thread: None,
    };
    let outcome = forge.update_comment(&deleted, "lost").await;
    assert!(
        matches!(outcome, Err(ForgeError::NotFound(_))),
        "{outcome:?}"
    );
}

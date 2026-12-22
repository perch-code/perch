//! The wire-ready boundary: `Command` and `Event` as JSON, the connection
//! layer's window mapping and routing, the handshake, and real commands
//! through the wire to an engine that runs its command loop on a test
//! context (never `run`, which reads the reader's own config and token).

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use super::connections::{Hub, Inbound, RESYNC};
use super::tests::{ctx, nowhere, pull_request};
use super::*;
use crate::wire::{self, Answer, Hello, PROTOCOL, VERSION};

/// Through JSON and back, compared as JSON: the types have no `PartialEq`,
/// and what matters is that nothing is lost on the way.
fn round_trip<T: serde::Serialize + serde::de::DeserializeOwned>(value: &T) -> T {
    let json = serde_json::to_value(value).unwrap();
    let back: T = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), json);
    back
}

#[test]
fn protocol_28_preserves_forge_references_and_defaults_older_messages() {
    let event = Event::OpenReferenceResolved {
        forge: Some(perch_core::ForgeKind::GitLab),
        navigation_id: 4,
        kind: ItemKind::PullRequest,
    };
    round_trip(&event);
    let mut json = serde_json::to_value(&event).unwrap();
    json["OpenReferenceResolved"]
        .as_object_mut()
        .unwrap()
        .remove("forge");
    let old: Event = serde_json::from_value(json).unwrap();
    assert!(matches!(
        old,
        Event::OpenReferenceResolved { forge: None, .. }
    ));
    let command = Command::IssueReferences {
        item_id: "item".into(),
        repo: "gitlab.com/org/repo".parse().unwrap(),
        query: "review".into(),
        merge_requests: true,
    };
    round_trip(&command);
    let mut json = serde_json::to_value(&command).unwrap();
    json["IssueReferences"]
        .as_object_mut()
        .unwrap()
        .remove("merge_requests");
    assert!(matches!(
        serde_json::from_value::<Command>(json).unwrap(),
        Command::IssueReferences {
            merge_requests: false,
            ..
        }
    ));
    let results = Event::IssueReferences {
        item_id: "item".into(),
        merge_requests: true,
        query: "review".into(),
        references: vec![],
    };
    round_trip(&results);
    let mut json = serde_json::to_value(&results).unwrap();
    json["IssueReferences"]
        .as_object_mut()
        .unwrap()
        .remove("merge_requests");
    assert!(matches!(
        serde_json::from_value::<Event>(json).unwrap(),
        Event::IssueReferences {
            merge_requests: false,
            ..
        }
    ));
}
#[test]
fn image_requests_and_replies_from_older_peers_have_no_account_context() {
    let cmd = serde_json::from_str::<Command>(r#"{"WantPicture":{"url":"image"}}"#).unwrap();
    assert!(matches!(cmd, Command::WantPicture { item_id: None, .. }));
    let picture =
        serde_json::from_str::<Event>(r#"{"Picture":{"url":"image","downloaded":null}}"#).unwrap();
    assert!(matches!(picture, Event::Picture { item_id: None, .. }));
    let avatar =
        serde_json::from_str::<Event>(r#"{"Avatar":{"url":"avatar","bytes":"AA=="}}"#).unwrap();
    assert!(matches!(avatar, Event::Avatar { repo: None, .. }));
}

#[test]
fn comment_threads_test_threads_round_trips_and_defaults_for_older_peers() {
    let event = Event::CommentThreads {
        item_id: "item-1".into(),
        threads: Vec::new(),
        review_group_id: None,
        review_request_id: None,
        test_threads: std::collections::BTreeSet::from(["t-1".into(), "t-2".into()]),
    };
    round_trip(&event);

    let mut json = serde_json::to_value(&event).unwrap();
    json["CommentThreads"]
        .as_object_mut()
        .unwrap()
        .remove("test_threads");
    let old: Event = serde_json::from_value(json).unwrap();
    assert!(matches!(
        old,
        Event::CommentThreads { test_threads, .. } if test_threads.is_empty()
    ));

    let empty = Event::CommentThreads {
        item_id: "item-1".into(),
        threads: Vec::new(),
        review_group_id: None,
        review_request_id: None,
        test_threads: Default::default(),
    };
    let empty_json = serde_json::to_value(&empty).unwrap();
    assert!(
        empty_json["CommentThreads"]
            .as_object()
            .unwrap()
            .get("test_threads")
            .is_none(),
        "empty test_threads is omitted on the wire"
    );
}

#[test]
fn open_subject_sends_a_host_qualified_repository() {
    let command = Command::OpenSubject {
        repo: "ghe.example/Team/Tools".parse().unwrap(),
        kind: ItemKind::Issue,
        number: 12,
        navigation_id: 1,
    };
    let mut wire = serde_json::to_value(&command).unwrap();
    assert_eq!(wire["OpenSubject"]["repo"], "ghe.example/Team/Tools");
    let Command::OpenSubject { repo, .. } = round_trip(&command) else {
        panic!("expected OpenSubject");
    };
    assert_eq!(repo.host(), "ghe.example");
    wire["OpenSubject"]["repo"] = serde_json::json!("invalid");
    assert!(serde_json::from_value::<Command>(wire).is_err());
}

#[test]
fn label_commands_preserve_the_subject_and_replies_route_to_the_right_windows() {
    let repo: perch_core::RepoKey = "ghe.example/a/b".parse().unwrap();
    let key = perch_core::SubjectKey::new(repo.clone(), ItemKind::Issue, 7);
    round_trip(&Command::LabelChoices { key: key.clone() });
    round_trip(&Command::SetLabel {
        token: 8,
        item_id: "item".into(),
        key: key.clone(),
        name: "help wanted".into(),
        add: true,
    });
    let choices = Event::LabelChoices {
        repo: repo.clone(),
        labels: Some(Arc::new(vec![perch_core::LabelChoice {
            name: "help wanted".into(),
            color: "008672".into(),
            description: Some("Extra attention is needed".into()),
        }])),
    };
    assert!(round_trip(&choices).for_one_window());
    assert!(round_trip(&Event::LabelChangeSettled { token: 8 }).for_one_window());
    let updated = Event::LabelsUpdated {
        item_id: "item".into(),
        item: Arc::new(Item::new(&repo, "2026-10-01T10:00:00Z".parse().unwrap())),
        key,
        labels: Arc::new(vec![perch_core::Label {
            name: "help wanted".into(),
            color: "008672".into(),
        }]),
    };
    assert!(!round_trip(&updated).for_one_window());
}

#[test]
fn commands_cross_the_wire_whole() {
    for command in [
        Command::WorkspaceSymbols {
            navigation_id: 7,
            token: 15,
            query: "qui".into(),
        },
        Command::SearchOpenReferences {
            token: 16,
            repos: vec!["slatedb/slatedb".parse().unwrap()],
            kind: Some(ItemKind::PullRequest),
            query: "1147".into(),
        },
        Command::SearchOpenReferences {
            token: 17,
            repos: vec![
                "slatedb/slatedb".parse().unwrap(),
                "criccomini/perch".parse().unwrap(),
            ],
            kind: None,
            query: "durability".into(),
        },
        Command::SearchFiles {
            token: 14,
            navigation_id: 7,
            query: "Hello?".into(),
            options: perch_git::search::SearchOptions {
                regex: true,
                ..Default::default()
            },
        },
        Command::WindowOpened,
        Command::Resync,
        Command::OpenItem {
            id: "i".into(),
            navigation_id: 1 << 40 | 3,
        },
        Command::SetScope {
            item_id: "i".into(),
            scope: perch_git::Scope::Commit { sha: "abc".into() },
            navigation_id: 4,
            scope_id: 1 << 40 | 5,
        },
        Command::ArchiveItem {
            id: "i".into(),
            fence_id: 9,
        },
        Command::RenameItem {
            id: "i".into(),
            name: Some("mine".into()),
        },
        Command::RevokeGrants {
            repo: "a/b".parse().unwrap(),
        },
        Command::WantGitHubPreview {
            key: "subject:a/b#7".into(),
            target: perch_forge::preview::Target::Subject {
                repo: "a/b".parse().unwrap(),
                number: 7,
            },
        },
        Command::WantCodePreview {
            key: "k".into(),
            item_id: "i".into(),
            path: "src/lib.rs".into(),
            outside: None,
            line: Some(12),
            end_line: Some(15),
            base: false,
        },
    ] {
        round_trip(&command);
    }
    // Unit variants read as their names, the rest as one key.
    assert_eq!(
        serde_json::to_string(&Command::Resync).unwrap(),
        "\"Resync\""
    );
    assert!(serde_json::to_string(&Command::ArchiveItem {
        id: "i".into(),
        fence_id: 9
    })
    .unwrap()
    .starts_with("{\"ArchiveItem\":"));
}

fn pr_item() -> Item {
    let mut item = Item::new(&"a/b".parse().unwrap(), Timestamp::now());
    item.subject = Some(ItemSubject::PullRequest(pull_request(7)));
    item
}

#[test]
fn events_cross_the_wire_whole() {
    let mut item = pr_item();
    item.name = Some("named".into());
    let Event::Items(items) = round_trip(&Event::Items(vec![item.clone()])) else {
        panic!("not items");
    };
    assert_eq!(items[0].id, item.id);
    assert_eq!(items[0].name.as_deref(), Some("named"));

    let file = build_loaded_file(
        "src/lib.rs".into(),
        "fn a() {}\nfn b() {}\n".into(),
        "fn a() {}\n".into(),
        Some(perch_git::ChangeStatus::Modified),
        false,
        perch_git::Scope::Branch,
        "blob".into(),
    );
    let path = file.path.clone();
    let Event::FileLoaded { file: back, .. } = round_trip(&Event::FileLoaded {
        navigation_id: 1,
        scope_gen: 2,
        item_id: "i".into(),
        path: "src/lib.rs".into(),
        file: Arc::new(file),
    }) else {
        panic!("not a file");
    };
    assert_eq!(back.path, path);

    let result = round_trip(&Event::SearchResults {
        navigation_id: 7,
        token: 14,
        results: Ok(perch_git::search::SearchResults {
            files: vec![perch_git::search::SearchFile {
                path: "dir/file".into(),
                hits: vec![perch_git::search::SearchHit {
                    line: 3,
                    column: 4,
                    before: "hey ".into(),
                    matched: "Hello".into(),
                    after: "!".into(),
                }],
            }],
            truncated: false,
        }),
    });
    assert!(result.for_one_window());

    let symbol = perch_lsp::client::SymbolInfo {
        name: "quick".into(),
        kind: perch_lsp::lsp_types::SymbolKind::METHOD,
        container: Some("Worker".into()),
        start: perch_lsp::lsp_types::Position::new(2, 7),
    };
    let result = round_trip(&Event::LspWorkspaceSymbols {
        navigation_id: 7,
        token: 15,
        symbols: vec![perch_lsp::client::WorkspaceSymbol {
            path: path.clone(),
            symbol: symbol.clone(),
        }],
    });
    assert!(result.for_one_window());
    let open_refs = round_trip(&Event::OpenReferences {
        token: 16,
        references: vec![perch_core::ScopedReference {
            repo: "slatedb/slatedb".parse().unwrap(),
            reference: perch_core::IssueReference {
                number: 1147,
                title: "Support `DurabilityLevel::Remote`".into(),
                state: perch_core::SubjectState::IssueOpen,
            },
        }],
    });
    assert!(open_refs.for_one_window());
    round_trip(&Event::LspDocumentSymbols {
        path,
        outline: Arc::new(crate::review::model::Outline {
            lines: 42,
            blocks: vec![(2, 4)],
            symbols: vec![symbol],
        }),
    });

    let run = perch_core::RunRecord {
        id: "run".into(),
        model: "opus".into(),
        ..Default::default()
    };
    round_trip(&Event::AgentRunUpdated { run: Box::new(run) });

    // Reveals are keyed by (path, blob), which JSON cannot have as a key.
    let reveals: perch_cache::StoredReveals =
        [(("src/lib.rs".to_string(), "blob".to_string()), vec![(3, 9)])].into();
    let Event::ViewedReady {
        reveals: Some(back),
        viewed,
        ..
    } = round_trip(&Event::ViewedReady {
        item_id: "i".into(),
        viewed: Arc::new([("src/lib.rs".to_string(), "blob".to_string())].into()),
        reveals: Some(Arc::new(reveals.clone())),
    })
    else {
        panic!("not viewed, or no reveals");
    };
    assert_eq!(*back, reveals);
    assert_eq!(viewed.len(), 1);
    let Event::ViewedReady { reveals: None, .. } = round_trip(&Event::ViewedReady {
        item_id: "i".into(),
        viewed: Arc::default(),
        reveals: None,
    }) else {
        panic!("reveals from nowhere");
    };

    // Bytes go as base64, not as a list of numbers.
    let avatar = Event::Avatar {
        account: None,
        repo: None,
        is_app_avatar: false,
        url: "u".into(),
        bytes: Arc::from([0u8, 255, 7]),
    };
    let json = serde_json::to_string(&avatar).unwrap();
    assert!(json.contains("\"AP8H\""), "{json}");
    let Event::Avatar {
        bytes,
        is_app_avatar,
        ..
    } = round_trip(&avatar)
    else {
        panic!("not an avatar");
    };
    assert!(!is_app_avatar);
    assert_eq!(bytes.as_ref(), &[0, 255, 7]);
    let app_avatar = Event::Avatar {
        account: None,
        repo: None,
        is_app_avatar: true,
        url: "u".into(),
        bytes: Arc::from([1u8, 2]),
    };
    let Event::Avatar { is_app_avatar, .. } = round_trip(&app_avatar) else {
        panic!("not an app avatar");
    };
    assert!(is_app_avatar);
    let Event::Picture {
        downloaded: Some(crate::review::images::Downloaded(picture)),
        ..
    } = round_trip(&Event::Picture {
        item_id: None,
        url: "u".into(),
        downloaded: Some(crate::review::images::Downloaded(Arc::from(&b"png"[..]))),
    })
    else {
        panic!("not a picture");
    };
    assert_eq!(&*picture, b"png");

    let Event::GitHubPreview { key, answer } = round_trip(&Event::GitHubPreview {
        key: "subject:a/b#7".into(),
        answer: LinkPreviewAnswer::Found(Box::new(perch_forge::preview::Preview::Issue {
            repo: "a/b".parse().unwrap(),
            number: 7,
            title: "Fix bug".into(),
            state: perch_core::SubjectState::IssueOpen,
            author_login: "alice".into(),
            author_avatar_url: String::new(),
            created_at: None,
            closed_at: None,
            body_excerpt: "Details".into(),
            labels: Vec::new(),
            comments: 2,
        })),
    }) else {
        panic!("not a github preview");
    };
    assert_eq!(key, "subject:a/b#7");
    assert!(matches!(answer, LinkPreviewAnswer::Found(_)));

    let Event::CodePreview { key, answer } = round_trip(&Event::CodePreview {
        key: "k".into(),
        answer: CodePreviewAnswer::Found(CodePreview {
            path: "src/lib.rs".into(),
            outside: None,
            start_line: 10,
            focus_start: Some(12),
            focus_end: Some(12),
            lines: vec!["fn main() {}".into()],
            total_lines: 20,
            binary: false,
        }),
    }) else {
        panic!("not a code preview");
    };
    assert_eq!(key, "k");
    assert!(matches!(answer, CodePreviewAnswer::Found(_)));
}

#[test]
fn what_discovery_found_reaches_a_window_across_the_wire() {
    let mut config = Config::parse_text(
        r#"
        [agent.env]
        SECRET_AGENT_VAR = "hidden-agent-secret"
        [agent.env_commands]
        SECRET_CMD = ["echo", "hidden-cmd-secret"]
        [agent.codex.env]
        CODEX_SECRET = "hidden-codex-secret"
        [[repo]]
        root = "/srv/notes"
        "#,
    )
    .unwrap();
    config
        .agent
        .codex
        .efforts
        .insert("gpt".into(), vec!["low".into(), "high".into()]);
    config.repo[0].resolve(Some("me/notes".parse().unwrap()));
    let event = Event::AgentConfig(Box::new(config.agent.redacted_for_wire()));
    let wire_json = serde_json::to_string(&event).unwrap();
    for secret in [
        "hidden-agent-secret",
        "hidden-cmd-secret",
        "hidden-codex-secret",
    ] {
        assert!(
            !wire_json.contains(secret),
            "wire leaked {secret}: {wire_json}"
        );
    }
    let Event::AgentConfig(agent) = round_trip(&event) else {
        panic!("not agent config");
    };
    assert_eq!(agent.codex.efforts, config.agent.codex.efforts);
    assert!(agent.env.is_empty());
    assert!(agent.env_commands.is_empty());
    assert!(agent.codex.env.is_empty());
    let Event::Repos(repos) = round_trip(&Event::Repos(config.declared_repos())) else {
        panic!("not repos");
    };
    assert_eq!(repos[0].identity, "me/notes".parse().unwrap());
}

#[test]
fn mixed_case_repokey_survives_event_repos_wire_round_trip() {
    let declared = vec![
        perch_core::DeclaredRepo {
            identity: perch_core::RepoKey::new("GitLab.Example", "Team/Sub/App").unwrap(),
            name: "App".into(),
        },
        perch_core::DeclaredRepo {
            identity: perch_core::RepoKey::github("Acme/Widgets").unwrap(),
            name: "Widgets".into(),
        },
    ];
    let Event::Repos(decoded) = round_trip(&Event::Repos(declared.clone())) else {
        panic!("not repos");
    };
    assert_eq!(decoded, declared);
    assert_eq!(decoded[0].identity.as_str(), "gitlab.example/Team/Sub/App");
    assert_eq!(decoded[1].identity.as_str(), "github.com/Acme/Widgets");
}

#[test]
fn the_token_stays_with_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = r#"
        token = "ghp_secret"
        poll_interval_secs = 90
        [agent.env]
        AGENT_SECRET = "agent-secret-value"
        [forge.providers.lab]
        kind = "gitlab"
        host = "gitlab.example"
        [forge.providers.lab.auth]
        token = "glpat_provider_secret"
        token_env = ["LAB_TOKEN"]
        "#;
    std::fs::write(&path, text).unwrap();
    let lab_id = perch_core::ForgeId::new("lab").unwrap();
    let write = Command::WriteSettingsTracked {
        request_id: 42,
        changes: vec![perch_core::Setting::ForgeToken {
            id: lab_id.clone(),
            token: Some(perch_core::WriteOnlyToken::new("saved_wire_fixture")),
        }],
    };
    let payload = serde_json::to_vec(&write).unwrap();
    let Command::WriteSettingsTracked {
        request_id: 42,
        changes,
    } = serde_json::from_slice(&payload).unwrap()
    else {
        panic!("expected settings write")
    };
    perch_core::write_settings(&path, &changes, &[]).unwrap();
    // An older config file may still contain a legacy fallback as well.
    std::fs::write(&path, text).unwrap();
    let config = Config::read(&path).unwrap();
    assert_eq!(config.token.as_deref(), Some("ghp_secret"));
    let settings = Event::Settings(Box::new(SettingsFile::read(&path, text, &config, &[])));
    let json = serde_json::to_string(&settings).unwrap();
    for secret in [
        "ghp_secret",
        "agent-secret-value",
        "glpat_provider_secret",
        "saved_wire_fixture",
    ] {
        assert!(
            !json.contains(secret),
            "settings wire leaked {secret}: {json}"
        );
    }
    let Event::Settings(file) = serde_json::from_str(&json).unwrap() else {
        panic!("not settings");
    };
    let SettingsFile {
        config: Some(back), ..
    } = *file
    else {
        panic!("not settings");
    };
    assert!(back.forge.saved_token_accounts.contains(&lab_id));
    assert!(back.forge.config_token_accounts.contains(&lab_id));
    assert_eq!(back.poll_interval_secs, 90);
    let lab = &back.forge.providers["lab"];
    assert!(lab.connection.auth.token.is_none());
    assert_eq!(lab.connection.auth.token_env, ["LAB_TOKEN"]);

    // ForgeSnapshot carries routes and plain_http cleanly over the wire.
    let mut http_config = config.clone();
    http_config
        .forge
        .providers
        .get_mut("lab")
        .unwrap()
        .connection
        .api_url = Some("http://gitlab.example/api/v4".into());
    let providers = http_config.resolved_forges();
    let routes = perch_core::ForgeRoutes::new(&providers, &http_config);
    let summary = perch_forge::ForgeSummary {
        id: perch_core::ForgeId::new("lab").unwrap(),
        kind: perch_core::ForgeKind::GitLab,
        host: "gitlab.example".into(),
        web_base_path: None,
        plain_http: providers
            .iter()
            .find(|p| p.id.as_str() == "lab")
            .unwrap()
            .connection
            .uses_plain_http(),
        capabilities: perch_forge::ForgeCapabilities::ISSUES,
        experimental: false,
        auth_status: perch_forge::ForgeAuthStatus::Unconfigured,
        viewer_identity: None,
    };
    assert!(summary.plain_http);
    let Event::Forges(round_tripped_forges) = round_trip(&Event::Forges(
        perch_forge::ForgeSnapshot::new(vec![summary.clone()], Some(routes.clone())),
    )) else {
        panic!("not forges snapshot");
    };
    assert_eq!(round_tripped_forges.summaries, vec![summary]);
    assert_eq!(round_tripped_forges.routes, Some(routes));

    // A file that doesn't parse because of its token line is said by line
    // number and toml's message, which never quotes the line, so its
    // reason crosses the wire with no token in it.
    for line in [
        "token = ghp_unquoted",
        "token = \"ghp_unquoted\" trailing",
        "token = [\"ghp_unquoted\"]",
        "token = { value = \"ghp_unquoted\" }",
    ] {
        let error = Config::parse_text(&format!("poll_interval_secs = 90\n{line}\n")).unwrap_err();
        assert!(error.starts_with("line 2: "), "{error}");
        assert!(!error.contains("ghp_unquoted"), "{error}");
    }
}

type Heard = UnboundedReceiver<(WindowId, Event)>;

fn listener() -> (impl Fn(WindowId, Event) + Send + Sync + 'static, Heard) {
    let (tx, rx) = unbounded_channel();
    (
        move |window, event| {
            let _ = tx.send((window, event));
        },
        rx,
    )
}

fn notice(text: &str) -> Event {
    Event::Notice(text.into())
}

fn heard(rx: &mut Heard) -> Vec<(WindowId, String)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|(window, event)| match event {
            Event::Notice(text) => (window, text),
            other => (window, format!("{other:?}").chars().take(20).collect()),
        })
        .collect()
}

/// The engine window a command ran as, and the command.
fn ran(rx: &mut UnboundedReceiver<Inbound>) -> Vec<(WindowId, String)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|inbound| match inbound {
            Inbound::Command(window, command, _) => (window, format!("{command:?}")),
            Inbound::Shutdown => (NO_WINDOW, "Shutdown".into()),
        })
        .collect()
}

#[test]
fn two_connections_keep_their_own_windows() {
    let (tx, mut commands) = unbounded_channel();
    let hub = Arc::new(Hub::new(tx, Lifetime::Service, Fencing::default()));
    let engine = Engine {
        hub: hub.clone(),
        runtime: tokio::runtime::Runtime::new().unwrap().handle().clone(),
    };
    let (sink_a, mut a_heard) = listener();
    let (sink_b, mut b_heard) = listener();
    let a = engine.connect(sink_a);
    let b = engine.connect(sink_b);
    // Homes 1 and 2; both clients call their first window 1.
    a.send(1, Command::WindowOpened).unwrap();
    b.send(1, Command::WindowOpened).unwrap();
    // Only a window opens or closes a window.
    a.send(NO_WINDOW, Command::WindowOpened).unwrap();
    b.send(NO_WINDOW, Command::WindowClosed).unwrap();
    // A resync, from any window, is the connection's.
    a.send(1, Command::Resync).unwrap();
    b.send(NO_WINDOW, Command::Resync).unwrap();
    a.send(
        NO_WINDOW,
        Command::RefreshOpenItem {
            item_id: "i".into(),
        },
    )
    .unwrap();
    // A window that never opened sends nothing.
    a.send(
        7,
        Command::RefreshOpenItem {
            item_id: "i".into(),
        },
    )
    .unwrap();
    assert_eq!(
        ran(&mut commands),
        vec![
            (3, "WindowOpened".into()),
            (4, "WindowOpened".into()),
            (RESYNC | 1, "Resync".into()),
            (RESYNC | 2, "Resync".into()),
            (1, "RefreshOpenItem { item_id: \"i\" }".into()),
        ]
    );

    // A window's own answer goes to its owner, as the owner's window.
    hub.route(3, notice("a's"));
    hub.route(4, notice("b's"));
    // A home's goes to its connection alone.
    hub.route(2, notice("b's home"));
    // What every window shows goes to all, the sender's as its window,
    // from a home as from a window.
    hub.route(3, Event::Items(Vec::new()));
    hub.route(2, Event::Repos(Vec::new()));
    // A repository's grants show wherever its item is open, so a revoke
    // in one window is seen in the others.
    hub.route(
        3,
        Event::Grants {
            repo: "a/r".parse().unwrap(),
            grants: Vec::new(),
        },
    );
    hub.route(NO_WINDOW, notice("everyone"));
    // A resync's goes to its asker alone, whatever it is.
    hub.route(RESYNC | 2, Event::Notifications(Vec::new()));
    assert_eq!(
        heard(&mut a_heard),
        vec![
            (1, "a's".into()),
            (1, "Items([])".into()),
            (NO_WINDOW, "Repos([])".into()),
            (1, "Grants { repo: RepoK".into()),
            (NO_WINDOW, "everyone".into()),
        ]
    );
    assert_eq!(
        heard(&mut b_heard),
        vec![
            (1, "b's".into()),
            (NO_WINDOW, "b's home".into()),
            (NO_WINDOW, "Items([])".into()),
            (NO_WINDOW, "Repos([])".into()),
            (NO_WINDOW, "Grants { repo: RepoK".into()),
            (NO_WINDOW, "everyone".into()),
            (NO_WINDOW, "Notifications([])".into()),
        ]
    );

    // Going closes a's window in the engine; b and the engine go on.
    drop(a);
    assert_eq!(ran(&mut commands), vec![(3, "WindowClosed".into())]);
    assert_eq!(engine.connections(), 1);
    hub.route(3, notice("late"));
    // The tail of a's resync has nobody to go to, not everybody.
    hub.route(RESYNC | 1, Event::Items(Vec::new()));
    hub.route(NO_WINDOW, notice("still here"));
    assert_eq!(heard(&mut b_heard), vec![(NO_WINDOW, "still here".into())]);
    b.send(1, Command::WindowClosed).unwrap();
    b.send(
        1,
        Command::RefreshOpenItem {
            item_id: "i".into(),
        },
    )
    .unwrap();
    drop(b);
    // A service engine outlives its clients.
    assert_eq!(ran(&mut commands), vec![(4, "WindowClosed".into())]);
}

/// The view `window` has in the engine.
fn view(fencing: &Fencing, window: WindowId) -> View {
    fencing
        .views
        .lock()
        .unwrap()
        .iter()
        .find(|view| view.window == window)
        .cloned()
        .expect("no view")
}

#[test]
fn a_command_is_fenced_as_it_is_sent_not_when_the_loop_gets_to_it() {
    // Nothing reads the commands, as when the loop is busy with a poll.
    let (tx, mut commands) = unbounded_channel();
    let fencing = Fencing::default();
    let engine = Engine {
        hub: Arc::new(Hub::new(tx, Lifetime::Service, fencing.clone())),
        runtime: tokio::runtime::Runtime::new().unwrap().handle().clone(),
    };
    let (backend, _events) = Backend::in_process(&engine);
    let window = backend.open_window();
    let first = window.open_item("a");
    let second = window.open_item("b");
    let fences = view(&fencing, 2).navigation_requests;
    assert!(!fences.is_current(first));
    assert!(fences.is_current(second));

    // A scope change is begun, and an archive suspends what it showed, as
    // they are sent; the loop is handed what that gave.
    window.set_scope("b", perch_git::Scope::Branch);
    let fence = window.archive_item("b");
    let fenced: Vec<Fenced> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|inbound| match inbound {
            Inbound::Command(_, command, fenced)
                if matches!(
                    *command,
                    Command::SetScope { .. } | Command::ArchiveItem { .. }
                ) =>
            {
                Some(fenced)
            }
            _ => None,
        })
        .collect();
    assert!(fenced[0].scope_request.is_some());
    assert_eq!(
        fenced[1]
            .suspended_navigation
            .as_ref()
            .map(|suspended| suspended.fence_id),
        Some(fence)
    );
}

#[test]
fn attempts_are_the_engine_s_own_and_follow_every_one_heard_of() {
    let (tx, _commands) = unbounded_channel();
    let engine = Engine {
        hub: Arc::new(Hub::new(tx, Lifetime::Service, Fencing::default())),
        runtime: tokio::runtime::Runtime::new().unwrap().handle().clone(),
    };
    let (a, _a_events) = Backend::in_process(&engine);
    let (b, _b_events) = Backend::in_process(&engine);
    let a_attempts: Vec<u64> = (0..10).map(|_| a.next_attempt()).collect();
    let b_first = b.next_attempt();
    // Never the same as another client's.
    assert!(!a_attempts.contains(&b_first));
    // A window of b's that heard a's latest takes b's next after it.
    let latest = *a_attempts.last().unwrap();
    engine.hub.route(
        NO_WINDOW,
        Event::PullRequestMergeStarted {
            item_id: "i".into(),
            repo: "a/b".parse().unwrap(),
            number: 7,
            expected_head_sha: "sha".into(),
            attempt_id: latest,
        },
    );
    let b_next = b.next_attempt();
    assert!(b_next > latest && !a_attempts.contains(&b_next));
}

#[test]
fn the_app_s_engine_stops_with_its_last_connection() {
    let (tx, mut commands) = unbounded_channel();
    let engine = Engine {
        hub: Arc::new(Hub::new(tx, Lifetime::WhileConnected, Fencing::default())),
        runtime: tokio::runtime::Runtime::new().unwrap().handle().clone(),
    };
    let connection = engine.connect(|_, _| {});
    connection.send(1, Command::WindowOpened).unwrap();
    drop(connection);
    assert_eq!(
        ran(&mut commands),
        vec![
            (2, "WindowOpened".into()),
            (2, "WindowClosed".into()),
            (NO_WINDOW, "Shutdown".into()),
        ]
    );
}

/// An engine running its command loop on a test context, with no GitHub
/// and one item, a pull request. Lives as a host's would.
fn engine(dir: &Path) -> (Engine, String) {
    engine_with(dir, |_| {})
}

/// `engine`, with `prepare` run on its context before the loop starts.
fn engine_with(dir: &Path, prepare: impl FnOnce(&Ctx)) -> (Engine, String) {
    let (mut ctx, _untagged) = ctx(dir, &nowhere(), &[]);
    prepare(&ctx);
    let item = pr_item();
    ctx.with_cache(|cache| cache.insert_item(&item))
        .unwrap()
        .unwrap();
    let (tx, commands) = unbounded_channel();
    let fencing = Fencing {
        views: ctx.views.clone(),
        navigation: ctx.navigation_requests.clone(),
        scopes: ctx.scope_requests.clone(),
    };
    let hub = Arc::new(Hub::new(tx, Lifetime::Service, fencing));
    let router = hub.clone();
    ctx.events = EventSender::to_sink(move |window, event| router.route(window, event));
    tokio::spawn(command_loop(ctx, commands));
    (
        Engine {
            hub,
            runtime: tokio::runtime::Handle::current(),
        },
        item.id,
    )
}

/// Wait for the first event `pick` takes, skipping the rest: the loop's
/// own first poll, against a GitHub that is not there, says things too.
fn wait<T>(
    events: &std::sync::mpsc::Receiver<(WindowId, Event)>,
    mut pick: impl FnMut(WindowId, &Event) -> Option<T>,
) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let (window, event) = events.recv_timeout(left).expect("the event never came");
        if let Some(found) = pick(window, &event) {
            return found;
        }
    }
}

/// Nothing `pick` takes arrives for a while.
fn never<T>(
    events: &std::sync::mpsc::Receiver<(WindowId, Event)>,
    mut pick: impl FnMut(WindowId, &Event) -> Option<T>,
) {
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while let Ok((window, event)) =
        events.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    {
        assert!(pick(window, &event).is_none(), "{event:?} for {window}");
    }
}

fn is_gone_notice(window: WindowId, event: &Event) -> Option<WindowId> {
    matches!(event, Event::Notice(text) if text == "That item is gone").then_some(window)
}

fn is_standing(window: WindowId, event: &Event) -> Option<WindowId> {
    matches!(event, Event::WorkDefaults(_)).then_some(window)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_hears_its_own_and_keeps_going_when_another_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, item_id) = engine(dir.path());
    let (a, a_events) = Backend::in_process(&engine);
    let (b, b_events) = Backend::in_process(&engine);
    let a_window = a.open_window();
    let b_window = b.open_window();
    assert_eq!((a_window.window(), b_window.window()), (1, 1));

    // Each window's answer reaches its own client.
    a_window.rename_item("missing", None);
    assert_eq!(wait(&a_events, is_gone_notice), 1);
    never(&b_events, is_gone_notice);

    // A resync is the asker's alone.
    b.resync();
    assert_eq!(wait(&b_events, is_standing), NO_WINDOW);
    never(&a_events, is_standing);

    // A rename is news to both: its window's, and every other client's.
    a_window.rename_item(&item_id, Some("after".into()));
    let renamed = |window: WindowId, event: &Event| match event {
        Event::Items(items) if items[0].name.as_deref() == Some("after") => Some(window),
        _ => None,
    };
    assert_eq!(wait(&a_events, renamed), 1);
    assert_eq!(wait(&b_events, renamed), NO_WINDOW);

    // a goes; its window closes in the engine, which goes on for b.
    drop((a, a_window));
    drop(a_events);
    while engine.connections() > 1 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    b_window.rename_item("missing", None);
    assert_eq!(wait(&b_events, is_gone_notice), 1);
    b.resync();
    assert_eq!(wait(&b_events, is_standing), NO_WINDOW);
}

/// Revoke all, from Settings, takes back every grant the repository has
/// and sends what is left, which is none, once; another repository keeps
/// its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_all_takes_back_a_repository_s_grants_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = engine_with(dir.path(), |ctx| {
        ctx.with_cache(|cache| {
            for (id, repo, key) in [
                ("g1", "a/b", "commit"),
                ("g2", "a/b", "command:cargo test"),
                ("g3", "c/d", "commit"),
            ] {
                cache
                    .insert_grant(&perch_cache::WorkGrantRecord {
                        id: id.into(),
                        repo: repo.into(),
                        key: key.into(),
                        label: key.into(),
                        created_at: "2026-09-22T10:00:00Z".parse().unwrap(),
                    })
                    .unwrap();
            }
        });
    });
    let (client, events) = Backend::in_process(&engine);
    let window = client.open_window();
    let ab: perch_core::RepoKey = "A/B".parse().unwrap();
    let cd: perch_core::RepoKey = "c/d".parse().unwrap();
    window.revoke_grants(&ab);
    let left = wait(&events, |_, event| match event {
        Event::Grants { repo, grants } if repo == &ab => Some(grants.len()),
        _ => None,
    });
    assert_eq!(left, 0);
    never(&events, |_, event| {
        matches!(event, Event::Grants { .. }).then_some(())
    });
    window.list_grants(&cd);
    let kept = wait(&events, |_, event| match event {
        Event::Grants { repo, grants } if repo == &cd => Some(grants.len()),
        _ => None,
    });
    assert_eq!(kept, 1);
}

/// Read one line off the client's end.
async fn line<R: tokio::io::AsyncBufRead + Unpin>(read: &mut R) -> Option<String> {
    let mut line = String::new();
    (read.read_line(&mut line).await.unwrap() > 0).then_some(line)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_on_another_protocol_is_told_both_versions() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = engine(dir.path());
    let (near, far) = tokio::io::duplex(1 << 16);
    let served = tokio::spawn(wire::serve(engine.clone(), far));
    let (read, mut write) = tokio::io::split(near);
    let mut read = BufReader::new(read);
    let hello = Hello {
        protocol: PROTOCOL + 1,
        app_version: "99.0.0".into(),
        intent: wire::Intent::Connect,
    };
    let mut first = serde_json::to_vec(&hello).unwrap();
    first.push(b'\n');
    write.write_all(&first).await.unwrap();
    let answer: Answer = serde_json::from_str(&line(&mut read).await.unwrap()).unwrap();
    let Answer::Refused { reason, about } = answer else {
        panic!("let in: {answer:?}");
    };
    // The refusal says who the engine is, for an app that would replace it.
    assert_eq!(about.engine_version, VERSION);
    assert_eq!(about.protocol, PROTOCOL);
    assert_eq!(about.build, wire::build());
    for named in [
        "99.0.0".to_string(),
        VERSION.to_string(),
        format!("protocol {}", PROTOCOL + 1),
        format!("protocol {PROTOCOL}"),
        "Update the engine".to_string(),
    ] {
        assert!(reason.contains(&named), "{named} not in {reason}");
    }
    assert!(line(&mut read).await.is_none(), "the engine hung up");
    assert!(matches!(
        served.await.unwrap(),
        Err(wire::WireError::Refused(..))
    ));
    assert_eq!(engine.connections(), 0);

    // And `connect` says so.
    let (near, far) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(far);
        let _ = line(&mut BufReader::new(read)).await;
        let refused = serde_json::to_string(&Answer::Refused {
            reason: "no".into(),
            about: wire::About::default(),
        })
        .unwrap();
        write
            .write_all(format!("{refused}\n").as_bytes())
            .await
            .unwrap();
    });
    assert!(matches!(
        wire::connect(near).await,
        Err(wire::WireError::Refused(reason, _)) if reason == "no"
    ));
}

/// A client's end of `serve` on a pipe, let in.
async fn raw_client(
    engine: &Engine,
    limits: wire::Limits,
) -> (
    BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    tokio::io::WriteHalf<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<Result<(), wire::WireError>>,
) {
    let (near, far) = tokio::io::duplex(1 << 12);
    let served = tokio::spawn(wire::serve_with(engine.clone(), far, limits));
    let (read, mut write) = tokio::io::split(near);
    let mut read = BufReader::new(read);
    let hello = serde_json::to_string(&Hello::connect()).unwrap();
    write
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .unwrap();
    let answer: Answer = serde_json::from_str(&line(&mut read).await.unwrap()).unwrap();
    assert!(matches!(answer, Answer::Welcome(_)), "{answer:?}");
    (read, write, served)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_line_is_dropped_and_the_next_still_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = engine(dir.path());
    let (mut read, mut write, served) = raw_client(&engine, wire::Limits::default()).await;
    write
        .write_all(b"{\"window\":0,\"command\":\"NoSuchThing\"}\nnot json at all\n")
        .await
        .unwrap();
    let resync = serde_json::to_string(&wire::CommandLine {
        window: NO_WINDOW,
        command: Command::Resync,
    })
    .unwrap();
    write
        .write_all(format!("{resync}\n").as_bytes())
        .await
        .unwrap();
    // The resync is answered: the connection outlived the lines before it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let next = tokio::time::timeout_at(deadline, line(&mut read))
            .await
            .expect("the resync never came")
            .expect("the engine hung up");
        if next.contains("\"WorkDefaults\"") {
            break;
        }
    }
    assert_eq!(engine.connections(), 1);
    write.shutdown().await.unwrap();
    while line(&mut read).await.is_some() {}
    assert!(served.await.unwrap().is_ok());
    assert_eq!(engine.connections(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_stops_reading_is_hung_up_on_once_it_is_too_far_behind() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = engine(dir.path());
    let (other, other_events) = Backend::in_process(&engine);
    let limits = wire::Limits {
        backlog: 64 << 10,
        last_writes: Duration::from_millis(100),
        ..wire::Limits::default()
    };
    // Never read again: the pipe fills, and then the backlog.
    let (_read, _write, served) = raw_client(&engine, limits).await;
    let big = "x".repeat(4 << 10);
    for _ in 0..64 {
        engine.hub.route(NO_WINDOW, Event::Notice(big.clone()));
    }
    let ended = tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .expect("the engine kept waiting on the client")
        .unwrap();
    assert!(matches!(ended, Err(wire::WireError::Behind)), "{ended:?}");
    assert_eq!(engine.connections(), 1);

    // The engine and its other client go on.
    other.open_window().rename_item("missing", None);
    assert_eq!(wait(&other_events, is_gone_notice), 1);
}

/// An engine with no command loop: enough for what the wire itself does.
fn bare_engine() -> (Engine, UnboundedReceiver<Inbound>) {
    let (tx, commands) = unbounded_channel();
    let engine = Engine {
        hub: Arc::new(Hub::new(tx, Lifetime::Service, Fencing::default())),
        runtime: tokio::runtime::Handle::current(),
    };
    (engine, commands)
}

#[tokio::test]
async fn a_client_is_kept_while_it_keeps_alive_and_hung_up_on_once_silent() {
    let (engine, _commands) = bare_engine();
    let limits = wire::Limits {
        idle: Duration::from_millis(400),
        ..wire::Limits::default()
    };
    let (_read, mut write, served) = raw_client(&engine, limits).await;
    // Keepalives alone hold the connection, for far longer than the wait.
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        write.write_all(b"\n").await.unwrap();
    }
    assert!(!served.is_finished());
    assert_eq!(engine.connections(), 1);

    // Then nothing: asleep, or the network gone with the stream still
    // open. The engine stops waiting, and the client's windows close.
    let silent_from = tokio::time::Instant::now();
    let ended = tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .expect("the engine kept a silent client")
        .unwrap();
    assert!(matches!(ended, Err(wire::WireError::Silent)), "{ended:?}");
    assert!(silent_from.elapsed() >= Duration::from_millis(300));
    assert_eq!(engine.connections(), 0);
}

#[tokio::test]
async fn a_client_that_never_says_hello_is_hung_up_on() {
    let (engine, _commands) = bare_engine();
    let limits = wire::Limits {
        idle: Duration::from_millis(300),
        ..wire::Limits::default()
    };
    let (_near, far) = tokio::io::duplex(1 << 12);
    let ended = tokio::time::timeout(
        Duration::from_secs(10),
        wire::serve_with(engine.clone(), far, limits),
    )
    .await
    .expect("the engine waited on the hello for ever");
    assert!(matches!(ended, Err(wire::WireError::Silent)), "{ended:?}");
    assert_eq!(engine.connections(), 0);
}

#[tokio::test]
async fn a_quiet_client_says_it_is_there_every_little_while() {
    let (near, far) = tokio::io::duplex(1 << 16);
    let (read, mut write) = tokio::io::split(far);
    let mut read = BufReader::new(read);
    let engine_side = async {
        let hello = line(&mut read).await.unwrap();
        assert!(hello.contains("\"protocol\""), "{hello}");
        let welcome = serde_json::to_string(&Answer::Welcome(wire::Welcome {
            protocol: PROTOCOL,
            engine_version: VERSION.into(),
            connection: 1,
            host: "halo".into(),
            home: "/home/chris".into(),
            data_root: "/home/chris/.perch".into(),
            clients: 0,
            runs: 0,
            build: VERSION.into(),
        }))
        .unwrap();
        write
            .write_all(format!("{welcome}\n").as_bytes())
            .await
            .unwrap();
    };
    let (shaken, ()) = tokio::join!(wire::handshake(near), engine_side);
    let (welcome, mut session) = shaken.unwrap();
    session.keepalive = Duration::from_millis(50);
    let (commands, outgoing) = unbounded_channel();
    let (backend, navigations) = Backend::over_wire(commands, welcome.connection);
    let (events, _received) = std::sync::mpsc::channel();
    let _ending = session.carry(outgoing, navigations, events);
    let since = tokio::time::Instant::now();
    for _ in 0..3 {
        assert_eq!(line(&mut read).await.as_deref(), Some("\n"));
    }
    assert!(since.elapsed() >= Duration::from_millis(150));
    // A command is said in its place, and the keepalives go on after it.
    backend.resync();
    assert!(line(&mut read).await.unwrap().contains("Resync"));
    assert_eq!(line(&mut read).await.as_deref(), Some("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_commands_go_through_the_json_wire() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, item_id) = engine(dir.path());
    let (near, far) = tokio::io::duplex(1 << 16);
    tokio::spawn(wire::serve(engine.clone(), far));
    let (backend, events, welcome) = wire::connect(near).await.unwrap();
    assert_eq!(welcome.protocol, PROTOCOL);
    assert_eq!(welcome.engine_version, VERSION);

    backend.resync();
    let items = wait(&events, |window, event| match event {
        Event::Items(items) if window == NO_WINDOW => Some(items.clone()),
        _ => None,
    });
    assert_eq!(items[0].id, item_id);

    let window = backend.open_window();
    window.rename_item(&item_id, Some("over the wire".into()));
    let named = wait(&events, |window, event| match event {
        Event::Items(items) if items[0].name.as_deref() == Some("over the wire") => Some(window),
        _ => None,
    });
    assert_eq!(named, 1);
    window.rename_item("missing", None);
    assert_eq!(wait(&events, is_gone_notice), 1);

    // Hanging up closes the client's window and leaves the engine running.
    drop((backend, window));
    while engine.connections() > 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resync_gives_a_late_client_what_one_there_all_along_has() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = engine_with(dir.path(), |ctx| {
        // A look at who acted last happened before the client came.
        ctx.participants.lock().unwrap().insert(
            ("a/b".parse().unwrap(), ItemKind::Issue, 7),
            vec![perch_core::Participant {
                login: "octocat".into(),
                avatar_url: String::new(),
            }],
        );
        ctx.with_cache(|cache| cache.set_meta("drawer.width", "300"))
            .unwrap()
            .unwrap();
    });
    let (backend, events) = Backend::in_process(&engine);
    backend.resync();
    let mut meta = std::collections::BTreeMap::new();
    let mut whole_runs = None;
    let participants = wait(&events, |_, event| {
        match event {
            Event::Meta { key, value } => {
                meta.insert(key.clone(), value.clone());
            }
            Event::AgentRuns { whole, .. } => whole_runs = Some(*whole),
            Event::Participants(found) => return Some(found.clone()),
            _ => {}
        }
        None
    });
    assert_eq!(
        participants[0].0,
        ("a/b".parse().unwrap(), ItemKind::Issue, 7)
    );
    // The runs replace what the client has, and every kept setting is
    // said, one never kept as none, so a reconnecting client's goes back.
    assert_eq!(whole_runs, Some(true));
    assert_eq!(meta.len(), UI_META_KEYS.len());
    assert_eq!(meta["drawer.width"].as_deref(), Some("300"));
    assert_eq!(meta["review.layout"], None);
}

#[test]
fn a_rescope_says_which_scope_pick_the_engine_had_heard_of() {
    let (tx, _commands) = unbounded_channel();
    let fencing = Fencing::default();
    let engine = Engine {
        hub: Arc::new(Hub::new(tx, Lifetime::Service, fencing.clone())),
        runtime: tokio::runtime::Runtime::new().unwrap().handle().clone(),
    };
    let (backend, _events) = Backend::in_process(&engine);
    let window = backend.open_window();
    window.open_item("a");
    let scopes = view(&fencing, 2).scope_requests;
    assert_eq!(scopes.heard(), 0);
    window.set_scope("a", perch_git::Scope::Branch);
    let picked = scopes.heard();
    assert!(picked > 0);
    // A look at the checkout carries the latest pick, and moves nothing.
    window.refresh_scope("a");
    assert_eq!(scopes.heard(), picked);
    window.set_scope("a", perch_git::Scope::Uncommitted);
    assert!(scopes.heard() > picked);
}

#[test]
fn loaded_file_travels_as_raw_inputs_and_rebuilds_whole() {
    let cases = [
        build_loaded_file(
            "src/lib.rs".into(),
            "fn a() {}\nfn b() {}\n\n".into(),
            "fn a() {}\nfn old() {}\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            "blob-mod".into(),
        ),
        build_loaded_file(
            "src/new.rs".into(),
            "pub const X: usize = 1;\n".into(),
            String::new(),
            Some(perch_git::ChangeStatus::Added),
            false,
            perch_git::Scope::Branch,
            "blob-add".into(),
        ),
        build_loaded_file(
            "src/gone.rs".into(),
            String::new(),
            "fn gone() {}\n".into(),
            Some(perch_git::ChangeStatus::Deleted),
            false,
            perch_git::Scope::Branch,
            String::new(),
        ),
        build_loaded_file(
            "src/plain.rs".into(),
            "fn plain() {}\n\n".into(),
            String::new(),
            None,
            false,
            perch_git::Scope::Branch,
            String::new(),
        ),
        build_loaded_file(
            "assets/logo.png".into(),
            String::new(),
            String::new(),
            Some(perch_git::ChangeStatus::Modified),
            true,
            perch_git::Scope::Branch,
            "blob-bin".into(),
        ),
        crate::review::model::LoadedFile::truncated(
            "/outside/big.rs".into(),
            "This file is too large to show.",
            None,
            perch_git::Scope::Branch,
            String::new(),
        ),
        build_loaded_file(
            "diagram.svg".into(),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"5\"/></svg>".into(),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            "blob-svg".into(),
        ),
    ];

    for original in cases {
        let json = serde_json::to_value(&original).unwrap();
        let object = json.as_object().expect("LoadedFile serializes as object");
        for derived in [
            "buffer",
            "base_buffer",
            "head_spans",
            "base_spans",
            "alignment",
            "base_to_display",
            "display_to_base",
            "picture",
            "language",
            "origin",
        ] {
            assert!(
                !object.contains_key(derived),
                "derived field {derived} should not cross the wire for {}",
                original.path
            );
        }

        let back: crate::review::model::LoadedFile = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), json);
        assert_eq!(back.path, original.path);
        assert_eq!(back.origin, original.origin);
        assert_eq!(back.language, original.language);
        assert_eq!(back.status, original.status);
        assert_eq!(back.truncated, original.truncated);
        assert_eq!(back.scope, original.scope);
        assert_eq!(back.blob, original.blob);
        assert_eq!(back.buffer.text, original.buffer.text);
        assert_eq!(
            back.buffer.iter_rows().collect::<Vec<_>>(),
            original.buffer.iter_rows().collect::<Vec<_>>()
        );
        assert_eq!(back.buffer.change_starts, original.buffer.change_starts);
        assert_eq!(back.base_text, original.base_text);
        assert_eq!(
            back.base_buffer
                .as_ref()
                .map(|b| (&b.text, b.iter_rows().collect::<Vec<_>>())),
            original
                .base_buffer
                .as_ref()
                .map(|b| (&b.text, b.iter_rows().collect::<Vec<_>>()))
        );
        assert_eq!(back.alignment, original.alignment);
        assert_eq!(back.base_to_display, original.base_to_display);
        assert_eq!(back.display_to_base, original.display_to_base);
        assert_eq!(back.head_spans.len(), original.head_spans.len());
        for i in 0..original.head_spans.len() {
            assert_eq!(back.head_spans.line(i), original.head_spans.line(i));
        }
        assert_eq!(back.base_spans.len(), original.base_spans.len());
        for i in 0..original.base_spans.len() {
            assert_eq!(back.base_spans.line(i), original.base_spans.line(i));
        }
        assert_eq!(back.picture.is_some(), original.picture.is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_notification_poll_does_not_block_open_reference() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Accept the poll's connection and hold it silent so refresh() stalls.
    let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut accepted_tx = Some(accepted_tx);
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            if let Some(tx) = accepted_tx.take() {
                let _ = tx.send(());
            }
            held.push(stream);
        }
    });

    let (mut ctx, _untagged) = ctx(dir.path(), &format!("http://{addr}"), &[]);
    let (tx, commands) = unbounded_channel();
    let fencing = Fencing {
        views: ctx.views.clone(),
        navigation: ctx.navigation_requests.clone(),
        scopes: ctx.scope_requests.clone(),
    };
    let hub = Arc::new(Hub::new(tx, Lifetime::Service, fencing));
    let router = hub.clone();
    ctx.events = EventSender::to_sink(move |window, event| router.route(window, event));
    tokio::spawn(command_loop(ctx, commands));
    let engine = Engine {
        hub,
        runtime: tokio::runtime::Handle::current(),
    };

    // Wait until the initial Refresh poll is actively blocked on the silent server.
    tokio::time::timeout(Duration::from_secs(5), accepted_rx)
        .await
        .expect("initial notification poll should connect")
        .unwrap();

    let (events_tx, events_rx) = std::sync::mpsc::channel();
    let conn = engine.connect(move |w, e| {
        let _ = events_tx.send((w, e));
    });
    conn.send(1, Command::WindowOpened).unwrap();
    conn.send(
        1,
        Command::OpenReference {
            repo: "slatedb/slatedb".parse().unwrap(),
            number: 2293,
            kind: Some(perch_core::ItemKind::PullRequest),
            navigation_id: 77,
        },
    )
    .unwrap();

    // OpenReferenceResolved must arrive immediately despite the stalled poll.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let (window, event) = events_rx
            .recv_timeout(left)
            .expect("OpenReferenceResolved was blocked by the stalled notification poll");
        if matches!(
            event,
            Event::OpenReferenceResolved {
                navigation_id: 77,
                kind: perch_core::ItemKind::PullRequest,
                ..
            }
        ) {
            assert_eq!(window, 1);
            break;
        }
    }

    engine.shutdown();
    server.abort();
}

#[tokio::test]
async fn a_stopping_engine_declines_new_connections_and_answers_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _item_id) = engine(dir.path());

    // Ask the engine to stop for another build: it answers Stopping and wakes
    // stop_asked().
    let (client, server) = tokio::io::duplex(1 << 16);
    let served = tokio::spawn(wire::serve(engine.clone(), server));
    let answer = wire::ask_to_stop(client, false, Some("other-build".into()))
        .await
        .unwrap();
    assert!(matches!(answer, wire::Answer::Stopping(_)), "{answer:?}");
    served.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(1), engine.stop_asked())
        .await
        .expect("stop_asked should be notified");

    // Once stopping, a Connect handshake accepted before shutdown finishes is
    // closed instead of welcomed.
    let (client, server) = tokio::io::duplex(1 << 16);
    let served = tokio::spawn(wire::serve(engine.clone(), server));
    assert!(matches!(
        wire::connect(client).await,
        Err(wire::WireError::Closed)
    ));
    assert!(matches!(
        served.await.unwrap(),
        Err(wire::WireError::Closed)
    ));

    // Another Stop hello — even for the engine's own build or with if_idle —
    // hears Stopping rather than Staying or Busy.
    let (client, server) = tokio::io::duplex(1 << 16);
    let served = tokio::spawn(wire::serve(engine.clone(), server));
    let answer = wire::ask_to_stop(client, true, Some(wire::build().to_string()))
        .await
        .unwrap();
    assert!(matches!(answer, wire::Answer::Stopping(_)), "{answer:?}");
    served.await.unwrap().unwrap();

    engine.shutdown();
}

#[tokio::test]
async fn code_preview_reads_worktree_lines_rejects_traversal_and_flags_binary() {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("wt");
    std::fs::create_dir_all(wt.join("src")).unwrap();
    let content = (1..=20)
        .map(|n| format!("pub fn f_{n}() {{}}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(wt.join("src/mem_table.rs"), &content).unwrap();
    std::fs::write(wt.join("src/bin.dat"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

    let slot = Arc::new(std::sync::Mutex::new(Some(ReviewContext {
        checkout: perch_git::Checkout {
            worktree: wt.clone(),
            bare: dir.path().join("bare"),
            branch: "main".into(),
            head_sha: "HEAD".into(),
            stale: None,
            merge_base: "HEAD".into(),
        },
        checkout_state: CheckoutState::Ready,
        files: Arc::new(Vec::new()),
        scope: perch_git::Scope::Branch,
        since: None,
        scope_gen: 1,
        navigation_id: 1,
        item_id: "item-1".into(),
        pull_request: None,
        body: None,
        issue: None,
        review_snapshot_id: None,
        review_group_id: None,
        review_request_id: None,
    })));
    let preparer = Arc::new(Preparer::new(Store::new(dir.path().join("store")), None));
    let servers: Servers = Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));

    // Valid file with target line returns windowed snippet.
    let answer = load_code_preview(
        preparer.clone(),
        slot.clone(),
        servers.clone(),
        "item-1",
        "src/mem_table.rs",
        None,
        Some(10),
        None,
        false,
    )
    .await;
    match answer {
        CodePreviewAnswer::Found(preview) => {
            assert_eq!(preview.path, "src/mem_table.rs");
            assert_eq!(preview.start_line, 8);
            assert_eq!(preview.focus_start, Some(10));
            assert_eq!(preview.focus_end, Some(10));
            assert_eq!(preview.total_lines, 20);
            assert!(!preview.binary);
            assert_eq!(preview.lines[2], "pub fn f_10() {}");
        }
        other => panic!("expected Found, got {other:?}"),
    }

    // Path traversal is refused.
    let traversal = load_code_preview(
        preparer.clone(),
        slot.clone(),
        servers.clone(),
        "item-1",
        "../secret.txt",
        None,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(traversal, CodePreviewAnswer::Unavailable);

    // Binary files are flagged without returning garbage text.
    let binary = load_code_preview(
        preparer,
        slot,
        servers,
        "item-1",
        "src/bin.dat",
        None,
        None,
        None,
        false,
    )
    .await;
    match binary {
        CodePreviewAnswer::Found(preview) => {
            assert!(preview.binary);
            assert!(preview.lines.is_empty());
        }
        other => panic!("expected binary Found, got {other:?}"),
    }
}

#[test]
fn memory_compact_type_sizes() {
    let event_sz = std::mem::size_of::<Event>();
    let msg_sz = std::mem::size_of::<perch_core::CommentMessage>();
    let run_sz = std::mem::size_of::<perch_core::RunRecord>();
    let span_sz = std::mem::size_of::<perch_syntax::Span>();
    let item_sz = std::mem::size_of::<perch_core::Item>();
    eprintln!(
        "SIZES: Event={event_sz} CommentMessage={msg_sz} RunRecord={run_sz} Span={span_sz} Item={item_sz}"
    );
    assert_eq!(span_sz, 12, "perch_syntax::Span must stay 12 bytes");
    assert!(msg_sz <= 320, "CommentMessage grew unexpectedly: {msg_sz}");
    assert!(event_sz <= 320, "Event grew unexpectedly: {event_sz}");
}

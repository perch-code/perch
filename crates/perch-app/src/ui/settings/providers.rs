//! Editor for explicit source forge accounts.
use std::cell::OnceCell;
use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{RwSignal, SignalGet, SignalUpdate};
use floem::views::{dyn_container, Decorators, Empty, Label, Stack};
use perch_core::config_edit::{
    provider_field_type, FieldType, ProviderEdit, ProviderFields, ProviderScope, ProviderValue,
};
use perch_core::{ForgeKind, RepoKey, Setting};

mod form;
use form::form;
use serde_json::Value;

use super::{controls, Group, Page, Row};
use crate::theme;

// Key, label, placeholder. Commands use shell-style quoting solely to split
// argv; the backend executes the program directly.
type Field = (&'static str, &'static str, &'static str);

const FORGE: &[Field] = &[
    ("kind", "Forge", ""),
    ("host", "Host", ""),
    (
        "auth.basic_username",
        "Atlassian account email",
        "you@example.com",
    ),
    ("auth.token_env", "Token environment variables", ""),
    ("auth.token_command", "Token command", ""),
];
const FORGE_ROUTING: &[Field] = &[
    ("owners", "Owners or groups", "team, other-team"),
    ("default", "Default account for this host", ""),
];
const FORGE_ADVANCED: &[Field] = &[
    ("api_url", "REST API URL", "Use the forge default"),
    ("graphql_url", "GraphQL URL", "Use the forge default"),
    ("web_base_path", "Web base path", "/"),
    ("plain_http", "Use HTTP for web and default API URLs", ""),
    ("git_protocol", "Git protocol", ""),
    ("ssh_user", "SSH user", "git"),
    ("ssh_port", "SSH port", "22"),
];
const TRANSPORT: &[Field] = &[
    ("access.header_name", "Access header", "X-Gateway-Access"),
    (
        "access.header_command",
        "Header value command",
        "company-auth access-token",
    ),
    (
        "access.headers_json_command",
        "JSON headers command",
        "company-auth headers --json",
    ),
    ("access.ttl_secs", "Access header cache (seconds)", "300"),
    (
        "access.remediation",
        "Access sign-in instructions",
        "How to renew the access session",
    ),
    ("tls.ca_cert", "Trusted CA bundle", "/path/to/ca.pem"),
    (
        "tls.client_cert",
        "TLS client certificate",
        "/path/to/client.pem",
    ),
    (
        "tls.client_key",
        "TLS client key file",
        "/path/to/client-key.pem",
    ),
    ("connect_timeout_secs", "Connection timeout (seconds)", "10"),
    (
        "request_timeout_secs",
        "Request timeout (seconds)",
        "Use the default",
    ),
];

fn configured(page: &Page, id: &str) -> Option<Value> {
    if let Some(entry) = page.state.settings_file.with(|file| {
        file.as_ref()?
            .editable_providers
            .get(&ProviderScope::Forge)
            .map(|entries| entries.get(id).cloned())
    }) {
        return entry;
    }
    page.with_config(|config| {
        serde_json::to_value(config.forge.providers.get(&id.to_ascii_lowercase())?).ok()
    })
}

fn provider_ids(page: &Page) -> Vec<String> {
    if let Some(ids) = page.state.settings_file.with(|file| {
        file.as_ref()?
            .editable_providers
            .get(&ProviderScope::Forge)
            .map(|entries| entries.keys().cloned().collect())
    }) {
        return ids;
    }
    page.with_config(|cfg| cfg.forge.providers.keys().cloned().collect())
}

pub(super) fn forge_group(page: &Page) -> Group {
    let ids = provider_ids(page);
    let mut rows: Vec<_> = ids
        .iter()
        .map(|id| provider_row(page, Some(id.clone()), None))
        .collect();
    for forge in page.state.forges.get() {
        if !ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(forge.id.as_str()))
        {
            let id = forge.id.to_string();
            rows.push(provider_row(page, Some(id), Some(forge.kind)));
        }
    }
    if let Some(hosts) = page
        .state
        .settings_file
        .with(|file| file.as_ref().map(|f| f.detected_cli_hosts.clone()))
    {
        for found in hosts {
            let page = page.clone();
            let host = found.host;
            let kind = found.kind;
            let settings = page.state.settings_file;
            let observed_host = host.clone();
            let slug = format!("forge-detected-{}-{host}", kind.as_str());
            rows.push(Row::new(
                slug.clone(),
                host.clone(),
                move || {
                    settings.with(|file| {
                        file.as_ref()
                            .and_then(|file| {
                                file.detected_cli_hosts
                                    .iter()
                                    .find(|entry| entry.kind == kind && entry.host == observed_host)
                            })
                            .map(|entry| {
                                let user = entry
                                    .user
                                    .as_deref()
                                    .map(|name| format!(" as {name}"))
                                    .unwrap_or_default();
                                format!("{} · Found in {}{user}", kind.display_name(), entry.cli)
                            })
                            .unwrap_or_default()
                    })
                },
                move || {
                    let enabled = page.clone();
                    let page = page.clone();
                    let host = host.clone();
                    controls::button(
                        "Connect",
                        format!("settings-{slug}-connect"),
                        move || enabled.writable(),
                        move || {
                            page.write(Setting::Provider {
                                scope: ProviderScope::Forge,
                                id: suggested_id(&host, &provider_ids(&page)),
                                edit: ProviderEdit::Add(ProviderFields::from([
                                    (
                                        "kind".into(),
                                        Some(ProviderValue::Text(kind.as_str().into())),
                                    ),
                                    ("host".into(), Some(ProviderValue::Text(host.clone()))),
                                ])),
                            });
                        },
                    )
                    .into_any()
                },
            ));
        }
    }
    rows.push(provider_row(page, None, None));
    Group::new("Source forges", rows)
}

fn forge_status(page: &Page, id: &str, implicit: bool) -> String {
    page.state.forges.with(|forges| {
        forges
            .iter()
            .find(|forge| forge.id.as_str().eq_ignore_ascii_case(id))
            .map(|forge| {
                use perch_forge::ForgeAuthStatus::*;
                let status = match &forge.auth_status {
                    Connected {
                        viewer: Some(viewer),
                    } => format!("Connected as {viewer}"),
                    Connected { viewer: None } => "Connected".into(),
                    Unconfigured => forge.kind.cli_auth().filter(|cli| {
                        page.with_config(|config| config.forge.cli_sign_in_accounts.contains(&forge.id))
                            // Older engines report implicit accounts without CLI sign-in metadata.
                            || (implicit && (forge.host == cli.public_host || id == "github-enterprise"))
                    }).map_or_else(|| "No credentials".into(), |cli| {
                        let command = cli.token_command[0];
                        if forge.host == cli.public_host {
                            format!("Not signed in · Run {command} auth login")
                        } else {
                            format!("Not signed in · Run {command} auth login --hostname {}", forge.host)
                        }
                    }),
                    Unauthorized => "Credentials rejected".into(),
                    AccessExpired { remediation } => format!("Access expired. {remediation}"),
                    Error { message } => message.clone(),
                };
                format!("{} · {} · {status}", forge.host, forge.kind.display_name())
            })
            .unwrap_or_default()
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Closed,
    Edit,
    Remove,
}

fn provider_row(page: &Page, id: Option<String>, implicit: Option<ForgeKind>) -> Row {
    let slug = match &id {
        Some(id) if implicit.is_some() => format!("forge-implicit-{id}"),
        Some(id) => format!("forge-provider-entry-{id}"),
        None => "forge-provider-add".to_owned(),
    };
    let title = id.clone().unwrap_or_else(|| "Add a forge account".into());
    let mode = Rc::new(OnceCell::new());
    let mode = move || *mode.get_or_init(|| RwSignal::new(Mode::Closed));
    let description = {
        let id = id.clone();
        let page = page.clone();
        move || {
            id.as_ref()
                .map(|id| {
                    let status = forge_status(&page, id, implicit.is_some());
                    if status.is_empty() {
                        configured(&page, id)
                            .and_then(|entry| entry.get("host")?.as_str().map(str::to_owned))
                            .unwrap_or_default()
                    } else {
                        status
                    }
                })
                .unwrap_or_default()
        }
    };
    let control = {
        let page = page.clone();
        let id = id.clone();
        let mode = mode.clone();
        let slug = slug.clone();
        move || {
            let mode = mode();
            if let Some(kind) = implicit {
                let name = id.clone().unwrap_or_default();
                if kind.cli_auth().is_none() || name != kind.as_str() {
                    return Empty::new().into_any();
                }
                let state = page.state;
                let enabled = page.clone();
                return controls::button(
                    "Use token…",
                    format!("settings-{slug}-token"),
                    move || enabled.writable(),
                    move || mode.set(Mode::Edit),
                )
                .style(move |s| {
                    s.apply_if(
                        !state.forges.with(|forges| {
                            forges.iter().any(|forge| {
                                forge.id.as_str() == name
                                    && matches!(
                                        forge.auth_status,
                                        perch_forge::ForgeAuthStatus::Unconfigured
                                    )
                            })
                        }),
                        |s| s.hide(),
                    )
                })
                .into_any();
            }
            let enabled = page.clone();
            let edit = controls::button(
                if id.is_some() { "Edit" } else { "Add…" },
                format!("settings-{slug}-edit"),
                move || enabled.writable(),
                move || mode.set(Mode::Edit),
            )
            .into_any();
            let mut buttons = vec![edit];
            if id.is_some() {
                let enabled = page.clone();
                buttons.push(
                    controls::button(
                        "Remove…",
                        format!("settings-{slug}-remove"),
                        move || enabled.writable(),
                        move || mode.set(Mode::Remove),
                    )
                    .into_any(),
                );
            }
            Stack::horizontal_from_iter(buttons)
                .style(|s| s.gap(6.0))
                .into_any()
        }
    };
    let page = page.clone();
    Row::new(slug.clone(), title, description, control)
        .keywords(&[
            "provider",
            "account",
            "gateway",
            "GitLab",
            "Bitbucket",
            "GitHub",
            "token",
            "TLS",
        ])
        .preview(move || {
            let mode = mode();
            let page = page.clone();
            let id = id.clone();
            let slug = slug.clone();
            dyn_container(
                move || mode.get(),
                move |show| match show {
                    Mode::Closed => Empty::new().style(|s| s.hide()).into_any(),
                    Mode::Edit => form(&page, id.as_deref(), implicit, &slug, mode),
                    Mode::Remove => {
                        let Some(id) = id.clone() else {
                            return Empty::new().into_any();
                        };
                        let page = page.clone();
                        crate::ui::widgets::confirmation(
                            "settings-remove-provider",
                            format!("Remove {id}?"),
                            "Its configuration and saved token will be removed from the engine."
                                .into(),
                            "Remove",
                            move || {
                                if page.writable() {
                                    page.write(Setting::Provider {
                                        scope: ProviderScope::Forge,
                                        id: id.clone(),
                                        edit: ProviderEdit::Remove,
                                    });
                                }
                            },
                            move || mode.set(Mode::Closed),
                        )
                        .into_any()
                    }
                },
            )
            .into_any()
        })
}

fn command_field(key: &str) -> bool {
    key.ends_with("_command")
}

fn field_text(value: Option<&Value>, key: &str) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(a)) => {
            let words = a.iter().filter_map(Value::as_str);
            if command_field(key) {
                shlex::try_join(words).unwrap_or_default()
            } else {
                words.collect::<Vec<_>>().join(", ")
            }
        }
        _ => String::new(),
    }
}

fn field_value(field: Field, text: &str) -> Result<Option<ProviderValue>, String> {
    let (key, label, _) = field;
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let value =
        match provider_field_type(ProviderScope::Forge, key).expect("known provider form field") {
            FieldType::Text => ProviderValue::Text(text.into()),
            FieldType::Number => ProviderValue::Number(
                text.parse()
                    .map_err(|_| format!("{label} must be a whole number"))?,
            ),
            FieldType::Bool => {
                ProviderValue::Bool(text.parse().map_err(|_| format!("Invalid {label}"))?)
            }
            FieldType::List if command_field(key) => ProviderValue::List(
                shlex::split(text)
                    .filter(|words| words.first().is_some_and(|s| !s.trim().is_empty()))
                    .ok_or_else(|| format!("Enter a command with balanced quotes for {label}"))?,
            ),
            FieldType::List => ProviderValue::List(controls::split_list(text)),
        };
    Ok(Some(value))
}

struct Draft {
    field: Field,
    original: String,
    value: RwSignal<String>,
}

fn form_kind(kind: &str) -> Option<ForgeKind> {
    ForgeKind::SELECTABLE
        .iter()
        .copied()
        .find(|k| k.as_str() == kind)
}

fn form_cli(kind: &str) -> Option<perch_core::id::ForgeCliAuth> {
    form_kind(kind)?.cli_auth()
}

fn placeholder(key: &str, kind: &str, host: &str, fallback: &str) -> String {
    let example = match kind {
        "gitlab" => "gitlab.example.com",
        "github" => "github.example.com",
        "bitbucket_cloud" => "bitbucket.org",
        _ => "bitbucket.example.com",
    };
    match key {
        "host" => example.into(),
        "ssh_port" if kind == "bitbucket_data_center" => "7999".into(),
        "web_base_path" if kind == "gitlab" => "/gitlab".into(),
        "web_base_path" if kind == "bitbucket_data_center" => "/bitbucket".into(),
        "auth.token_env" if kind == "bitbucket_cloud" => "BITBUCKET_API_TOKEN".into(),
        "auth.token_env" if kind == "bitbucket_data_center" => "BITBUCKET_DC_TOKEN".into(),
        "auth.token_env" => form_cli(kind)
            .map_or("WORK_FORGE_TOKEN", |cli| cli.token_env[0])
            .into(),
        "auth.token_command" => {
            let host = RepoKey::normalize_host(host.trim()).unwrap_or_else(|_| example.into());
            form_cli(kind).map_or_else(
                || "company-auth token".into(),
                |cli| format!("{} {host}", cli.token_command.join(" ")),
            )
        }
        _ => fallback.into(),
    }
}

/// Use the host as the ID unless the user supplies their own. Reserve the
/// built-in IDs, and allow a second account to be added on the same host.
fn suggested_id(host: &str, ids: &[String]) -> String {
    let mut base = host
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if base.is_empty() {
        base = "forge".into();
    }
    if matches!(
        base.as_str(),
        "github" | "gitlab" | "local" | "github-enterprise"
    ) {
        base.push_str("-host");
    }
    let mut id = base.clone();
    let mut n = 2;
    while ids.iter().any(|used| used.eq_ignore_ascii_case(&id)) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

fn field_row(label: impl Fn() -> String + 'static, input: floem::AnyView) -> floem::AnyView {
    Stack::horizontal((
        Label::derived(label).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .flex_grow(1.0_f32)
        }),
        input,
    ))
    .style(|s| s.width_full().gap(8.0).items_center())
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::super::{
        tests::{click, file, open_on, pick, rect, settle, shown, type_text, window, written},
        Section,
    };
    use super::*;

    fn submitted(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<crate::backend::Command>,
    ) -> (u64, Vec<Setting>) {
        std::iter::from_fn(|| commands.try_recv().ok())
            .find_map(|command| match command {
                crate::backend::Command::WriteSettingsTracked {
                    request_id,
                    changes,
                } => Some((request_id, changes)),
                _ => None,
            })
            .expect("a tracked settings write")
    }

    #[test]
    fn forge_form_writes_only_edits_and_keeps_an_existing_credential_on_disk() {
        let source = r#"
[forge.providers.team]
kind="gitlab"
host="lab.example"
[forge.providers.team.auth]
token="never-send-or-replace-this"
token_env=["TEAM_TOKEN"]
"#;
        let (mut ui, state, mut commands) = window(1120., 2200., source);
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-entry-team-edit");
        click(&mut ui, "settings-forge-provider-entry-team-advanced");
        click(&mut ui, "settings-forge-provider-entry-team-owners");
        type_text(&mut ui, "platform");
        click(&mut ui, "settings-forge-provider-entry-team-default");
        click(&mut ui, "settings-forge-provider-entry-team-save");
        let (request_id, changes) = submitted(&mut commands);
        assert_eq!(
            changes,
            vec![Setting::Provider {
                scope: ProviderScope::Forge,
                id: "team".into(),
                edit: ProviderEdit::Edit(ProviderFields::from([
                    (
                        "owners".into(),
                        Some(ProviderValue::List(vec!["platform".into()]))
                    ),
                    ("default".into(), Some(ProviderValue::Bool(true))),
                ]))
            }]
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, source).unwrap();
        perch_core::write_settings(&path, &changes, &[]).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("never-send-or-replace-this"));
        state.settings_file.set(Some(file(&text)));
        state.apply(crate::backend::Event::SettingsWritten(request_id));
        settle(&mut ui);
        assert!(!shown(&ui, "settings-forge-provider-entry-team-save"));
        click(&mut ui, "settings-forge-provider-entry-team-remove");
        click(&mut ui, "confirm-settings-remove-provider");
        assert_eq!(
            written(&mut commands),
            [Setting::Provider {
                scope: ProviderScope::Forge,
                id: "team".into(),
                edit: ProviderEdit::Remove
            }]
        );
    }

    #[test]
    fn self_hosted_http_round_trips_without_changing_explicit_routes() {
        let source = r#"
[forge.providers.office]
kind = "bitbucket_data_center"
host = "code.example:7990"
web_base_path = "/bitbucket"
api_url = "https://proxy.example/rest/api/1.0"
graphql_url = "https://proxy.example/unused"
auth.token_env = ["DC_TOKEN"]
"#;
        let (mut ui, state, mut commands) = window(1120., 2200., source);
        open_on(&mut ui, state, Section::General);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, source).unwrap();
        for enabled in [true, false] {
            click(&mut ui, "settings-forge-provider-entry-office-edit");
            click(&mut ui, "settings-forge-provider-entry-office-advanced");
            assert!(!shown(
                &ui,
                "settings-forge-provider-entry-office-graphql_url"
            ));
            click(&mut ui, "settings-forge-provider-entry-office-plain_http");
            click(&mut ui, "settings-forge-provider-entry-office-save");
            let (request, changes) = submitted(&mut commands);
            assert_eq!(
                changes,
                [Setting::Provider {
                    scope: ProviderScope::Forge,
                    id: "office".into(),
                    edit: ProviderEdit::Edit(ProviderFields::from([(
                        "plain_http".into(),
                        Some(ProviderValue::Bool(enabled))
                    )])),
                }]
            );
            perch_core::write_settings(&path, &changes, &[]).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let config = perch_core::Config::parse(&text).unwrap();
            let connection = &config.forge.providers["office"].connection;
            assert_eq!(connection.uses_plain_http(), enabled);
            assert_eq!(
                connection.api_url.as_deref(),
                Some("https://proxy.example/rest/api/1.0")
            );
            assert_eq!(
                connection.graphql_url.as_deref(),
                Some("https://proxy.example/unused")
            );
            state.settings_file.set(Some(file(&text)));
            state.apply(crate::backend::Event::SettingsWritten(request));
            settle(&mut ui);
        }
    }

    #[test]
    fn gitlab_sign_in_hints_and_account_form() {
        let (mut ui, state, mut commands) = window(1120., 1500., "");
        let mut gitlab = state.forges.get_untracked()[0].clone();
        gitlab.kind = ForgeKind::GitLab;
        gitlab.host = "gitlab.com".into();
        gitlab.id = perch_core::ForgeId::new("gitlab").unwrap();
        state.forges.update(|forges| forges.push(gitlab));
        open_on(&mut ui, state, Section::General);
        assert!(shown(
            &ui,
            "gitlab.com · GitLab · Not signed in · Run glab auth login"
        ));
        assert!(shown(
            &ui,
            "github.com · GitHub · Not signed in · Run gh auth login"
        ));
        click(&mut ui, "settings-forge-provider-add-edit");
        pick(
            &mut ui,
            "settings-forge-provider-add-kind",
            "Self-hosted GitLab",
        );
        assert!(!shown(&ui, "settings-forge-provider-add-create-token"));
        click(&mut ui, "settings-forge-provider-add-host");
        type_text(&mut ui, "lab.internal");
        assert!(shown(&ui, "glab auth login --hostname lab.internal"));
        assert!(!shown(&ui, "settings-forge-provider-add-owners"));
        click(&mut ui, "settings-forge-provider-add-save");
        let (request_id, changes) = submitted(&mut commands);
        assert_eq!(
            changes,
            [Setting::Provider {
                scope: ProviderScope::Forge,
                id: "lab-internal".into(),
                edit: ProviderEdit::Add(ProviderFields::from([
                    (
                        "host".into(),
                        Some(ProviderValue::Text("lab.internal".into()))
                    ),
                    ("kind".into(), Some(ProviderValue::Text("gitlab".into()))),
                ])),
            }]
        );
        state.settings_file.set(Some(file(
            "[forge.providers.lab-internal]\nkind='gitlab'\nhost='lab.internal'",
        )));
        state.apply(crate::backend::Event::SettingsWritten(request_id));
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-add-edit");
        pick(
            &mut ui,
            "settings-forge-provider-add-kind",
            "Self-hosted GitLab",
        );
        click(&mut ui, "settings-forge-provider-add-host");
        type_text(&mut ui, "LAB.internal");
        let owners = "settings-forge-provider-add-owners";
        let default = "settings-forge-provider-add-default";
        let advanced = "settings-forge-provider-add-advanced";
        assert!(shown(&ui, owners) && shown(&ui, default));
        assert!(rect(&ui, owners).y1 <= rect(&ui, default).y0);
        assert!(rect(&ui, default).y1 <= rect(&ui, advanced).y0);
        assert!(shown(&ui, "settings-forge-provider-add-token-input"));
        assert!(!shown(
            &ui,
            "settings-forge-provider-add-auth.token_command"
        ));
        click(&mut ui, default);
        assert!(shown(&ui, "glab auth login --hostname lab.internal"));
        let method = "settings-forge-provider-add-auth-method";
        pick(&mut ui, method, "Env var or command");
        assert!(shown(&ui, "settings-forge-provider-add-auth.token_command"));
        assert!(!shown(&ui, "settings-forge-provider-add-token-input"));
    }

    #[test]
    fn connect_a_discovered_host_in_one_click() {
        let (mut ui, state, mut commands) = window(1120., 1600., "");
        let mut settings = file("");
        settings
            .detected_cli_hosts
            .push(perch_engine::backend::DetectedCliHost {
                kind: ForgeKind::GitLab,
                host: "work.example".into(),
                cli: "glab".into(),
                user: Some("alice".into()),
            });
        state.settings_file.set(Some(settings));
        open_on(&mut ui, state, Section::General);
        assert!(shown(&ui, "GitLab · Found in glab as alice"));
        state
            .settings_file
            .update(|file| file.as_mut().unwrap().detected_cli_hosts[0].user = Some("bob".into()));
        settle(&mut ui);
        assert!(shown(&ui, "GitLab · Found in glab as bob"));
        click(
            &mut ui,
            "settings-forge-detected-gitlab-work.example-connect",
        );
        assert_eq!(
            written(&mut commands),
            [Setting::Provider {
                scope: ProviderScope::Forge,
                id: "work-example".into(),
                edit: ProviderEdit::Add(ProviderFields::from([
                    ("kind".into(), Some(ProviderValue::Text("gitlab".into()))),
                    (
                        "host".into(),
                        Some(ProviderValue::Text("work.example".into()))
                    ),
                ]))
            }]
        );
    }

    #[test]
    fn public_gitlab_token_flow_sends_only_a_masked_write_only_draft() {
        let (mut ui, state, mut commands) = window(1120., 1600., "");
        let mut gitlab = state.forges.get_untracked()[0].clone();
        gitlab.kind = ForgeKind::GitLab;
        gitlab.host = "gitlab.com".into();
        gitlab.id = perch_core::ForgeId::new("gitlab").unwrap();
        state.forges.update(|forges| forges.push(gitlab));
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-implicit-gitlab-token");
        let save = "settings-forge-implicit-gitlab-save";
        click(&mut ui, save);
        assert!(written(&mut commands).is_empty());
        assert!(shown(&ui, "Enter an access token"));
        click(&mut ui, "settings-forge-implicit-gitlab-token-input");
        type_text(&mut ui, "private-token");
        assert!(!shown(&ui, "private-token"));
        click(&mut ui, save);
        assert_eq!(
            written(&mut commands),
            [
                Setting::Provider {
                    scope: ProviderScope::Forge,
                    id: "gitlab".into(),
                    edit: ProviderEdit::Add(ProviderFields::from([
                        ("kind".into(), Some(ProviderValue::Text("gitlab".into()))),
                        (
                            "host".into(),
                            Some(ProviderValue::Text("gitlab.com".into()))
                        ),
                    ]))
                },
                Setting::ForgeToken {
                    id: perch_core::ForgeId::new("gitlab").unwrap(),
                    token: Some(perch_core::WriteOnlyToken::new("private-token"))
                },
            ]
        );
    }

    #[test]
    fn first_public_account_keeps_the_builtin_id_and_cli_clears_configured_sources() {
        let (mut ui, state, mut commands) = window(1120., 1800., "");
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-add-edit");
        pick(&mut ui, "settings-forge-provider-add-kind", "GitHub.com");
        click(&mut ui, "settings-forge-provider-add-save");
        assert!(
            matches!(written(&mut commands).as_slice(), [Setting::Provider { id, edit: ProviderEdit::Add(_), .. }] if id == "github")
        );
        state.settings_file.set(Some(file("[forge.providers.github]\nkind='github'\nhost='github.com'\nauth.token_env=['BOT_TOKEN']\nauth.token='legacy'")));
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-entry-github-edit");
        assert!(shown(
            &ui,
            "settings-forge-provider-entry-github-auth.token_env"
        ));
        pick(
            &mut ui,
            "settings-forge-provider-entry-github-auth-method",
            "CLI (gh)",
        );
        click(&mut ui, "settings-forge-provider-entry-github-save");
        assert_eq!(
            written(&mut commands),
            [
                Setting::Provider {
                    id: "github".into(),
                    scope: ProviderScope::Forge,
                    edit: ProviderEdit::Edit(ProviderFields::from([(
                        "auth.token_env".into(),
                        None
                    )]))
                },
                Setting::ForgeToken {
                    id: perch_core::ForgeId::new("github").unwrap(),
                    token: None
                },
            ]
        );
    }

    #[test]
    fn first_custom_public_account_handles_all_repositories_and_retries_with_its_token() {
        let (mut ui, state, mut commands) = window(1120., 1800., "");
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-add-edit");
        pick(&mut ui, "settings-forge-provider-add-kind", "GitHub.com");
        click(&mut ui, "settings-forge-provider-add-advanced");
        click(&mut ui, "settings-forge-provider-add-id");
        type_text(&mut ui, "work");
        click(&mut ui, "settings-forge-provider-add-advanced");
        assert!(!shown(&ui, "settings-forge-provider-add-owners"));
        pick(
            &mut ui,
            "settings-forge-provider-add-auth-method",
            "Access token",
        );
        click(&mut ui, "settings-forge-provider-add-token-input");
        type_text(&mut ui, "private-token");
        click(&mut ui, "settings-forge-provider-add-save");
        let (_, changes) = submitted(&mut commands);
        state.settings_file.set(Some(file("")));
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-add-save");
        assert_eq!(submitted(&mut commands).1, changes);
        let dir = tempfile::tempdir().unwrap();
        let written =
            perch_core::write_settings(&dir.path().join("config.toml"), &changes, &[]).unwrap();
        assert_eq!(
            written
                .config
                .forge_for_host("github.com")
                .unwrap()
                .id
                .as_str(),
            "work"
        );
        assert!(written.config.forge_by_id("github").is_none());
    }

    #[test]
    fn changing_a_token_account_to_env_auth_removes_the_saved_token() {
        let (mut ui, state, mut commands) = window(
            1120.,
            1800.,
            "[forge.providers.work]\nkind='gitlab'\nhost='lab.example'\nauth.token='old'",
        );
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-entry-work-edit");
        pick(
            &mut ui,
            "settings-forge-provider-entry-work-auth-method",
            "Env var or command",
        );
        click(&mut ui, "settings-forge-provider-entry-work-auth.token_env");
        type_text(&mut ui, "WORK_TOKEN");
        click(&mut ui, "settings-forge-provider-entry-work-save");
        let (_, changes) = submitted(&mut commands);
        assert!(
            matches!(&changes[..], [Setting::Provider { .. }, Setting::ForgeToken {id, token: None}] if id.as_str() == "work")
        );
    }

    #[test]
    fn adding_a_second_public_account_preserves_the_signed_in_account_and_its_routes() {
        let (mut ui, state, mut commands) = window(1120., 1800., "");
        state.forges.update(|forges| {
            forges[0].auth_status = perch_forge::ForgeAuthStatus::Connected {
                viewer: Some("personal".into()),
            }
        });
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-add-edit");
        pick(&mut ui, "settings-forge-provider-add-kind", "GitHub.com");
        assert!(shown(&ui, "settings-forge-provider-add-owners"));
        assert!(shown(&ui, "settings-forge-provider-add-default"));
        click(&mut ui, "settings-forge-provider-add-token-input");
        type_text(&mut ui, "work-credential");
        click(&mut ui, "settings-forge-provider-add-save");
        let changes = written(&mut commands);
        let dir = tempfile::tempdir().unwrap();
        let written =
            perch_core::write_settings(&dir.path().join("config.toml"), &changes, &[]).unwrap();
        let original = written.config.forge_by_id("github").unwrap();
        assert!(original.routing.default);
        assert!(original.connection.ambient_discovery);
        let work = written.config.forge_by_id("github-com").unwrap();
        assert!(!work.routing.default && !work.connection.ambient_discovery);
        assert!(written
            .config
            .to_client_config()
            .forge
            .saved_token_accounts
            .contains(&work.id));
    }

    #[test]
    fn switching_presets_resets_secrets_and_email_and_saved_tokens_are_write_only() {
        let (mut ui, state, mut commands) = window(
            1120.,
            1800.,
            "[forge.providers.work]\nkind='github'\nhost='work.example'",
        );
        let mut config = state.settings_file.get_untracked().unwrap();
        std::sync::Arc::make_mut(config.config.as_mut().unwrap())
            .forge
            .saved_token_accounts
            .insert(perch_core::ForgeId::new("work").unwrap());
        state.settings_file.set(Some(config));
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-entry-work-edit");
        assert!(shown(&ui, "Token saved"));
        assert!(!shown(
            &ui,
            "settings-forge-provider-entry-work-token-input"
        ));
        click(&mut ui, "settings-forge-provider-entry-work-replace");
        click(&mut ui, "settings-forge-provider-entry-work-token-input");
        type_text(&mut ui, "new");
        click(&mut ui, "settings-forge-provider-entry-work-save");
        let (first, changes) = submitted(&mut commands);
        assert_eq!(
            changes,
            [Setting::ForgeToken {
                id: perch_core::ForgeId::new("work").unwrap(),
                token: Some(perch_core::WriteOnlyToken::new("new"))
            }]
        );
        // A refused rotation replays the same redacted settings. The retry
        // sends the original draft even if an older request later succeeds.
        state.settings_file.set(state.settings_file.get_untracked());
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-entry-work-save");
        let (retry, retry_changes) = submitted(&mut commands);
        assert_eq!(retry_changes, changes);
        state.apply(crate::backend::Event::SettingsWritten(first));
        settle(&mut ui);
        assert!(shown(&ui, "settings-forge-provider-entry-work-save"));
        state.apply(crate::backend::Event::SettingsWritten(retry));
        settle(&mut ui);
        assert!(!shown(&ui, "settings-forge-provider-entry-work-save"));
        click(&mut ui, "settings-forge-provider-entry-work-edit");
        click(&mut ui, "settings-forge-provider-entry-work-clear");
        click(&mut ui, "settings-forge-provider-entry-work-save");
        assert_eq!(
            written(&mut commands),
            [Setting::ForgeToken {
                id: perch_core::ForgeId::new("work").unwrap(),
                token: None
            }]
        );
        click(&mut ui, "settings-forge-provider-add-edit");
        let preset = "settings-forge-provider-add-kind";
        let email = "settings-forge-provider-add-auth.basic_username";
        let token = "settings-forge-provider-add-token-input";
        let host = "settings-forge-provider-add-host";
        let save = "settings-forge-provider-add-save";
        pick(&mut ui, preset, "Bitbucket Cloud");
        assert!(shown(&ui, email) && shown(&ui, token) && !shown(&ui, host));
        click(&mut ui, token);
        type_text(&mut ui, "cloud");
        pick(&mut ui, preset, "GitHub Enterprise");
        assert!(shown(&ui, host) && !shown(&ui, email) && !shown(&ui, token));
        pick(&mut ui, preset, "Bitbucket Cloud");
        click(&mut ui, save);
        assert!(written(&mut commands).is_empty());
        click(&mut ui, email);
        type_text(&mut ui, "a@b.com");
        click(&mut ui, token);
        type_text(&mut ui, "cloud");
        click(&mut ui, save);
        assert_eq!(
            written(&mut commands),
            [
                Setting::Provider {
                    scope: ProviderScope::Forge,
                    id: "bitbucket-org".into(),
                    edit: ProviderEdit::Add(ProviderFields::from([
                        (
                            "kind".into(),
                            Some(ProviderValue::Text("bitbucket_cloud".into()))
                        ),
                        (
                            "host".into(),
                            Some(ProviderValue::Text("bitbucket.org".into()))
                        ),
                        (
                            "auth.basic_username".into(),
                            Some(ProviderValue::Text("a@b.com".into()))
                        ),
                    ]))
                },
                Setting::ForgeToken {
                    id: perch_core::ForgeId::new("bitbucket-org").unwrap(),
                    token: Some(perch_core::WriteOnlyToken::new("cloud"))
                },
            ]
        );
        assert_eq!(
            form::token_url("bitbucket_cloud", "bitbucket.org", "", true).as_deref(),
            Some("https://id.atlassian.com/manage-profile/security/api-tokens")
        );
    }

    #[test]
    fn account_status_only_offers_cli_sign_in_to_its_owner() {
        let (mut ui, state, _) = window(
            1120.,
            1500.,
            r#"
github_host = "enterprise.example"
[forge.providers.lab]
kind = "gitlab"
host = "lab.example"
[forge.providers.bot]
kind = "gitlab"
host = "bot.example"
auth.token = "private"
[forge.providers.work]
kind = "gitlab"
host = "shared.example"
[forge.providers.other]
kind = "gitlab"
host = "shared.example"
"#,
        );
        let template = state.forges.get_untracked()[0].clone();
        state.forges.set(
            [
                ("github-enterprise", "enterprise.example", ForgeKind::GitHub),
                ("lab", "lab.example", ForgeKind::GitLab),
                ("bot", "bot.example", ForgeKind::GitLab),
                ("work", "shared.example", ForgeKind::GitLab),
                ("other", "shared.example", ForgeKind::GitLab),
            ]
            .into_iter()
            .map(|(id, host, kind)| perch_forge::ForgeSummary {
                id: perch_core::ForgeId::new(id).unwrap(),
                host: host.into(),
                kind,
                ..template.clone()
            })
            .collect(),
        );
        open_on(&mut ui, state, Section::General);
        assert!(shown(
            &ui,
            "Not signed in · Run gh auth login --hostname enterprise.example"
        ));
        assert!(shown(
            &ui,
            "Not signed in · Run glab auth login --hostname lab.example"
        ));
        assert!(shown(&ui, "bot.example · GitLab · No credentials"));
        assert!(shown(&ui, "shared.example · GitLab · No credentials"));
        assert!(!shown(&ui, "glab auth login --hostname shared.example"));
    }

    #[test]
    fn gitlab_hosts_commands_and_token_links() {
        assert_eq!(placeholder("host", "gitlab", "", ""), "gitlab.example.com");
        assert_eq!(placeholder("host", "github", "", ""), "github.example.com");
        assert_eq!(
            placeholder("auth.token_env", "gitlab", "", ""),
            "GITLAB_TOKEN"
        );
        assert_eq!(
            placeholder("auth.token_command", "gitlab", "example.org:8443", ""),
            "glab config get token --host example.org:8443"
        );
        assert_eq!(
            form::token_url("gitlab", "gitlab.com", "", true).as_deref(),
            Some("https://gitlab.com/-/user_settings/personal_access_tokens?name=Perch&scopes=api")
        );
        assert_eq!(
            placeholder("web_base_path", "bitbucket_data_center", "", ""),
            "/bitbucket"
        );
        assert_eq!(placeholder("web_base_path", "gitlab", "", ""), "/gitlab");
        assert_eq!(
            form::token_url(
                "bitbucket_data_center",
                "code.example:7990",
                "/bitbucket",
                true
            )
            .as_deref(),
            Some("http://code.example:7990/bitbucket/account")
        );
        assert!(form::token_url("github", "GitHub.com.:80", "", true)
            .unwrap()
            .starts_with("https://github.com:80/"));
        assert_eq!(form::token_url("gitlab","Example.ORG:8443", "/lab", false).as_deref(), Some("https://example.org:8443/lab/-/user_settings/personal_access_tokens?name=Perch&scopes=api"));
        assert!(form::token_url("gitlab", "example.org@elsewhere", "", true).is_none());
        assert!(form::token_url("gitlab", "example.org", "//elsewhere", false).is_none());
        assert_eq!(
            suggested_id("example.org", &["Example-org".into()]),
            "example-org-2"
        );
    }

    #[test]
    fn a_successful_forge_add_closes_the_form_in_search() {
        let (mut ui, state, mut commands) = window(1100., 1200., "");
        open_on(&mut ui, state, Section::General);
        state.settings.query.set("add a forge account".into());
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-add-edit");
        click(&mut ui, "settings-forge-provider-add-advanced");
        for (field, value) in [("id", "Work"), ("host", "git.example")] {
            click(&mut ui, &format!("settings-forge-provider-add-{field}"));
            type_text(&mut ui, value);
        }
        click(&mut ui, "settings-forge-provider-add-save");
        let (request_id, changes) = submitted(&mut commands);
        // Only the row for adding a provider matches this search. Its outline
        // stays the same through a rejected write or a successful file reload.
        state.settings_file.set(Some(file("")));
        settle(&mut ui);
        assert!(shown(&ui, "settings-forge-provider-add-save"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        perch_core::write_settings(&path, &changes, &[]).unwrap();
        state
            .settings_file
            .set(Some(file(&std::fs::read_to_string(path).unwrap())));
        settle(&mut ui);
        state.apply(crate::backend::Event::SettingsWritten(request_id));
        settle(&mut ui);
        assert!(shown(&ui, "settings-forge-provider-add-edit"));
        assert!(!shown(&ui, "settings-forge-provider-add-save"));
    }

    #[test]
    fn access_command_arguments_roundtrip_including_quoted_whitespace() {
        let field = ("access.header_command", "Access command", "");
        let args = serde_json::json!(["corp-auth", "team west", "", "a'b"]);
        let text = field_text(Some(&args), field.0);
        assert_eq!(
            field_value(field, &text).unwrap(),
            Some(ProviderValue::List(vec![
                "corp-auth".into(),
                "team west".into(),
                "".into(),
                "a'b".into()
            ]))
        );
        assert!(field_value(field, "corp-auth 'unterminated").is_err());
    }
}

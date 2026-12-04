//! Editors for explicit forge accounts and custom completion gateways.
use std::cell::OnceCell;
use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{Effect, RwSignal, SignalGet, SignalUpdate};
use floem::views::{dyn_container, Decorators, Empty, Label, Stack};
use perch_core::config_edit::{
    provider_field_type, FieldType, ProviderEdit, ProviderFields, ProviderScope, ProviderValue,
};
use perch_core::Setting;
use serde_json::Value;

use super::{controls, Group, Page, Row};
use crate::theme;

// Key, label, placeholder. Commands use shell-style quoting solely to split
// argv; the backend executes the program directly.
type Field = (&'static str, &'static str, &'static str);

const FORGE: &[Field] = &[
    ("kind", "Forge", ""),
    ("host", "Host", "gitlab.example.com"),
    ("owners", "Owners or groups", "team, other-team"),
    ("default", "Default account for this host", ""),
    (
        "auth.token_env",
        "Token environment variables",
        "WORK_FORGE_TOKEN",
    ),
    (
        "auth.token_command",
        "Token command",
        "glab auth token --hostname gitlab.example.com",
    ),
];
const FORGE_ADVANCED: &[Field] = &[
    ("api_url", "REST API URL", "Use the forge default"),
    ("graphql_url", "GraphQL URL", "Use the forge default"),
    ("web_base_path", "Web base path", "/gitlab"),
    ("git_protocol", "Git protocol", ""),
    ("ssh_user", "SSH user", "git"),
    ("ssh_port", "SSH port", "22"),
    (
        "auth.basic_username",
        "Basic auth username",
        "Bitbucket Cloud account email",
    ),
];
const AGENT: &[Field] = &[
    ("adapter", "API format", ""),
    ("base_url", "Gateway URL", "https://gateway.example.com/v1"),
    ("model", "Default model", "model ID"),
    ("token_env", "Token environment variables", "GATEWAY_TOKEN"),
    ("token_command", "Token command", "company-auth print-token"),
];
const AGENT_ADVANCED: &[Field] = &[
    ("auth_scheme", "Authentication header", ""),
    ("models", "Additional models", "model-a, model-b"),
    (
        "max_concurrent_runs",
        "Concurrent run limit",
        "Use the configured agent limit",
    ),
];
const CLI: &[Field] = &[
    ("binary", "Executable", "program or absolute path"),
    ("args", "Arguments", "--profile 'team west'"),
    ("effort", "Default effort", "medium"),
    ("sandbox", "Sandbox", ""),
    ("respect_user_config", "Use user configuration", ""),
    (
        "env_passthrough",
        "Environment passthrough",
        "GATEWAY_REGION, CORP_AUTH",
    ),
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

fn choices(key: &str) -> Option<&'static [(&'static str, &'static str)]> {
    Some(match key {
        "kind" => &[
            ("GitHub / Enterprise", "github"),
            ("GitLab", "gitlab"),
            ("Bitbucket Cloud (Experimental)", "bitbucket_cloud"),
            (
                "Bitbucket Data Center (Experimental)",
                "bitbucket_data_center",
            ),
        ],
        "adapter" => &[("OpenAI", "http_openai"), ("Anthropic", "http_anthropic")],
        "git_protocol" => &[("Forge default", ""), ("SSH", "ssh"), ("HTTPS", "https")],
        "auth_scheme" => &[
            ("API default", ""),
            ("Bearer token", "bearer"),
            ("API key", "x-api-key"),
        ],
        _ => return None,
    })
}

fn configured(page: &Page, scope: ProviderScope, id: &str) -> Option<Value> {
    if let Some(entry) = page.state.settings_file.with(|file| {
        file.as_ref()?
            .editable_providers
            .get(&scope)
            .map(|entries| entries.get(id).cloned())
    }) {
        return entry;
    }
    page.with_config(|config| match scope {
        ProviderScope::Forge => serde_json::to_value(config.forge.providers.get(id)?).ok(),
        ProviderScope::Agent => serde_json::to_value(config.agent.providers.get(id)?).ok(),
    })
}

fn provider_ids(page: &Page, scope: ProviderScope) -> Vec<String> {
    if let Some(ids) = page.state.settings_file.with(|file| {
        file.as_ref()?
            .editable_providers
            .get(&scope)
            .map(|entries| entries.keys().cloned().collect())
    }) {
        return ids;
    }
    page.with_config(|cfg| match scope {
        ProviderScope::Forge => cfg.forge.providers.keys().cloned().collect(),
        ProviderScope::Agent => cfg.agent.providers.keys().cloned().collect(),
    })
}

pub(super) fn forge_group(page: &Page) -> Group {
    let ids = provider_ids(page, ProviderScope::Forge);
    let mut rows: Vec<_> = ids
        .iter()
        .map(|id| provider_row(page, ProviderScope::Forge, Some(id.clone())))
        .collect();
    for forge in page.state.forges.get() {
        if !ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(forge.id.as_str()))
        {
            let id = forge.id.to_string();
            let name = id.clone();
            let state = page.state;
            rows.push(Row::new(
                format!("forge-implicit-{id}"),
                id,
                move || forge_status(state, &name),
                || Empty::new().into_any(),
            ));
        }
    }
    rows.push(provider_row(page, ProviderScope::Forge, None));
    Group::new("Source forges", rows)
}

fn forge_status(state: crate::state::AppState, id: &str) -> String {
    state.forges.with(|forges| {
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
                    Unconfigured => "No credentials".into(),
                    Unauthorized => "Credentials rejected".into(),
                    AccessExpired { remediation } => format!("Access expired. {remediation}"),
                    Error { message } => message.clone(),
                };
                format!(
                    "{} · {}{} · {status}",
                    forge.host,
                    forge.kind.display_name(),
                    if forge.experimental || forge.kind.experimental() {
                        " (Experimental)"
                    } else {
                        ""
                    }
                )
            })
            .unwrap_or_default()
    })
}

pub(super) fn agent_group(page: &Page) -> Group {
    let mut rows: Vec<_> = provider_ids(page, ProviderScope::Agent)
        .into_iter()
        .map(|id| provider_row(page, ProviderScope::Agent, Some(id)))
        .collect();
    rows.push(provider_row(page, ProviderScope::Agent, None));
    Group::new("Custom providers", rows)
}

pub(super) fn summary_provider(page: &Page) -> Row {
    let page = page.clone();
    Row::new(
        "agent-summary-provider",
        "Summary provider",
        || "Choose the provider used to rewrite pull request and issue descriptions.".into(),
        move || {
            controls::dropdown(
                &page,
                |p| {
                    p.with_config(|cfg| {
                        let current = cfg.agent.summary_provider.as_ref().map(|id| {
                            cfg.agent
                                .named_provider(id)
                                .map(|(name, _)| name)
                                .unwrap_or(id)
                                .clone()
                        });
                        let mut options = vec![("Installed agent".into(), None)];
                        options.extend(
                            cfg.agent
                                .providers
                                .iter()
                                .filter(|(_, c)| {
                                    matches!(
                                        c.adapter.to_ascii_lowercase().as_str(),
                                        "http_openai" | "http_anthropic"
                                    ) && c.gateway_base_url().is_ok()
                                })
                                .map(|(id, _)| (id.clone(), Some(id.clone()))),
                        );
                        if let Some(id) = &current {
                            if !options.iter().any(|(_, v)| v == &current) {
                                options.push((format!("{id} (unavailable)"), current.clone()));
                            }
                        }
                        (options, current)
                    })
                },
                Setting::AgentSummaryProvider,
                "settings-agent-summary-provider",
            )
        },
    )
    .reset(
        "agent.summary_provider",
        Setting::AgentSummaryProvider(None),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Closed,
    Edit,
    Remove,
}

fn provider_row(page: &Page, scope: ProviderScope, id: Option<String>) -> Row {
    let target = id.as_deref().unwrap_or("add");
    let slug = format!(
        "{}-provider-{}",
        scope.table(),
        if id.is_some() {
            format!("entry-{target}")
        } else {
            "add".to_string()
        }
    );
    let title = id.clone().unwrap_or_else(|| match scope {
        ProviderScope::Forge => "Add a forge account".into(),
        ProviderScope::Agent => "Add a custom provider".into(),
    });
    let mode = Rc::new(OnceCell::new());
    let mode = move || *mode.get_or_init(|| RwSignal::new(Mode::Closed));
    let description = {
        let id = id.clone();
        let page = page.clone();
        move || match (scope, &id) {
            (_, None) => String::new(),
            (ProviderScope::Forge, Some(id)) => {
                let status = forge_status(page.state, id);
                if status.is_empty() {
                    configured(&page, ProviderScope::Forge, id)
                        .and_then(|entry| entry.get("host")?.as_str().map(str::to_owned))
                        .unwrap_or_default()
                } else {
                    status
                }
            }
            (ProviderScope::Agent, Some(id)) => page.with_config(|cfg| {
                cfg.agent
                    .providers
                    .get(id)
                    .map(|c| {
                        format!(
                            "{} · {}",
                            c.adapter,
                            c.base_url
                                .as_deref()
                                .or(c.binary.as_deref())
                                .unwrap_or("Unconfigured")
                        )
                    })
                    .unwrap_or_default()
            }),
        }
    };
    let control = {
        let page = page.clone();
        let id = id.clone();
        let mode = mode.clone();
        let slug = slug.clone();
        move || {
            let mode = mode();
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
        .keywords(&["provider", "account", "gateway", "GitLab", "Bitbucket", "GitHub", "token", "TLS"])
        .preview(move || {
            let mode = mode();
            let page = page.clone();
            let id = id.clone();
            let slug = slug.clone();
            dyn_container(
                move || mode.get(),
                move |show| match show {
                    Mode::Closed => Empty::new().style(|s| s.hide()).into_any(),
                    Mode::Edit => form(&page, scope, id.as_deref(), &slug, mode),
                    Mode::Remove => {
                        let Some(id) = id.clone() else {
                            return Empty::new().into_any();
                        };
                        let page = page.clone();
                        crate::ui::widgets::confirmation(
                            "settings-remove-provider",
                            format!("Remove {id}?"),
                            "Its configuration and saved credential settings will be removed from this file.".into(),
                            "Remove",
                            move || {
                                if page.writable() {
                                    page.write(Setting::Provider {
                                        scope,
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
    key.ends_with("_command") || key == "args"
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

fn field_value(
    scope: ProviderScope,
    field: Field,
    text: &str,
) -> Result<Option<ProviderValue>, String> {
    let (key, label, _) = field;
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let value = match provider_field_type(scope, key).expect("known provider form field") {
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
                .filter(|words| {
                    key == "args" || words.first().is_some_and(|s| !s.trim().is_empty())
                })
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

fn form(
    page: &Page,
    scope: ProviderScope,
    id: Option<&str>,
    slug: &str,
    mode: RwSignal<Mode>,
) -> floem::AnyView {
    let prior = id.and_then(|id| configured(page, scope, id));
    let id_field = RwSignal::new(id.unwrap_or_default().to_owned());
    let (basic, advanced) = match scope {
        ProviderScope::Forge => (FORGE, FORGE_ADVANCED),
        ProviderScope::Agent => (AGENT, AGENT_ADVANCED),
    };
    let cli = if scope == ProviderScope::Agent
        && prior
            .as_ref()
            .and_then(|v| v.get("adapter"))
            .and_then(Value::as_str)
            .is_some_and(|a| {
                !matches!(
                    a.to_ascii_lowercase().as_str(),
                    "http_openai" | "http_anthropic"
                )
            }) {
        CLI
    } else {
        &[]
    };
    let fields: Rc<Vec<Draft>> = Rc::new(
        basic
            .iter()
            .chain(advanced)
            .chain(cli)
            .chain(TRANSPORT)
            .map(|&field| {
                let key = field.0;
                let original = field_text(
                    prior
                        .as_ref()
                        .and_then(|v| key.split('.').try_fold(v, |v, k| v.get(k))),
                    key,
                );
                let initial = if original.is_empty() && prior.is_none() {
                    match key {
                        "kind" => "github",
                        "adapter" => "http_openai",
                        _ => "",
                    }
                    .into()
                } else {
                    original.clone()
                };
                Draft {
                    field,
                    original,
                    value: RwSignal::new(initial),
                }
            })
            .collect(),
    );
    let error = RwSignal::new(String::new());
    let submitted_id = RwSignal::new(None::<String>);
    let edit = id.is_some();
    let submit = {
        let fields = fields.clone();
        let page = page.clone();
        Rc::new(move || {
            if !page.writable() {
                return;
            }
            let id = id_field.get_untracked().trim().to_owned();
            if id.is_empty() {
                error.set("Enter a provider ID".into());
                return;
            }
            if !edit
                && provider_ids(&page, scope)
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&id))
            {
                error.set(format!("Provider {id} already exists"));
                return;
            }
            let mut patch = ProviderFields::new();
            for field in fields.iter() {
                let typed = field.value.get_untracked();
                if typed == field.original {
                    continue;
                }
                match field_value(scope, field.field, &typed) {
                    Ok(value) => {
                        patch.insert(field.field.0.into(), value);
                    }
                    Err(message) => {
                        error.set(message);
                        return;
                    }
                }
            }
            if edit && patch.is_empty() {
                mode.set(Mode::Closed);
                return;
            }
            error.set(String::new());
            submitted_id.set(Some(id.clone()));
            page.write(Setting::Provider {
                scope,
                id,
                edit: if edit {
                    ProviderEdit::Edit(patch)
                } else {
                    ProviderEdit::Add(patch)
                },
            });
        })
    };
    // The backend reload is the acknowledgement. Keep drafts on a refused write.
    let observed = page.clone();
    Effect::new(move |_| {
        if let Some(id) = submitted_id.get() {
            if configured(&observed, scope, &id)
                .is_some_and(|current| Some(&current) != prior.as_ref())
            {
                mode.set(Mode::Closed);
            }
        }
    });
    let mut rows = Vec::new();
    if !edit {
        let write = page.clone();
        let submit = submit.clone();
        rows.push(field_row(
            "Provider ID",
            controls::entry_input(
                page.state.settings,
                move || write.writable(),
                id_field,
                "work",
                move || submit(),
                format!("settings-{slug}-id"),
            )
            .into_any(),
        ));
    }
    let expanded = RwSignal::new(false);
    for (index, draft) in fields.iter().enumerate() {
        if index == basic.len() {
            let button = crate::ui::widgets::action_button(
                move || {
                    if expanded.get() {
                        "Hide advanced settings".into()
                    } else {
                        "Advanced settings…".into()
                    }
                },
                format!("settings-{slug}-advanced"),
                false,
                || true,
                move || expanded.update(|v| *v = !*v),
            );
            rows.push(button.into_any());
        }
        let (key, label, placeholder) = draft.field;
        let value = draft.value;
        let debug = format!("settings-{slug}-{key}");
        let enabled = page.clone();
        let input = if let Some(options) = choices(key) {
            controls::select(
                move || {
                    let current = value.get();
                    options
                        .iter()
                        .find(|(_, v)| *v == current)
                        .map(|(label, _)| label.to_string())
                        .unwrap_or(current)
                },
                move || {
                    controls::choices(
                        options
                            .iter()
                            .map(|(k, v)| (k.to_string(), v.to_string()))
                            .collect(),
                        &value.get_untracked(),
                        Rc::new(move |v| value.set(v)),
                    )
                },
                move || enabled.writable(),
                debug,
            )
            .into_any()
        } else if provider_field_type(scope, key) == Some(FieldType::Bool) {
            controls::toggle(
                move || value.get() == "true",
                move || enabled.writable(),
                move |v| value.set(v.to_string()),
                debug,
            )
            .into_any()
        } else {
            let submit = submit.clone();
            controls::entry_input(
                page.state.settings,
                move || enabled.writable(),
                value,
                placeholder,
                move || submit(),
                debug,
            )
            .into_any()
        };
        let row = field_row(label, input);
        rows.push(
            row.style(move |s| s.apply_if(index >= basic.len() && !expanded.get(), |s| s.hide()))
                .into_any(),
        );
    }
    rows.push(
        Label::derived(move || error.get())
            .style(move |s| {
                s.color(theme::notice_fg())
                    .apply_if(error.get().is_empty(), |s| s.hide())
            })
            .into_any(),
    );
    let enabled = page.clone();
    rows.push(
        Stack::horizontal((
            controls::button(
                "Save",
                format!("settings-{slug}-save"),
                move || enabled.writable(),
                move || submit(),
            ),
            controls::button(
                "Cancel",
                format!("settings-{slug}-cancel"),
                || true,
                move || mode.set(Mode::Closed),
            ),
        ))
        .style(|s| s.gap(8.0))
        .into_any(),
    );
    Stack::vertical_from_iter(rows)
        .style(|s| s.flex_col().width_full().gap(8.0))
        .into_any()
}

fn field_row(label: &str, input: floem::AnyView) -> floem::AnyView {
    Stack::horizontal((
        Label::new(label.to_owned()).style(|s| {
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
        tests::{click, file, open_on, pick, settle, shown, type_text, window, written},
        Section,
    };
    use super::*;

    #[test]
    fn forge_form_writes_only_edits_and_keeps_an_existing_credential_on_disk() {
        let source = r#"
[forge.providers.team]
kind="gitlab"
host="lab.example"
[forge.providers.team.auth]
token="never-send-or-replace-this"
"#;
        let (mut ui, state, mut commands) = window(1120., 2200., source);
        open_on(&mut ui, state, Section::General);
        click(&mut ui, "settings-forge-provider-entry-team-edit");
        click(&mut ui, "settings-forge-provider-entry-team-owners");
        type_text(&mut ui, "platform");
        click(&mut ui, "settings-forge-provider-entry-team-default");
        click(&mut ui, "settings-forge-provider-entry-team-save");
        let changes = written(&mut commands);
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
    fn a_successful_forge_add_closes_the_form_in_search() {
        let (mut ui, state, mut commands) = window(1100., 1200., "");
        open_on(&mut ui, state, Section::General);
        state.settings.query.set("add a forge account".into());
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-add-edit");
        for (field, value) in [("id", "Work"), ("host", "git.example")] {
            click(&mut ui, &format!("settings-forge-provider-add-{field}"));
            type_text(&mut ui, value);
        }
        click(&mut ui, "settings-forge-provider-add-save");
        let changes = written(&mut commands);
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
        assert!(shown(&ui, "settings-forge-provider-add-edit"));
        assert!(!shown(&ui, "settings-forge-provider-add-save"));
    }

    #[test]
    fn a_gateway_added_in_settings_is_available_to_the_summary_picker() {
        let (mut ui, state, mut commands) = window(1100., 6400., "");
        open_on(&mut ui, state, Section::Agents);
        state.settings.query.set("add a custom provider".into());
        settle(&mut ui);
        click(&mut ui, "settings-agent-provider-add-edit");
        for (field, input) in [
            ("id", "corp"),
            ("base_url", "https://gateway.example/v1"),
            ("model", "enterprise-model"),
        ] {
            click(&mut ui, &format!("settings-agent-provider-add-{field}"));
            type_text(&mut ui, input);
        }
        click(&mut ui, "settings-agent-provider-add-save");
        let changes = written(&mut commands);
        assert!(
            matches!(changes.as_slice(),[Setting::Provider{scope:ProviderScope::Agent,id,edit:ProviderEdit::Add(_)}] if id=="corp")
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let written_gateway = perch_core::write_settings(&path, &changes, &[]).unwrap();
        assert_eq!(
            written_gateway.config.agent.providers["corp"].gateway_model(),
            Some("enterprise-model")
        );
        state
            .settings_file
            .set(Some(file(&std::fs::read_to_string(&path).unwrap())));
        settle(&mut ui);
        assert!(shown(&ui, "settings-agent-provider-add-edit"));
        assert!(!shown(&ui, "settings-agent-provider-add-save"));
        state.settings.query.set(String::new());
        settle(&mut ui);
        pick(&mut ui, "settings-agent-summary-provider", "corp");
        assert_eq!(
            written(&mut commands),
            [Setting::AgentSummaryProvider(Some("corp".into()))]
        );
    }

    #[test]
    fn access_command_arguments_roundtrip_including_quoted_whitespace() {
        let field = ("access.header_command", "Access command", "");
        let args = serde_json::json!(["corp-auth", "team west", "", "a'b"]);
        let text = field_text(Some(&args), field.0);
        assert_eq!(
            field_value(ProviderScope::Forge, field, &text).unwrap(),
            Some(ProviderValue::List(vec![
                "corp-auth".into(),
                "team west".into(),
                "".into(),
                "a'b".into()
            ]))
        );
        assert!(field_value(ProviderScope::Forge, field, "corp-auth 'unterminated").is_err());
    }
}

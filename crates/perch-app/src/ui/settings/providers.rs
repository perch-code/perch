//! Editor for explicit source forge accounts.
use std::cell::OnceCell;
use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate};
use floem::views::{dyn_container, Decorators, Empty, Label, Stack};
use perch_core::config_edit::{
    provider_field_type, FieldType, ProviderEdit, ProviderFields, ProviderScope, ProviderValue,
};
use perch_core::{ForgeKind, RepoKey, Setting};
use serde_json::Value;

use super::{controls, Group, Page, Row};
use crate::theme;

// Key, label, placeholder. Commands use shell-style quoting solely to split
// argv; the backend executes the program directly.
type Field = (&'static str, &'static str, &'static str);

const FORGE: &[Field] = &[
    ("kind", "Forge", ""),
    ("host", "Host", ""),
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
    static KIND_CHOICES: std::sync::OnceLock<Vec<(&'static str, &'static str)>> =
        std::sync::OnceLock::new();
    Some(match key {
        "kind" => KIND_CHOICES.get_or_init(|| {
            perch_core::ForgeKind::SELECTABLE
                .iter()
                .map(|kind| (kind.settings_label(), kind.as_str()))
                .collect()
        }),
        "git_protocol" => &[("Forge default", ""), ("SSH", "ssh"), ("HTTPS", "https")],
        _ => return None,
    })
}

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
        .map(|id| provider_row(page, Some(id.clone())))
        .collect();
    for forge in page.state.forges.get() {
        if !ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(forge.id.as_str()))
        {
            let id = forge.id.to_string();
            let name = id.clone();
            let page = page.clone();
            rows.push(Row::new(
                format!("forge-implicit-{id}"),
                id,
                move || forge_status(&page, &name, true),
                || Empty::new().into_any(),
            ));
        }
    }
    rows.push(provider_row(page, None));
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Closed,
    Edit,
    Remove,
}

fn provider_row(page: &Page, id: Option<String>) -> Row {
    let slug = match &id {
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
                    let status = forge_status(&page, id, false);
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
                    Mode::Edit => form(&page, id.as_deref(), &slug, mode),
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

fn form_cli(kind: &str) -> Option<perch_core::id::ForgeCliAuth> {
    ForgeKind::SELECTABLE
        .iter()
        .find(|k| k.as_str() == kind)?
        .cli_auth()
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
    if matches!(base.as_str(), "github" | "gitlab" | "local") {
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

fn gitlab_token_url(host: &str, mount: &str) -> Option<String> {
    let host = host.trim();
    let host = RepoKey::normalize_host(if host.is_empty() {
        perch_core::GITLAB_COM
    } else {
        host
    })
    .ok()?;
    let mount = mount.trim_end_matches('/');
    perch_core::config::validate_forge_paths((!mount.is_empty()).then_some(mount), None, None)
        .ok()?;
    Some(format!(
        "https://{host}{mount}/-/user_settings/personal_access_tokens?name=Perch&scopes=api"
    ))
}

// Floem placeholders are set when the input is built. Only replace the view
// when its hint changes; the draft signal keeps the user's text.
fn draft_input(
    page: &Page,
    value: RwSignal<String>,
    hint: Memo<String>,
    submit: Rc<dyn Fn()>,
    debug: String,
) -> floem::AnyView {
    let page = page.clone();
    dyn_container(
        move || hint.get(),
        move |hint| {
            let submit = submit.clone();
            let enabled = page.clone();
            controls::entry_input(
                page.state.settings,
                move || enabled.writable(),
                value,
                &hint,
                move || submit(),
                debug.clone(),
            )
        },
    )
    .into_any()
}

fn gitlab_help(
    slug: &str,
    kind: RwSignal<String>,
    host: RwSignal<String>,
    mount: RwSignal<String>,
    shared_host: Memo<bool>,
) -> impl View {
    let token_url = Memo::new(move |_| gitlab_token_url(&host.get(), &mount.get()));
    let hint = Label::derived(move || {
        let host = RepoKey::normalize_host(host.get().trim())
            .unwrap_or_else(|_| perch_core::GITLAB_COM.into());
        if shared_host.get() {
            format!("Choose a default account to use glab auth login --hostname {host}. Set credentials for your other accounts.")
        } else {
            format!("Leave credentials blank to use glab. Sign in with glab auth login --hostname {host}.")
        }
    }).style(|s| s.font_size(theme::TEXT_META).color(theme::fg_muted()).text_wrap());
    let create_token = controls::button(
        "Create personal access token ↗",
        format!("settings-{slug}-create-token"),
        || true,
        move || {
            if let Some(url) = token_url.get_untracked() {
                crate::ui::widgets::open_in_browser(&url);
            }
        },
    )
    .style(move |s| s.apply_if(token_url.get().is_none(), |s| s.hide()));
    Stack::vertical((hint, create_token)).style(move |s| {
        s.width_full()
            .items_start()
            .gap(6.0)
            .apply_if(kind.get() != "gitlab", |s| s.hide())
    })
}

fn form(page: &Page, id: Option<&str>, slug: &str, mode: RwSignal<Mode>) -> floem::AnyView {
    let prior = id.and_then(|id| configured(page, id));
    let id_field = RwSignal::new(id.unwrap_or_default().to_owned());
    let fields: Rc<Vec<Draft>> = Rc::new(
        FORGE
            .iter()
            .chain(FORGE_ROUTING)
            .chain(FORGE_ADVANCED)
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
    let signal = |key| fields.iter().find(|f| f.field.0 == key).unwrap().value;
    let kind = signal("kind");
    let host = signal("host");
    let default_account = signal("default");
    let mount = signal("web_base_path");
    let normalized_host = Memo::new(move |_| RepoKey::normalize_host(host.get().trim()).ok());
    let shared_host = {
        let id = id.map(str::to_owned);
        let page = page.clone();
        Memo::new(move |_| {
            normalized_host.get().is_some_and(|host| {
                provider_ids(&page)
                    .into_iter()
                    .filter(|other| Some(other) != id.as_ref())
                    .any(|other| {
                        configured(&page, &other)
                            .and_then(|v| {
                                RepoKey::normalize_host(v.get("host")?.as_str()?.trim()).ok()
                            })
                            .as_deref()
                            == Some(&host)
                    })
            })
        })
    };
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
            let mut id = id_field.get_untracked().trim().to_owned();
            if !edit {
                let Some(host) = normalized_host.get_untracked() else {
                    error.set("Enter a valid forge host".into());
                    return;
                };
                let ids = provider_ids(&page);
                if id.is_empty() {
                    id = suggested_id(&host, &ids);
                } else if ids.iter().any(|name| name.eq_ignore_ascii_case(&id)) {
                    error.set(format!("Provider {id} already exists"));
                    return;
                }
            }
            let mut patch = ProviderFields::new();
            for field in fields.iter() {
                let typed = field.value.get_untracked();
                if typed == field.original {
                    continue;
                }
                match field_value(field.field, &typed) {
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
                scope: ProviderScope::Forge,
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
            if configured(&observed, &id).is_some_and(|current| Some(&current) != prior.as_ref()) {
                mode.set(Mode::Closed);
            }
        }
    });
    let mut rows = Vec::new();
    let expanded = RwSignal::new(false);
    for (index, draft) in fields.iter().enumerate() {
        if index == FORGE.len() {
            rows.push(gitlab_help(slug, kind, host, mount, shared_host).into_any());
        }
        if index == FORGE.len() + FORGE_ROUTING.len() {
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
        let (key, label, fallback) = draft.field;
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
        } else if provider_field_type(ProviderScope::Forge, key) == Some(FieldType::Bool) {
            controls::toggle(
                move || value.get() == "true",
                move || enabled.writable(),
                move |v| value.set(v.to_string()),
                debug,
            )
            .into_any()
        } else {
            let hint = Memo::new(move |_| placeholder(key, &kind.get(), &host.get(), fallback));
            draft_input(page, value, hint, submit.clone(), debug)
        };
        let row = field_row(
            move || {
                if matches!(key, "auth.token_env" | "auth.token_command")
                    && (!shared_host.get() || default_account.get() == "true")
                    && form_cli(&kind.get()).is_some_and(|cli| {
                        cli.discovers_host(normalized_host.get().as_deref().unwrap_or_default())
                    })
                {
                    format!("{label} (optional override)")
                } else {
                    label.into()
                }
            },
            input,
        );
        rows.push(
            row.style(move |s| {
                let routing = matches!(key, "owners" | "default");
                let hidden =
                    index >= FORGE.len() && !expanded.get() && !(routing && shared_host.get());
                s.apply_if(hidden, |s| s.hide())
            })
            .into_any(),
        );
        if key == "host" && !edit {
            let observed = page.clone();
            let hint = Memo::new(move |_| {
                normalized_host.get().map_or_else(
                    || "Use the host name".into(),
                    |host| suggested_id(&host, &provider_ids(&observed)),
                )
            });
            rows.push(field_row(
                || "Provider ID (optional)".into(),
                draft_input(
                    page,
                    id_field,
                    hint,
                    submit.clone(),
                    format!("settings-{slug}-id"),
                ),
            ));
        }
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
        click(&mut ui, "settings-forge-provider-entry-team-advanced");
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
        pick(&mut ui, "settings-forge-provider-add-kind", "GitLab");
        assert!(shown(&ui, "settings-forge-provider-add-create-token"));
        click(&mut ui, "settings-forge-provider-add-host");
        type_text(&mut ui, "lab.internal");
        assert!(shown(&ui, "glab auth login --hostname lab.internal"));
        assert!(!shown(&ui, "settings-forge-provider-add-owners"));
        click(&mut ui, "settings-forge-provider-add-save");
        assert_eq!(
            written(&mut commands),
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
        settle(&mut ui);
        click(&mut ui, "settings-forge-provider-add-edit");
        pick(&mut ui, "settings-forge-provider-add-kind", "GitLab");
        click(&mut ui, "settings-forge-provider-add-host");
        type_text(&mut ui, "LAB.internal");
        let owners = "settings-forge-provider-add-owners";
        let default = "settings-forge-provider-add-default";
        let advanced = "settings-forge-provider-add-advanced";
        assert!(shown(&ui, owners) && shown(&ui, default));
        assert!(rect(&ui, owners).y1 <= rect(&ui, default).y0);
        assert!(rect(&ui, default).y1 <= rect(&ui, advanced).y0);
        assert!(!shown(&ui, "Token command (optional override)"));
        click(&mut ui, default);
        assert!(shown(
            &ui,
            "Token environment variables (optional override)"
        ));
        assert!(shown(&ui, "Token command (optional override)"));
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
            gitlab_token_url("", "").as_deref(),
            Some("https://gitlab.com/-/user_settings/personal_access_tokens?name=Perch&scopes=api")
        );
        assert_eq!(gitlab_token_url("Example.ORG:8443", "/lab").as_deref(), Some("https://example.org:8443/lab/-/user_settings/personal_access_tokens?name=Perch&scopes=api"));
        assert!(gitlab_token_url("example.org@elsewhere", "").is_none());
        assert!(gitlab_token_url("example.org", "//elsewhere").is_none());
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

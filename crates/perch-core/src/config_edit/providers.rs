//! Provider records are edited as a patch of public fields. The disk table
//! also owns comments, future keys and credentials that a window never sees.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProviderScope {
    Forge,
    Agent,
}

impl ProviderScope {
    pub fn table(self) -> &'static str {
        match self {
            Self::Forge => "forge",
            Self::Agent => "agent",
        }
    }
}

pub type ProviderFields = BTreeMap<String, Option<ProviderValue>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderValue {
    Text(String),
    List(Vec<String>),
    Number(u64),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderEdit {
    Add(ProviderFields),
    Edit(ProviderFields),
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    Text,
    List,
    Number,
    Bool,
}

/// The write allowlist doubles as the UI parser's schema. In particular the
/// static token and arbitrarily named environment fields are never writable.
pub fn provider_field_type(scope: ProviderScope, key: &str) -> Option<FieldType> {
    use FieldType::*;
    Some(match (scope, key) {
        (
            _,
            "access.header_name" | "access.remediation" | "tls.ca_cert" | "tls.client_cert"
            | "tls.client_key",
        ) => Text,
        (_, "access.header_command" | "access.headers_json_command") => List,
        (_, "access.ttl_secs" | "connect_timeout_secs" | "request_timeout_secs") => Number,
        (
            ProviderScope::Forge,
            "kind"
            | "host"
            | "api_url"
            | "graphql_url"
            | "git_protocol"
            | "ssh_user"
            | "web_base_path"
            | "auth.basic_username",
        ) => Text,
        (ProviderScope::Forge, "owners" | "auth.token_env" | "auth.token_command") => List,
        (ProviderScope::Forge, "ssh_port") => Number,
        (ProviderScope::Forge, "default") => Bool,
        (
            ProviderScope::Agent,
            "adapter" | "base_url" | "model" | "auth_scheme" | "binary" | "effort",
        ) => Text,
        (
            ProviderScope::Agent,
            "models" | "token_env" | "token_command" | "args" | "env_passthrough",
        ) => List,
        (ProviderScope::Agent, "max_concurrent_runs") => Number,
        (ProviderScope::Agent, "sandbox" | "respect_user_config") => Bool,
        _ => return None,
    })
}

/// Source spelling and values for editable settings, including accounts whose
/// invalid fields kept them out of the runtime registry. Unknown fields and
/// static credentials must never be included in the Settings wire snapshot.
pub type EditableProviders = BTreeMap<ProviderScope, BTreeMap<String, serde_json::Value>>;

pub fn editable_providers(text: &str) -> EditableProviders {
    let mut scopes = EditableProviders::new();
    let Ok(doc) = text.parse::<toml::Table>() else {
        return scopes;
    };
    for scope in [ProviderScope::Forge, ProviderScope::Agent] {
        let Some(entries) = doc
            .get(scope.table())
            .and_then(|t| t.get("providers"))
            .and_then(toml::Value::as_table)
        else {
            continue;
        };
        let mut providers = BTreeMap::new();
        for (id, entry) in entries {
            let Some(table) = entry.as_table() else {
                continue;
            };
            let mut fields = serde_json::Map::new();
            for (key, value) in table {
                if matches!(key.as_str(), "auth" | "access" | "tls") {
                    if let Some(nested) = value.as_table() {
                        let safe: serde_json::Map<_, _> = nested
                            .iter()
                            .filter_map(|(name, value)| {
                                editable_value(scope, &format!("{key}.{name}"), value)
                                    .map(|v| (name.clone(), v))
                            })
                            .collect();
                        if !safe.is_empty() {
                            fields.insert(key.clone(), safe.into());
                        }
                    }
                } else if let Some(value) = editable_value(scope, key, value) {
                    fields.insert(key.clone(), value);
                }
            }
            providers.insert(id.clone(), fields.into());
        }
        scopes.insert(scope, providers);
    }
    scopes
}

fn editable_value(
    scope: ProviderScope,
    key: &str,
    value: &toml::Value,
) -> Option<serde_json::Value> {
    match provider_field_type(scope, key)? {
        FieldType::Text => value.as_str().map(Into::into),
        FieldType::Number => value.as_integer().map(Into::into),
        FieldType::Bool => value.as_bool().map(Into::into),
        FieldType::List => value
            .as_array()?
            .iter()
            .map(|v| v.as_str())
            .collect::<Option<Vec<_>>>()
            .map(Into::into),
    }
}

pub(super) fn apply_provider(
    doc: &mut DocumentMut,
    scope: ProviderScope,
    id: &str,
    edit: &ProviderEdit,
) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("Enter a provider ID".into());
    }
    let section = scope.table();
    let providers = doc
        .get(section)
        .and_then(Item::as_table_like)
        .and_then(|t| t.get("providers"))
        .and_then(Item::as_table_like);
    let existing = if providers.is_some_and(|entries| entries.contains_key(id)) {
        Some(id.to_owned())
    } else {
        let mut matches = providers
            .into_iter()
            .flat_map(|t| t.iter())
            .filter(|(name, _)| name.eq_ignore_ascii_case(id));
        let matched = matches.next().map(|(name, _)| name.to_owned());
        if matches.next().is_some() {
            return Err(format!(
                "Multiple providers match {id}. Select the exact ID to edit"
            ));
        }
        matched
    };
    let fields = match edit {
        ProviderEdit::Add(fields) => {
            if scope == ProviderScope::Forge {
                crate::ForgeId::new(id).map_err(|err| err.to_string())?;
            }
            if existing.is_some() {
                return Err(format!("Provider {id} already exists"));
            }
            fields
        }
        ProviderEdit::Edit(fields) => {
            if existing.is_none() {
                return Err(format!("Provider {id} no longer exists"));
            }
            fields
        }
        ProviderEdit::Remove => {
            let existing = existing.ok_or_else(|| format!("Provider {id} no longer exists"))?;
            let place = Place {
                repo: None,
                tables: &[],
                key: existing.into(),
                label: format!("{section}.providers.{id}"),
            };
            if let Some(left) = edit_in(
                doc.as_table_mut(),
                false,
                &[section, "providers"],
                &place,
                None,
            )? {
                put_above_header(doc, left);
            }
            return Ok(());
        }
    };
    let disk_id = existing.as_deref().unwrap_or(id);
    for (path, entry) in fields {
        let kind = provider_field_type(scope, path)
            .ok_or_else(|| format!("Unsupported {section} provider field {path}"))?;
        let value = match (kind, entry) {
            (_, None) => None,
            (FieldType::Text, Some(ProviderValue::Text(s))) => Some(Value::from(s.as_str())),
            (FieldType::Bool, Some(ProviderValue::Bool(b))) => Some(Value::from(*b)),
            (FieldType::Number, Some(ProviderValue::Number(n))) => integer(Some(*n), path)?,
            (FieldType::List, Some(ProviderValue::List(list))) => {
                Some(Value::Array(list.iter().collect()))
            }
            _ => return Err(format!("Invalid value for {path}")),
        };
        let mut tables = vec![section, "providers", disk_id];
        let key = if let Some((nested, key)) = path.split_once('.') {
            tables.push(nested);
            key
        } else {
            path
        };
        let place = Place {
            repo: None,
            tables: &[],
            key: key.to_owned().into(),
            label: format!("{section}.providers.{id}.{path}"),
        };
        if let Some(left) = edit_in(doc.as_table_mut(), false, &tables, &place, value)? {
            put_above_header(doc, left);
        }
    }
    Ok(())
}

/// Selections keep their spelling on disk. Removing one case-colliding
/// declaration can restore the selected provider through its surviving alias.
fn validate_removal(
    doc: &DocumentMut,
    before: &Config,
    after: &Config,
    scope: ProviderScope,
    id: &str,
) -> Result<(), String> {
    let section = doc.get(scope.table()).and_then(Item::as_table_like);
    let remaining = section
        .and_then(|s| s.get("providers"))
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(|t| t.iter())
        .filter(|(name, _)| name.eq_ignore_ascii_case(id))
        .count();
    let loses_reference = |value: &str, summary: bool| {
        if !value.eq_ignore_ascii_case(id) {
            return false;
        }
        match scope {
            // With three or more spellings the route was already ambiguous.
            // Allow successive removals until one valid declaration remains.
            ProviderScope::Forge => {
                remaining <= 1
                    && !after
                        .forge
                        .providers
                        .contains_key(&value.to_ascii_lowercase())
            }
            ProviderScope::Agent => match after.agent.named_provider(value) {
                Some((_, entry)) => {
                    summary
                        && !(matches!(
                            entry.adapter.to_ascii_lowercase().as_str(),
                            "http_openai" | "http_anthropic"
                        ) && entry.gateway_base_url().is_ok())
                }
                None => remaining <= 1 || before.agent.named_provider(value).is_some(),
            },
        }
    };
    for key in ["default_provider", "summary_provider"] {
        if section
            .and_then(|s| s.get(key))
            .and_then(Item::as_str)
            .is_some_and(|v| loses_reference(v, key == "summary_provider"))
        {
            return Err(format!(
                "Change {}.{key} before removing provider {id}",
                scope.table()
            ));
        }
    }
    if scope == ProviderScope::Forge {
        let table_refs = repo_elements(doc).filter_map(|repo| repo.get("forge")?.as_str());
        let inline_refs = doc
            .get("repo")
            .and_then(Item::as_array)
            .into_iter()
            .flatten()
            .filter_map(|repo| repo.as_inline_table()?.get("forge")?.as_str());
        if table_refs
            .chain(inline_refs)
            .any(|value| loses_reference(value, false))
        {
            return Err(format!(
                "A repository still uses {id}. Change its forge before removing this provider"
            ));
        }
    }
    Ok(())
}

/// Reject an edit that would silently skip a provider or invalidate another
/// account's owner/default routing.
pub(super) fn validate_changes(
    doc: &DocumentMut,
    before: &Config,
    after: &Config,
    changes: &[Setting],
) -> Result<(), String> {
    for change in changes {
        match change {
            Setting::Provider {
                scope,
                id,
                edit: ProviderEdit::Add(_) | ProviderEdit::Edit(_),
            } => {
                let available = match scope {
                    ProviderScope::Forge => {
                        after.forge.providers.contains_key(&id.to_ascii_lowercase())
                    }
                    ProviderScope::Agent => after
                        .agent
                        .providers
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case(id)),
                };
                if let Some(warning) = after.warnings.iter().find(|w| {
                    w.contains(&format!("[{}.providers.", scope.table()))
                        && !before.warnings.contains(w)
                }) {
                    return Err(warning.clone());
                }
                if !available {
                    return Err(format!("Provider {id} has incomplete or invalid settings"));
                }
            }
            Setting::Provider {
                scope,
                id,
                edit: ProviderEdit::Remove,
            } => {
                validate_removal(doc, before, after, *scope, id)?;
            }
            Setting::AgentSummaryProvider(Some(id)) if !id.trim().is_empty() => {
                let (_, provider) = after
                    .agent
                    .named_provider(id)
                    .ok_or_else(|| format!("No custom agent provider named {id}"))?;
                if !matches!(
                    provider.adapter.to_ascii_lowercase().as_str(),
                    "http_openai" | "http_anthropic"
                ) {
                    return Err("Choose an HTTP provider for summaries".into());
                }
                provider.gateway_base_url().map_err(str::to_owned)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn text(v: &str) -> Option<ProviderValue> {
        Some(ProviderValue::Text(v.into()))
    }
    fn edit(scope: ProviderScope, id: &str, edit: ProviderEdit) -> Setting {
        Setting::Provider {
            scope,
            id: id.into(),
            edit,
        }
    }

    #[test]
    fn provider_patches_preserve_the_original_table_comments_and_secret_fields() {
        let initial = r#"# leave me
[forge.providers."Work.CE"]
kind = 'gitlab'
host = 'gitlab.example' # host annotation
owners = ['old'] # routing
future = 7
[forge.providers."Work.CE".auth]
token = 'keep-this-token' # on the daemon
token_env = ["OLD_ENV"]
[forge.providers."Work.CE".extra]
anything = 42
"#;
        let change = edit(
            ProviderScope::Forge,
            "work.ce",
            ProviderEdit::Edit(BTreeMap::from([
                (
                    "owners".into(),
                    Some(ProviderValue::List(vec!["new".into()])),
                ),
                ("auth.token_env".into(), None),
                ("access.header_name".into(), text("X-Access")),
                (
                    "access.header_command".into(),
                    Some(ProviderValue::List(vec!["corp".into(), "team west".into()])),
                ),
                ("tls.ca_cert".into(), text("/srv/ca.pem")),
            ])),
        );
        let (changed, after) = edit_text(initial, &[change], &[]).unwrap();
        for kept in [
            "# leave me",
            "host = 'gitlab.example' # host annotation",
            "# routing",
            "future = 7",
            "[forge.providers.\"Work.CE\".extra]",
            "token = 'keep-this-token' # on the daemon",
        ] {
            assert!(changed.contains(kept), "{kept}: {changed}");
        }
        let account = &after.forge.providers["work.ce"];
        assert_eq!(account.owners, ["new"]);
        assert!(account.auth.token_env.is_empty());
        assert_eq!(
            account.access.as_ref().unwrap().header_command,
            ["corp", "team west"]
        );
        let view = editable_providers(&changed);
        let wire = serde_json::to_string(&view).unwrap();
        assert!(
            !wire.contains("keep-this-token")
                && !wire.contains("anything")
                && !wire.contains("future")
        );
        assert_eq!(
            view[&ProviderScope::Forge]["Work.CE"]["tls"]["ca_cert"],
            "/srv/ca.pem"
        );
        for key in ["auth.token", "tls.arbitrary", "unknown"] {
            assert!(edit_text(
                &changed,
                &[edit(
                    ProviderScope::Forge,
                    "Work.CE",
                    ProviderEdit::Edit(BTreeMap::from([(key.into(), text("plaintext"))]))
                )],
                &[]
            )
            .is_err());
        }
        assert!(edit_text(
            &changed,
            &[edit(
                ProviderScope::Forge,
                "WORK.CE",
                ProviderEdit::Add(Default::default())
            )],
            &[]
        )
        .is_err());
    }

    #[test]
    fn validation_prevents_collisions_and_preserves_inline_and_foreign_fields() {
        let initial="forge.providers.a = { kind='gitlab', host='lab.example', owners=['A'], extra=23 } # keep\n";
        let route = |owner: &str| {
            edit(
                ProviderScope::Forge,
                "second",
                ProviderEdit::Add(BTreeMap::from([
                    ("kind".into(), text("gitlab")),
                    ("host".into(), text("lab.example")),
                    (
                        "owners".into(),
                        Some(ProviderValue::List(vec![owner.into()])),
                    ),
                ])),
            )
        };
        assert!(edit_text(initial, &[route("a")], &[]).is_err());
        let (changed, after) = edit_text(initial, &[route("b")], &[]).unwrap();
        assert_eq!(after.forge.providers.len(), 2);
        let removed = edit(ProviderScope::Forge, "second", ProviderEdit::Remove);
        let (reverted, _) = edit_text(&changed, &[removed], &[]).unwrap();
        assert_eq!(initial, reverted);
        let bad = initial.replace("lab.example", "bad/host");
        let snap = editable_providers(&bad);
        assert_eq!(snap[&ProviderScope::Forge]["a"]["host"], "bad/host");
        let fix = edit(
            ProviderScope::Forge,
            "a",
            ProviderEdit::Edit(BTreeMap::from([("host".into(), text("lab.example"))])),
        );
        let (fixed, cfg) = edit_text(&bad, &[fix], &[]).unwrap();
        assert!(fixed.contains("extra=23") && fixed.contains("# keep"));
        assert_eq!(cfg.forge.providers["a"].host, "lab.example");
    }

    #[test]
    fn removing_a_provider_checks_inline_repository_references() {
        let source = "repo = [{forge = 'WORK', path = 'team/project'}]\n[forge.providers.work]\nkind = 'gitlab'\nhost = 'lab.example'\n";
        let err = edit_text(
            source,
            &[edit(ProviderScope::Forge, "work", ProviderEdit::Remove)],
            &[],
        )
        .unwrap_err();
        assert!(err.contains("repository still uses work"), "{err}");
    }

    #[test]
    fn deleting_either_colliding_forge_restores_repository_and_default_references() {
        for reference in ["Work", "work", "WORK"] {
            let source = format!(
                r#"
[forge]
default_provider = "{reference}"
[forge.providers.Work]
kind = "gitlab"
host = "upper.example"
[forge.providers.work]
kind = "gitlab"
host = "lower.example"
[[repo]]
forge = "{reference}"
path = "team/repo"
"#
            );
            assert!(Config::parse(&source).unwrap().repo.is_empty());
            for (removed, surviving_host) in [("Work", "lower.example"), ("work", "upper.example")]
            {
                let (text, config) = edit_text(
                    &source,
                    &[edit(ProviderScope::Forge, removed, ProviderEdit::Remove)],
                    &[],
                )
                .unwrap();
                assert_eq!(config.forge_by_id(reference).unwrap().host, surviving_host);
                assert_eq!(
                    config.repo[0].repo_key(&config).unwrap().host(),
                    surviving_host
                );
                assert_eq!(config.forge.default_provider.as_deref(), Some(reference));
                assert!(text.contains(&format!("forge = \"{reference}\"")));
            }
        }
    }

    #[test]
    fn deleting_either_colliding_gateway_preserves_a_resolvable_summary_and_default() {
        for reference in ["Work", "work", "WORK"] {
            let source = format!(
                r#"
[agent]
summary_provider = "{reference}"
default_provider = "{reference}"
[agent.providers.Work]
adapter = "http_openai"
base_url = "https://upper.example"
model = "one"
[agent.providers.work]
adapter = "http_openai"
base_url = "https://lower.example"
model = "two"
"#
            );
            for (removed, remaining) in [("Work", "work"), ("work", "Work")] {
                let (_, cfg) = edit_text(
                    &source,
                    &[edit(ProviderScope::Agent, removed, ProviderEdit::Remove)],
                    &[],
                )
                .unwrap();
                assert_eq!(cfg.agent.default_provider.as_deref(), Some(reference));
                let selected = cfg.agent.summary_provider.as_deref().unwrap();
                assert_eq!(selected, reference);
                assert_eq!(cfg.agent.named_provider(selected).unwrap().0, remaining);
            }
            let invalid_sibling = source.replace("https://lower.example", "invalid-url");
            assert!(edit_text(
                &invalid_sibling,
                &[edit(ProviderScope::Agent, "Work", ProviderEdit::Remove)],
                &[]
            )
            .is_err());
        }
    }

    #[test]
    fn a_summary_gateway_can_be_added_selected_updated_and_removed() {
        let create = edit(
            ProviderScope::Agent,
            "corp",
            ProviderEdit::Add(BTreeMap::from([
                ("adapter".into(), text("HTTP_ANTHROPIC")),
                ("model".into(), text("sonnet")),
                ("base_url".into(), text("https://gateway.example/company")),
                (
                    "token_env".into(),
                    Some(ProviderValue::List(vec!["AI_GATEWAY_TOKEN".into()])),
                ),
            ])),
        );
        let (source, after) = edit_text(
            "",
            &[create, Setting::AgentSummaryProvider(Some("corp".into()))],
            &[],
        )
        .unwrap();
        assert_eq!(after.agent.summary_provider.as_deref(), Some("corp"));
        let update = edit(
            ProviderScope::Agent,
            "corp",
            ProviderEdit::Edit(BTreeMap::from([("model".into(), text("replacement"))])),
        );
        let (updated, cfg) = edit_text(&source, std::slice::from_ref(&update), &[]).unwrap();
        assert_eq!(
            cfg.agent.providers["corp"].gateway_model(),
            Some("replacement")
        );
        let json = serde_json::to_string(&update).unwrap();
        assert_eq!(serde_json::from_str::<Setting>(&json).unwrap(), update);
        let remove = edit(ProviderScope::Agent, "corp", ProviderEdit::Remove);
        assert!(edit_text(&updated, std::slice::from_ref(&remove), &[]).is_err());
        let (_, cfg) = edit_text(
            &updated,
            &[Setting::AgentSummaryProvider(None), remove],
            &[],
        )
        .unwrap();
        assert!(cfg.agent.providers.is_empty());
    }
}

//! Provider records are edited as a patch of public fields. The disk table
//! also owns comments, future keys and credentials that a window never sees.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProviderScope {
    Forge,
    /// Read older wire snapshots and reject writes from the retired custom-provider form.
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
    if scope != ProviderScope::Forge {
        return None;
    }
    Some(match key {
        "kind"
        | "host"
        | "api_url"
        | "graphql_url"
        | "git_protocol"
        | "ssh_user"
        | "web_base_path"
        | "auth.basic_username"
        | "access.header_name"
        | "access.remediation"
        | "tls.ca_cert"
        | "tls.client_cert"
        | "tls.client_key" => Text,
        "owners"
        | "auth.token_env"
        | "auth.token_command"
        | "access.header_command"
        | "access.headers_json_command" => List,
        "ssh_port" | "access.ttl_secs" | "connect_timeout_secs" | "request_timeout_secs" => Number,
        "default" | "plain_http" => Bool,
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
    let scope = ProviderScope::Forge;
    let Some(entries) = doc
        .get(scope.table())
        .and_then(|t| t.get("providers"))
        .and_then(toml::Value::as_table)
    else {
        return scopes;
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
    if scope != ProviderScope::Forge {
        return Err(
            "Custom agent providers are unavailable. Choose a CLI in the Summary model menu".into(),
        );
    }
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
            crate::ForgeId::new(id).map_err(|err| err.to_string())?;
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
            if scope == ProviderScope::Forge
                && doc
                    .get("forge")
                    .and_then(Item::as_table_like)
                    .and_then(|s| s.get("default_provider"))
                    .and_then(Item::as_str)
                    .is_some_and(|value| value.eq_ignore_ascii_case(id))
            {
                let default_place = Place {
                    repo: None,
                    tables: &[],
                    key: "default_provider".into(),
                    label: "forge.default_provider".into(),
                };
                if let Some(left) =
                    edit_in(doc.as_table_mut(), false, &["forge"], &default_place, None)?
                {
                    put_above_header(doc, left);
                }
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

pub(super) fn remove_legacy_token(doc: &mut DocumentMut, id: &ForgeId) -> Result<(), String> {
    let providers = doc
        .get_mut("forge")
        .and_then(Item::as_table_like_mut)
        .and_then(|table| table.get_mut("providers"))
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("Unknown forge provider {id}"))?;
    let mut matches = providers
        .iter_mut()
        .filter(|(name, _)| name.get().eq_ignore_ascii_case(id.as_str()));
    let (_, entry) = matches
        .next()
        .ok_or_else(|| format!("Unknown forge provider {id}"))?;
    if matches.next().is_some() {
        return Err(format!("Multiple providers match {id}"));
    }
    if let Some(auth) = entry
        .as_table_like_mut()
        .and_then(|t| t.get_mut("auth"))
        .and_then(Item::as_table_like_mut)
    {
        auth.remove("token");
    }
    Ok(())
}

/// Selections keep their spelling on disk. Removing one case-colliding
/// declaration can restore the selected provider through its surviving alias.
fn validate_removal(doc: &DocumentMut, after: &Config, id: &str) -> Result<(), String> {
    let section = doc.get("forge").and_then(Item::as_table_like);
    let remaining = section
        .and_then(|s| s.get("providers"))
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(|t| t.iter())
        .filter(|(name, _)| name.eq_ignore_ascii_case(id))
        .count();
    // A third colliding spelling can be removed before the remaining two are repaired.
    if remaining > 1 || after.forge.providers.contains_key(&id.to_ascii_lowercase()) {
        return Ok(());
    }
    let table_refs = repo_elements(doc).filter_map(|repo| repo.get("forge")?.as_str());
    let inline_refs = doc
        .get("repo")
        .and_then(Item::as_array)
        .into_iter()
        .flatten()
        .filter_map(|repo| repo.as_inline_table()?.get("forge")?.as_str());
    if table_refs
        .chain(inline_refs)
        .any(|value| value.eq_ignore_ascii_case(id))
    {
        return Err(format!(
            "A repository still uses {id}. Change its forge before removing this provider"
        ));
    }
    Ok(())
}

/// Reject an edit that would silently skip a provider or invalidate another
/// account's owner/default routing.
pub(super) fn validate_changes(
    doc: &DocumentMut,
    before: &LoadedConfig,
    after: &LoadedConfig,
    changes: &[Setting],
) -> Result<(), String> {
    for change in changes {
        match change {
            Setting::Provider {
                scope,
                id,
                edit: ProviderEdit::Add(_) | ProviderEdit::Edit(_),
            } => {
                let available = after
                    .config
                    .forge
                    .providers
                    .contains_key(&id.to_ascii_lowercase());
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
                id,
                edit: ProviderEdit::Remove,
                ..
            } => {
                validate_removal(doc, &after.config, id)?;
            }
            Setting::ForgeToken { id, .. }
                if !after.config.forge.providers.contains_key(id.as_str()) =>
            {
                return Err(format!("Provider {id} has incomplete or invalid settings"));
            }
            Setting::AgentSummaryProvider(Some(id)) if crate::AgentBackend::parse(id).is_none() => {
                return Err("Choose claude-code, codex, gemini, or opencode for summaries".into());
            }
            Setting::AgentReviewConsolidationProvider(Some(id))
                if crate::AgentBackend::parse(id).is_none() =>
            {
                return Err(
                    "Choose claude-code, codex, gemini, or opencode for review consolidation"
                        .into(),
                );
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
        assert_eq!(account.routing.owners, ["new"]);
        assert!(account.connection.auth.token_env.is_empty());
        assert_eq!(
            account.connection.access.as_ref().unwrap().header_command,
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
                        "auth.token_env".into(),
                        Some(ProviderValue::List(vec!["LAB_SECOND".into()])),
                    ),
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
        assert_eq!(cfg.forge.providers["a"].connection.host, "lab.example");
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
                assert_eq!(
                    config.forge_by_id(reference).unwrap().connection.host,
                    surviving_host
                );
                assert_eq!(
                    config.repo[0].repo_key(&config).unwrap().host(),
                    surviving_host
                );
                assert!(!text.contains("default_provider"));
                assert!(text.contains(&format!("forge = \"{reference}\"")));
            }
        }
        let sole = "[forge]\ndefault_provider = 'solo'\n[forge.providers.solo]\nkind = 'gitlab'\nhost = 'lab.example'\n";
        let (cleaned, after) = edit_text(
            sole,
            &[edit(ProviderScope::Forge, "solo", ProviderEdit::Remove)],
            &[],
        )
        .unwrap();
        assert!(!cleaned.contains("default_provider"), "{cleaned}");
        assert!(after.forge.providers.is_empty());
    }

    #[test]
    fn selecting_a_cli_preserves_legacy_custom_provider_toml_and_summary_preferences() {
        let original = r#"[agent]
summary_provider = "corp"
summary_model = "team-model"
summary_effort = "high"

[agent.providers.corp]
adapter = "http_openai"
base_url = "https://gateway.example/v1" # kept locally
token_command = ["old-helper", "token"]
"#;
        assert!(!editable_providers(original).contains_key(&ProviderScope::Agent));
        for cli in crate::AgentBackend::ALL {
            let id = cli.name();
            let (updated, cfg) = edit_text(
                original,
                &[Setting::AgentSummaryProvider(Some(id.into()))],
                &[],
            )
            .unwrap();
            assert_eq!(cfg.agent.summary_provider.as_deref(), Some(id));
            assert_eq!(cfg.agent.summary_model.as_deref(), Some("team-model"));
            assert_eq!(cfg.agent.summary_effort.as_deref(), Some("high"));
            assert_eq!(
                updated,
                original.replacen(
                    "summary_provider = \"corp\"",
                    &format!("summary_provider = \"{id}\""),
                    1
                )
            );
            let (_, automatic) =
                edit_text(&updated, &[Setting::AgentSummaryProvider(None)], &[]).unwrap();
            assert!(automatic.agent.summary_provider.is_none());
        }
        for refused in [
            Setting::AgentSummaryProvider(Some("corp".into())),
            edit(ProviderScope::Agent, "corp", ProviderEdit::Remove),
            edit(
                ProviderScope::Agent,
                "new",
                ProviderEdit::Add(Default::default()),
            ),
        ] {
            assert!(edit_text(original, &[refused], &[]).is_err());
        }
    }

    #[test]
    fn review_consolidation_settings_write_validate_and_clear() {
        let (updated, cfg) = edit_text(
            "",
            &[
                Setting::AgentReviewConsolidationProvider(Some("gemini".into())),
                Setting::AgentReviewConsolidationModel(Some("gemini-4-neon".into())),
                Setting::AgentReviewConsolidationEffort(Some("high".into())),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(
            cfg.agent.review_consolidation_provider.as_deref(),
            Some("gemini")
        );
        assert_eq!(
            cfg.agent.review_consolidation_model.as_deref(),
            Some("gemini-4-neon")
        );
        assert_eq!(
            cfg.agent.review_consolidation_effort.as_deref(),
            Some("high")
        );

        let (_, cleared) = edit_text(
            &updated,
            &[
                Setting::AgentReviewConsolidationProvider(None),
                Setting::AgentReviewConsolidationModel(None),
                Setting::AgentReviewConsolidationEffort(None),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(cleared.agent.review_consolidation_provider, None);
        assert_eq!(cleared.agent.review_consolidation_model, None);
        assert_eq!(cleared.agent.review_consolidation_effort, None);

        assert!(edit_text(
            "",
            &[Setting::AgentReviewConsolidationProvider(Some(
                "unknown-cli".into()
            ))],
            &[],
        )
        .is_err());
    }
}

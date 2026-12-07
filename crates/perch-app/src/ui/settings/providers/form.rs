//! Presets supply the connection defaults. Only explicitly edited fields go
//! into a provider patch, and the write-only token travels as a separate setting.
use super::*;
use floem::reactive::{Effect, Memo};
use perch_core::config::{allows_plain_http, forge_uses_plain_http};
use perch_core::{ForgeId, WriteOnlyToken};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Preset {
    label: &'static str,
    kind: &'static str,
    host: &'static str,
}

const PRESETS: [Preset; 6] = [
    Preset {
        label: "GitHub Enterprise",
        kind: "github",
        host: "",
    },
    Preset {
        label: "Self-hosted GitLab",
        kind: "gitlab",
        host: "",
    },
    Preset {
        label: "Bitbucket Cloud",
        kind: "bitbucket_cloud",
        host: "bitbucket.org",
    },
    Preset {
        label: "Bitbucket Data Center",
        kind: "bitbucket_data_center",
        host: "",
    },
    Preset {
        label: "GitHub.com",
        kind: "github",
        host: "github.com",
    },
    Preset {
        label: "GitLab.com",
        kind: "gitlab",
        host: "gitlab.com",
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Cli,
    Token,
    Source,
}

impl Method {
    fn label(self, kind: &str) -> String {
        match self {
            Self::Cli => form_cli(kind).map_or("CLI".into(), |cli| {
                format!("CLI ({})", cli.token_command[0])
            }),
            Self::Token => "Access token".into(),
            Self::Source => "Env var or command".into(),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TokenEdit {
    Keep,
    Replace,
    Clear,
}

pub(super) fn token_url(kind: &str, host: &str, mount: &str, plain_http: bool) -> Option<String> {
    if kind == "bitbucket_cloud" {
        return Some("https://id.atlassian.com/manage-profile/security/api-tokens".into());
    }
    let host = RepoKey::normalize_host(host.trim()).ok()?;
    let mount = mount.trim();
    perch_core::config::validate_forge_paths((!mount.is_empty()).then_some(mount), None, None)
        .ok()?;
    let mount = mount.trim_end_matches('/');
    let path = match kind {
        "gitlab" => "/-/user_settings/personal_access_tokens?name=Perch&scopes=api",
        "github" => "/settings/tokens/new?description=Perch&scopes=repo,read:org,notifications",
        "bitbucket_data_center" => "/account",
        _ => return None,
    };
    let scheme = if plain_http && allows_plain_http(form_kind(kind)?, &host) {
        "http"
    } else {
        "https"
    };
    Some(format!("{scheme}://{host}{mount}{path}"))
}

fn scopes(kind: &str) -> &'static str {
    match kind {
        "gitlab" => "Select the api scope.",
        "github" => "Select repo, read:org and notifications.",
        "bitbucket_cloud" => "Select read:user:bitbucket, read:workspace:bitbucket, read:repository:bitbucket and read:pullrequest:bitbucket. Add write:pullrequest:bitbucket for pull request actions and write:repository:bitbucket to push.",
        "bitbucket_data_center" => "Under Manage account → HTTP access tokens, select Repository read or write.",
        _ => "",
    }
}

fn hint(text: impl Fn() -> String + 'static) -> impl View {
    Label::derived(text).style(|s| {
        s.font_size(theme::TEXT_META)
            .color(theme::fg_muted())
            .text_wrap()
    })
}

fn configured_on_host(page: &Page, id: &str, host: &str) -> bool {
    configured(page, id)
        .and_then(|entry| RepoKey::normalize_host(entry.get("host")?.as_str()?.trim()).ok())
        .as_deref()
        == Some(host)
}

/// Declaring any account on a host suppresses the synthesized account for it,
/// including a GitHub Enterprise account supplied by legacy `github_host`.
#[derive(Clone, PartialEq)]
struct ImplicitAccount {
    id: String,
    configured_login: bool,
}

impl ImplicitAccount {
    fn suggested_id(existing: Option<Self>, host: &str, ids: &[String]) -> String {
        match existing {
            Some(account) if !account.configured_login => account.id,
            _ => suggested_id(host, ids),
        }
    }
}

struct Form {
    page: Page,
    slug: String,
    fields: Vec<Draft>,
    id: RwSignal<String>,
    method: Memo<Method>,
    selected: RwSignal<Option<Method>>,
    token: RwSignal<String>,
    token_edit: RwSignal<TokenEdit>,
    existing: Memo<Option<ImplicitAccount>>,
    saved: bool,
    original_source: bool,
    editing: bool,
    mode: RwSignal<Mode>,
    error: RwSignal<String>,
    submitted: RwSignal<Option<u64>>,
}

impl Form {
    fn signal(&self, key: &str) -> RwSignal<String> {
        self.fields
            .iter()
            .find(|field| field.field.0 == key)
            .unwrap()
            .value
    }

    fn plain_http(&self) -> bool {
        let host = self.signal("host").get();
        let setting = self.signal("plain_http").get().parse().ok();
        let api = self.signal("api_url").get();
        form_kind(&self.signal("kind").get())
            .is_some_and(|kind| forge_uses_plain_http(kind, host.trim(), setting, Some(api.trim())))
    }

    fn submit(&self) {
        if !self.page.writable() {
            return;
        }
        if let Err(error) = self.write() {
            self.error.set(error);
        }
    }

    fn write(&self) -> Result<(), String> {
        let host = self.signal("host").get_untracked();
        let host = RepoKey::normalize_host(host.trim()).map_err(|_| "Enter a valid forge host")?;
        let ids = provider_ids(&self.page);
        let existing = self.existing.get_untracked();
        let mut id = self.id.get_untracked().trim().to_owned();
        if id.is_empty() {
            id = ImplicitAccount::suggested_id(existing.clone(), &host, &ids);
        } else if !self.editing && ids.iter().any(|name| name.eq_ignore_ascii_case(&id)) {
            return Err(format!("Provider {id} already exists"));
        }
        let forge_id = ForgeId::new(&id).map_err(|e| e.to_string())?;
        let method = self.method.get_untracked();
        let plain_http_allowed = form_kind(&self.signal("kind").get_untracked())
            .is_some_and(|kind| allows_plain_http(kind, &host));
        let mut patch = ProviderFields::new();
        for field in &self.fields {
            let key = field.field.0;
            let value = if (key == "plain_http" && !plain_http_allowed)
                || (method != Method::Source
                    && matches!(key, "auth.token_env" | "auth.token_command"))
            {
                String::new()
            } else {
                field.value.get_untracked()
            };
            if value != field.original {
                patch.insert(key.to_owned(), field_value(field.field, &value)?);
            }
        }

        let mut changes = Vec::new();
        if let Some(existing) = existing.filter(|account| account.configured_login) {
            if existing.id.eq_ignore_ascii_case(&id) {
                return Err(format!(
                    "Provider {id} already exists. Choose another ID for this account."
                ));
            }
            let mut fields = ProviderFields::from([
                (
                    "kind".into(),
                    Some(ProviderValue::Text(self.signal("kind").get_untracked())),
                ),
                ("host".into(), Some(ProviderValue::Text(host))),
            ]);
            if self.signal("default").get_untracked() != "true" {
                fields.insert("default".into(), Some(ProviderValue::Bool(true)));
            }
            changes.push(Setting::Provider {
                scope: ProviderScope::Forge,
                id: existing.id,
                edit: ProviderEdit::Add(fields),
            });
        }
        if !self.editing || !patch.is_empty() {
            changes.push(Setting::Provider {
                scope: ProviderScope::Forge,
                id: id.clone(),
                edit: if self.editing {
                    ProviderEdit::Edit(patch)
                } else {
                    ProviderEdit::Add(patch)
                },
            });
        }
        let token_change = match (method, self.token_edit.get_untracked()) {
            (Method::Token, TokenEdit::Replace) => {
                let token = self.token.with_untracked(|s| s.trim().to_owned());
                if !token.is_empty() {
                    Some(Some(WriteOnlyToken::new(token)))
                } else if self.editing && !self.saved && self.selected.get_untracked().is_none() {
                    // Keep an unconfigured account while editing unrelated fields.
                    None
                } else {
                    return Err("Enter an access token".into());
                }
            }
            (Method::Token, TokenEdit::Clear) => Some(None),
            (Method::Cli, _) if self.saved => Some(None),
            (Method::Source, _) if self.saved && !self.original_source => Some(None),
            _ => None,
        };
        if method == Method::Source
            && ["auth.token_env", "auth.token_command"]
                .iter()
                .all(|key| self.signal(key).with_untracked(|v| v.trim().is_empty()))
        {
            return Err("Enter a token environment variable or command".into());
        }

        if let Some(token) = token_change {
            changes.push(Setting::ForgeToken {
                id: forge_id,
                token,
            });
        }
        self.error.set(String::new());
        if changes.is_empty() {
            self.mode.set(Mode::Closed);
        } else {
            let request = self.page.backend.write_settings_tracked(changes)?;
            self.submitted.set(Some(request));
        }
        Ok(())
    }

    fn field(self: &Rc<Self>, key: &'static str) -> floem::AnyView {
        let field = self.fields.iter().find(|d| d.field.0 == key).unwrap();
        let (_, label, fallback) = field.field;
        let value = field.value;
        let enabled = self.page.clone();
        let debug = format!("settings-{}-{key}", self.slug);
        let input = match key {
            "default" | "plain_http" => {
                let form = self.clone();
                controls::toggle(
                    move || {
                        if key == "plain_http" {
                            form.plain_http()
                        } else {
                            value.get() == "true"
                        }
                    },
                    move || enabled.writable(),
                    move |v| value.set(v.to_string()),
                    debug,
                )
                .into_any()
            }
            "git_protocol" => {
                const OPTIONS: [(&str, &str); 3] =
                    [("Forge default", ""), ("SSH", "ssh"), ("HTTPS", "https")];
                controls::select(
                    move || {
                        OPTIONS
                            .iter()
                            .find(|(_, v)| *v == value.get())
                            .map_or("Forge default", |(s, _)| s)
                            .to_string()
                    },
                    move || {
                        controls::choices(
                            OPTIONS
                                .iter()
                                .map(|(s, v)| (s.to_string(), v.to_string()))
                                .collect(),
                            &value.get_untracked(),
                            Rc::new(move |s| value.set(s)),
                        )
                    },
                    move || enabled.writable(),
                    debug,
                )
                .into_any()
            }
            _ => {
                let kind = self.signal("kind");
                let host = self.signal("host");
                let hint = Memo::new(move |_| placeholder(key, &kind.get(), &host.get(), fallback));
                self.input(value, hint, debug)
            }
        };
        field_row(move || label.into(), input)
    }

    fn input(
        self: &Rc<Self>,
        value: RwSignal<String>,
        hint: Memo<String>,
        debug: String,
    ) -> floem::AnyView {
        let form = self.clone();
        dyn_container(
            move || hint.get(),
            move |hint| {
                let submit = form.clone();
                let enabled = form.page.clone();
                controls::entry_input(
                    form.page.state.settings,
                    move || enabled.writable(),
                    value,
                    &hint,
                    move || submit.submit(),
                    debug.clone(),
                )
            },
        )
        .into_any()
    }

    fn routing(self: &Rc<Self>, visible: impl Fn() -> bool + 'static) -> floem::AnyView {
        let form = self.clone();
        dyn_container(visible, move |visible| {
            if visible {
                Stack::vertical_from_iter(FORGE_ROUTING.iter().map(|f| form.field(f.0)))
                    .style(|s| s.width_full().gap(8.))
                    .into_any()
            } else {
                Empty::new().style(|s| s.hide()).into_any()
            }
        })
        .into_any()
    }

    fn preset_picker(
        self: &Rc<Self>,
        preset: RwSignal<Option<Preset>>,
        locked: bool,
    ) -> floem::AnyView {
        let form = self.clone();
        let kind = self.signal("kind");
        let host = self.signal("host");
        let pick = Rc::new(move |next: Option<Preset>| {
            let Some(next) = next.filter(|next| Some(*next) != preset.get_untracked()) else {
                return;
            };
            Effect::batch(|| {
                // Transport overrides and credentials belong to the previous forge.
                for draft in &form.fields {
                    draft.value.set(String::new());
                }
                form.id.set(String::new());
                form.error.set(String::new());
                form.token.set(String::new());
                form.selected.set(None);
                kind.set(next.kind.into());
                host.set(next.host.into());
                preset.set(Some(next));
            });
        });
        let page = self.page.clone();
        let select = controls::select(
            move || preset.get().map_or_else(|| kind.get(), |p| p.label.into()),
            move || {
                controls::choices(
                    PRESETS.iter().map(|p| (p.label.into(), Some(*p))).collect(),
                    &preset.get_untracked(),
                    pick.clone(),
                )
            },
            move || !locked && page.writable(),
            format!("settings-{}-kind", self.slug),
        );
        field_row(|| "Forge".into(), select.into_any())
    }

    fn auth_picker(&self) -> floem::AnyView {
        let kind = self.signal("kind");
        let method = self.method;
        let selected = self.selected;
        let token = self.token;
        let page = self.page.clone();
        let select = controls::select(
            move || method.get().label(&kind.get()),
            move || {
                let kind = kind.get_untracked();
                let choices = [Method::Cli, Method::Token, Method::Source]
                    .into_iter()
                    .filter(|m| *m != Method::Cli || form_cli(&kind).is_some())
                    .map(|m| (m.label(&kind), m))
                    .collect();
                controls::choices(
                    choices,
                    &method.get_untracked(),
                    Rc::new(move |next| {
                        if next != Method::Token {
                            token.set(String::new());
                        }
                        selected.set(Some(next));
                    }),
                )
            },
            move || page.writable(),
            format!("settings-{}-auth-method", self.slug),
        );
        field_row(|| "Authentication".into(), select.into_any())
    }

    fn cli_hint(&self, shared: Memo<bool>) -> floem::AnyView {
        let kind = self.signal("kind");
        let host = self.signal("host");
        let default = self.signal("default");
        let state = self.page.state;
        let method = self.method;
        let text = move || {
            if shared.get() && default.get() != "true" {
                return "Choose this account as the default for CLI sign-in, or supply its own credentials.".into();
            }
            let Some(cli) = form_cli(&kind.get()) else {
                return String::new();
            };
            let cli_name = cli.token_command[0];
            let host = RepoKey::normalize_host(host.get().trim()).ok();
            let user = state.settings_file.with(|file| {
                file.as_ref()?
                    .detected_cli_hosts
                    .iter()
                    .find(|entry| entry.cli == cli_name && Some(&entry.host) == host.as_ref())
                    .map(|entry| entry.user.clone())
            });
            if let Some(user) = user {
                let user = user.map(|user| format!(" as {user}")).unwrap_or_default();
                return format!("Found in {cli_name}{user} · ready to connect");
            }
            let host = host.unwrap_or_else(|| placeholder("host", &kind.get(), "", ""));
            let engine = state
                .place
                .get()
                .host()
                .unwrap_or_else(|| perch_engine::host::HERE.into());
            format!("Sign in on {engine} with {cli_name} auth login --hostname {host}")
        };
        hint(text)
            .style(move |s| s.apply_if(method.get() != Method::Cli, |s| s.hide()))
            .into_any()
    }

    fn token_controls(self: &Rc<Self>) -> impl View {
        let kind = self.signal("kind");
        let host = self.signal("host");
        let mount = self.signal("web_base_path");
        let form = self.clone();
        let url = Memo::new(move |_| {
            token_url(&kind.get(), &host.get(), &mount.get(), form.plain_http())
        });
        let edit = self.token_edit;
        let token = self.token;
        let submit = self.clone();
        let enabled = self.page.clone();
        let input = controls::secret_input(
            self.page.state.settings,
            move || enabled.writable(),
            token,
            move || submit.submit(),
            format!("settings-{}-token-input", self.slug),
        );
        let enabled = self.page.clone();
        let replace = controls::button(
            "Replace",
            format!("settings-{}-replace", self.slug),
            move || enabled.writable(),
            move || edit.set(TokenEdit::Replace),
        );
        let enabled = self.page.clone();
        let clear = controls::button(
            "Clear",
            format!("settings-{}-clear", self.slug),
            move || enabled.writable(),
            move || {
                token.set(String::new());
                edit.set(TokenEdit::Clear);
            },
        );
        Stack::vertical((
            field_row(|| "Access token".into(), input.into_any())
                .style(move |s| s.apply_if(edit.get() != TokenEdit::Replace, |s| s.hide())),
            Stack::horizontal((
                hint(move || {
                    if edit.get() == TokenEdit::Clear {
                        "Token will be cleared on Save".into()
                    } else {
                        "Token saved".into()
                    }
                }),
                replace,
                clear.style(move |s| s.apply_if(edit.get() == TokenEdit::Clear, |s| s.hide())),
            ))
            .style(move |s| {
                s.items_center()
                    .gap(8.)
                    .apply_if(edit.get() == TokenEdit::Replace, |s| s.hide())
            }),
            hint(move || scopes(&kind.get()).into()),
            controls::button(
                "Create token ↗",
                format!("settings-{}-create-token", self.slug),
                move || url.get().is_some(),
                move || {
                    if let Some(url) = url.get_untracked() {
                        crate::ui::widgets::open_in_browser(&url);
                    }
                },
            ),
        ))
        .style(|s| s.width_full().items_start().gap(6.))
    }
}

pub(super) fn form(
    page: &Page,
    id: Option<&str>,
    implicit: Option<ForgeKind>,
    slug: &str,
    mode: RwSignal<Mode>,
) -> floem::AnyView {
    let prior = id.and_then(|id| configured(page, id));
    let editing = id.is_some() && implicit.is_none();
    let initial_kind = implicit
        .map(ForgeKind::as_str)
        .or_else(|| prior.as_ref()?.get("kind")?.as_str())
        .unwrap_or("github");
    let initial_host = implicit
        .and_then(ForgeKind::cli_auth)
        .map(|c| c.public_host)
        .or_else(|| prior.as_ref()?.get("host")?.as_str())
        .unwrap_or("");
    let initial_preset = PRESETS
        .iter()
        .find(|p| p.kind == initial_kind && p.host.eq_ignore_ascii_case(initial_host))
        .or_else(|| PRESETS.iter().find(|p| p.kind == initial_kind))
        .copied();
    let preset = RwSignal::new(initial_preset);
    let fields: Vec<_> = FORGE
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
            let initial = match key {
                "kind" => initial_kind,
                "host" => initial_host,
                _ => &original,
            };
            Draft {
                field,
                value: RwSignal::new(initial.into()),
                original,
            }
        })
        .collect();
    let signal = |key| fields.iter().find(|d| d.field.0 == key).unwrap().value;
    let kind = signal("kind");
    let host = signal("host");
    let default = signal("default");
    let env = signal("auth.token_env");
    let command = signal("auth.token_command");
    let id_field = RwSignal::new(id.unwrap_or_default().to_owned());
    let existing = {
        let page = page.clone();
        let adding = id.is_none();
        Memo::new(move |_| {
            if !adding {
                return None;
            }
            let kind = kind.get();
            let host = RepoKey::normalize_host(host.get().trim()).ok()?;
            let ids = provider_ids(&page);
            if ids.iter().any(|id| configured_on_host(&page, id, &host)) {
                return None;
            }
            page.state.forges.with(|forges| {
                let forge = forges.iter().find(|f| {
                    f.host == host
                        && f.kind.as_str() == kind
                        && f.kind.cli_auth().is_some()
                        && !ids.iter().any(|id| id.eq_ignore_ascii_case(f.id.as_str()))
                })?;
                Some(ImplicitAccount {
                    id: forge.id.to_string(),
                    configured_login: !matches!(
                        forge.auth_status,
                        perch_forge::ForgeAuthStatus::Unconfigured
                    ),
                })
            })
        })
    };
    let shared = {
        let id = id.map(str::to_owned);
        let page = page.clone();
        Memo::new(move |_| {
            if existing
                .get()
                .is_some_and(|account| account.configured_login)
            {
                return true;
            }
            RepoKey::normalize_host(host.get().trim()).is_ok_and(|host| {
                provider_ids(&page)
                    .into_iter()
                    .filter(|other| Some(other) != id.as_ref())
                    .any(|other| configured_on_host(&page, &other, &host))
            })
        })
    };
    let saved = id.and_then(|id| ForgeId::new(id).ok()).is_some_and(|id| {
        page.with_config(|c| {
            c.forge.saved_token_accounts.contains(&id)
                || c.forge.config_token_accounts.contains(&id)
        })
    });
    let original_source = !env.get_untracked().is_empty() || !command.get_untracked().is_empty();
    let selected = RwSignal::new(if original_source {
        Some(Method::Source)
    } else if saved || implicit.is_some() {
        Some(Method::Token)
    } else {
        None
    });
    let token = RwSignal::new(String::new());
    let method = Memo::new(move |_| {
        selected.get().unwrap_or_else(|| {
            if token.with(String::is_empty)
                && form_cli(&kind.get()).is_some()
                && (!shared.get() || default.get() == "true")
            {
                Method::Cli
            } else {
                Method::Token
            }
        })
    });
    let form = Rc::new(Form {
        page: page.clone(),
        slug: slug.into(),
        fields,
        id: id_field,
        method,
        selected,
        token,
        token_edit: RwSignal::new(if saved {
            TokenEdit::Keep
        } else {
            TokenEdit::Replace
        }),
        existing,
        saved,
        original_source,
        editing,
        mode,
        error: RwSignal::new(String::new()),
        submitted: RwSignal::new(None),
    });
    let confirmed = page.state.settings.confirmed_write;
    let submitted = form.submitted;
    Effect::new(move |_| {
        if submitted
            .get()
            .is_some_and(|request| confirmed.get() == Some(request))
        {
            mode.set(Mode::Closed);
        }
    });

    let mut rows = Vec::new();
    rows.push(form.preset_picker(preset, id.is_some()));
    rows.push(
        form.field("host")
            .style(move |s| {
                s.apply_if(
                    preset.get().is_some_and(|p| {
                        !p.host.is_empty() && p.host.eq_ignore_ascii_case(host.get().trim())
                    }),
                    |s| s.hide(),
                )
            })
            .into_any(),
    );
    let email_help = hint(|| {
        "Leave blank to use a workspace or repository access token with Bearer authentication."
            .into()
    });
    rows.push(
        Stack::vertical((form.field("auth.basic_username"), email_help))
            .style(move |s| {
                s.width_full()
                    .gap(4.)
                    .apply_if(kind.get() != "bitbucket_cloud", |s| s.hide())
            })
            .into_any(),
    );
    rows.push(form.auth_picker());
    rows.push(form.cli_hint(shared));
    rows.push(
        form.token_controls()
            .style(move |s| s.apply_if(method.get() != Method::Token, |s| s.hide()))
            .into_any(),
    );
    for key in ["auth.token_env", "auth.token_command"] {
        rows.push(
            form.field(key)
                .style(move |s| s.apply_if(method.get() != Method::Source, |s| s.hide()))
                .into_any(),
        );
    }

    let expanded = RwSignal::new(false);
    rows.push(form.routing(move || shared.get()));
    rows.push(
        crate::ui::widgets::action_button(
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
        )
        .into_any(),
    );
    let mut advanced = Vec::new();
    if !editing && implicit.is_none() {
        let page = page.clone();
        let hint = Memo::new(move |_| {
            RepoKey::normalize_host(host.get().trim()).map_or_else(
                |_| "Use the host name".into(),
                |host| ImplicitAccount::suggested_id(existing.get(), &host, &provider_ids(&page)),
            )
        });
        advanced.push(field_row(
            || "Provider ID (optional)".into(),
            form.input(form.id, hint, format!("settings-{slug}-id")),
        ));
    }
    advanced.push(form.routing(move || !shared.get()));
    advanced.extend(FORGE_ADVANCED.iter().chain(TRANSPORT).map(|&(key, _, _)| {
        form.field(key)
            .style(move |s| {
                let kind = form_kind(&kind.get());
                let show = match key {
                    "graphql_url" => kind.is_some_and(ForgeKind::supports_graphql_url),
                    "plain_http" => kind.is_some_and(|kind| allows_plain_http(kind, &host.get())),
                    _ => true,
                };
                s.apply_if(!show, |s| s.hide())
            })
            .into_any()
    }));
    rows.push(
        Stack::vertical_from_iter(advanced)
            .style(move |s| {
                s.width_full()
                    .gap(8.)
                    .apply_if(!expanded.get(), |s| s.hide())
            })
            .into_any(),
    );
    let error = form.error;
    rows.push(
        hint(move || error.get())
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
                move || form.submit(),
            ),
            controls::button(
                "Cancel",
                format!("settings-{slug}-cancel"),
                || true,
                move || mode.set(Mode::Closed),
            ),
        ))
        .style(|s| s.gap(8.))
        .into_any(),
    );
    Stack::vertical_from_iter(rows)
        .on_cleanup(move || {
            token.try_update(String::clear);
        })
        .style(|s| s.width_full().gap(8.))
        .into_any()
}

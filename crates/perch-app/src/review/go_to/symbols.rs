//! Quick Open's two symbol sources. Only workspace queries go over the
//! wire as the reader types. The active file already has a full outline.

use std::cmp::Reverse;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use floem::reactive::{Effect, Memo, SignalGet, SignalUpdate, SignalWith};
use perch_lsp::client::{SymbolInfo, WorkspaceSymbol};
use perch_lsp::lsp_types::SymbolKind;
use perch_lsp::{ServerKind, Status};

use super::{
    lower, merged, GoTo, Hit, Matcher, Pick, Prepared, Results, Score, Section, MAX_PICKS,
    PATH_SCORE,
};
use crate::backend::Backend;
use crate::review::model::ReviewState;
use crate::review::{search, sticky};
use crate::state::AppState;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct WorkspaceKey {
    navigation_id: u64,
    scope_gen: Option<u64>,
    servers: [Option<bool>; ServerKind::ALL.len()],
    name: String,
}

#[derive(Clone)]
pub(super) struct WorkspaceCache {
    key: WorkspaceKey,
    symbols: Arc<Vec<WorkspaceSymbol>>,
}

impl GoTo {
    fn current(self, token: u64) -> bool {
        self.open.try_get_untracked() == Some(true) && self.symbol_token.get_untracked() == token
    }

    fn cancel_workspace(self) {
        if self.workspace_pending.with_untracked(Option::is_some) {
            self.workspace_pending.set(None);
        }
        let token = self.symbol_token.get_untracked().wrapping_add(1);
        self.symbol_token.set(token);
    }

    pub(super) fn clear_workspace(self) {
        self.workspace_pending.set(None);
        self.workspace_cache.set(None);
    }

    pub(crate) fn finish_symbols(self, token: u64, symbols: Vec<WorkspaceSymbol>) {
        if !self.current(token) {
            return;
        }
        let pending_key = self
            .workspace_pending
            .try_update(|pending| pending.take_if(|(t, _)| *t == token).map(|(_, key)| key))
            .flatten();
        let symbols = Arc::new(symbols);
        if let Some(key) = pending_key {
            self.workspace_cache.set(Some(WorkspaceCache {
                key,
                symbols: symbols.clone(),
            }));
        }
        let query = self.query.get_untracked();
        let Some(filter) = query.strip_prefix('#') else {
            return;
        };
        let results = matches(
            filter,
            Section::Workspace,
            false,
            symbols.iter().map(|s| (s.path.as_str(), &s.symbol)),
        );
        self.results.set(results.into());
    }
}

/// Keep indexing progress from restarting a search at every percentage
/// point. Ask again when another server joins or finishes indexing.
pub(super) fn search(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
) -> impl Fn(&str) -> Option<Results> {
    let go = state.go_to;
    let servers = Memo::new(move |_| {
        state.lsp_status.with(|statuses| {
            ServerKind::ALL.map(|kind| {
                statuses
                    .get(kind)
                    .filter(|s| s.is_usable())
                    .map(|s| *s == Status::Ready)
            })
        })
    });
    // Hash only on entering @ or changing the file, never per letter.
    let in_file = Memo::new(move |_| go.query.with(|q| q.starts_with('@')));
    let document = Memo::new(move |_| {
        if !in_file.get() {
            return None;
        }
        let file = state.active_file().filter(|f| !f.truncated)?;
        Some((
            file.path.clone(),
            sticky::file_lines_hash(&file),
            sticky::pins_base(&file),
        ))
    });
    let outline = Memo::new(move |_| {
        let (path, hash, _) = document.get()?;
        state
            .symbols
            .with(|all| all.get(&path).filter(|o| o.lines == hash).cloned())
    });
    // A restored file can be open behind Conversation without a mounted
    // editor to ask for its outline when the server becomes ready.
    let missing = Memo::new(move |_| {
        let (path, hash, _) = document.get()?;
        let kind = ServerKind::for_path(&path)?;
        let ready = state.lsp_status.with(|s| {
            s.get(kind)
                .filter(|s| s.is_usable())
                .map(|s| *s == Status::Ready)
        })?;
        let needs_outline =
            outline.with(|o| o.as_ref().is_none_or(|o| ready && o.symbols.is_empty()));
        needs_outline.then_some((path, hash, ready))
    });
    let for_outline = backend.clone();
    Effect::new(move |_| {
        if missing.get().is_some() {
            if let Some(file) = Effect::untrack(|| state.active_file()) {
                sticky::request_outline(&for_outline, &file);
            }
        }
    });
    move |query| {
        if let Some(filter) = query.strip_prefix('#') {
            let active_servers = servers.get();
            if !active_servers.iter().any(Option::is_some) {
                go.cancel_workspace();
                return Some(Results::note(
                    "No language server is ready for this checkout",
                ));
            }
            let Some(navigation_id) = search::checkout(app, state) else {
                go.cancel_workspace();
                return Some(Results::note("Waiting for checkout…"));
            };
            let scope_gen = state.scope_gen.get();
            let (name_raw, _) = split(filter);
            if Prepared::new(name_raw).is_empty() {
                go.cancel_workspace();
                return Some(Results::note("Type a symbol name to search the workspace"));
            }
            let key = WorkspaceKey {
                navigation_id,
                scope_gen,
                servers: active_servers,
                name: name_raw.to_owned(),
            };
            if let Some(cached) = go.workspace_cache.with_untracked(|cache| {
                cache
                    .as_ref()
                    .filter(|c| c.key == key)
                    .map(|c| c.symbols.clone())
            }) {
                return Some(matches(
                    filter,
                    Section::Workspace,
                    false,
                    cached.iter().map(|s| (s.path.as_str(), &s.symbol)),
                ));
            }
            if go.workspace_pending.with_untracked(|pending| {
                pending
                    .as_ref()
                    .is_some_and(|(t, k)| *t == go.symbol_token.get_untracked() && *k == key)
            }) {
                return Some(Results::note("Searching workspace symbols…"));
            }
            let token = go.symbol_token.get_untracked().wrapping_add(1);
            go.symbol_token.set(token);
            let name = key.name.clone();
            go.workspace_pending.set(Some((token, key)));
            let backend = backend.clone();
            floem::action::exec_after(Duration::from_millis(200), move |_| {
                if go.current(token) {
                    backend.workspace_symbols(token, name);
                }
            });
            return Some(Results::note("Searching workspace symbols…"));
        }
        go.cancel_workspace();
        let filter = query.strip_prefix('@')?;
        let Some((path, _, base)) = document.get() else {
            return Some(Results::note("Open a file to search its symbols"));
        };
        let Some(outline) = outline.get() else {
            let reason = state.lsp_status.with(|s| s.unusable_reason(&path));
            return Some(Results::note(
                reason.unwrap_or_else(|| "Loading file symbols…".into()),
            ));
        };
        Some(matches(
            filter,
            Section::Document,
            base,
            outline.symbols.iter().map(|s| (path.as_str(), s)),
        ))
    }
}

/// The first word searches symbol names (and is sent to workspace LSPs).
/// Further words narrow matches by container, file path, or later words of
/// the symbol's name (such as `impl Default for X`).
fn split(filter: &str) -> (&str, &str) {
    let filter = filter.trim();
    filter
        .split_once(char::is_whitespace)
        .unwrap_or((filter, ""))
}

fn char_len(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

/// Strictly ordered ranking tuple for a single matched field (name or
/// description): exact match first, higher fuzzy score, tighter span,
/// earlier match start, and shorter text.
type MatchRank = (bool, Reverse<u32>, usize, usize, usize);

fn match_rank(exact: bool, score: &Score, text_len: usize) -> MatchRank {
    let (span, start) = match (score.name.first(), score.name.last()) {
        (Some(first), Some(last)) => (last.end - first.start, first.start),
        _ => (usize::MAX, usize::MAX),
    };
    (!exact, Reverse(score.score), span, start, text_len)
}

fn matches<'a>(
    filter: &str,
    section: Section,
    base: bool,
    symbols: impl Iterator<Item = (&'a str, &'a SymbolInfo)>,
) -> Results {
    let grouped = section == Section::Document && filter.starts_with(':');
    let filter = if grouped { &filter[1..] } else { filter };
    let (name_raw, context_raw) = split(filter);
    let name = Prepared::new(name_raw);
    let context_words: Vec<Prepared> = context_raw
        .split_whitespace()
        .map(Prepared::new)
        .filter(|w| !w.is_empty())
        .collect();
    let format_description = |path: &str, symbol: &SymbolInfo| {
        let place = match section {
            Section::Document => format!(":{}", symbol.start.line + 1),
            _ => format!("{}:{}", path, symbol.start.line + 1),
        };
        match symbol.container.as_deref().filter(|s| !s.is_empty()) {
            Some(parent) => format!("{parent} · {place}"),
            None => place,
        }
    };
    struct SymbolHit<'a> {
        kind: &'static str,
        name_rank: MatchRank,
        detail_rank: MatchRank,
        path: &'a str,
        symbol: &'a SymbolInfo,
        description: Option<String>,
        name_matches: Vec<std::ops::Range<usize>>,
        directory_matches: Vec<std::ops::Range<usize>>,
    }
    let mut matcher = Matcher::default();
    let mut hits: Vec<SymbolHit<'a>> = symbols
        .filter_map(|(path, symbol)| {
            let mut name_score = if name.is_empty() {
                Score::default()
            } else {
                matcher.score(&symbol.name, "", &symbol.name, &name, true)?
            };
            let name_exact = !name.is_empty() && name_score.score == PATH_SCORE;
            let (description, detail_score, detail_exact) = if context_words.is_empty() {
                (None, Score::default(), false)
            } else {
                let description = format_description(path, symbol);
                let mut detail_score = Score::default();
                let mut detail_exact = false;
                for word in &context_words {
                    let in_desc = matcher.score(&description, "", &description, word, true);
                    let in_name = matcher.score(&symbol.name, "", &symbol.name, word, true);
                    match (in_desc, in_name) {
                        (Some(desc), Some(sym)) if sym.score > desc.score => {
                            name_score.score = name_score.score.saturating_add(sym.score);
                            name_score.name.extend(sym.name);
                        }
                        (Some(desc), _) => {
                            if context_words.len() == 1 && desc.score == PATH_SCORE {
                                detail_exact = true;
                            }
                            detail_score.score = detail_score.score.saturating_add(desc.score);
                            detail_score.name.extend(desc.name);
                        }
                        (None, Some(sym)) => {
                            name_score.score = name_score.score.saturating_add(sym.score);
                            name_score.name.extend(sym.name);
                        }
                        (None, None) => return None,
                    }
                }
                name_score.name = merged(name_score.name);
                detail_score.name = merged(detail_score.name);
                (Some(description), detail_score, detail_exact)
            };
            let name_rank = match_rank(name_exact, &name_score, char_len(&symbol.name));
            let detail_rank = match description.as_deref() {
                Some(desc) => match_rank(detail_exact, &detail_score, char_len(desc)),
                None => match_rank(false, &detail_score, 0),
            };
            Some(SymbolHit {
                kind: kind(symbol.kind, path),
                name_rank,
                detail_rank,
                path,
                symbol,
                description,
                name_matches: name_score.name,
                directory_matches: detail_score.name,
            })
        })
        .collect();
    let unfiltered = name.is_empty() && context_words.is_empty();
    let cmp_hit = |a: &SymbolHit<'a>, b: &SymbolHit<'a>| {
        if grouped && a.kind != b.kind {
            return a.kind.cmp(b.kind);
        }
        if unfiltered {
            return match section {
                Section::Workspace => a
                    .symbol
                    .name
                    .cmp(&b.symbol.name)
                    .then_with(|| a.path.cmp(b.path))
                    .then_with(|| a.symbol.start.cmp(&b.symbol.start)),
                _ => a.symbol.start.cmp(&b.symbol.start),
            };
        }
        a.name_rank
            .cmp(&b.name_rank)
            .then_with(|| a.detail_rank.cmp(&b.detail_rank))
            .then_with(|| char_len(a.path).cmp(&char_len(b.path)))
            .then_with(|| {
                a.symbol
                    .name
                    .chars()
                    .map(lower)
                    .cmp(b.symbol.name.chars().map(lower))
            })
            .then_with(|| a.symbol.name.cmp(&b.symbol.name))
            .then_with(|| a.path.cmp(b.path))
            .then_with(|| a.symbol.start.cmp(&b.symbol.start))
    };
    // An unfiltered document reads from top to bottom. A workspace can
    // receive replies in any order, so ties there also use path and position.
    if section == Section::Workspace && hits.len() > MAX_PICKS {
        hits.select_nth_unstable_by(MAX_PICKS - 1, cmp_hit);
        hits.truncate(MAX_PICKS);
    }
    hits.sort_by(cmp_hit);
    if hits.is_empty() {
        return Results::note(match section {
            Section::Workspace if name.is_empty() => "Type a symbol name to search the workspace",
            Section::Workspace => "No matching workspace symbols",
            _ => "No matching symbols in this file",
        });
    }
    let picks = hits
        .into_iter()
        .map(|hit| {
            let description = hit
                .description
                .unwrap_or_else(|| format_description(hit.path, hit.symbol));
            Pick::Symbol {
                hit: Hit {
                    path: hit.path.into(),
                    name: hit.symbol.name.clone(),
                    directory: description,
                    name_matches: hit.name_matches,
                    directory_matches: hit.directory_matches,
                    section: if grouped {
                        Section::Kind(hit.kind)
                    } else {
                        section
                    },
                    status: None,
                },
                kind: hit.kind,
                line: hit.symbol.start.line as usize,
                column: hit.symbol.start.character as usize,
                base,
            }
        })
        .collect();
    Results {
        picks,
        ..Results::default()
    }
}

fn kind(kind: SymbolKind, path: &str) -> &'static str {
    match kind {
        SymbolKind::FILE => "file",
        SymbolKind::MODULE => "module",
        SymbolKind::NAMESPACE => "namespace",
        SymbolKind::PACKAGE => "package",
        SymbolKind::CLASS => "class",
        SymbolKind::METHOD => "method",
        SymbolKind::PROPERTY => "property",
        SymbolKind::FIELD => "field",
        SymbolKind::CONSTRUCTOR => "constructor",
        SymbolKind::ENUM => "enum",
        SymbolKind::INTERFACE if path.ends_with(".rs") => "trait",
        SymbolKind::INTERFACE => "interface",
        SymbolKind::FUNCTION => "function",
        SymbolKind::VARIABLE => "variable",
        SymbolKind::CONSTANT => "constant",
        SymbolKind::STRING => "string",
        SymbolKind::NUMBER => "number",
        SymbolKind::BOOLEAN => "boolean",
        SymbolKind::ARRAY => "array",
        SymbolKind::OBJECT => "object",
        SymbolKind::KEY => "key",
        SymbolKind::NULL => "null",
        SymbolKind::ENUM_MEMBER => "enum member",
        SymbolKind::STRUCT => "struct",
        SymbolKind::EVENT => "event",
        SymbolKind::OPERATOR => "operator",
        SymbolKind::TYPE_PARAMETER => "type parameter",
        _ => "symbol",
    }
}

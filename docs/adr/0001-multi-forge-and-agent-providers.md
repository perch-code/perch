# ADR 0001: Multi-forge and pluggable agent providers

## Status

Accepted

## Context

Perch currently couples its domain types, configuration, SQLite cache, and GitHub HTTP/GraphQL client inside `perch-github`. Roughly 120 files across `perch-engine`, `perch-app`, `perch-git`, and `perchd` import `perch_github` directly, and GitHub-specific invariants leak across layers:

- Repository identifiers assume two path segments (`owner/repo`) via `split_once('/')`, which cannot represent nested groups on GitLab.
- GraphQL `node_id` values are used directly by the engine and UI to edit/delete comments, resolve threads, and toggle reactions.
- `perch-git` hardcodes `github.com` credential helpers, clone URLs, `repos/github.com/...` paths, and `refs/pull/<n>/head`.
- `history_subjects` assumes issues and pull requests share a single number space.
- `perch-agent` uses a closed four-variant `Backend` enum mirrored across four crates, and `scrub_env` strips custom gateway credentials outside a hardcoded seven-entry allowlist.

## Decision

1. **Extract `perch-core`:** Move forge-neutral domain models, canonical identifiers (`ForgeId`, `ForgeKind`, `RepoKey`, `SubjectKey`, `RemoteId`, `CommentRef`), `Config`, `config_edit`, and the SQLite `Cache` out of `perch-github` with zero `octocrab`/`reqwest` dependencies.
2. **Introduce `perch-forge`:** Define a capability-based `Forge` trait with optional sub-traits (`NotificationForge`, `IssueForge`, `CiForge`, `ReactionForge`, `HistoryForge`, `RemoteFileForge`, `StarForge`), a structured `BrowseQuery` AST, a `ForgeRegistry`, and a shared `ForgeHttpClient` supporting pluggable token commands, custom TLS/mTLS, and non-interactive reverse-proxy access headers.
3. **Implement three forge crates:** `perch-forge-github` (GitHub and GitHub Enterprise), `perch-forge-gitlab` (GitLab.com and self-hosted GitLab), and `perch-forge-bitbucket` (Bitbucket Cloud and Data Center), all verified against a shared `perch-forge-conformance` contract suite.
4. **Generalize `perch-git` and SQLite (schema v42):** Key repositories by `(host, arbitrary-depth path)`, parameterize change-request fetch refs via `Forge::change_ref_spec` / `ChangeRefSpec`, support SSH-first git transport and per-host HTTPS credentials, and migrate v41 SQLite databases in place.
5. **Extend `perch-agent` for corporate gateways and pluggable providers:** Add per-backend `env`, `env_passthrough`, and async bounded-timeout `env_commands` (while unconditionally scrubbing forge tokens), add `[agent.opencode] respect_user_config`, and introduce `AgentProvider` / `ProviderRegistry` with `HttpCompletionProvider` (wired for `[agent] summary_provider`).

## Consequences

- `perch-git` (normal deps), `perchd` (direct deps), and all `perch-app` UI/review modules depend on `perch-core` and `perch-forge` rather than `perch-github` (only `perch-app`'s `ask_cli.rs` and `dump.rs` CLI helpers still import `perch-github` directly until full `perch-github` absorption).
- A single Perch instance can work across multiple hosts and forges simultaneously while preserving full backward compatibility for existing `config.toml` files and v41 SQLite caches.
- Existing coding-agent CLIs can route through corporate AI gateways via `config.toml` without modifying Perch code.

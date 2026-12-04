# ADR 0001: Multi-forge and pluggable agent providers

## Status

Accepted

## Context

Before the split, Perch coupled its domain types, configuration, SQLite cache, and GitHub HTTP/GraphQL client inside `perch-github`. Roughly 120 files across `perch-engine`, `perch-app`, `perch-git`, and `perchd` imported `perch_github` directly. The following assumptions motivated the change.

- Repository identifiers assume two path segments (`owner/repo`) via `split_once('/')`, which cannot represent nested groups on GitLab.
- GraphQL `node_id` values are used directly by the engine and UI to edit/delete comments, resolve threads, and toggle reactions.
- `perch-git` hardcodes `github.com` credential helpers, clone URLs, `repos/github.com/...` paths, and `refs/pull/<n>/head`.
- `history_subjects` assumes issues and pull requests share a single number space.
- `perch-agent` uses a closed four-variant `Backend` enum mirrored across four crates, and `scrub_env` strips custom gateway credentials outside a hardcoded seven-entry allowlist.

## Decision

1. **Extract forge-neutral types and persistence.** `perch-core` owns domain models, identifiers, and configuration. `perch-cache` owns SQLite storage and backup-before-migration.
2. **Introduce forge and HTTP interfaces.** `perch-forge` owns the capability-based `Forge` trait, optional sub-traits, Browse queries, and registry. `perch-http` supplies the HTTP client, token commands, custom TLS/mTLS, and reverse-proxy access headers to forge providers.
3. **Implement three forge crates:** `perch-forge-github` (GitHub and GitHub Enterprise), `perch-forge-gitlab` (GitLab.com and self-hosted GitLab), and `perch-forge-bitbucket` (Bitbucket Cloud and Data Center), all verified against a shared `perch-forge-conformance` contract suite.
4. **Generalize `perch-git` and SQLite (schema v42):** Key repositories by `(host, arbitrary-depth path)`, parameterize change-request fetch refs via `Forge::change_ref_spec` / `ChangeRefSpec`, support SSH-first git transport and per-host HTTPS credentials, and migrate v41 SQLite databases in place.
5. **Run automatic summaries through coding-agent CLIs.** `[agent] summary_provider` selects the CLI used to rewrite descriptions. Each CLI owns its gateway protocol and authentication. Perch supports per-backend `env`, `env_passthrough`, and bounded-timeout `env_commands`, scrubs forge tokens, and can use OpenCode’s existing gateway configuration through `[agent.opencode] respect_user_config`.

## Consequences

- `perch-forge-github` owns the GitHub HTTP client and wire types. The desktop app uses the shared domain and forge interfaces. The engine builds the repository-specific Git transport and passes plain data to `perch-git`.
- Repository identity is its host and path. An explicit account, owner rule, or host default determines the credentials used for that repository. Settings can change this routing while preserving the checkout and cached items.
- A single Perch instance can work across multiple hosts and forges simultaneously while preserving full backward compatibility for existing `config.toml` files and v41 SQLite caches.
- Existing coding-agent CLIs can route through corporate AI gateways via `config.toml` without modifying Perch code.

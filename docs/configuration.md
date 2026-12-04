# Configuration

Perch reads `~/.perch/config.toml`, or `$PERCH_HOME/config.toml` when
`PERCH_HOME` is set. Every setting is optional.

### Environment variables and settings on an SSH host

`PERCH_HOME` contains the cache and logs. Only
[one engine](reference.md#one-engine-to-a-perch-home) can use a home at a time.
If another engine owns the directory, Perch reports its process ID. Each engine
reads `config.toml` on the machine where it runs.

`PERCH_SSH` selects the SSH program the desktop app uses for connections,
engine uploads, and remote terminals. For example, it can name a wrapper that
supplies `-F <config>`.

Set `PERCH_IDLE_EXIT_SECS` in the host’s login environment to change how long
the app-started engine waits with no clients or active or queued agent runs.
The default is 900 seconds.

In a [remote environment](reference.md#an-engine-on-another-machine), `[ui]`,
`[display]`, `[keybindings]`, and `[remote]` belong to the desktop app and use
its local file. The engine reads all other settings from the host. Settings
saves each change on the appropriate machine. Adding a repository or fixing the
host’s token triggers the [host checks](reference.md#what-the-app-checks)
again.

### All config.toml keys

Settings changes only the keys you edit and preserves comments. Most edits
apply within seconds. Restart the app for `[display]` or `[ui] code_font`
changes, and restart the engine for `worktrees_dir`. Edit the file directly to
change `token`, `worktrees_dir`, or an existing repository’s `github` and
`root`.

| Key | Default | What it does |
|---|---|---|
| `token` | none | GitHub token to use if the process environment and `gh` provide none. Editing this setting clears the current public session. The next poll resolves credentials again. Perch also checks again when GitHub rejects the token. |
| `poll_interval_secs` | `60` | Shortest time between inbox polls; GitHub can ask for longer |
| `github_host` | none | A GitHub Enterprise host to connect using its own gh CLI credentials |
| `[forge.providers.<id>]` | none | Additional source forge (`kind`: `github`, `gitlab`, `bitbucket_cloud`, `bitbucket_data_center`; `host`, `git_protocol`, `.auth`, `.access`, `.tls`) |
| `[[repo]] forge`, `path` | none | Forge provider id and arbitrary-depth repository path (for example `org/group/sub/repo`) |
| `[agent] binary` | `"claude"` | Claude Code executable, a name on `PATH` or a path |
| `[agent] summary_provider` | none | Optional `[agent.providers.<id>]` HTTP provider for single-shot description rewrites |
| `[agent] env_passthrough` | `[]` | Env var names kept through secret scrubbing for gateway auth (forge tokens remain unconditionally scrubbed; also supported on `codex`, `gemini`, `opencode`) |
| `[agent.env]`, `[agent.env_commands]` | `{}` | Static env vars and bounded-timeout command outputs injected into agent runs (also supported on `codex`, `gemini`, `opencode`) |
| `[agent.providers.<id>]` | none | Custom single-shot HTTP gateway provider (`adapter`: `http_openai`, `http_anthropic`) |
| `[agent] model` | `"opus"` | Model the composer's picker starts on |
| `[agent] effort` | `"high"` | Claude Code's default effort: `low`, `medium`, `high`, `xhigh`, `max` or `ultra` |
| `[agent] models` | `["fable", "opus", "sonnet", "haiku"]` | Claude models the picker offers |
| `[agent] max_concurrent_runs` | `4` | Maximum simultaneous Claude Code runs. Other Claude runs wait. |
| `[agent] sandbox` | `true` | Run Claude Code commands in its sandbox. See [Without the agent sandbox](reference.md#without-the-agent-sandbox). |
| `[agent.codex] binary` | `"codex"` | Codex executable, a name on `PATH` or a path |
| `[agent.codex] effort` | `"high"` | Codex's default effort |
| `[agent.codex] models` | Codex's own list | Codex models the picker offers |
| `[agent.codex] max_concurrent_runs` | `4` | Maximum simultaneous Codex runs |
| `[agent.codex] sandbox` | `true` | Run Codex commands in its sandbox, under Perch's read-only or Work permission profile. Off uses `danger-full-access`. |
| `[agent.gemini] binary` | `"agy"` | Antigravity CLI executable, a name on `PATH` or a path |
| `[agent.gemini] effort` | `"high"` | Gemini's default effort |
| `[agent.gemini] models` | `agy`'s own list | Gemini models the picker offers |
| `[agent.gemini] max_concurrent_runs` | `1` | Maximum simultaneous Gemini (`agy`) runs |
| `[agent.gemini] sandbox` | `true` | Run Gemini (`agy`) print-mode commands in its terminal sandbox. See [Without the agent sandbox](reference.md#without-the-agent-sandbox). |
| `[agent.opencode] binary` | `"opencode"` | OpenCode 2.3.0+ executable, a name on `PATH` or a path |
| `[agent.opencode] effort` | `"high"` | OpenCode's default effort |
| `[agent.opencode] models` | OpenCode's own list | Provider-qualified IDs from `opencode models` |
| `[agent.opencode] max_concurrent_runs` | `4` | Maximum simultaneous OpenCode runs |
| `[agent.opencode] respect_user_config` | `false` | Preserve the user's `OPENCODE_CONFIG` / `OPENCODE_CONFIG_DIR` instead of isolating OpenCode under `~/.perch/opencode` |
| `[work] branch_prefix` | `""` | Put before branch names Perch fills in, such as `"chris/"` |
| `[work] approvals` | `"auto"` | Who answers a Work run's requests outside its sandbox: `"auto"` (the CLI's auto-reviewer, then you) or `"ask"` (you) |
| `[work] approval_timeout_mins` | `15` in the app, `480` under `perchd` | Minutes a request to you waits before it is denied |
| `[prompts] ask` | none | Additional preferences appended to Ask runs after Perch's framing and safety boundaries |
| `[prompts] work` | none | Additional preferences appended to Work runs after Perch's framing and safety boundaries |
| `[prompts] review` | none | Additional focus areas or rules appended to automated code reviews across all backends (per-run instructions still take precedence) |
| `[prompts] pr_summary` | built-in default | Editorial instructions for automatic pull request description rewrites (Perch keeps its read-only, untrusted-data, and Markdown-only wrappers) |
| `[prompts] issue_summary` | built-in default | Editorial instructions for automatic issue description rewrites (Perch keeps its read-only, untrusted-data, and Markdown-only wrappers) |
| `[prompts] pr_description` | built-in default | Editorial instructions when drafting a new pull request's title and description (Perch keeps its read-only, untrusted-data, and output-format wrappers) |
| `[prompts] issue_draft` | built-in default | Editorial instructions when drafting a GitHub issue from a pull request being closed, or already closed (Perch keeps its read-only, untrusted-data, and output-format wrappers) |
| `[keybindings]` *action* | the action's keys | Keys for an action by its id: a string such as `"super+t"`, a list of them, or `""` for none; see [Keyboard shortcuts](reference.md#keyboard-shortcuts) |
| `[ui] appearance` | `"system"` | `"light"`, `"dark"` or `"system"` |
| `[ui] theme` | `"classic"` | `"classic"`, `"warm-linen"` or `"blue-mist"`. A fresh Perch home starts with `"warm-linen"`. |
| `[ui] code_font` | none | Code font off macOS; on macOS code is always SF Mono; applies after a restart |
| `[display] zoom` | `1.0` | Scales the whole window, `0.75` to `2.0`; applies after a restart |
| `[display] code_font_size` | `12` | Code font size before zoom, `8` to `32`; applies after a restart |
| `clone_root` | `~` | Directory on the SSH host for repositories you add by name, such as `"~/Code"` |
| `worktrees_dir` | `$PERCH_HOME/worktrees` (normally `~/.perch/worktrees`) | Base directory for new Perch-managed branch worktrees. Applies after an engine restart. |
| `[remote] host` | none | SSH host to use when there is no saved window session (for example `"chris@devbox:2222"`). Perch subsequently reopens each window in its last environment. |
| `[remote] command` | none | Custom engine command for the host’s login shell, such as `"perchd bridge"`. By default the app uploads and starts its bundled engine. |
| `[lsp] max_memory_mb` | `8192` | Combined memory budget for language servers. Perch stops idle servers first. |
| `[[knowledge]] dir` | required per entry | External directory relative to `$PERCH_HOME/knowledge/` |
| `[[knowledge]] repos` | every repository | Repositories whose agents may read this directory |
| `[[repo]] github` | none | The repository's `owner/repo` on GitHub; leave out for a local-only repository |
| `[[repo]] name` | the repo's name | Name shown in the sidebar |
| `[[repo]] root` | none | Path to your local clone, where Perch finds branches and creates worktrees |
| `[[repo]] base` | the remote's default | Base branch, when the remote doesn't say |
| `[[repo]] sync_history` | `false` | Keep the repository's GitHub issues, pull requests and discussions available to agents |
| `[repo.work] write` | `[]` | Extra directories Work runs may write, such as a package cache |
| `[repo.work] network` | `[]` | Hosts Work runs may reach, such as `index.crates.io` |
| `[repo.work] approvals` | `[work] approvals` | Overrides it for this repository; also takes `"never"`, which allows every request |
| `[repo.work] trust` | `false` | Load the repository's own `.claude/`, `.mcp.json`, `.codex/` and `.agents/` config for Work runs |
| `[repo.lsp] trust` | `false` | Start rust-analyzer and jdtls on anything in this repository without asking |

The [reference](reference.md) covers what each setting does in more detail.

## Worktree directory

Add `worktrees_dir` as a top-level key in `config.toml` on the machine
running the engine, then restart the engine.

```toml
worktrees_dir = "~/.herdr/worktrees"
```

`~` expands to the engine user’s home. Relative paths start at `PERCH_HOME`
(usually `~/.perch`). Changing this setting affects only new worktrees.
Existing checkouts stay where they are, and Perch leaves unrelated directories
alone.

<a id="github-history"></a>

## Repository history

GitHub and GitLab repositories support history sync. Turn on **Sync repository
history** in the repository’s card under
**Settings → Repositories**, or set `sync_history = true` in its `[[repo]]`
entry on the engine's machine.

```toml
[[repo]]
github = "slatedb/slatedb"
root = "~/Code/slatedb"
sync_history = true
```

The engine downloads open and closed issues, PRs, and their discussions into
the [repository archive](reference.md#repository-history-for-agents). It
refreshes at startup and about once an hour while the engine runs. You can
close the desktop app while a remote engine continues syncing.

## External knowledge

Add directories in **Settings → Knowledge** or in the engine's
`config.toml`.

```toml
[[knowledge]]
dir = "discord/slatedb"
repos = ["slatedb/slatedb", "slatedb/slatedb-go"]

[[knowledge]]
dir = "notes"
```

List GitHub repositories as `owner/repo` or local repositories as
`local/<name>`. Names are case-insensitive. Omit `repos` to share the directory
with every repository, or use an empty list to share it with none. In Settings,
turning off **All repositories** starts with an empty list.

Put Markdown on the machine running the engine. An optional `INDEX.md` gives
agents a starting point. Links to original messages or documents let them check
a source. Use regular files and directories without symlinks or instruction
files such as `AGENTS.md`, `CLAUDE.md`, or `GEMINI.md`. Perch reserves the
top-level names `perch` and `reviews`.

Start a new Ask, Work, or Review session to use a newly shared directory. Perch
treats its contents as untrusted reference material. You or the tool that
supplies the files must keep them up to date.

Settings explains why a directory was skipped. Common reasons include a missing
folder, a symlink or agent instruction file anywhere inside, more than 200,000
entries, or an agent that cannot accept the directory. The engine logs changes
and caches each check for up to a minute. After a fix, try a new run once that
minute has passed.

## OpenCode

In **Settings → Agents → OpenCode**, check that Perch found the executable
on the machine with your checkout. Leave **Models** empty to use OpenCode’s
catalog, or enter the models you want in the picker.

![OpenCode settings with the detected executable and an empty Models field using OpenCode’s catalog](../website/img/guide/opencode-settings-light.png)

Sign in on that machine with the command below, then restart Perch to refresh
the picker. Perch uses its own OpenCode profile so an “always allow” decision
from your terminal can’t approve a command in Perch.

```sh
perch_home="${PERCH_HOME:-$HOME/.perch}"
OPENCODE_DB="$perch_home/opencode/opencode.db" OPENCODE_CONFIG_DIR="$perch_home/opencode/config" opencode auth login --standalone
```

Custom provider configuration goes in `$perch_home/opencode/config/opencode.json`.
OpenCode Zen also accepts `OPENCODE_API_KEY` in the engine's environment.

Ask and Review have read and search tools. Work allows worktree edits and sends
shell commands through Perch's approval controls. Perch disables project
configuration, plugins and MCP servers for these sessions. When the model
offers the selected effort variant, Perch uses it. Otherwise OpenCode uses
the model's default.

To keep your existing OpenCode provider and gateway configuration instead of
Perch's isolated config directory, set `respect_user_config = true`:

```toml
[agent.opencode]
respect_user_config = true
```

## Source forges (`[forge.providers.<id>]`)

Perch connects to `github.com` by default. Add `[forge.providers.<id>]` tables
to work with self-hosted GitLab, `gitlab.com`, Bitbucket Cloud, Bitbucket Data
Center, or GitHub Enterprise alongside `github.com` in the same window.

In **Settings → General → Source forges**, add an account or edit an existing
one. Use an environment variable name or a token command for credentials.
For multiple accounts on one host, set their owners and choose a default
account. Under **Settings → Repositories**, enter a repository URL or
`account:path` to bind that repository to a particular account.

```toml
[forge.providers.work-gitlab]
kind = "gitlab"                     # github | gitlab | bitbucket_cloud | bitbucket_data_center
host = "gitlab.internal.example"
git_protocol = "ssh"                # ssh | https
connect_timeout_secs = 10
request_timeout_secs = 30

[forge.providers.work-gitlab.auth]
token_env = ["GITLAB_TOKEN"]
token_command = [
  "sh",
  "-c",
  "glab api user --hostname gitlab.internal.example >/dev/null 2>&1; glab config get token --host gitlab.internal.example",
]

# Optional reverse-proxy / zero-trust access header (non-interactive, cached for ttl_secs)
[forge.providers.work-gitlab.access]
header_name = "cf-access-token"
header_command = ["cloudflared", "access", "token", "-app", "https://gitlab.internal.example"]
ttl_secs = 300

# Optional custom CA bundle or mTLS client certificate
# [forge.providers.work-gitlab.tls]
# ca_cert = "~/.config/certs/corp-root.pem"
# client_cert = "~/.config/certs/client.pem"
# client_key = "~/.config/certs/client.key"

[[repo]]
forge = "work-gitlab"
path = "org/group/subgroup/service" # arbitrary subgroup depth supported
root = "~/Workspace/service"
```

### Bitbucket Cloud and Data Center

Both providers are **Tier 2 (Experimental)**. Perch tests their request formats
against mock servers. The Cloud adapter supports pull requests, paginated
discussions and commit build statuses. Data Center supports pull-request
metadata and build statuses. Its discussion view includes the description.
Versioned edits, participant verdicts and the full activity feed on Data Center,
and guarded merges on either provider, are unavailable.

Bitbucket Cloud supports HTTP Basic authentication with an Atlassian account
email and API token. Set the username separately so the existing token command
or environment lookup can supply the secret.

```toml
[forge.providers.bitbucket]
kind = "bitbucket_cloud"
host = "bitbucket.org"

[forge.providers.bitbucket.auth]
basic_username = "you@example.com"
token_env = ["BITBUCKET_API_TOKEN"]
```

Omit `basic_username` for a bearer access token. For a service using legacy
username and app-password credentials, set `basic_username` to that username.
[Atlassian API tokens](https://support.atlassian.com/bitbucket-cloud/docs/using-api-tokens/)

### Multiple accounts on one host

A repository keeps the same identity and checkout when you change its account.
An explicit `[[repo]] forge` selects the account for that repository. For all
other repositories, Perch looks up the first path segment in each account's
`owners` list, ignoring case. Remaining repositories use the host's `default`
account. On a host with just one account, that account is the default.

```toml
[forge.providers.personal]
kind = "github"
host = "github.com"
default = true
# An empty auth table uses the normal public GitHub credential lookup.

[forge.providers.company]
kind = "github"
host = "github.com"
owners = ["acme", "acme-labs"]
[forge.providers.company.auth]
token_env = ["ACME_GITHUB_TOKEN"]

[[repo]]
forge = "personal"       # overrides the acme owner rule for this repository
path = "acme/community"
```

On a shared host each owner can appear on one account and at most one account
can set `default = true`. Perch reports conflicting declarations in the
configuration warnings. A conflicting owner or default cannot select an
account. A repository assigned to an unavailable account remains unavailable
until its configuration is repaired. Give each additional GitHub account an
explicit credential source. If several accounts leave auth empty, only a
unique explicit default can use the public GitHub credentials.

With several accounts and no default, a repository
needs an explicit declaration or an owner match. Provider IDs use ASCII
letters, digits, dots, hyphens, and underscores, begin with a letter or digit,
and are compared in lowercase. GitHub repositories take an `owner/repo`
path. GitLab paths can include subgroups.

### Connections

Both HTTP timeouts take a positive number of seconds. The connection timeout
covers connecting to an endpoint. The request timeout covers reading the
response and any retries of that read.

For GitHub Enterprise, Perch derives the REST and GraphQL endpoints from the
host. For example, `host = "git.example.com"` uses
`https://git.example.com/api/v3` and `https://git.example.com/api/graphql`.
Set `api_url` or `graphql_url` on the provider when your installation uses
different endpoints. These origins can receive the configured credentials.
The same `.access` and `.tls` settings shown above apply to GitHub Enterprise.
A CA file can contain several PEM certificates. Set both `client_cert` and
`client_key` for mutual TLS.

For GitLab served under a path such as `https://git.example.com/gitlab`,
set `host = "git.example.com"` and `web_base_path = "/gitlab"`. Perch uses
that prefix for web links, HTTPS clone URLs and the default REST endpoint.
Set `ssh_port` if GitLab advertises a separate SSH port.

The legacy `github_host` setting creates an Enterprise provider that runs
`gh auth token --hostname <host>`. Public GitHub credentials stay with the
`github.com` provider. To select another credential source, declare the
Enterprise provider explicitly.

```toml
[forge.providers.enterprise]
kind = "github"
host = "git.example.com"

[forge.providers.enterprise.auth]
token_env = ["WORK_GHE_TOKEN"]
token_command = ["gh", "auth", "token", "--hostname", "git.example.com"]
```

## Agent providers and corporate AI gateways

Perch can send pull-request description rewrites to an OpenAI- or
Anthropic-compatible HTTP gateway. Set `summary_provider` to the name of
a gateway entry. Its `model` (or the first non-empty entry in `models`) is the default.
Use `summary_model` to override it or `summary_model = "off"` to disable
rewrites. Interactive Ask, Work, and Review sessions use their configured
CLI backends. Custom adapter names other than `http_openai` and
`http_anthropic` produce a configuration warning.

In **Settings → Agents → Custom providers**, add the gateway and its model.
Select it under **Summary provider** to use it for description rewrites.

```toml
[agent]
summary_provider = "corp-http"

[agent.providers.corp-http]
adapter = "http_openai"
base_url = "https://gateway.internal.example/openai/v1"
model = "gpt-5"
token_env = ["MY_GATEWAY_TOKEN"]
token_command = ["company-auth", "token", "--service", "completion"]
connect_timeout_secs = 10
request_timeout_secs = 60
```

Perch checks the listed environment variables in order, then runs
`token_command` if it still needs a token. The helper must be non-interactive
and print the token to stdout. Configuring a token source makes authentication
mandatory. Leave both fields out for a gateway that accepts anonymous requests
or authenticates through mTLS. Connect and total request timeouts default to
10 and 60 seconds. Prompt requests stay on the configured endpoint. A completion
response can contain up to 2 MiB of decompressed JSON.

OpenAI-compatible gateways receive `POST {base_url}/chat/completions` with
`Authorization: Bearer`. Anthropic-compatible gateways receive `POST
{base_url}/v1/messages` with `x-api-key`. A trailing `/v1` in an Anthropic
base URL is used once. Either adapter accepts `auth_scheme = "bearer"` or
`auth_scheme = "x-api-key"`. This example uses Bearer auth and a separate
access header for a mounted Anthropic gateway. The TLS settings add private
CA certificates to the normal trust store and present a client identity.

```toml
[agent.providers.corp-anthropic]
adapter = "http_anthropic"
base_url = "https://gateway.internal.example/anthropic"
model = "claude-sonnet-4-6"
auth_scheme = "bearer"
token_env = ["MY_GATEWAY_TOKEN"]

[agent.providers.corp-anthropic.access]
header_name = "X-Gateway-Access"
header_command = ["company-access", "session-token"]
ttl_secs = 300

[agent.providers.corp-anthropic.tls]
ca_cert = "~/certs/company-ca.pem"
client_cert = "~/certs/gateway-client.pem"
client_key = "~/certs/gateway-client.key"
```

For multiple access headers, use `headers_json_command` with a helper that
prints a JSON object mapping header names to values. Configure `client_cert`
and `client_key` together. Configured gateways become available when Perch
reloads Settings.

For a Claude Code gateway connection, configure the backend environment
variables and header commands in its own settings.

```toml
[agent]
env_passthrough = ["MY_GATEWAY_TOKEN"]

[agent.env]
ANTHROPIC_BASE_URL = "https://gateway.internal.example/anthropic"

[agent.env_commands]
ANTHROPIC_CUSTOM_HEADERS = ["my-access-helper", "--format", "headers"]
```

Perch runs the environment helpers concurrently, with a five-second timeout
per helper, and caches successful results for up to one minute. A failed
helper stops the run and reports which variable could not be resolved.
After signing in again, reload the configuration to refresh the cached
credentials, agent discovery, and usage information.

Perch removes forge tokens from every agent subprocess, including names
listed in a forge provider’s `auth.token_env` and built-in names such as
`GITHUB_TOKEN`, `GH_TOKEN`, `GITLAB_TOKEN`, and `PERCH_GIT_TOKEN`.
This also applies when a name appears in `env_passthrough` or `env_commands`.

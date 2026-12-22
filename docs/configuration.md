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
`[display]`, `[voice]`, `[keybindings]`, and `[remote]` belong to the desktop app
and use its local file. The engine reads all other settings (and saved forge tokens in
`credentials.toml`) from the host. Settings saves each change on the appropriate
machine. Adding a repository or fixing the host’s token triggers the
[host checks](reference.md#what-the-app-checks) again.

### All config.toml keys

Settings changes only the keys you edit and preserves comments. Most edits
apply within seconds. Restart the app for `[display] zoom` or `[ui] code_font`
changes, and restart the engine for `worktrees_dir`.

These settings require an edit to the engine’s file.

- Legacy static tokens in `config.toml` (`token` and a forge account’s `auth.token`; paste forge tokens in Settings instead to store them in `credentials.toml`).
- `worktrees_dir`, an existing repository’s `github`, `forge`, `path`, or `root`, and a local-only repository’s `name`.
- `[work] approval_timeout_mins`, each agent’s `env_passthrough`, `env`, and `env_commands`, and `[agent.opencode] respect_user_config`.

Edit `[remote] command` in the desktop machine’s file. To change the Voice
Input shortcut, set `dictation` in `[keybindings]`. Its default is
`"super+shift+d"` (`Cmd-Shift-D` on macOS or `Ctrl-Shift-D` on Linux).

| Key | Default | What it does |
|---|---|---|
| `token` | none | GitHub token to use if the process environment and `gh` provide none. Editing this setting clears the current public session. The next poll resolves credentials again. Perch also checks again when GitHub rejects the token. |
| `poll_interval_secs` | `60` | Shortest time between inbox polls. A forge can request a longer interval. |
| `github_host` | none | Shorthand for a GitHub Enterprise Server host that uses its own `gh` credentials. |
| `[forge.providers.<id>]` | none | One source forge account. Set `kind` and `host`. Leave `.auth` empty to use a `gh` or `glab` CLI login for that host, paste a token in Settings (`credentials.toml`), or configure explicit credentials under `.auth`. |
| `[[repo]] forge`, `path` | none | Account ID and repository path on that forge. GitLab paths can include subgroups. |
| `[agent] binary` | `"claude"` | Claude Code executable, a name on `PATH` or a path |
| `[agent] summary_provider` | none | CLI for automatic PR and issue summaries. Use `claude-code`, `codex`, `gemini`, or `opencode`. |
| `[agent] env_passthrough` | `[]` | Env var names kept through secret scrubbing for gateway auth (forge tokens remain unconditionally scrubbed; also supported on `codex`, `gemini`, `opencode`) |
| `[agent.env]`, `[agent.env_commands]` | `{}` | Static env vars and bounded-timeout command outputs injected into agent runs (also supported on `codex`, `gemini`, `opencode`) |
| `[agent] summary_model` | automatic | Model for automatic summaries. Set to `"off"` to disable them. |
| `[agent] summary_effort` | `"medium"` | Effort for automatic summaries |
| `[agent] review_consolidation_provider` | none | CLI for post-review finding deduplication and ranking. Use `claude-code`, `codex`, `gemini`, or `opencode`. |
| `[agent] review_consolidation_model` | automatic | Model for deduplicating and ranking findings across reviewers. Set to `"off"` to keep heuristic matching only. |
| `[agent] review_consolidation_effort` | `"medium"` | Effort for review consolidation |
| `[agent] model` | `"opus"` | Model the composer's picker starts on |
| `[agent] effort` | `"high"` | Claude Code's default effort: `low`, `medium`, `high`, `xhigh`, `max` or `ultra` |
| `[agent] models` | `["fable", "opus", "sonnet", "haiku"]` | Claude models the picker offers |
| `[agent] max_concurrent_runs` | `4` | Maximum simultaneous Claude Code runs. Other Claude runs wait. |
| `[agent] sandbox` | `true` | Run Claude Code commands in its sandbox. See [Without the agent sandbox](reference.md#without-the-agent-sandbox). |
| `[agent.codex] binary` | `"codex"` | Codex executable, a name on `PATH` or a path |
| `[agent.codex] effort` | `"high"` | Codex's default effort |
| `[agent.codex] models` | Codex's own list | Codex models the picker offers |
| `[agent.codex] max_concurrent_runs` | `4` | Maximum simultaneous Codex runs |
| `[agent.codex] sandbox` | `true` | Run Codex commands in its sandbox, under Perch's read-only or Work permission profile. Off uses `danger-full-access` for interactive runs and reviews. |
| `[agent.gemini] binary` | `"agy"` | Antigravity CLI executable, a name on `PATH` or a path |
| `[agent.gemini] effort` | `"high"` | Gemini's default effort |
| `[agent.gemini] models` | `agy`'s own list | Gemini models the picker offers |
| `[agent.gemini] max_concurrent_runs` | `4` | Maximum simultaneous Gemini (`agy`) runs |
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
| `[prompts] pr_summary` | built-in default | Editorial instructions for pull and merge request summaries (Perch keeps its read-only, untrusted-data, and Markdown-only wrappers) |
| `[prompts] issue_summary` | built-in default | Editorial instructions for issue summaries (Perch keeps its read-only, untrusted-data, and Markdown-only wrappers) |
| `[prompts] pr_description` | built-in default | Editorial instructions when drafting a new pull request's title and description (Perch keeps its read-only, untrusted-data, and output-format wrappers) |
| `[prompts] issue_draft` | built-in default | Editorial instructions when drafting an issue from a pull request being closed, or already closed (Perch keeps its read-only, untrusted-data, and output-format wrappers) |
| `[keybindings]` *action* | the action's keys | Keys for an action by its id: a string such as `"super+t"`, a list of them, or `""` for none; see [Keyboard shortcuts](reference.md#keyboard-shortcuts) |
| `[ui] appearance` | `"system"` | `"light"`, `"dark"` or `"system"` |
| `[ui] theme` | `"classic"` | `"classic"`, `"warm-linen"` or `"blue-mist"`. A fresh Perch home starts with `"warm-linen"`. |
| `[ui] code_font` | none | Code font off macOS; on macOS code is always SF Mono; applies after a restart |
| `[display] zoom` | `1.0` | Scales the whole window, `0.75` to `2.0`; applies after a restart |
| `[display] code_font_size` | `12` | Code font size before zoom, `8` to `32` |
| `[voice] input_mode` | `"auto"` | How the [dictation shortcut](reference.md#voice-input) works. In `"auto"`, tap to toggle or hold for at least 300 ms to stop on release. Choose `"toggle"` or `"push_to_talk"` for one behavior only. |
| `[voice] microphone` | system default | Input device name from **Settings → Voice**. Perch uses the system default when the saved device is unavailable. |
| `[voice] filter_silence` | `true` | Use Silero VAD to skip pauses when transcribing speech. |
| `clone_root` | `~` | Parent directory for repositories cloned by name or URL on the machine running the engine. Set **Clone into** in Settings → Repositories, for example to `~/Code`. |
| `worktrees_dir` | `$PERCH_HOME/worktrees` (normally `~/.perch/worktrees`) | Base directory for new Perch-managed branch worktrees. Applies after an engine restart. |
| `[remote] host` | none | SSH host to use when there is no saved window session (for example `"chris@devbox:2222"`). Perch subsequently reopens each window in its last environment. |
| `[remote] command` | none | Custom engine command for the host’s login shell, such as `"perchd bridge"`. By default the app uploads and starts its bundled engine. |
| `[lsp] max_memory_mb` | `8192` | Combined memory budget for language servers. Perch stops idle servers first. |
| `[[knowledge]] dir` | required per entry | External directory relative to `$PERCH_HOME/knowledge/` |
| `[[knowledge]] repos` | every repository | Repositories whose agents may read this directory |
| `[[repo]] github` | none | Shorthand for the `owner/repo` on github.com. A root-only entry takes its identity from a recognized remote or uses `local/<name>`. |
| `[[repo]] name` | the repo's name | Name shown in the sidebar |
| `[[repo]] root` | none | Path to your local clone, where Perch finds branches and creates worktrees |
| `[[repo]] base` | the remote's default | Base branch, when the remote doesn't say |
| `[[repo]] sync_history` | `false` | Keep pull or merge requests and their discussions available to agents. GitHub and GitLab also include issues. |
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

Turn on **Sync repository history** in the repository’s card under
**Settings → Repositories**, or set `sync_history = true` in its `[[repo]]`
entry on the engine's machine.

```toml
[[repo]]
github = "slatedb/slatedb"
root = "~/Code/slatedb"
sync_history = true
```

The engine downloads open and finished PRs or merge requests and their
discussions into the [repository archive](reference.md#repository-history-for-agents).
GitHub and GitLab also include issues. On Bitbucket Cloud and Data Center,
the archive includes merged and declined PRs. The engine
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

Use `owner/repo` for github.com, `host/path` for another configured host
(for example `gitlab.example.com/team/subgroup/service`), or `local/<name>`
for a local repository. Names are case-insensitive. Omit `repos` to share the
directory with every repository, or use an empty list to share it with none. In
Settings, turning off **All repositories** starts with an empty list.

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

Each account has an ID, a host, and a source of credentials on the machine
running the engine. Perch includes accounts for github.com and gitlab.com.
Sign in with `gh auth login` or `glab auth login` on that machine. Perch
picks up the login on its next poll. GitLab.com also accepts `GITLAB_TOKEN`
and `GITLAB_ACCESS_TOKEN` when `GITLAB_HOST` is unset or names gitlab.com. See [Authentication](reference.md#authentication)
for the lookup order.

Open **Settings → General → Source forges**. Built-in `github` and `gitlab`
rows show their connection status and CLI sign-in command (or **Use token…**
when unconfigured). For GitHub Enterprise or self-hosted GitLab, sign in with
`gh auth login --hostname <host>` or `glab auth login --hostname <host>` on the
engine’s machine. Perch detects unconfigured self-hosted entries from `gh` and
`glab`’s config files automatically; choose **Connect** beside the detected
host. You can also choose **Add…** under **Add a forge account**, pick a preset
(**GitHub Enterprise**, **Self-hosted GitLab**, **Bitbucket Cloud**,
**Bitbucket Data Center**, **GitHub.com**, or **GitLab.com**), and enter its
hostname when needed. Perch suggests a provider ID from the hostname, which you
can change under **Advanced settings…** before saving.

Under **Authentication**, choose **Access token** or **Env var or command**.
GitHub also offers **CLI (`gh`)** and GitLab offers **CLI (`glab`)**.
With **Access token**, click **Create
token ↗** to open the forge’s token page and paste the token into the masked
field. The engine saves pasted tokens in `$PERCH_HOME/credentials.toml`
(default `~/.perch/credentials.toml`), where you can **Replace** or **Clear**
them in Settings. With **Env var or command**, supply environment variable
names or a command that prints the token without prompting.

When adding a second account on a host that already has one, **Owners or
groups** and **Default account for this host** appear in the main form instead
of under **Advanced settings…**. When adding a second account for an active
built-in GitHub.com or GitLab.com CLI login, Perch writes the existing CLI
account into `config.toml` too so its login and repository routes stay intact.
Choose a default for the shared host and give each additional account its own
token or credential source.

Under **Settings → Repositories**, enter a repository URL or use
`account:path` to select an account explicitly. For example,
`work-gitlab:org/group/subgroup/service` selects the GitLab account below.
To use an existing checkout, enter its folder on the engine's machine.

```toml
[forge.providers.work-gitlab]
kind = "gitlab"
host = "gitlab.internal.example"
git_protocol = "https"

[[repo]]
forge = "work-gitlab"
path = "org/group/subgroup/service"
root = "~/Workspace/service"
```

This example uses the GitLab CLI credential stored for `gitlab.internal.example`.
To use an environment variable for that host, explicitly set
`token_env = ["WORK_GITLAB_TOKEN"]` under `[forge.providers.work-gitlab.auth]`.
The built-in GitLab.com variables apply only to gitlab.com. Perch sends GitLab
tokens beginning with `glpat-` in the `PRIVATE-TOKEN` header and other GitLab
tokens as `Authorization: Bearer`.

### Bitbucket Cloud and Data Center

Use **Browse** to find a
pull request, read its discussion and build statuses, and submit a review.
Both editions support immediate merge. Data Center 9.x and later can also
queue an eligible PR for auto-merge. See the
[forge capability matrix](reference.md#forge-capability-matrix).

Choose **Bitbucket Cloud** and enter your **Atlassian account email** and
API token. Leave the email blank for a workspace or repository bearer token.
The email maps to `auth.basic_username`. This example reads the token from the
engine’s environment.
[Atlassian API tokens](https://support.atlassian.com/bitbucket-cloud/docs/using-api-tokens/)

```toml
[forge.providers.bitbucket]
kind = "bitbucket_cloud"
host = "bitbucket.org"
git_protocol = "https"

[forge.providers.bitbucket.auth]
basic_username = "you@example.com"
token_env = ["BITBUCKET_API_TOKEN"]

[[repo]]
forge = "bitbucket"
path = "workspace/repo"
```

For **Bitbucket Data Center**, use the installation's host, a bearer token, and the
repository’s project key and slug. Leave `basic_username` unset. Perch
accepts that setting only for Bitbucket Cloud.

```toml
[forge.providers.company-dc]
kind = "bitbucket_data_center"
host = "bitbucket.internal.example"
git_protocol = "https"

[forge.providers.company-dc.auth]
token_env = ["BITBUCKET_DC_TOKEN"]

[[repo]]
forge = "company-dc"
path = "PROJECT/repo"
```

Perch reads the optional `origin` field to identify a Data Center fork’s
parent. Stock Data Center 9.4 has no supported REST endpoint for repository
disk size, so Perch cannot show a size estimate from that server.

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
until its configuration is repaired. Give each additional GitHub or GitLab
account on the same host its own token or credential source. If several
accounts on one host leave auth empty, only a unique explicit default can use
that host’s CLI login.

With several accounts and no default, a repository
needs an explicit declaration or an owner match. Provider IDs use ASCII
letters, digits, dots, hyphens, and underscores, begin with a letter or digit,
and are compared in lowercase. GitHub repositories take an `owner/repo`
path. GitLab paths can include subgroups.

### Connections

Under **Advanced settings…**, use **Git protocol** (`git_protocol`) to choose
`ssh` or `https` for clones. Explicit provider tables default to SSH. The
built-in `github.com` and `gitlab.com` accounts, and the account created by
`github_host`, default to HTTPS. The SSH user (`ssh_user`) defaults to `git`.
Use `ssh_port` for a custom port. Bitbucket Data Center defaults to 7999. On
other forges, Perch omits the port and lets your SSH client select it (normally
22).

`web_base_path` is the URL path where the web UI is mounted. It defaults to
the server root. For a GitLab installation at `https://git.example.com/gitlab`,
set `host = "git.example.com"` and `web_base_path = "/gitlab"`. The prefix
applies to web links, HTTPS clone URLs, and the derived API endpoints. SSH
clone URLs use the repository path.

GitHub Enterprise Server and Bitbucket Data Center also honor this setting.
For Enterprise mounted at `/engineering`, Perch uses `/engineering/owner/repo`
for the repository web link, `/engineering/owner/repo.git` for an HTTPS clone,
and `/engineering/api/v3` and `/engineering/api/graphql` for the default API
endpoints. For Data Center mounted at `/stash`, the corresponding paths are
`/stash/projects/PROJECT/repos/repo`, `/stash/scm/PROJECT/repo.git`, and
`/stash/rest/api/1.0`. If a proxy exposes the Data Center REST API at another
address, set `api_url` to its full REST base, including `/rest/api/1.0`.
Leave the mount out of `[[repo]] path` on all three forges.

For a self-hosted installation reached over HTTP, select **Use HTTP for web and default API URLs**
(`plain_http = true`) under **Advanced settings…**. Perch uses that scheme for
web links, HTTP Git clones, the token creation page, and derived API endpoints.

A self-hosted forge behind an access proxy might also need a header command
and a private CA bundle. Put `.access` and `.tls` under the account ID for
that host, including for Bitbucket Data Center.

```toml
[forge.providers.work-gitlab.access]
header_name = "cf-access-token"
header_command = ["cloudflared", "access", "token", "-app", "https://gitlab.internal.example"]
ttl_secs = 300

[forge.providers.work-gitlab.tls]
ca_cert = "~/.config/certs/corp-root.pem"
```

To supply several access headers, set `access.headers_json_command` to a
command that prints a JSON object mapping header names to string values.
Perch caches header values for `access.ttl_secs` seconds (default 300).
Set `access.remediation` to the sign-in instructions Perch should display
when the access session expires.

Set `connect_timeout_secs` or `request_timeout_secs` in the provider table
to a positive number of seconds. The connection timeout defaults to 10
seconds. GitHub API requests default to 20 seconds, and GitLab and Bitbucket
API requests default to 30 seconds. The request timeout includes retries of
that request.

For GitHub Enterprise, Perch derives the REST and GraphQL endpoints from the
host. For example, `host = "git.example.com"` uses
`https://git.example.com/api/v3` and `https://git.example.com/api/graphql`.
Set `api_url` or `graphql_url` on the provider when your installation uses
different endpoints. These origins can receive the configured credentials.
The same `.access` and `.tls` settings apply to GitHub Enterprise.
A CA file can contain several PEM certificates. Set both `client_cert` and
`client_key` for mutual TLS.

Both an Enterprise provider with empty authentication and the legacy
`github_host` setting use `gh auth token --hostname <host>` with process-wide
GitHub environment variables (`GITHUB_TOKEN`, `GH_TOKEN`, `GH_HOST`,
`GH_ENTERPRISE_TOKEN`, and `GITHUB_ENTERPRISE_TOKEN`) ignored so only that
host’s CLI login is used. Public GitHub credentials stay with the `github.com`
provider. To use an environment variable, custom command, or saved token
instead, configure credentials on the Enterprise provider.

```toml
[forge.providers.enterprise]
kind = "github"
host = "git.example.com"

[forge.providers.enterprise.auth]
token_env = ["WORK_GHE_TOKEN"]
token_command = ["gh", "auth", "token", "--hostname", "git.example.com"]
```

## Summary provider and corporate AI gateways

**Settings → Agents → Summary model** controls the summary Perch generates
when you open a pull request, merge request, or issue. By default, Perch asks
the model to write a one- or two-sentence TL;DR from scratch and add a short
**Model Assessment**. The author's text stays in **Description**. You can
customize the summary under **Settings → Prompts**.

- Choose **Auto** to let Perch look for Codex Astra, then Gemini Neon,
  then Claude Opus. Perch uses the first standard-speed Astra in the
  Codex model list.
- Open a CLI’s submenu to choose a specific model, or choose **Auto** there
  to let Perch pick from that CLI’s models. Perch first looks for the CLI’s
  preferred summary model, then your default agent model, then the first
  model the CLI offers. If the selected CLI becomes unavailable, Perch
  reports that it could not generate the summary.
- Open **Effort** in the same menu to choose a level the model supports.
  This works with **Auto** too. Perch remembers your choice and shows the
  closest supported level beside the model. **Reset effort** restores the
  default of Medium or the closest available level.
- After choosing a specific model, open **Speed** to select a faster tier
  if the model offers one. Speed and effort are independent.
- Choose **Off** to stop generating summaries. Perch hides **Effort**
  and remembers your choice for when you turn summaries back on.

For issues, Perch supplies the issue text and labels. For pull and merge
requests, it includes the description, up to 30 commit subjects, and file
statistics. A diff of at most 2,500 lines and 200 KiB goes directly in the
prompt. When lockfiles or generated files push a PR past that budget, Perch
first checks whether omitting them from the inline diff lets the remaining
changes fit in a single prompt (their line counts still appear in the file
statistics).

If the remaining diff still exceeds either limit, Perch asks the agent to
inspect the full patch and a temporary read-only checkout of the changed files
at the proposed head commit. The patch includes deletions and a list of all
changed files. The agent chooses which parts to read. Untouched repository
files, local edits, untracked files, and Git metadata stay out of the
checkout. Perch keeps temporary summary workspaces under its data directory,
removes them when the run ends, and sweeps any leftovers on startup.

The agent starts in a private directory outside the checkout to avoid loading
repository instructions at startup. For large changes, Claude Code skips user
and project settings files (`--setting-sources ""`) and runs in `dontAsk`
mode so Read, Glob, and Grep stay confined to the temporary workspace while
forwarding gateway environment variables and auth helpers from your Claude
settings. For other summaries, Claude Code gets no tools. Codex and Gemini
keep sandboxing enabled for summaries even when you turn it off for
interactive runs. OpenCode uses its read-only tool permissions.

To draft a PR or issue, choose the model and effort beside the drafting
button. The button names the selected agent, for example **Write with Codex**.
The picker starts with the model and effort you last used to ask an agent in
that review, or your default agent settings on first use. Your choice applies
to that draft.

For example, to use a model served by your company’s OpenCode gateway, use
its ID from `opencode models` and enable your existing OpenCode configuration.

```toml
[agent]
summary_provider = "opencode"
summary_model = "company/review-model"
summary_effort = "medium"

[agent.opencode]
respect_user_config = true
```

If you previously set `summary_provider` to a custom HTTP provider, select
the CLI that can reach your gateway and configure the gateway in that CLI.
Use `summary_model = "off"` to turn off automatic summaries.

**Settings → Agents → Review consolidation model** has its own model and
effort picker with the same **Auto** order. Its settings are
`review_consolidation_provider`, `review_consolidation_model`, and
`review_consolidation_effort`. After a review finishes, Perch runs one
read-only consolidation pass to group duplicate findings across reviewers and
earlier reviews, pick the clearest version as the visible comment (and PR
draft), keep the remaining reviewers' comments collapsed underneath it, and
suppress repeats of dismissed findings without reopening them. Set
`review_consolidation_model = "off"` to skip LLM consolidation and use
heuristic matching only.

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
Non-empty values for `HOME`, `CLAUDE_CONFIG_DIR`, and `CODEX_HOME` must be absolute paths.
After signing in again, reload the configuration to refresh the cached
credentials, agent discovery, and usage information.

Perch removes forge tokens from every agent subprocess, including names
listed in a forge provider’s `auth.token_env` and built-in names such as
`GITHUB_TOKEN`, `GH_TOKEN`, `GITLAB_TOKEN`, `GITLAB_ACCESS_TOKEN`, and `PERCH_GIT_TOKEN`.
This also applies when a name appears in `env_passthrough` or `env_commands`.

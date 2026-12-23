---
title: Authentication
description: Connect an account on the machine running Perch’s engine. Choose where Perch gets the credentials for each forge.
---

Perch includes built-in accounts for GitHub.com and GitLab.com. When no forge
account has credentials yet, Perch shows **Connect a source forge** with the
`gh auth login` and `glab auth login` commands and a **Source forge settings…**
button.

Sign in on the machine running the engine with `gh auth login` or
`glab auth login`. For GitHub Enterprise or self-hosted GitLab, sign in with
the same CLI and `--hostname <host>`. In **Settings → General → Source forges**,
choose **Connect** beside the detected host. You can also choose **Use token…**
beside an unconfigured public account, or choose **Add…** under **Add a forge
account** to pick a forge preset (**GitHub Enterprise**, **Self-hosted GitLab**,
**Bitbucket Cloud**, **Bitbucket Data Center**, **GitHub.com**, or
**GitLab.com**) and choose **Access token** or **Env var or command**.
GitHub and GitLab accounts also offer **CLI** authentication.
Under **Access token**, **Create token ↗** opens the forge’s
token page with the needed scopes or instructions. Under
**Settings → Repositories**, enter a repository URL or use `account:path` to
choose the account explicitly.

## Forge capability matrix

These are the actions Perch offers for each account. Repository permissions,
branch protections, and server settings determine which actions you can take
on an individual change.

| In Perch | GitHub / GitHub Enterprise | GitLab | Bitbucket Cloud | Bitbucket Data Center |
| --- | --- | --- | --- | --- |
| Inbox | Notifications, Done, Snooze, unread reminders, unsubscribe | To-Dos, Done, Snooze | Local activity only | Local activity only |
| Browse by text across repositories | Yes | Yes, including subgroups | Repository by repository | Dashboard or repository by repository |
| Browse by involvement | Yours, review requested, assigned, mentioned | Yours, review requested, assigned, mentioned | Yours, review requested | Yours, review requested |
| Issues and assignees | Yes, with issue close reasons | Yes | No | No |
| Add or remove labels on issues and pull requests | Yes | No | No | No |
| Request reviewers, approve, request changes | Yes | Yes, request changes depends on the server | Yes | Yes |
| Submit inline drafts | Batched, multiline | Batched when available, multiline | Individually, multiline | Batched when available, single line |
| Edit descriptions and comments, delete comments, resolve threads | Yes | Yes | Yes | Yes |
| Apply a suggestion as a commit | Yes | Yes | Yes | Yes |
| Reactions | Yes | Yes | No | No |
| CI results | Checks and statuses | Pipelines, jobs and commit statuses | Build statuses | Build statuses |
| Open a change from a fork | Yes | Yes | Yes | Yes |
| Draft, close or reopen a change | All three | All three | Draft and decline | Draft on 8.18+, decline and reopen |
| Merge immediately | Yes | Yes | Yes | Yes |
| Auto-merge | Yes | Yes | No | 9.x and later, when enabled |
| Administrator merge bypass | When permitted | No | No | No |
| Sync repository history | Issues and PRs | Issues and merge requests | PRs | PRs |
| Stars and release data in Perch | Yes | No | No | No |

## Where Perch looks for a token

For the default github.com connection, Perch uses the first token it finds
in this list.

1. `GITHUB_TOKEN`
2. `GH_TOKEN`
3. `gh auth token --hostname github.com`
4. `token` in `~/.perch/config.toml`
5. `GITHUB_TOKEN`, then `GH_TOKEN`, as your login shell exports them

For the default gitlab.com connection, Perch checks these sources in order.

1. `GITLAB_TOKEN`
2. `GITLAB_ACCESS_TOKEN`
3. The gitlab.com credential stored by `glab`
4. `GITLAB_TOKEN`, then `GITLAB_ACCESS_TOKEN`, from the login shell

For the default gitlab.com account, Perch skips environment tokens when
`GITLAB_HOST` names another host. This also applies to login-shell lookup.

A self-hosted GitHub Enterprise or GitLab account with CLI authentication
looks up only the login stored by `gh` or `glab` for its own hostname on the
engine. Perch ignores process-wide environment tokens (`GITHUB_TOKEN`,
`GH_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, `GITLAB_TOKEN`,
`GITLAB_ACCESS_TOKEN`, and `OAUTH_TOKEN`) during these host-scoped CLI lookups
so credentials never leak across hosts. To use an environment variable for a
self-hosted instance, choose **Env var or command** or set `auth.token_env` on
that account. For GitLab CLI accounts, Perch asks `glab auth git-credential get`
first and falls back to `glab config get token --host <host>` for older `glab`
releases; if GitLab rejects a CLI token, Perch runs
`glab auth status --hostname <host>` to refresh an OAuth login and retries when
the token changes.

To suggest unconfigured self-hosted accounts in **Settings → General → Source
forges**, the engine reads only hostnames and optional usernames (never tokens)
from `gh`’s `hosts.yml` (`$GH_CONFIG_DIR` or `~/.config/gh`) and `glab`’s
`config.yml` (`$GLAB_CONFIG_DIR` or `~/.config/glab-cli`). It polls those files
every two seconds alongside `config.toml`.

For accounts with explicit credentials, Perch checks these sources in order.

1. The account’s `auth.token_env` variables, in order
2. Its `auth.token_command`
3. Its saved access token in `credentials.toml`
4. Its legacy `auth.token` in `config.toml`

A saved token belongs to one provider ID. An account with a saved token uses
only its explicit credential sources. For Bitbucket Cloud with an Atlassian
API token, enter your Atlassian account email (`auth.basic_username`).

## Where pasted tokens are stored

The engine writes pasted tokens to `$PERCH_HOME/credentials.toml`, beside
`config.toml` (by default in `~/.perch`). The file contains plaintext tokens
and is written with owner-only read/write permissions (`0600` on Unix). In an
SSH window, the file lives on the remote engine. Perch refuses a symlink or
non-regular file at the credentials path, checks `credentials.toml` every two
seconds for external changes, and reloads automatically. If `credentials.toml`
cannot be read or parsed, Perch reports a warning, keeps declared account
routes, and does not fall back to CLI logins for declared accounts.

Settings shows **Token saved** (never displaying the token back) and lets you
**Replace** or **Clear** it. Replacing a legacy provider token in Settings
moves its replacement into `credentials.toml`. Clearing a token also removes
the provider’s legacy `auth.token`, so it cannot become a fallback. Removing
the account clears its saved token. Switching from **Access token** to **CLI**
or **Env var or command** also clears the old token (switching to **CLI**
clears `auth.token_env` and `auth.token_command` as well). If you configured a
token fallback alongside an environment variable or command by hand, editing
other account fields preserves it. Feedback diagnostics redact saved tokens
(including tokens replaced earlier in the session) and exclude
`credentials.toml`.

## Signing in from the desktop

If you open Perch from Finder or the Dock, it may miss variables you export in
your terminal. Signing in with `gh` or `glab` lets Perch use your CLI
credentials on its next poll without restarting, and newly signed-in
self-hosted hosts appear in **Settings → General → Source forges** within two
seconds.

When either public account lacks credentials, Perch checks the token variables
for both in one background login shell, even if the other account is already
signed in. The lookup runs at most once per launch and waits up to five seconds.
Restart Perch after adding an export to your shell profile.

## Required GitHub permissions

**Create token ↗** opens GitHub’s classic personal access token form with
`repo`, `read:org`, and `notifications` selected. These scopes cover repository
actions, organization membership, and the notification inbox. Your account
still needs permission to write or merge in the repository. GitHub’s
notification endpoints require a classic token when using a personal access
token. [GitHub notification API](https://docs.github.com/en/rest/activity/notifications)

## GitLab token scopes

**Create token ↗** opens GitLab’s personal access token form with `api`
selected. This scope lets Perch post reviews, complete To-Dos, merge, and
read or write the repository over HTTPS. For a read-only account, choose
`read_api` for merge requests, issues, and To-Dos, and add `read_repository`
to clone over HTTPS. SSH clones use your SSH key. Project membership and branch
protections still apply. [GitLab access token scopes](https://docs.gitlab.com/security/tokens/access_token_scopes/)

## Bitbucket token permissions

For a Bitbucket Cloud **API token**, select `read:user:bitbucket` for account
lookup, `read:repository:bitbucket` for repository access, and
`read:pullrequest:bitbucket` for PRs. Add `read:workspace:bitbucket` to
browse across workspaces and find members for mentions and reviewer requests. Use
`write:pullrequest:bitbucket` for PR actions such as reviewing or merging,
and `write:repository:bitbucket` to commit suggestions or push over HTTPS.
Select the read scopes explicitly alongside
the write scopes. [Bitbucket Cloud API token permissions](https://support.atlassian.com/bitbucket-cloud/docs/api-token-permissions/)

For a Bitbucket Data Center **HTTP access token**, repository read permission
covers browsing and cloning. Use repository write for PR actions and for
pushing branches over HTTPS. The account also needs access to the project.
[Bitbucket Data Center HTTP access tokens](https://confluence.atlassian.com/bitbucketserver/http-access-tokens-939515499.html)

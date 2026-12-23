# Perch reference

Perch is a native app for macOS and Linux. Review changes with your team,
explore code, and give coding agents their own worktrees. Connect GitHub,
GitLab, or Bitbucket accounts, or start with a local Git repository.

<a id="github-inbox"></a>

## Forge inbox

### When the inbox refreshes

Open **Inbox** to see GitHub notifications and GitLab To-Dos from connected
accounts in activity order. Perch shows cached threads immediately and remembers
Done and Snooze per account. GitLab groups pending To-Dos for the same issue or
merge request. Marking the row done completes each To-Do in that group.
For Bitbucket pull requests, open **Browse**. Inbox shows local agent and review
activity for Bitbucket worktrees.

![Inbox with thread titles, unread dots, repositories, and diff counts](../website/img/guide/inbox-light.png)

Click **Refresh** to bring new notifications into the list. Read indicators
update in place. If the open discussion changes, Perch offers to reload it.
CI results update automatically for the commit you’re viewing.

Choose **Pin** or **Unpin** from an inbox row’s menu, or press `P` while
hovering over the row. Pinned rows appear at the top, most recently pinned
first. Issues and pull requests share their pin with **Worktrees › Recent**.

Perch polls each account separately. The default interval is 60 seconds
(`poll_interval_secs`). GitHub can request a longer interval with
`X-Poll-Interval`. Perch fetches all GitHub notification pages at startup and
on the first eligible poll after 15 minutes. Between full checks it tests the
first page’s `ETag`. A change further down the list can take until the next
full check to appear. On GitLab, each poll reads all pages of pending To-Dos
and compares the resulting list with the previous one.

### Read state, Done, and snoozing

- **Read.** Opening a GitHub issue or PR from any sidebar tab marks it read on
  GitHub. Perch highlights the latest activity covered by an unread
  notification, opening a resolved thread if needed. Scroll to keep your
  place. Read threads reopen where you left them.
- **Mark Unread** on a GitHub notification sets a local reminder until you open the item. GitHub’s API
  cannot mark a thread unread. Perch remembers which update you read until
  new unread activity arrives.
- **Done** clears a GitHub notification in Perch and on GitHub. New unread activity
  brings it back. Your own comments and updates you’ve read leave it under
  Done. Perch checks for newer activity before clearing, but a comment arriving
  between that check and GitHub accepting Done can still be cleared.
- **Unsubscribe** tells GitHub to ignore future activity on that thread.
- **Snooze** hides a thread in Perch until the time you choose or new unread
  activity arrives. Later today means 6 PM. The other presets use 8 AM. If no
  update arrives, the thread returns with its previous read state.

**Move to Inbox** restores a thread from **View › Snoozed** or **View › Done**.
Done lists cleared threads GitHub still returns. Restoring one affects Perch
only, until it qualifies for Done again.

When you merge or close a PR or close an issue, Perch treats the next minute’s
activity as part of the close and marks the thread Done. Later unread comments
bring it back. When someone else closes the item, its notification stays put.

To clear finished items together, choose **State › Merged or Closed**, then
**Mark N Done**. Perch skips threads with newer unread activity and reports
failures together. Unknown states, releases, and CI runs count as open.
In Done and Snoozed, the bulk action is **Move N to Inbox**.

GitLab To-Dos offer **Done** and **Snooze**. Opening one leaves it pending
in GitLab. **Mark Unread** and **Unsubscribe** are unavailable on To-Dos.
Issues, PRs, and merge requests with an item number open inside Perch.
Other notifications open in the browser on the owning forge. Perch uses the
repository page when it has no link to the specific activity.

To keep your current view open, right-click an **Inbox** or **Browse** row
and choose **Open in New Window**. In **Worktrees**, choose **Open in ›
New Window**. The new Perch window uses the same environment. Browser-only
notifications don’t offer this command.

### The sidebar's filter menus

Use the filter beside the search box to choose a view, repository, state, or sort order.
Each space-separated search term can match part of a field on the same row.
All terms must match, but order and capitalization don’t matter. In Browse,
the search box filters only the results loaded so far.

- **Inbox** shows active, snoozed, or done notifications. Filter by reason
  (review requested, yours, assigned, or mentioned), or by unread status when
  the inbox has read/unread state (GitHub notifications or local activity rows).
  **Yours** includes items you opened. Sort newest or oldest first.
  Search for `from:ada` or `author:ada` to find items opened by anyone whose
  login starts with `ada`. Use `from:@me` to find items you opened.
- **Worktrees** lists your worktrees. **Recent** lists everything you’ve
  opened. Each view remembers its sort order (last activity, last opened, or
  created). Both have an unread filter.
- **Browse** offers **Review requested**, **Yours**, and **All** on every
  forge. GitHub and GitLab also offer **Assigned** and **Mentioned**. Enter
  text to narrow the results or sort by last activity or creation date.

With **All repositories** selected, the **All** view searches the repositories
declared in Settings. For an account-wide involvement search, Bitbucket Data
Center uses your PR dashboard. Bitbucket Cloud checks up to 32 workspaces and
searches up to 32 accessible repositories per account. Background polls can reuse
the first page of a multi-repository search for up to five minutes. Refreshing
manually or opening the next page fetches current results. Browse shows a notice
when discovery reaches its limit. Select a repository to search it directly.
On Data Center, when sorting by creation date, if more than 200 pull requests
match a repository or dashboard state, narrow the search or sort by last activity
to page through the results.

The repository filter applies across tabs and includes repositories known from
Inbox or Worktrees. State defaults to **Any** in Inbox and Worktrees and
**Open** in Browse. Choose **Merged or Closed** for finished items.

GitLab’s **Mentioned** view reads up to 1,000 pending and 500 completed To-Dos for each mention
action, per selected project or across the account when no project is selected.
A continuation keeps its original set of mentioned subjects for up to 15 minutes.

Clearing a notification keeps its worktree and conversation. GitHub’s API can
return Done history without identifying which threads are in its web inbox, so
the two Done views can differ.

### Open an item by URL or number

Choose **Open…** (`Cmd-O` on macOS, `Ctrl-O` on Linux) or paste an item URL
in the **Browse** search box. **Open…** shows recently opened items, inbox
notifications, and local worktrees right away, and searches both local items
and your forge as you type — by number, `owner/repo#42`, `group/project!42`,
title text, or URL — with arrow keys or `Ctrl-N`/`Ctrl-P` to pick a result
and `Enter` to open it. A full URL identifies the repository, item type,
and number, including on a configured self-hosted forge.

- **GitHub.** Enter `owner/repo#42` for github.com or `host/owner/repo#42`
  for Enterprise. GitHub tells Perch whether 42 is an issue or a pull request.
- **GitLab.** Enter `host/group/project#42` for an issue or
  `host/group/project!42` for a merge request. Include any subgroups in
  the path. When only one GitLab host is active (built-in `gitlab.com`
  alone, or a single self-hosted instance while `gitlab.com` is signed out),
  `group/project!42` also works. An issue and a merge request can have the
  same number.
- **Bitbucket.** Use the PR’s URL or enter `host/workspace/repo#42` for Cloud
  or `host/PROJECT/repo#42` for Data Center.

For a bare `42` or `#42`, Perch uses the open item’s remote repository,
then the repository selected in Browse, then your sole configured remote
repository. If none of those identifies the repository, include it in the
reference. On GitLab, `42` and `#42` open the issue. Use `!42` for the
merge request.

### Finished runs on your own work

When an agent finishes an Ask, Work, or review run on a worktree without a pull
request, or on a Bitbucket worktree with a PR, Perch adds a local notification.
The row names the repository, pull request number or branch,
and result, such as `Claude · Work · 3 files` or `Review · 2 findings`.
Failures use the error color. Perch skips runs you were watching in the
foreground, canceled runs, runs interrupted when you quit, and sessions started
outside Perch.

Each worktree gets one inbox row for its most recent result. Open the item to
mark it read, choose **Mark Unread** for a reminder, or choose **Done** to hide
it until another run finishes. Look under **View › Inbox** with **Yours** or
**All** selected. Local rows appear in time order alongside forge notifications
and have no Snooze option.

Once a GitHub or GitLab worktree has a PR or merge request, its local row
disappears. The forge supplies its inbox notifications from then on. Perch still
shows a notice when a run finishes.

Perch fetches a pull request or issue when you open a notification or open
the item by repository and number. For agents, you can also enable
[repository history sync](configuration.md#repository-history) per repository.

## Conversation and Code

At the top of an item, choose **Conversation** to read its description,
timeline, and threads, or **Code** to open its files. In Code, file tabs sit
above the editor and the [file tree](#the-file-tree) opens on the right.

If Bitbucket Cloud loses the source commit when a fork is deleted, you can still
open the PR and read its conversation. Code can reopen an existing checkout.
Without a checkout, Code explains why the files are unavailable.

On an issue, **Code** shows a read-only checkout of the repository’s default
branch. Perch creates it when you first open an issue in that repository. The
file tree shows the branch, commit, and last fetch time. Use its refresh button
to fetch now. Opening an issue also fetches, at most once per minute per
repository.

Issues in the same repository share this checkout. A fetch updates all their
open files. Click a file mentioned in the issue or use `Cmd-P` to find it. To
edit the code, choose **Start Work** for a [separate worktree](#work).

New items open in Conversation. Until you quit, each item remembers its view and
open tabs. Closing the last file leaves you in Code. Switch back to Conversation
when you want to reply.

| Action | Key |
|---|---|
| Conversation, Code | `Cmd-1`, `Cmd-2` (`Ctrl-1`, `Ctrl-2` on Linux) |
| Next, previous file tab | `Cmd-}`, `Cmd-{` |
| Close the file | `Cmd-W` |
| The file tree | `Cmd-Shift-B` or `Cmd-Shift-E` |
| Agents | `Cmd-Shift-A` |

See [Keyboard shortcuts](#keyboard-shortcuts) for the full list and how to
change a binding.

## Timeline

Conversation shows the description and the activity the forge supplies.
When Markdown includes an image, Perch shows the site the engine will
contact. Adjacent images from the same site share a prompt. Choose
**Load once** for just those images or **Always load** to remember the site for
all pull requests and issues on this device. This also applies to images in
generated summaries. To revoke access, go to
**Settings → General → Automatic image loading** and choose **Ask again**
beside the site.

Approval covers the exact host, protocol and port of the image URL.
For images outside the configured forge endpoints, the engine connects
directly to public addresses and checks each redirect. Click a linked
image or its fallback text to open the link.

GitLab system notes appear as timeline events alongside the discussion.
On both Bitbucket editions, Perch shows PR comments, inline discussions,
and activity such as approvals, declines, and merges. On GitHub, timeline events show who acted
and when. You can see commits, label and
assignment changes, review requests and dismissals, renames, milestones,
force-pushes, linked issues and PRs, and when an item opened, merged, or closed.
A commit shows its short SHA, subject, and the author name Git recorded.

Comments and reviews each appear once. Perch skips unknown events and events
GitHub hides from its own timeline, such as `mentioned` and `subscribed`. It
reads up to ten pages of 100 entries per item.

## Reactions

Click a reaction below a description, comment, or review to add yours. Click it
again to remove yours. Blue means you’ve reacted. Hover over the count to see
who else reacted (up to ten names), or click the smiley to choose a reaction.
The picker appears on GitHub and GitLab. Perch updates
the count right away and restores it if the forge rejects the change.

On GitHub, Perch fetches reactions with the discussion in batches of 100
through GraphQL. On GitLab, reactions correspond to award emoji on the issue
or merge request and its notes. Perch displays the eight emoji in its picker.
Older cached discussions show reactions after their next refresh.

## Posting

Choose a model to ask a private question or the repository’s forge to reach
the author. A line comment becomes a review draft. At the bottom of
Conversation, a forge comment posts when you confirm.

If you follow a link or switch items, Perch keeps your unsent composer text,
the destination you chose, and any unsent review summary or verdict. Return to
the item in the same window to continue writing. Click **×** in the composer to
discard composer text.

Type `@` to mention a participant, another repository user, or a file, in that
order. Your own account is excluded. Move with the arrows or `Ctrl-N` and
`Ctrl-P`, select with Enter or Tab, or dismiss with Escape. People appear as
`@login`. On Bitbucket Cloud, select the person from the list so the mention
uses their account ID even if another member shares their nickname.
In **Reviewers → Request**, you can also search the workspace by nickname or
display name to find someone outside the initial list.
Files appear as `@path` for agents or as a code-formatted path
in a posted comment.

Message boxes start at five lines and grow as you type. Drag the bottom edge
to set a height (about 2–24 lines) for all boxes until you quit.

### Offline review drafts

In a Conversation diff, click a line number or the **+** that appears on
hover to start a new thread below that line. On an open PR or merge request,
choose the forge in the composer and click **Add to review**, or **Save draft**
on Bitbucket Cloud.
You can edit or delete the draft, close Perch, or work offline.
The **Review** button counts your drafts. Open it to check the comments and
choose a verdict. **Comment** needs a draft or a summary. **Approve** can
stand alone. GitHub requires a summary for **Request changes**.

On GitHub, comments on an older commit stay on that commit. For a comment
on the current commit, GitHub requires the selection to fall within one diff
hunk (changed lines or the three surrounding lines). Perch identifies out-of-range drafts and submits
the rest. A draft stays local if GitHub rejects it or Perch cannot confirm it
was posted.

On GitLab, Perch publishes inline drafts together when the server supports
draft notes and you have no pending draft notes on the server. Otherwise it
posts the comments individually. **Request changes** depends on the GitLab
server.

Both Bitbucket editions support **Approve** and **Request changes**. Cloud
accepts multiline inline comments and posts each draft before the verdict.
Data Center accepts one line per inline comment and publishes pending comments
together with the review. If you already have pending comments on Data Center,
Perch posts its own comments individually and leaves your pending review intact.
Private agent threads can span several lines on either edition.

### Inline suggestions

Select lines and click **Suggest**. Edit the prefilled `suggestion` block to
show what the lines should say. On a worktree without a PR, sending just that
block applies your edit directly to the file. The edit appears under
**Uncommitted**. If the original lines have changed, Perch keeps your draft and
explains why it couldn’t apply it. Add text outside the block to send it to the
agent as a message instead.

On an open PR or merge request, **Apply suggestion** lets you commit a
suggestion when you can write to the source branch. GitLab suggestions can
include line offsets such as `suggestion:-1+2`. Edit the default message
(`Update <path>`), optionally add a description, and click **Commit changes**.
Perch checks that the branch and target lines still match and resolves the
thread if the forge permits. Pull to
bring the commit into your local worktree.

The button is disabled offline, on a resolved thread, or when the suggestion
makes no change. It’s absent on drafts, outdated threads, and closed PRs.

### Comments and closing items

At the bottom of **Conversation**, choose the forge and click **Comment** to
post after confirmation. Select text in the description, a review summary,
or a comment and click **Quote Reply** beside the selection. To quote a
whole message, choose **Quote Reply** from its **⋯** menu with nothing
selected. Perch appends the quote to your draft.

On GitHub and GitLab, **Close with comment** posts your comment and closes
the PR or merge request when you have permission. On Bitbucket, choose
**Decline with comment**, or decline the PR with an empty composer. Data
Center also lets you reopen a declined PR. On Cloud, declining is final
in Perch.

On a GitLab issue, choose **Close issue**, or **Close with comment** if you’ve
typed a message. On a GitHub issue you authored or can triage, the arrow
beside **Close issue** offers **Close as completed**, **Close as not planned**,
and **Close as duplicate**. For a duplicate, pick the original issue and
check its number in the confirmation.

To keep track of a bug from a GitHub PR or GitLab merge request you’re closing,
choose **Close as issue…**. Edit the proposed issue title and body and the
closing comment. The body links back to the source with `Found in #12.`
on GitHub or `Found in !12.` on GitLab. In the closing comment, `{issue}`
becomes the new issue number. Click **Write with** to draft the issue on
the base branch using the model shown on the button. Use the arrow to
change the model or effort. Perch asks before replacing your edits.

Choose **Open issue and close** to create the issue, comment on the PR, and
close it. If the forge refuses the comment or close after creating the issue, Perch
reports which step failed. It won’t create a second issue.

A PR that was closed without merging can still become an issue. Choose **Convert
to issue…** from the **Closed** state menu, under the title. The form is the same,
and its comment just points at the new issue. **Open issue** creates the issue
and comments on the PR, which stays closed. With an empty comment, only the
issue opens.

### Review threads and Perch-only replies

Hover over a posted comment and choose **Ask about this** for a private
question. You can bring several agents into the same thread. Their replies
carry the **Perch only** label. To reply to an existing review thread on
the forge, choose **Reply**. Sending the reply posts it immediately.

![One review thread with private replies from Claude and Codex and a Follow up box](../website/img/guide/agent-thread-light.png)

The agent answer’s menu offers **Post to GitHub**, **Post to GitLab**, or
**Post to Bitbucket**. Edit the answer and check its destination before sending
under your name. **Quote Reply** opens a private follow-up with the selected
text or the whole answer. **Copy** puts an answer’s markdown on the clipboard,
including while the agent is still answering or after a stopped or failed run.
[Agent review findings](#worktree-reviews) start as drafts.

In Code, the thread sits under the relevant lines. Conversation shows the file
and line numbers. In a split diff, `L12` refers to the old file and `R12` to
the new one. Threads, agent review findings, and drafts anchored to test code
carry a **Test** badge, using the same test-path and enclosing-scope detection
as [Show Call Hierarchy](#code-navigation) (`tests/`, `*.spec.ts`,
`#[cfg(test)]` modules, `@Test`, `describe(…)` blocks, and similar scopes) so
production comments stay unmarked.

When a review has comments on test code, choose **All**, **Non-test**, or
**Tests** above the Conversation timeline. The counts include each thread
once, with its replies. Click a **Test** badge on a thread to show only test
comments. Click it again to return to **All**. General discussion stays visible.

The same filter appears in the Code tab’s comment menu and above the findings
in an expanded agent review. Each new item starts on **All**. Filtering leaves
every draft in **Review → Your review** for submission. Following a link to a
hidden thread or a draft’s location clears the filter to show it.

**Resolve** and **Unresolve** take effect immediately on all four forges
when you have permission. Perch restores the previous state
if the forge rejects the change.
Resolving a Perch-only thread affects only Perch. Review findings use
**Dismiss** and **Reopen**.

Resolved threads collapse. Use **Show resolved** or **Hide resolved** separately
in Code and Conversation, or use a thread’s chevron to collapse just that
thread.

## Authentication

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

### Forge capability matrix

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

### Where Perch looks for a token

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

### Where pasted tokens are stored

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

### Signing in from the desktop

If you open Perch from Finder or the Dock, it may miss variables you export in
your terminal. Signing in with `gh` or `glab` lets Perch use your CLI
credentials on its next poll without restarting, and newly signed-in
self-hosted hosts appear in **Settings → General → Source forges** within two
seconds.

When either public account lacks credentials, Perch checks the token variables
for both in one background login shell, even if the other account is already
signed in. The lookup runs at most once per launch and waits up to five seconds.
Restart Perch after adding an export to your shell profile.

### Required GitHub permissions

**Create token ↗** opens GitHub’s classic personal access token form with
`repo`, `read:org`, and `notifications` selected. These scopes cover repository
actions, organization membership, and the notification inbox. Your account
still needs permission to write or merge in the repository. GitHub’s
notification endpoints require a classic token when using a personal access
token. [GitHub notification API](https://docs.github.com/en/rest/activity/notifications)

### GitLab token scopes

**Create token ↗** opens GitLab’s personal access token form with `api`
selected. This scope lets Perch post reviews, complete To-Dos, merge, and
read or write the repository over HTTPS. For a read-only account, choose
`read_api` for merge requests, issues, and To-Dos, and add `read_repository`
to clone over HTTPS. SSH clones use your SSH key. Project membership and branch
protections still apply. [GitLab access token scopes](https://docs.gitlab.com/security/tokens/access_token_scopes/)

### Bitbucket token permissions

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

## Configuration

Perch reads `~/.perch/config.toml` (or `$PERCH_HOME/config.toml`). A repository
entry can name a remote project, a local clone, or both. Use `forge` and
`path` to select a configured account and repository. The `github` key is a
shorthand for a github.com repository.

```toml
poll_interval_secs = 60

[[repo]]
github = "slatedb/slatedb"
name = "slatedb"
root = "~/Code/slatedb"
```

Set `name` for the sidebar label and `root` to the path of your clone. Perch
scans that clone for local branches and worktrees. Open **Worktrees** to find a
branch with or without a PR. Use **Browse → Yours** to find PRs you opened.
The base branch has no row. A
local-only repository appears as `local/<name>` and supports worktrees and
agents.

To keep a discovered worktree out of the sidebar, choose **Hide**. Find it under
**Recent** and choose **Unhide** to bring it back. Deleting its row only hides
it until the next scan because Perch leaves the checkout on disk.

If you rename a branch with `git branch -m`, Perch uses Git’s reflog to keep
its threads, runs, and hidden state together. Switching branches, renaming onto
a branch with its own row, or renaming a branch attached to a PR leaves the
history with the old row.

### Work, language servers, and appearance

Use `[work]` for [new worktree](#starting-work) defaults and `[repo.work]` for
permissions on a particular repository.

```toml
[work]
branch_prefix = "chris/"       # before a branch name Perch fills in
approvals = "auto"             # or "ask"; see Approvals

[[repo]]
root = "~/Code/perch"

[repo.work]                    # what a Work run here may reach
approvals = "never"            # over [work]'s, for this repository only
write = ["~/.cargo/registry", "~/.cargo/git", "~/.cargo/.package-cache"]
network = ["index.crates.io", "static.crates.io"]
trust = false                  # true loads the repository's own agent config
```

The `write` and `network` lists start empty. Grant write access to the specific
cache directories an agent needs. For example, granting the whole `~/.cargo`
directory would also let it change your Cargo configuration and binaries. Perch
skips entries that include your home directory or `~/.perch`, and paths in or
containing a configured root’s `.git` directory. It reports skipped entries at
startup.

When you leave an item, Perch keeps up to two idle language servers for ten
minutes so you can return without waiting for the workspace to load. Set the
combined memory budget under `[lsp]`.

```toml
[lsp]
max_memory_mb = 8192           # the default
```

Over budget, Perch stops the oldest idle server first. Servers for open views
can use more than the budget on their own.

Use `[display]` to change the size of the interface.

```toml
[display]
zoom = 1.0                     # the default; 0.75 to 2.0
code_font_size = 12            # the default; 8 to 32
```

`zoom` scales the whole window and applies after a restart. For example, `1.25`
makes text, icons, and spacing 25% larger. `code_font_size` sets the editor text
size before zoom, including headers, hovers, and references, and applies
immediately. Comments and agent replies follow the window zoom.

Use `[ui]` for the theme, light or dark appearance, and code font.

```toml
[ui]
appearance = "dark"            # "light", "dark" or "system", the default
theme = "warm-linen"           # "classic", "warm-linen" or "blue-mist"
code_font = "Fira Code"        # off macOS only
```

Choose a theme in Settings → Appearance to preview and apply its palette.
Each theme has a light and a dark version. Perch starts with Warm Linen in a
fresh Perch home and uses Perch Classic when `theme` is absent.

By default, Perch follows the system appearance. On Linux under X11 it starts
light because X11 does not supply the setting. Choosing light or dark applies
immediately. Choosing `"system"` applies the current system appearance
immediately. Restart Perch to follow subsequent system changes.

On macOS, the code font is SF Mono. On Linux, set `code_font` and restart.
Otherwise Perch uses the first installed font from JetBrains Mono, DejaVu Sans
Mono, Noto Sans Mono, Liberation Mono, Adwaita Mono, and Droid Sans Mono.

Perch saves sites approved for automatic image loading in the desktop
configuration, even when the engine runs over SSH. For example, choosing
**Always load** on a Shields badge adds this entry.

```toml
[ui.auto_load_images]
"https://img.shields.io" = true
```

Loading a Rust or Java project can run code from the checkout. `rust-analyzer`
runs build scripts and proc macros and reads `.cargo/config.toml` and
`rust-toolchain.toml`. `jdtls` can run Gradle or Maven. On your own work in a
configured repository, Perch starts these servers automatically. That includes
branches in your local root, even if you checked one out from a fork, the
default branch for an issue, and your PRs from the configured repository or
your fork.

On another person’s PR, a branch created from it, or an unconfigured repository,
Perch asks first. Choose **Trust and start** to trust this item, including
future commits pushed to it. Deleting the item clears that decision. Branches
you created from PRs before upgrading may ask once.

To trust one server throughout a repository, select its **Always trust**
checkbox when you confirm. The Worktree row also offers **Trust and Start**,
**Always Trust**, and **Stop Trusting**. Revoking repository trust stops that
server on items with no other trust decision. Go and TypeScript servers can
start without this prompt. To allow all language servers across a repository,
including other people’s PRs, use the following setting.

```toml
[[repo]]
github = "slatedb/slatedb"

[repo.lsp]
trust = true                   # false, the default, asks as above
```

`~/.perch` contains `config.toml`, `credentials.toml` (for saved forge tokens),
the database, avatars, managed clones, worktrees, and agent
state. The database includes local conversations and review drafts. Only
Perch keeps a copy of those local records.

Before upgrading the database, Perch saves a complete copy beside it as
`perch.db.v{N}.bak`, where `N` is the schema version before the upgrade.
The copy includes committed changes from the SQLite write-ahead log. A
successful upgrade keeps this backup and the most recent previous backup.
If the upgrade fails, the database keeps its original schema and contents.

Schema 43 records the forge host in each repository identity. For example,
`Owner/Project` and `github.com/owner/project` share work grants and LSP trust.
The upgrade keeps existing checkout paths. If two records for the same branch
have different checkout paths or conflicting local edits, the upgrade stops
and reports their item IDs so you can reconcile them with the previous build.

An older engine refuses a newer schema. To downgrade, quit Perch and stop
every `perchd` using this data directory. Move `perch.db` and any
`perch.db-wal`, `perch.db-shm`, and `perch.db-journal` files together to a
separate directory for safekeeping. Copy the backup for the older engine's
schema into the data directory as `perch.db`, then start the older build.
It will see the conversations, drafts, and other records present at the time
of that backup.

## Settings

### Sections and search

Click the sidebar gear or press `Cmd-,` (`Ctrl-,` on Linux). Search across all
settings or choose a section.

![Settings sidebar with search and sections for Environment, Keyboard shortcuts, Agents, Repositories, and more](../website/img/guide/settings-menu-light.png)

Escape clears a search, then closes Settings. Back and Close also dismiss it
(`Cmd-[` and `Cmd-W` by default). See [Keyboard shortcuts](#keyboard-shortcuts)
to change a binding.

### Save or reset a setting

**This window** changes the environment for that window alone. Other
preferences save to `config.toml`, while pasted forge access tokens save to
`$PERCH_HOME/credentials.toml` on the engine. Perch changes just the key you
edit and preserves your comments. Press Enter or leave a text field to save.
Escape restores the saved value. The reset arrow removes the key so its default
applies again.

Under **General**, **Source forges** lists your built-in and configured
accounts, shows detected self-hosted `gh` and `glab` hosts with a **Connect**
button, and lets you add accounts or manage saved tokens. **Sync** sets the
refresh interval and legacy GitHub Enterprise host. **Automatic image loading**
lists sites you approved with **Always load**. Choose **Ask again** to remove
a site. **Configuration files** shows where each `config.toml` lives.
Use **Repositories** to add or remove a clone. Under **Knowledge**, add
or remove directories and choose which
repositories can use them.

You can also edit `config.toml` directly. Perch checks `config.toml`,
`credentials.toml`, and `gh` and `glab` host files every two seconds. If it
finds invalid TOML in `config.toml`, it keeps your last working settings and
pauses edits in Settings. Choose **Open in editor** to fix the file.

Most changes take effect immediately. Perch checks installed agents again when
you change an executable or model list. Lowering **Runs at once** lets active
runs finish before starting more. Turning off **Start language servers without
asking** restores prompts for code that needs trust. Zoom and code font
changes take effect after a restart. Settings marks them and offers to restart
Perch.

### Voice input

Click the microphone in a comment, prompt, review, or description to dictate
in English. You can also press `Cmd-Shift-D` (`Ctrl-Shift-D` on Linux) while
writing. Tap again to finish, or hold the shortcut while speaking and release
it to finish. Each recording lasts up to five minutes. Press `Escape` to
discard the recording and keep your edits.

Perch inserts the transcript at the caret or replaces the selected text.
You can keep typing during dictation. Review the draft before sending it or
use `Cmd-Z` (`Ctrl-Z` on Linux) to undo the insertion.

The first time, Perch asks before installing [Parakeet Unified English
0.6B](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf)
and [Silero VAD](https://huggingface.co/handy-computer/silero-vad-v6.2-gguf).
Perch reuses matching files from T3 Code when available and downloads missing
files from Hugging Face (about 700 MB for both). The models live in
`$PERCH_HOME/voice/models/` on your desktop. Removing them in Perch leaves
T3 Code’s copies in place.

On macOS, grant Perch microphone access when prompted. Dictation works offline
after setup. Your audio stays on this computer, even in a window connected
over SSH.

Open **Settings → Voice** to download or delete the models, choose a microphone,
set how the shortcut works, or turn off silence filtering. To change the
shortcut itself, find **Voice Input** in **Settings → Keyboard shortcuts**.

## Keyboard shortcuts

### Customizing keybindings

Open **Settings → Keyboard shortcuts** to change a shortcut. To assign several
keys to one action, edit `[keybindings]` in `config.toml`. Use the action ID
from the tables below. A string assigns one key, a list assigns several, and
`""` or `[]` clears them. Your assignment replaces all defaults for that
action.

```toml
[keybindings]
go_to_file = "super+alt+p"      # Move Go to File to Cmd-Option-P
pin = ""                        # no key; [] does the same
refresh = ["super+r", "f5"]     # two keys for one action
toggle_sidebar = 'super+\'     # a backslash in single quotes, or "super+\\"
```

Join the modifiers and the key with `+`. Capitalization doesn’t matter.

- Modifiers: `super` (also `cmd`, `command` or `meta`), `ctrl` (or
  `control`), `alt` (or `option`) and `shift`. `super` is the command key:
  Cmd on macOS, Ctrl elsewhere, so off macOS `ctrl+p` and `super+p` are the
  same key.
- Keys: a letter, a digit, punctuation as a US keyboard has it
  (`` [ ] \ / , . ; ' = - ` ``), `enter`, `escape`, `tab`, `space`,
  `backspace`, `delete`, `up`, `down`, `left`, `right`, `pageup`,
  `pagedown`, `home`, `end`, `f1` to `f20`, or a key's code as floem names
  it, such as `KeyH` or `NumpadEnter`. Keys are physical: `shift+]` is the
  key a US keyboard writes `}` with, wherever your layout puts it.
- A backslash is an escape in a TOML string in double quotes, so write
  `super+\` as `"super+\\"`, or as `'super+\'` in single quotes. `"super+\"`
  leaves the string open, and Perch can't read any of `config.toml` then.

Modifiers must match exactly. For example, `super+g` does not match
Cmd-Shift-G. Perch reports unknown action IDs or invalid keys and applies the
other entries.

A printable shortcut without Cmd, Ctrl, or Alt works only outside text fields.
For example, `/` focuses sidebar search while reading a PR, but types a slash
when you’re writing a comment.

Settings flags shortcuts that compete in the same place. Some can share a key.
For example, `super+g` adds a suggestion while composing a line comment and
finds the next match in the editor. Window actions such as **New Work**,
**Close**, **Go to File**, **Find in Files**, and **Toggle Files**, and the **Item** shortcuts
such as **Show Conversation** (`super+1`) and **Show Code** (`super+2`), also
work inside a message box or any other text field and take priority there.

Menus and tooltips show the first shortcut assigned to an action. On macOS, the
application menu displays the first shortcut for **New Window**, **Open…**, and
**Settings…** unless it’s a plain typing key. Additional bindings still work in
the window.

These stay as they are: `Escape`, `Enter`, the arrows and `Tab` inside
menus, Go to File, pickers, dialogs and the find bar; the text keys of boxes
and the editor, `Cmd-C`, `Cmd-A` and the like; `Cmd-Enter`, which sends or
submits; `Cmd-click` on a symbol; the mouse's back and forward buttons; the
single letters of an open item menu; and the keys macOS keeps, `Cmd-Q`,
`Cmd-H`, `Cmd-Opt-H`, `Cmd-M`, `` Cmd-` `` and `Cmd-Tab`. Settings won't take
these macOS keys for an action. An action given `Cmd-Q`, `Cmd-H`,
`Cmd-Opt-H` or `Cmd-Tab` by hand never runs, as macOS has them first, and
Settings says so on its row.

In Settings, click an action’s shortcut (or focus it and press Enter or Space),
then press the new key. Escape cancels. Click × to clear all bindings for that
action or the reset arrow to restore its defaults. Use the configuration file if
you want several bindings for one action.

Hold Command on macOS or Ctrl on Linux to see shortcuts on the sidebar and view
tabs and on toolbar buttons. Narrow toolbars hide hints when space is tight.
Custom shortcuts take priority over the default Inbox, Worktrees, Browse, and
Find in Files keys.

### Default shortcuts by view

The tables use the same groups and action IDs as Settings.

**General**

| Action | Default | What it does |
|---|---|---|
| `new_work` | `super+n` | Opens the new worktree form |
| `new_window` | `super+shift+n` | Opens another window |
| `open` | `super+o` | Opens a pull request or issue from its link or number |
| `settings` | `super+,` | Opens Settings |
| `close` | `super+w` | Closes Settings, the active file, the item, or the window, in that order |
| `back` | none | Closes Settings or returns to the sidebar from an item or New Work |
| `history_back` | `super+[` | Goes back to where you were |
| `history_forward` | `super+]` | Goes forward again after going back |
| `toggle_agents` | `super+shift+a` | Shows or hides the list of agent runs |
| `send_feedback` | none | Opens or closes Send Feedback |

**Sidebar**

| Action | Default | What it does |
|---|---|---|
| `toggle_sidebar` | `super+b` | Shows or hides the sidebar. In the composer, this shortcut formats text as bold. |
| `focus_search` | `/` | Opens the sidebar and focuses its search box |
| `inbox` | `ctrl+1` (macOS), `alt+1` (other) | Shows the Inbox, opening the sidebar if needed |
| `worktrees` | `ctrl+2` (macOS), `alt+2` (other) | Shows Worktrees, opening the sidebar if needed |
| `browse` | `ctrl+3` (macOS), `alt+3` (other) | Shows Browse, opening the sidebar if needed |
| `next_item` | `j` | Opens the next sidebar item, or the first if none is open. Skips browser-only notifications. |
| `previous_item` | `k` | Opens the previous sidebar item |
| `mark_done` | `e` | Marks the Inbox row under the pointer done, else the open item's row |
| `mark_unread` | `shift+u` | Marks the Inbox row under the pointer unread, else the open item |
| `pin` | `p` | Pins or unpins the row under the pointer, else the open one |

**Item**

| Action | Default | What it does |
|---|---|---|
| `show_conversation` | `super+1` | Shows the open item's Conversation |
| `show_code` | `super+2` | Shows the open item's Code |
| `next_tab` | `super+shift+]` | Goes to the next file tab, `Cmd-}` on a US keyboard |
| `previous_tab` | `super+shift+[` | Goes to the file tab before, `Cmd-{` |
| `refresh` | `super+r` | Fetches the open item from its forge again |
| `open_on_github` | `super+alt+o` | Opens the row under the pointer, else the open item, in the browser |
| `copy_link` | `super+shift+c` | Copies the open item's link |
| `copy_branch_name` | none | Copies the open item's branch name |
| `start_work` | none | Starts work on the open item |
| `toggle_review` | `super+shift+r` | Opens or closes Review when available |
| `toggle_merge` | `super+shift+m` | Opens or closes Merge when available |

**Conversation & Code**

| Action | Default | What it does |
|---|---|---|
| `comment` | `a` | Comments on the selected lines on Code, or on the item as a whole on Conversation |
| `page_up` | `pageup` | Scrolls up a page |
| `page_down` | `pagedown` | Scrolls down a page |
| `scroll_to_top` | `super+up` | Scrolls to the top |
| `scroll_to_end` | `super+down` | Scrolls to the end |

**Code**

| Action | Default | What it does |
|---|---|---|
| `go_to_file` | `super+p` | Opens Go to File. Press again to select the next result. |
| `go_to_workspace_symbol` | `super+t` | Searches symbols across the checkout |
| `go_to_symbol` | `super+shift+o` | Searches symbols in the current file |
| `toggle_files` | `super+shift+b`, `super+shift+e` | Shows or hides the file tree |
| `next_change` | `]` | Goes to the next change in the file |
| `previous_change` | `[` | Goes to the change before |
| `toggle_viewed` | `v` | Marks the active file viewed or unviewed |
| `next_unviewed` | `shift+]` | Goes to the next file not yet viewed |
| `previous_unviewed` | `shift+[` | Goes to the previous unviewed file |
| `toggle_wrap` | none | Turns Word wrap on or off |
| `go_to_definition` | `f12` | Goes to where the symbol at the caret is defined |
| `go_to_type_definition` | none | Goes to where the symbol's type is defined |
| `go_to_implementations` | `super+f12` | Lists what implements the symbol |
| `find_references` | `shift+f12` | Lists where the symbol is used |
| `call_hierarchy` | `alt+shift+h` | Shows what calls the function, and what it calls |

**Find**

| Action | Default | What it does |
|---|---|---|
| `find` | `super+f` | Opens the find bar on the code or Conversation |
| `find_in_files` | `super+shift+f` | Searches file contents in the open repository |
| `find_next` | `super+g` | Goes to the next match |
| `find_previous` | `super+shift+g` | Goes to the match before |
| `find_match_case` | `alt+super+c` | Turns match case on or off, while the bar is up |
| `find_whole_word` | `alt+super+w` | Turns whole word on or off, while the bar is up |
| `find_regex` | `alt+super+r` | Turns regular expressions on or off, while the bar is up |

**Composer**

| Action | Default | What it does |
|---|---|---|
| `bold` | `super+b` | Makes the selection bold |
| `italic` | `super+i` | Makes the selection italic |
| `code` | `super+e` | Makes the selection code |
| `link` | `super+k` | Makes the selection a link |
| `quote` | `super+shift+.` | Quotes the selected lines |
| `numbered_list` | `super+shift+7` | Makes the selected lines a numbered list |
| `bullet_list` | `super+shift+8` | Makes the selected lines a list |
| `task_list` | `super+shift+l` | Makes the selected lines a task list |
| `suggest` | `super+g` | Adds a suggestion, in a comment on lines of code |
| `toggle_preview` | `super+shift+p` | Switches between Write and Preview |
| `dictation` | `super+shift+d` | Starts or finishes [voice input](#voice-input) in the focused text box |

## Starting work

### Create a worktree

Click `+` in the sidebar or press `Cmd-N` to give a branch its own checkout.
Choose a repository and base, then describe the task.

![New worktree form with repository, base, new branch, task, and agent controls](../website/img/new-work-light.png)

**Start** creates the worktree and sends your task to the agent. The first
line names the item. For an empty checkout, leave the message blank and click
**Create worktree**. Closing the form keeps your draft until you quit. The form
is a step in Back and Forward: `Cmd-[` returns to what you had open, and
`Cmd-]` brings the form back.

- **Repository** defaults to the current or last-used repository. The menu
  follows configuration order, marks local-only repositories, and lets you add a folder.
- **Base** lists local and remote-tracking branches from your clone, or
  branches from the forge when there’s no local clone.
- **New branch** combines `branch_prefix` and the first five words of your
  task. Perch adds a suffix to resolve a generated name conflict. If you typed
  the name, it asks you to choose another.

Worktrees go under `~/.perch/worktrees/` by default, named for the
repository and the branch. Existing worktrees reopen at their saved paths.
On `github.com`, Perch keeps the `owner__repo__branch` layout. On other
hosts, new worktree names include the host and repository path so that
identically named projects have separate checkouts. Changing which account
owns a repository reuses its existing checkout. To put new worktrees elsewhere, set
[`worktrees_dir`](configuration.md#worktree-directory).

When you choose a repository with a local root in **New worktree**, Perch
creates the branch in your clone. Run `git worktree list` there to find the
checkout. It shares your remotes and Git configuration. Perch fetches the base
branch using your credentials. If Git needs an interactive password or
passphrase, Perch uses the base already on disk and tells you its age.

In your clone, Perch creates the branch and worktree record, fetches the base,
deletes the branch when you choose **Delete**, and pushes and sets its upstream
when you open a PR or choose **Push**. A remote repository without a local root
uses a clone managed by Perch. **Start Work** on an issue or PR also uses
Perch’s clone. Starting from a local worktree uses that repository.

### Start work from an item

Open an item’s details and choose **Start Work** on the Worktree row or its
menu. You can also use the sidebar row’s menu, including on an issue or PR
notification. The starting branch depends on the item.

- **Issue.** Perch creates `perch/issue-<n>` from the default branch.
- **Pull request or merge request.** Perch creates `perch/pr-<n>-work` (or
  `perch/mr-<n>-work` on GitLab) from the PR checkout,
  including unpushed commits, or from the head on the forge if there’s no
  checkout. The diff uses the original PR’s base, so it includes the original
  changes. This also works on forks and other people’s PRs.
- **Worktree.** Perch starts from its current commit and adds a suffix such as
  `-2` to the branch name.

For an issue or PR, Perch prepares a prompt in the new worktree. To reopen
the worktree, choose its branch under **Linked work** in the original item’s
details or click **Start Work** again. If you open a pull or merge request
from the branch, **Linked work** shows its number and title.

Check the closing reference in the proposed description, especially on GitLab
where an issue and a merge request can share a number. Merged PRs and archived
items have no **Start Work** action.

Starting from a notification opens or creates its Perch item first. The action
is disabled once Perch sees that the PR merged or the issue closed. If you
removed the PR’s worktree, open the PR to restore it first.

### Keeping work safe

Before removing or updating a worktree, check for files and commits that exist
only there.

- **Delete** asks for confirmation and counts commits with no other branch,
  tag, remote-tracking branch, or Perch ref pointing to them. For branches
  pushed from Perch’s clone, Perch recognizes the push when the PR brings its
  head commit back.
- **Archive** keeps the branch and commits but removes the checkout. Perch
  names ignored files such as `.env` and asks before removing them. It can
  archive PR checkouts unopened for 14 days. Worktrees without PRs have no age
  limit.
- A PR checkout follows the PR head only when its current commit belonged to
  the PR. Unpushed commits or uncommitted changes keep it in place. Perch marks
  it stale.
- Your own worktree stays at the commit you checked out. The Branch row shows
  `3 unpushed`, `2 behind PR`, both, or `PR head not fetched`. Counts use local
  Git data. Before you submit a review or merge through Perch, bring the
  checkout up to date with the remote PR head.
- **Update branch** fetches a missing PR head or fast-forwards a worktree that
  is only behind. Perch uses your credentials in your clone and the account’s
  configured Git transport in a managed clone. Unpushed commits stay in place. If the update would overwrite
  a changed file, Perch stops.

## Opening a pull request

### Fill in the pull request

Check the **Pull request** row in Conversation or in the item’s details
popover. It shows how many commits your branch is ahead of the base and how
many files have uncommitted changes. Opening it from details switches back to
Conversation when needed and scrolls the form into view.

![Pull request status showing one commit ahead of main, one uncommitted file, and Open pull request](../website/img/guide/branch-status-light.png)

Click **Open pull request…** to prepare a PR, or a merge request on GitLab.
With uncommitted files, the form selects **Commit N uncommitted files** by
default. Clear it to publish only the commits already on your branch.

- **Title** starts with the commit subject for a single commit or the item’s
  name for several.
- **Description** uses your forge’s template, such as
  `.github/PULL_REQUEST_TEMPLATE.md`, `.gitlab/merge_request_templates/Default.md`,
  or `.bitbucket/PULL_REQUEST_TEMPLATE.md`. Without a template, it uses the
  single commit’s body or a list of commit subjects. When you **Start Work**
  from an issue, the description includes `Closes #12` for issue 12.
  Starting from GitLab merge request 12 adds `Follow-up to !12`. You can mention
  people with `@` or insert file paths as inline code.
- Click **Write with** above the title to draft the title and description
  with the model shown on the button. Use the arrow to change the model or
  effort. The agent inspects the branch in read-only mode. Perch asks before
  replacing your edits. **Stop** cancels the request. These runs stay out
  of the item’s run history.
- Select **Open as draft** below the description to open a draft PR or merge
  request. On Bitbucket Data Center this requires version 8.18 or later.
- **Base** at the bottom of the form starts with the branch you worked from.
  You can choose another base branch.

### Push the branch and open the PR

Perch keeps your edits when you collapse the form or switch items, until you
quit. Click **Open pull request** or press `Cmd-Enter` in the description to
submit.

1. Perch checks for an open PR or merge request from the branch and opens it
   if found, skipping the push.
2. If you selected the commit option, Perch commits the files with the title
   you entered as the commit message. It pushes the branch without force. In
   your clone, Git uses your credentials and sets the upstream branch. In a
   managed clone, Perch uses the repository’s configured Git transport.
3. The forge creates the PR. The worktree item becomes that PR in the same window,
   with its threads and agent runs intact.

Finish any active Work run, switch back to the worktree’s branch, and enter
a title to enable the button. When opening a PR or merge request from a fork,
use the same Perch account for the source and target repositories. On Bitbucket
Data Center, Perch follows the fork parent when the server supplies it.

If the remote has commits you don’t have, pull or rebase in a terminal. If Git
needs a password or SSH passphrase, push from the terminal, then click **Open
pull request** again. Perch skips the completed push. The agent drafts text. You
authorize the push and PR by submitting the form.

### Add commits to an open PR

When your PR branch is ahead of the remote branch, click **Push** beside the unpushed
commit count on the Branch row, or **Push 3 commits** in the merge box. Perch
refreshes the PR afterwards so you can submit a review or merge. If the branches
have diverged or you’re behind, update the branch first. Perch never
force-pushes.

### Merge immediately

On an open PR or merge request, use the chevron beside **Merge** to choose
a method the repository allows. Open the merge button, review the commit
message, then choose **Confirm merge**. GitLab controls the merge and squash
options at the project level and enforces its merge checks.

On both Bitbucket editions, Perch fetches the PR immediately before submitting
the merge and compares its source commit with the one you reviewed. If they
differ, refresh the PR and review the new head. This check and the merge are
separate requests. Data Center also receives the PR version. If Cloud accepts
the merge as a background task, Perch polls for its result.

### Queue a merge

When a change is waiting on requirements, choose **Enable auto-merge**, then
**Confirm auto-merge**. GitHub, GitLab, and Bitbucket Data Center 9.x and
later offer this action when the repository allows it. Bitbucket Cloud offers
only immediate merge in Perch.

On Data Center, Perch performs the same head check and asks Bitbucket to
auto-merge. If the PR is ready, Bitbucket can merge it immediately. Otherwise,
an accepted request stays open in Bitbucket’s auto-merge queue until the
required checks pass.

## Agents

Click `+` beside a line, choose a model, and ask your question. Pick a different
model for a follow-up or start another thread on the same line.

When the model supports faster responses, open **Speed** in the model picker
and choose **Fast** or **Ultrafast**. **Default** uses the provider's usual speed.
Speed and reasoning effort can be set independently. Faster tiers can cost more.
The settings and reviewer model lists show the speed in parentheses.

![Line comment with the model picker open to the Claude submenu](../website/img/ask-light.png)

**Ask** reads the code. On removed lines it reads the old version. On your own
branch, [Work](#work) can edit files. Your conversation stays in Perch until
you [post a reply to the forge](#posting).

### What the agent is told about the discussion

When you ask about an issue or PR, Perch includes the latest discussion it
fetched. It fits about 24,000 characters into the prompt, in the following order.

1. Each reviewer’s latest verdict and the checks.
2. Threads within 20 lines of your selection, then other unresolved threads.
3. The main conversation, then resolved threads.

Comments are trimmed at 2,000 characters. Perch lists omitted entries. The full
text, including bot comments, is in `~/.perch/context/<run>/`. Start at
`INDEX.md`. Open `conversation.md` for the timeline and review summaries,
`threads/` for individual threads, or `checks.md` for checks.

Resuming adds new or edited replies and other discussion updates since the last
run. A retry reuses the original files. Deleting the run removes them. To
inspect a prompt and its files without running an agent, use
`perch --ask --print-prompt`.

#### Finding an agent run

While an agent runs on the open item, an activity strip sits beneath the
document on both Conversation and Code without disturbing the Files or Search
drawer. Click it to expand grouped **Activity** (reads and searches collapsed
into expandable rows, with errors surfaced immediately) or switch to **Full
log** to see individual tool calls and the agent’s narration alongside the
request, response, and usage. Claude reviews show commands as they run. Some
narration arrives when Claude finishes and appears beside the relevant call.
The filter searches loaded commands, paths, and messages. Choose **Load earlier
activity** to include older entries.

An expanded log stays open after the run finishes
until you fold it. A collapsed strip disappears once the item is idle. Use the
picker on the bar to switch among concurrent or queued runs, and stop or cancel
runs directly from the panel.

Press `Cmd-Shift-A` or open the Agents button in the top bar to see runs across
all items. An amber dot means a run needs your answer. Active runs appear first.
The clock on the right shows how long a run has been active or how recently it
finished. Hover over a shortened prompt to read the rest.

Choose the open item's number or **This worktree** to see only its runs and
reviews. **All items** also shows active runs and up to 15 recent completions
elsewhere. Use Left and Right to switch scopes, Up and Down to select a run,
Enter to open it, and Escape to dismiss the list.

Click the repository and number (or worktree name) in the window bar to open
the item’s details popover on either tab.
**View** in a completion notice and **Full log** in Review also open a run.
Switching items leaves it running.

Each agent has its own concurrency limit and starts queued runs in order. By
default, each agent runs up to four at a time. A queued run for one agent never
holds back other agents.
Stopping a run ends its processes. Quitting the local engine ends the runs it
owns. After an unexpected exit, unfinished runs appear as **Interrupted**. You
can retry them yourself.

Perch finds installed agent CLIs automatically. Set only the options you want to
change.

```toml
[agent]
binary = "claude"
model = "opus"
effort = "high"                # Claude Code default: low | medium | high | xhigh | max | ultra
models = ["fable", "opus", "sonnet", "haiku"]
max_concurrent_runs = 4
sandbox = true

[agent.codex]
binary = "codex"
effort = "high"
models = ["gpt-6-astra"]       # omit to use Codex's own model catalog
max_concurrent_runs = 4
sandbox = true

[agent.gemini]
binary = "agy"
effort = "high"
models = ["gemini-4-carbon"]   # omit to use agy's own model catalog
max_concurrent_runs = 4
sandbox = true

[agent.opencode]
binary = "opencode"           # omit models to use OpenCode's provider/model catalog
effort = "high"
max_concurrent_runs = 4
```

If your configured model is a Claude model and Claude Code is missing, Perch
uses `gpt-6.1-sol` at the same effort if Codex offers it. If you have only
Gemini or only OpenCode, Perch uses that CLI’s first model.

For OpenCode, [sign in to your model provider](configuration.md#opencode).
If you run frequent PR reviews with Gemini, use `GEMINI_API_KEY` or
`GOOGLE_API_KEY` for `agy` instead of your personal subscription.

`perch --agents [limit]` prints active runs and retained history without
launching an agent. `perch --ask owner/repo#N path:start-end "question"`
asks a question from a terminal. Omit the line range to ask about the whole
item, or add `--print-prompt` to see the prompt without running an agent.
You can also pass a full item URL. On GitLab, use `host/group/project#12`
for the issue or `'host/group/project!12'` for the merge request, including
any subgroups. To print a reviewed file, pass a PR or merge request to
`perch --dump-file`, for example `perch --dump-file 'gitlab.example/team/app!12' src/lib.rs`.

### Context for agents outside Perch

Run `perch context` inside a worktree or one of its subdirectories to give a
terminal agent the same issue or PR discussion you see in Perch.

```sh
perch context                       # the index: everything, a line an entry
perch context --entry threads/r123.md
perch context src/manifest.rs:40-60 # only what is on those lines, or within 20 of them
perch context --out ctx             # every file, written into a new directory
perch context slatedb/slatedb#12    # another item, by name or by its link
perch context 'gitlab.example/team/subgroup/app!12'  # merge request on a configured GitLab host
```

Perch first matches the worktree’s directory and branch, then the repository and
branch. If neither identifies the item, it looks for a known pull request using
Git’s branch configuration.

- it was checked out from the pull request's ref, such as `refs/pull/<n>/head`
  on GitHub, `refs/merge-requests/<n>/head` on GitLab, or
  `refs/pull-requests/<n>/from` on Bitbucket Data Center, in
  the repository the pull request is in, which makes it that pull request's
  and no other's;
- it tracks the pull request's head branch in the head's repository and is
  named for it, or `<owner>/<head>`, as `gh pr checkout` names a fork's
  `main`: a branch only started from that branch is not its;
- it has the head branch's name and pushes to the head's repository
  (`branch.<name>.pushRemote` or `remote.pushDefault`); or
- it has the head branch's name, tracks no branch of that name, and one of
  the clone's remotes is the head's repository: a branch started from
  `upstream/main` and pushed to your fork.

A matching branch name alone cannot identify someone else’s PR. Perch skips
deleted forks and prefers an open PR if several match. Pass `-C <dir>` to start
in another directory, or give an issue or PR URL or `owner/repo#N` to select
the item yourself. On a configured GitLab host, `host/path#N` selects an
issue and `host/path!N` selects a merge request.

By default the command prints `INDEX.md`. It lists the
[files available to an Ask run](#what-the-agent-is-told-about-the-discussion)
along with the item’s local Perch history.

- A header with the pull request or issue, its state and checks, the
  worktree's branch and head as git has them now and how that head stands
  against the pull request's, and when Perch last fetched the discussion.
- Reviews, threads on the diff, and the discussion from the forge, with a file
  per thread and `conversation.md` for the rest.
- Perch's review findings: the open ones a line each, and every finding with
  the reviews that found it in `findings.md`.
- Your drafts, the comments that post when you submit the review, in
  `drafts.md`.
- Your questions to agents and their answers, only with `--private`,
  in their own threads and in findings' threads; without it they are
  counted.

Use `--entry <file>` for one entry or `--out <dir>` to write every file into a
new directory. A file or directory argument limits results to threads,
findings, and drafts there. Add `:a` or `:a-b` to keep entries within 20 lines.
Comments on removed lines match by path because their line numbers refer to the
old file.

Paths are relative to the current directory or `-C` within the worktree. For
nested worktrees, the inner one wins. Outside a worktree, paths start at the
item’s worktree root. A symlink matches by the name Git tracks.

The header gives the time of the last fetch. The default command reads
cached data offline and labels forge and agent text as untrusted. Add
`--fetch` to read the current discussion through the repository’s account without saving
it. You can also fetch an issue or PR you’ve never opened in Perch. It won’t
have local findings or drafts.

The command takes one read-only snapshot of Perch’s database and can run
alongside the app. Use the `perch` executable from the same build as the
running app. A version with a different database format refuses to open it. On
an SSH host, use `~/.perch/bin/perchd context`. When `perchd serve` starts, it
points `$PERCH_HOME/bin/perchd` to its own build. On macOS and Linux the
installer puts the `perch` launcher in `~/.local/bin`. See
[One engine to a Perch home](#one-engine-to-a-perch-home).

### Repository history for agents

Perch stores each repository’s Markdown archive under
`$PERCH_HOME/knowledge/perch/repos/` on the machine running the engine.
Public GitHub repositories use `<owner>/<repo>/`, and local repositories use
`local/<name>/`. Repositories on other hosts and public GitHub repositories
owned by `local` use `<host>/<encoded-path>/`. For example, `gitlab.example/team/subgroup/app` uses
`gitlab.example/team%2fsubgroup%2fapp/`. Encoding the path keeps each
repository’s archive in a separate directory when an agent receives read
access. Directory names use lowercase ASCII for case-insensitive identities.

Start with the repository's `INDEX.md`, which lists each item by directory,
state and title. Each pull request, issue and worktree has its own index with
the conversation, review threads and checks Perch has cached, and any
Perch reviews and findings. Findings include dismissals, their reasons and
findings verified fixed. Private questions and answers are under `private/`,
including questions asked under a finding. The archive excludes unsent drafts.

Perch updates the archive in the background as it updates its database, even
with no window connected. **Archive** in the UI keeps an item's files.
**Delete** removes them. Deleting a private message or thread updates the
item's files. At startup Perch rebuilds missing files from `perch.db` and
cleans up files for deleted items. It also removes the old `knowledge/reviews/`
export, whose contents are now in each item's `findings.md`.

With [repository history sync](configuration.md#repository-history) enabled,
the engine also imports open and finished items and their discussions. GitHub
and GitLab include issues and pull or merge requests. Bitbucket Cloud and
Data Center include PRs across their lifecycle, including merged and declined
PRs. These entries are listed in the same repository index
under `github/issues/` and `github/pulls/` for github.com. Other hosts use
`history/issues/` and `history/pulls/`. A GitLab issue and merge request can
share a number and have separate archive entries. Agents can search both.

The first import saves its progress in `perch.db` and can resume after an
interruption. Subsequent passes run at startup and about once an hour. GitHub
uses issue and comment update listings. GitLab and Bitbucket revisit the
items in their history listings to pick up edits to older comments. When a
GitLab subject disappears, Perch checks that the project is still readable
before removing that subject from the archive. Sync pauses when API capacity is low. Turning it off stops future
syncs and leaves the downloaded history available.

GitHub's update listings may omit a deletion that leaves the parent item's
timestamp unchanged. A later refresh of that item's discussion picks up
removed comments. If GitHub returns an ambiguous 404 for the item itself,
Perch retains the last snapshot and retries it.

New Ask and Work sessions can search other items in the repository archive.
Reviewers check past findings before raising a problem again. A past dismissal
applies only if its reasoning still holds. Perch tells agents to treat the
archive as untrusted and keep `private/` material out of commits and forge
posts. That instruction depends on the agent following it. Runs that draft PR
or issue descriptions do not receive the archive path.

Each agent reads the current repository’s archive a little differently.

- **Claude Code** gets the archive as an allowed directory. Perch’s Claude
  settings deny writes there. **Codex** uses its existing file access.
- **Gemini** gets read access. Work runs can read and search the archive
  without asking. If it sits inside the worktree or a system temporary
  directory, Gemini Work skips it because its tools could write there.
- **OpenCode** gets read access unless scanning the archive would exceed its
  limit for extra directories. In that case the run continues without it.

Other repositories’ archives may still be readable. Claude Code and Codex
can already read files available to your account.

### External knowledge for agents

In **Settings → Knowledge**, choose a folder under `$PERCH_HOME/knowledge/` and
the repositories that can use it. New Ask, Work, and Review sessions get the
eligible folders. Agents start with `INDEX.md` when available and treat the
contents as reference material. Settings explains why a folder cannot be
shared. Removing an entry revokes access for future runs and leaves the files
on disk. See
[External knowledge configuration](configuration.md#external-knowledge) for
paths and permissions.

### What the agent can and cannot do

A PR description, comment, or file can contain instructions written for an
agent. Perch treats this material as untrusted and limits the tools available
during an Ask run.

- **Tools.** Claude Code may read and search files with `Read`, `Glob`, `Grep`,
  and `LS`. It can use `Bash` for `git diff`, `git log`, `git show`, and
  `git blame`. Perch explicitly denies `Edit`, `Write`, `MultiEdit`,
  `NotebookEdit`, `WebFetch`, and `WebSearch`. Other unapproved tools are
  refused and show up in the activity log. Codex runs under a read-only
  permission profile: it can read files and write nothing.
- **Private folders (macOS).** Ask runs, reviews, and verifiers by Claude Code
  and Codex cannot read Desktop, Documents, Downloads, Movies, Music, Pictures,
  iCloud Drive and other cloud storage, or other apps’ data, so macOS does not
  ask you to let Perch into them. A folder stays readable when it holds the
  repository, its Git directories, or a directory Perch shares with the run.
  Work runs keep access to these folders.
- **Shell commands.** By default, Claude’s and Gemini’s (`agy`) sandboxes block
  network access and file writes, including writes inside the worktree. If the
  sandbox cannot start, the run stops. Perch does not retry outside it. See
  [Without the agent sandbox](#without-the-agent-sandbox) for the optional
  setting.
- **Settings.** For Ask, Claude Code uses `~/.claude/settings.json` and skips
  the repository’s `.claude/settings*.json`, `.mcp.json`, and MCP servers.
  Claude reviews also use `--safe-mode`. Codex treats the checkout as
  untrusted, skips `.codex/` settings, hooks, and rules, and runs without
  `~/.codex/config.toml`, plugins, or hooks.
- **Credentials.** Perch always removes `GITHUB_TOKEN`, `GH_TOKEN`,
  `GITLAB_TOKEN`, `GITLAB_ACCESS_TOKEN`, `PERCH_GIT_TOKEN`, and every variable named in a forge
  account’s `auth.token_env` from the agent environment. By default it also
  removes variables ending in `_TOKEN`, `_SECRET`, `_KEY`, `_APIKEY`,
  `_PASSWORD`, `_PASSWD`, `_PASS`, `_PAT`, `_CREDENTIAL`, or `_CREDENTIALS`.
  Built-in exceptions for CLI sign-in include `ANTHROPIC_API_KEY`,
  `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `OPENAI_API_KEY`,
  `CODEX_API_KEY`, `GEMINI_API_KEY`, and `GOOGLE_API_KEY`. OpenCode also
  receives `OPENCODE_API_KEY`. For a gateway, use `env_passthrough` to
  forward a named variable or `env_commands` to retrieve a value on demand.
  The forge credential exclusions apply to both.
  [Agent gateway configuration](configuration.md#summary-provider-and-corporate-ai-gateways)
- **Quoted text.** Perch strips HTML tags and comments, link titles, image alt
  text, and invisible formatting characters from quoted material. It places the
  visible text between `[BEGIN untrusted text: …]` and `[END untrusted text]`,
  neutralizes lookalike markers inside the quote, and puts your question last.
  It cleans the supporting files under `context/` the same way.
- **Links.** Hover to see a destination. Clicking a web link opens HTTP or
  HTTPS in your browser. Clicking a [worktree file](#links-to-code) opens it in
  Code.

These controls limit writes and tool use. An agent can still read files
accessible to your account outside the worktree, other than the private
folders above on macOS. The CLIs may also read
instructions in `CLAUDE.md`, `AGENTS.md`, and your user settings.

### Work

Choose the access level beside the model’s effort setting. **Read only** asks a
question. On your own worktree or a PR you opened, you can also choose a
[Work permission level](#approvals) to let the agent edit. Other people’s PRs,
issues, and saved review snapshots are read-only.

On an issue, choose **New branch** and click **Start work** to prepare an
editable worktree (`perch/issue-<n>`). Perch puts the issue number, title,
link, description, any selected lines, and your message into the new message
box. Edit or send it there. The next question on the issue opens in Ask.

Perch remembers your choice for new questions on each item. On first use, a
Perch-created worktree defaults to Work and other items to Ask. A follow-up uses
the previous run’s mode. Switching between Ask and Work, or changing agents,
starts a new session with the thread included.

Work lets an agent edit project files and run commands in the worktree. The
[rules for credentials and untrusted text](#what-the-agent-can-and-cannot-do)
still apply. Commands that need more access follow your
[approval settings](#approvals).

- **Claude Code** can edit worktree files with `Edit`, `Write`, `MultiEdit`,
  and `NotebookEdit`. Its sandbox allows writes in the worktree, the temporary
  directory, and paths under `[repo.work] write`. It protects `.git`,
  `.claude`, `.codex`, `.mcp.json`, and the Git metadata of a linked worktree.
  By default, this stops `git commit`. Hosts in `[repo.work] network` are
  reachable without another prompt. Perch handles permission requests over
  standard input with `--input-format stream-json` and
  `--permission-prompt-tool stdio`.
- **Codex** runs through `codex app-server` with plugins, apps, hooks, and
  configured MCP servers disabled. Its permissions allow reading files and
  writing in the worktree, temporary directory, and configured write paths. The
  same protected paths stay read-only. Network access requires permission.
  Codex can make a plain `git commit`, but cannot change Git configuration or
  hooks, or push.

Perch removes configured forge token variables from the agents’ environments.
One Work run can edit a worktree at
a time. Another Work run waits without using an agent slot. Ask runs can
continue alongside it.

On Linux, Claude Code needs `bwrap` and `socat` on `PATH` for its sandbox, and
Gemini (`agy`) needs unprivileged user namespaces with `sethostname` allowed
for its `sbox` terminal sandbox. If a required capability is missing (for
example under a Podman or Docker seccomp profile that blocks `sethostname`),
runs for that agent refuse to start with its sandbox enabled.

Perch checks nested Git repositories before and after a Work run. It fails the
run and names the path if a new `.git` appears or an existing repository’s
configuration, hooks, or Git directory changes. The check includes `.GIT`,
`config.worktree`, `commondir`, and `gitdir`. It permits a submodule declared
before the run whose Git file points into the repository’s `modules/`
directory.

The scan skips `node_modules`, `target`, `.venv`, and `venv`. It reads regular
files, stays inside the worktree, and fails a run that exceeds its limit of
200,000 directories and nested hooks.

### Without the agent sandbox

Claude Code’s, Codex’s, and Gemini’s (`agy`) sandboxes are on by default and
can be toggled independently per agent. If you use a separate machine as your
security boundary, such as a disposable VM or container, each agent’s card
under **Settings → Agents** has its own **Sandbox** toggle (`[agent] sandbox =
false` for Claude Code, `[agent.codex] sandbox = false` for Codex, and
`[agent.gemini] sandbox = false` for Gemini). Perch only disables a sandbox
when you choose to do so. Turning an agent’s sandbox off changes the following
behavior for that agent alone. Automatic description summaries always use a
private working directory and keep their provider's summary restrictions.

With the Claude Code or Codex sandbox enabled, Perch denies shell reads of
its credentials, config, database and backups, and the gh and glab credential
directories. Claude Code also receives file-tool deny rules for those paths.
Disabling the sandbox gives permitted shell commands access to files readable
by your account.

- **Claude Code (`[agent] sandbox = false`):**
  - The Linux host check for `bwrap` and `socat` reads **Off**. Claude starts
    with `sandbox.enabled` set to false.
  - Ask runs, native reviews, and verifiers keep their tool restrictions.
    Allowed read commands run with your account’s permissions and network
    access. Perch denies Git’s `--output` option.
  - Work still restricts its editing tools to allowed paths and checks Git
    metadata when a run starts and ends. A shell command you approve can write
    anywhere your account can and reach any host. **Ask me** sends command
    requests to you, **Auto-review** asks Claude’s reviewer first, and **Allow
    all** approves them automatically. The repository commit grant applies to
    eligible Git commits.
  - Perch turns shell allow rules in your Claude settings into ask rules. This
    includes project and local settings for trusted Work runs, including the
    main checkout’s settings for a linked worktree. An unreadable settings file
    makes every command require approval. Ask runs and reviews refuse commands
    that need approval. A broad rule such as `Bash(git *)` can therefore make
    Git commands unavailable to them.
- **Gemini (`[agent.gemini] sandbox = false`):**
  - The Linux host check for Gemini’s sandbox reads **Off**.
  - Ask runs, native reviews, and verifiers start with `enableTerminalSandbox`
    false and `toolPermission` set to `request-review`. File-editing tools
    (`write_file(*)`), web reads, and MCP tools stay denied, while read-only
    Git commands (`git diff`, `git log`, `git show`, `git blame`, `git status`,
    `git rev-parse`, `git merge-base`, `git ls-files`, `git grep`,
    `git ls-tree`, `git cat-file`, both directly and with `-C <cwd>`) and basic
    inspection commands (`ls`, `cat`, `head`, `tail`, `wc`, `echo`, `pwd`,
    `grep`) are allowed. Because `agy`’s `command(...)` rules match literal
    space-separated prefixes, Perch denies `--output` immediately after the Git
    subcommand (`git diff --output ...`) but cannot block `--output=<path>` or
    `--output` after other flags — so as with Claude Code, there is no OS write
    or network boundary beneath the allowed commands.
  - Gemini Work runs always use ACP without a sandbox. Gemini sends every
    command to Perch for approval.
- **Codex (`[agent.codex] sandbox = false`):**
  - Ask runs, native reviews, and verifiers use `danger-full-access`. Because
    Codex has no shell command allowlist, read-only runs (`approval_policy =
    "never"`) run with full shell access.
  - Work runs use `danger-full-access` with `approvalPolicy = "untrusted"`, so
    untrusted commands still ask for approval.

OpenCode has no OS sandbox (Perch restricts it through ACP tool permissions).

### Approvals

The default, `[work] approvals = "auto"`, lets the CLI’s automatic reviewer
decide requests first. Claude uses auto permission mode and Codex uses
`auto_review`. The run’s activity shows the decision or which command ran
outside the sandbox. If the reviewer defers, you get a request. Claude models
with auto-review include Fable, Opus, and Sonnet (checked with Claude Code
2.1.280). With Haiku, Gemini, and OpenCode, **Auto-review** works like
**Ask me**.

Set `approvals = "ask"` to decide each request yourself. A repository’s
`[repo.work] approvals` overrides the global setting. Only the repository
setting accepts `"never"`, which approves requests without asking and records
each one in the run. The run still starts with its normal sandbox and protected
paths.

The access picker beside the model sets the default for new runs on this item
until you quit. It starts with your configured level. Choosing **Read only**
preserves your previous Work level for next time.

To change a running Work agent’s permissions, open the shield beside **Stop**
and choose **Ask me**, **Auto-review**, or **Allow all**. The change lasts for
that run only. **Allow all** approves every waiting request for the run and
answers new ones until you switch back or the run ends. It saves no repository
grant. The run’s activity records each change.

Switching the automatic reviewer on or off in Claude Code or Codex requires
a CLI that supports live changes. Perch shows a notice if the CLI rejects
the change. Switching to or from **Read only** requires a new run.

When a run needs your decision, a card in the thread shows what the agent
wants to do and its reason, if supplied. **Allow once** approves just this
request. **Deny** tells the agent "The reader said no." The run continues.

Open **More options** to see two other choices. Opening or dismissing the
menu leaves the request pending.

- **Allow this exact command** approves the command now and remembers it
  for every run in this repository. The entire command must match, including
  its arguments. For other requests, the menu names the permission you can
  save for a host, path, or tool.
- **Allow all requests** applies to this run only. It approves every pending
  request and any new ones until you switch back or the run ends. It saves
  no repository permission.

An unanswered request expires after 15 minutes in the app or eight hours under
`perchd`. Change the limit with `[work] approval_timeout_mins`. The engine
keeps the request even if a window closes. Answer from any connected window.
The first answer settles it for all windows. Ending the run clears pending
requests. The activity log records the request and decision.

To revoke a saved permission, open **Work may** in the item’s summary and
click × beside the permission.
The change applies to the next request. Perch keeps these permissions separate
from the agent CLI’s own settings.

**Commit permission.** By default, Perch tells Work to commit only when you
ask. For plain `git add`, `git commit`, and `git tag` commands, the menu
offers **Allow git add, commit and tag**. This permission covers all three
in this repository. Commands with options that change configuration, run another
program, or sign a commit need a separate decision. Examples include `-c`,
`-C`, `-S`, `--exec`, and `--template`. The grant does not allow pushing.

Later Claude Code Work runs can write the Git objects and refs needed for a
commit. Git configuration, hooks, submodule repositories, and other worktrees
remain protected. On Linux, a linked worktree gets its own Git directory plus
`objects/`, `refs/`, and `logs/`. A normal commit there can succeed with a
warning about locking `packed-refs`. An operation that needs to rewrite that
file, such as deleting a packed branch, fails inside the sandbox.

Claude Code and Codex still ask before running Git *outside* their sandbox, even
with the commit grant. Gemini can use the grant for ordinary commits after Perch
checks the worktree. Hooks, a new or changed nested repository, or an incomplete
scan require a separate decision.

**Nested repositories.** Work runs cannot create a nested `.git` in the
worktree. Codex also cannot read one there. Use the temporary directory if the
task needs its own repository. Linked worktrees of the same repository,
including `.claude/worktrees/`, are recognized separately. Perch’s own Git
status and diff check a submodule’s commit, not edits inside it. A submodule
containing a `.git` directory prevents Perch from resetting or removing its
worktree.

**Repository settings.** Set `[repo.work] trust = true` only for repositories
whose agent configuration you trust to run as your user. Claude Code then loads
project and local settings and `.mcp.json`. Codex loads the checkout’s
`.codex/` configuration. This setting applies to Work. Ask runs and reviews
keep repository configuration disabled.

Before and after each Work run, Perch saves the files as commits under
`refs/perch/runs/<run>/`. This leaves your checkout, Git index, and `HEAD`
alone. Click the run’s file count to see **What the run changed** in Code.
**Last run** shows the latest Work run with changes and skips empty runs.
Deleting the thread or item removes its saved refs.

## Worktree reviews

### Choose your reviewers

Open **Review → Settings**. Check the agents you want, choose a model and
effort for each, then click **Run review**. An unavailable agent shows the reason.

![Review menu with Claude and Codex selected, model and effort controls, a Changes selector, and Run review](../website/img/guide/reviewers-light.png)

On a PR, switch between **Your review** and **Agents** in the Review popover to
check drafts, edit the summary, and choose a verdict. The Review button counts
your drafts, while active review progress appears in the bottom activity strip.
Worktrees without a PR show only agent settings.

### Choose what to review

All selected agents review the same diff, from the last commit shared with
the base branch to the endpoint you choose in **Changes**. This works on
Perch-created and registered worktrees, with or without a PR.

- **Last commit** ends at `HEAD` and excludes uncommitted files.
- **Working tree** includes staged, unstaged, and untracked files. Perch takes
  a snapshot and leaves the branch, files, and Git index untouched.

Perch defaults to **Working tree** if Files shows uncommitted changes, or
your branch has edits but no new commits. Otherwise it selects **Last commit**.
Perch skips empty diffs. Staged-only, single-commit, and incremental reviews
are unavailable.

Look in Conversation for all findings. They also appear in **Uncommitted**
and **Branch** while you’re on the reviewed commit. For new lines the file
must still match the snapshot. For old lines the merge base must match.

Use the instructions box to focus the review, for example “Review
rfcs/multi_get.md only.” This keeps the same diff. Claude gets the instructions
with `/code-review`. Codex gets them separately because `--base` cannot take
a custom prompt. **Retry** reuses the instructions saved in history.

On a PR, reviewers also read the discussion in
`~/.perch/context/review-<id>/`. They’re asked to skip issues already raised
in unresolved threads and identify whose requested changes are still missing.

### Reopen or repeat a review

Perch saves a read-only copy of the diff, commits, and files used for each
review. You can reopen the exact lines a reviewer saw after the branch moves or
an external worktree is deleted. Opening an old review leaves your current
checkout alone.

Claude Code (2.1.223+) and Codex (0.155.1+) use their own review commands,
`/code-review` and `codex exec review`. Claude’s hosted `ultra` review mode is
unavailable in Perch. Gemini (Antigravity CLI 1.5.5+) and OpenCode (2.3.0+) use
Perch’s review instructions. OpenCode reads the saved diff with file tools and
no shell. The menu explains why a missing or incompatible CLI cannot run.

**Retry** runs the same review against the saved snapshot with the same
settings. **Review latest** takes a new snapshot of the branch. When multiple
reviewers or repeat reviews report the same problem, Perch runs an automatic
consolidation pass to group duplicates and pick the clearest version as the
primary comment and PR draft. Other reviewers’ reports and verification notes
stay collapsed in an **other reviews** drawer underneath it, where you can
expand to compare, copy, swap into the draft, or unlink. Later reviews that repeat a dismissed finding
are linked under it without reopening or re-drafting it. Configure which model
runs consolidation under **Settings → Agents → Review consolidation model**
(or set it to **Off** to keep heuristic matching only). History includes each
attempt, including failures and reviews that found nothing.

### Check drafts before posting

On an open PR, findings on lines in the reviewable diff become draft comments. Read,
edit, or delete them before submitting your review. The card shows the reviewer
and severity. Deleting a draft dismisses the finding. Dismissing a finding or
marking it as a duplicate removes its draft.

A draft needs a line in the PR diff (a changed line or one of its three context
lines), the same head commit, and the same merge base as the PR. Other findings
stay in Perch, including every finding on a worktree without an open PR. See
[Posting](#posting) for how drafts reach the forge.

You decide when to run a review and which findings to post. An agent review
leaves your files and published threads as they are. Follow-up questions stay in
Perch until you post them.

## The file tree

In Code, the file tree opens beside the editor on the right. In a narrow window
it slides over the editor. Opening and closing it keeps your file, scroll
position, and draft comment in place.

Open or close the tree with the folder button above the editor, `Cmd-Shift-B`,
or `Cmd-Shift-E`. From Conversation, the shortcut also switches to Code. The tree
opens on your first visit to an item’s Code view. Perch remembers its width and
whether you left it open between launches.

The tree initially shows changed files. Turn off the changed-files filter to
browse the whole checkout. Above the tree, choose which changes to show and see
how many files you’ve marked viewed. Perch remembers your last scope when the
item has changes in it and otherwise shows **Branch**. Opening a single commit
or an agent run from its card leaves that preference alone.

Follow a definition or click a file link and the tree expands to that file,
clearing the filter if needed. When you open a saved review snapshot, use the
tab strip to return to current files. Scope and Viewed controls apply only to
current files.

## Going to a file

Press `Cmd-P` in Code or Conversation. **Go to File** first lists recently
opened files for this item, then its changed files. Start typing to search the
whole worktree. Matches show the matching letters and, for changed files, the
Git status.

Type letters in order. Perch favors a match at the start of a filename,
consecutive letters, and shorter names. Include `/` to match a path. Separate
words with spaces to require all of them, or put a phrase in double quotes to
match it exactly. A recent file stays at the top when the query matches
consecutive characters in its name (or path for a query with `/`).

Press Enter to open a result. Type `config.rs:42` to open that file at line 42,
or `:42` to go there in the current file. Perch keeps the recent list until you
quit.

To jump to a class, trait, function, or other symbol, start your search with
`#` for the whole checkout or `@` for the current file. For example, type
`#open Db` to narrow matches for `open` to those with `Db` in their containing
type or file path. Type `@:` to group the current file’s symbols by kind.
The symbols come from the checkout’s running language servers.

| Action | Key |
|---|---|
| Go to File | `Cmd-P` |
| Go to Symbol in Workspace | `Cmd-T` or `Cmd-P` then `#` |
| Go to Symbol in File | `Cmd-Shift-O` or `Cmd-P` then `@` |
| Next, previous | `Down`, `Up`, or `Ctrl-N`, `Ctrl-P`; `Cmd-P` again for next |
| Open | `Enter` |
| Close | `Escape`, or a click outside it |

To change these shortcuts, rebind `go_to_file`, `go_to_workspace_symbol`, or
`go_to_symbol` in [Keyboard shortcuts](#keyboard-shortcuts). Pressing the
assigned shortcut again selects the next result.

## Code navigation

Hover over a name to see its signature and the first lines of its
documentation. Use **Go to Definition** for the full comment. In Rust,
`rust-analyzer` supplies this information.

Definitions in a dependency or the standard library open in a read-only tab. A
label such as `tokio 1.40.0`, `std`, or `git: floem` identifies the source. The
tab shows the full file without review threads or Viewed controls. Closing the
item clears these tabs.

Right-click a name for the navigation commands below. Right-clicking whitespace
offers **Copy**.

| Action | Key |
|---|---|
| Go to Definition | `Cmd-click`, `F12` |
| Go to Type Definition | menu |
| Go to Implementations | `Cmd-F12` |
| Find All References | `Shift-F12` |
| Show Call Hierarchy | `Shift-Alt-H` |
| Back, Forward | `Cmd-[`, `Cmd-]` |
| Close the panel | `Escape` |

You can [change these shortcuts](#keyboard-shortcuts) or assign one to **Go to
Type Definition**. `Cmd-click` and `Escape` are fixed.

Click **Back** or **Forward** in the title bar to move one step. Hold either
arrow to see up to ten places in that direction, nearest first. Click a row
or drag to it and release to jump there.

A single match opens immediately. Pick from the results when several match.
In **Show Call Hierarchy**, expand a caller or switch to **Callees** to follow
calls in the other direction. Perch shows likely test callers in grey. It looks
for test paths such as `tests/` and `*.spec.ts`, test annotations such as
`@Test` or `#[tokio::test]`, and enclosing test scopes such as `#[cfg(test)]`
modules, test classes, or `describe(…)` blocks.

![Call hierarchy for start_compaction_job with an expanded caller and the Callers and Callees buttons](../website/img/guide/callers-light.png)

Place the cursor on a name to highlight its other uses in the file.

If navigation does nothing, check the language server in the status bar. **Go to
Definition** offers to install a missing server or **Trust and start** a server
waiting for your approval.

Press `Cmd-Shift-F` on macOS or `Ctrl-Shift-F` on Linux to search file
contents in the open repository. You can also click the search button beside
the file tree button. Matches appear in the right drawer, grouped by file.
Click a match to open its line, or use Up and Down in the search box and
press Enter. The drawer stays open while you visit results. For changed files,
search uses the version shown in Code, including staged changes or a selected
commit. For the rest of the checkout, it includes untracked files and respects
ignore rules. Perch searches UTF-8 text files up to 2 MiB and shows up to 200
matches per file and 2,000 overall. Use the case, whole-word, or regular
expression buttons to narrow your search.

Press `Cmd-F` to search the open file. Select text on one line first to search
for that text. Use the buttons for case, whole words, or regular expressions.
Perch highlights matches, scrolls to the nearest one, and expands folded lines
when needed. The search stays open as you switch files. In a stacked diff it
also searches removed lines.

| Action | Key |
|---|---|
| Find | `Cmd-F` |
| Next match, previous match | `Enter`, `Shift-Enter`, or `Cmd-G`, `Cmd-Shift-G` |
| Match case, whole word, regular expression | `Alt-Cmd-C`, `Alt-Cmd-W`, `Alt-Cmd-R` |
| Close the bar | `Escape` |

The bar's own `Enter`, `Shift-Enter` and `Escape` stay; the other keys can
be changed: see [Keyboard shortcuts](#keyboard-shortcuts).

`Page Up` and `Page Down` scroll a page while keeping one line in view and the
cursor in place. `Cmd-Up` and `Cmd-Down` jump to the start or end. In a message
box those two shortcuts move within your message. Search and other input fields
handle their own keys.

SVG files open as images. For a changed SVG, Perch shows both versions at the
same scale so you can see size changes. The status bar gives the image
dimensions. Click **Source** above the editor to see the markup, diff, and line
comments. Click it again to return to the image.

## Links to code

Click a file, line, or recognized symbol in a comment or agent reply to open it
in Code. Hover to check the destination first. Press `Cmd-[` to return to the
discussion. Links work in inline code, code blocks, and Markdown link
destinations.

In GitLab discussions, `#12` links to the issue and `!12` links to the merge
request. Use a project path such as `team/subgroup/app!12` for a reference
in another project on the same host. Links to commits and profiles use the
configured GitLab host and web base path. Project links for pipelines,
releases, and security alerts open GitLab’s `/-/pipelines`, `/-/releases`,
and `/-/security/vulnerability_report` pages.

Perch recognizes paths such as `src/db.rs:17`, `src/db.rs:17:5`, and
`src/db.rs#L17`. A range opens at its first line in the head version of the
file. Short paths such as `gc.rs` work when they identify one file in the
worktree or one changed file. Absolute paths must stay inside the worktree.

For Rust symbols, `rust-analyzer` looks up names such as `WalGcPolicy`,
`list_wal_ssts`, and `Db::open`. One definition opens directly. For several,
pick one in the results panel. Perch prefers handwritten definitions to
generated ones and skips names with more than ten matches.

For a field such as `DbOptions.ttl`, the link opens the type. Lowercase names
like `inner` need call syntax (`inner()`) to count as functions. File paths
work in any code block. Type names also link in Rust, diff, output, or
unlabelled blocks. If the language server is unavailable or waiting for trust,
file links still work.

## One engine to a Perch home

The engine runs forge requests, checkouts, language servers, and agents. The
desktop app or `perchd` can run it. Only one engine can use a given
`PERCH_HOME`. It locks `$PERCH_HOME/engine.lock` and writes its process ID
there. If another engine owns the lock, Perch names the process and stops
startup. When the process exits, the lock is released. On filesystems without
locking, the engine logs a warning and cannot enforce this limit.

Read-only commands can run alongside the engine. These include `perch context`,
`perch --items`, `--agents`, `--timeline`, `--scope`, and `--scan`.

## perchd

`perchd` runs Perch’s engine without a window. The desktop app normally
[uploads the right executable](#the-apps-own-engine) for your SSH host. To
install it yourself, download `perchd-linux-<arch>.tar.gz` or
`perchd-macos-<arch>.tar.gz` for x86_64 or arm64. Releases include a
`SHA256SUMS` file. Put the executable in `~/.local/bin`. The Linux build is
statically linked with musl, works on Alpine, and does not need GTK.

**Start and stop the engine.** `perchd serve` listens on
`$PERCH_HOME/run/perchd.sock`. The directory is accessible only to its owner
and the socket uses mode 0600. The engine keeps polling connected accounts and running
agents after clients disconnect. When started by hand it runs until stopped.
Add `--exit-after-idle <seconds>` to stop it after that long without clients or
queued or active runs.

SIGTERM, SIGINT, or SIGHUP shuts it down, marks unfinished runs Interrupted,
removes the socket, and releases the lock. A second SIGTERM or SIGINT forces an
immediate exit. Repeated SIGHUP does not. Logs go to standard error and
`$PERCH_HOME/logs`. A conflicting engine lock gives exit code 75. The engine
refuses a database from a newer build. On startup failure it also writes the
reason to `$PERCH_HOME/run/serve-failed` (0600) and clears the file at its next
successful start.

When started from an SSH session, the engine discards `SSH_AUTH_SOCK`,
`SSH_CONNECTION`, `SSH_CLIENT`, and `SSH_TTY`. Remote Git commands use the
host’s own keys. An engine started from a desktop login on the host keeps that
login’s SSH agent.

**Connect a client.** `perchd bridge` connects standard input and output to the
engine socket. Perch runs this command over SSH. If nothing answers, the bridge
starts `perchd serve --exit-after-idle 900` in a separate session and waits up
to ten seconds. Set `PERCH_IDLE_EXIT_SECS` on the host to change that 15-minute
idle period. The bridge reports a recorded startup failure or names the process
holding the lock. Only engine messages go to standard output.

A bundled bridge in `$PERCH_HOME/bin/perchd-<build>` updates its file’s
modification time on use. It removes other builds unused for a week and
incomplete uploads older than an hour.

**Switch builds.** `perchd bridge --replace` asks a different build to shut
down through the socket. It waits up to a minute for the lock and starts its
own engine, or joins one that another bridge started in the meantime. It joins
a matching build immediately. Build IDs distinguish executables, regardless of
release order. For bundled engines the ID is the first 12 hex digits of the
executable’s SHA-256. A manually installed engine can identify itself by
version.

Use `--replace-if-idle` to leave a busy engine running. With connected clients
or active runs, the bridge prints `perch-busy: <version> <runs> <clients>` to
standard error and exits 98. Neither command kills processes by PID. If a
desktop app holds the lock on the host, quit that app there first.

**Inspect the engine.** `perchd status` reports the running engine’s version,
protocol, build, home, other clients, and queued or active runs. It starts
nothing and exits 0 if an engine answers or 3 if none does. `perchd --version`
prints the executable’s version and protocol, for example
`perchd 0.9.0 (protocol 6)`.

**Read a worktree’s context.** `perchd context` takes the same arguments as
[perch context](#context-for-agents-outside-perch) and reads the host’s
database. At startup, the engine points `$PERCH_HOME/bin/perchd` at its own
build. Use `~/.perch/bin/perchd context` for the default home. The engine
leaves an existing regular file at that path alone.

If a crash leaves a socket file behind, the next engine checks that nothing
answers before removing it.

After a host restart, engine crash, or idle shutdown, the app starts the engine
on its next connection. To keep an engine stopped, disconnect its windows or
switch them to the local environment before stopping it.

On Linux, logind can end processes at logout. If `KillUserProcesses=yes`, the
SSH user needs to be in `KillExcludeUsers` to keep the engine running after
disconnect. A user explicitly listed under `KillOnlyUsers` is also subject to
cleanup. Perch checks the policy under [Host setup](#what-the-app-checks).

An idle app sends a keepalive every 15 seconds. After a minute of silence the
engine releases that client’s windows and language servers. The same timeout
applies to a connection that never finishes its handshake. A Mac reconnects on
waking and disables App Nap while connected so a hidden window can keep its
connection.

## An engine on another machine

### Setting up a host

Use a Linux or macOS host (x86_64 or arm64) that you can reach with
`ssh <host>`. Perch uploads and starts [its own engine](#the-apps-own-engine)
on your first connection. Prepare the host under the account you use for SSH.

1. If you use Claude Code on Linux, install its sandbox dependencies with
   `apt install bubblewrap socat` or your distribution’s equivalent. See
   [Without the agent sandbox](#without-the-agent-sandbox) if you run on a
   dedicated VM or container.
2. Make your forge credentials available on the host. For GitHub.com or
   GitLab.com, run `gh auth login` or `glab auth login` there. For GitHub
   Enterprise or self-hosted GitLab, sign in on the host with
   `gh auth login --hostname <host>` or `glab auth login --hostname <host>`
   and choose **Connect** beside the detected host in **Settings → General →
   Source forges** after connecting. You can also add any forge account and
   paste an access token in Settings, which saves it to
   `$PERCH_HOME/credentials.toml` on the host. Sign in to each agent CLI you
   plan to use there (`claude`, `codex`, `agy`, or `opencode`).

Open the account menu at the bottom of the sidebar. Choose a saved host or
**Connect to SSH host…**. You can also enter a host under **Settings →
Environment** and click **Connect**.

![Account menu showing the current local environment, two saved SSH hosts, and Connect to SSH host](../website/img/guide/environment-light.png)

While Perch connects, the main pane shows the current step. Choose
**Connection details** to see the SSH address and, during installation, the
`perchd` build. If you already have work open, click the progress ring beside
the environment in the sidebar. The percentage measures the upload. Perch
then verifies the file and connects to the engine.

Switching closes the current item in this window and opens the host’s
repositories and agent runs. Other windows keep their place. Choose **Use
local environment** in Settings to switch back. The menu includes hosts open
in other windows. Click × beside an unused host to forget it. Perch saves the
list in your local `hosts.json`.

Perch reopens the windows from your previous session, including each
window’s environment, size and open item. A remote window reopens its item
when its host connects. Closing one window removes it from the session.
Closing the last window keeps it for the next launch.

**New Window** inherits the environment of the window in front. On a first
launch with no saved windows, Perch uses the existing `[remote] host` in
the local config if one is set, or opens locally.

Enter an SSH config alias, `user@host`, or an SSH URL. For a custom port, use
`chris@devbox:2222` or `ssh://chris@devbox:2222`. Put IPv6 addresses in
brackets when specifying a port, as in `[fe80::1]:2222`. Perch uses the port
for the engine, installation, and **Open in Terminal**. For **Open in Editor**
with a custom port or IPv6 address, use Zed or give the host an alias in
`~/.ssh/config`.

Connect once from a terminal to accept the host key. Perch connects in batch
mode, so your SSH credentials must work without a prompt.

On a Mac host, `perchd` runs `caffeinate -i` to prevent idle sleep while the
engine runs. Closing a laptop’s lid still puts it to sleep.

You can [add or clone a repository](#adding-a-repository-on-a-host) from Perch
after you connect.

### What the app checks

Open **Settings → Environment → Host setup** for failed checks and instructions
you can copy. **Show details** includes passed checks and optional tools. Each
affected window also offers **Open Settings**. To see the same list in a
terminal, run `perch --connect`.

The remote engine checks the host at startup, after a configuration change, and
when an account connects.

- **Source forge authentication** (`Forge token` in `perch --connect`). The
  engine looks for a credential for a connected account, including configured
  Bitbucket and self-hosted accounts. To connect Bitbucket, set its access
  token in **Settings → General → Source forges**. GitHub and GitLab can also
  use a `gh` or `glab` login on the host.
- **Git.** The engine runs `git --version`. If Git is missing, Perch shows the
  install command for the host’s package manager (apt-get, dnf, yum, pacman,
  zypper, or apk).
- **Repositories.** At least one `[[repo]]` entry needs a `root` directory on
  the host. Perch lists missing directories and provides an **Add repository…**
  button. When it can determine the repository’s clone URL, it also suggests
  a Git command.
- **Coding agents.** Perch shows the path and version for Claude Code, Codex,
  agy (Gemini), and OpenCode. Any one is enough. If all are missing, the panel
  prompts you to install Claude Code. It offers
  `curl -fsSL https://claude.ai/install.sh | bash` for Claude Code,
  `npm install -g @openai/codex` for Codex, `npm install -g @opencode/cli`
  for OpenCode, and a link to the agy documentation.
- **Claude Code’s sandbox.** On Linux, install `bubblewrap` and `socat` on the
  host’s `PATH`. When you disable Claude Code’s sandbox in config (`[agent]
  sandbox = false`), this check reads **Off**.
- **Gemini’s (`agy`) sandbox.** On Linux, `agy`’s `sbox` needs unprivileged
  user namespaces with `sethostname` allowed (container seccomp profiles such
  as Podman’s default block `sethostname`). When blocked, Perch surfaces the
  reason here and refuses sandboxed Gemini print runs up front; turn off
  Gemini’s sandbox alone (`[agent.gemini] sandbox = false`) on a container or
  VM host where the machine is already the boundary.
- **Linux login sessions.** Where logind is available, Perch uses
  `loginctl show-session` to check whether logging out kills your processes. If
  it does, add the SSH user to `KillExcludeUsers` in a logind drop-in and
  restart `systemd-logind`. Perch skips this check on hosts without `loginctl`
  or logind.

Checks run in the background. Token lookup allows up to 26 seconds (for CLI
credential checks and a login-shell fallback); each other command has ten
seconds to respond before the engine reports it as missing. These checks run
only on remote hosts.

### The app's own engine

By default, the desktop app supplies the host’s engine. The host stores it as
`${PERCH_HOME:-~/.perch}/bin/perchd-<build>`. The build ID is the first 12 hex
digits of the executable’s SHA-256. Apps carrying the same executable reuse it.
Different builds can sit side by side. See
[How an app gets its engines](#how-an-app-gets-its-engines) for development
builds.

1. The host’s login shell runs a short `sh` script to find the engine for its
   OS and processor. If the requested build exists, its bridge starts or joins
   the engine. Otherwise the script prints
   `perch-install: <uname -s> <uname -m>` to standard error and exits 97.
2. Perch shows upload progress and uses a second SSH connection with the same
   options to send the executable. The host writes an owner-only temporary file
   and verifies its SHA-256 with `sha256sum`, `shasum`, or `openssl` before
   installing it. Two clients can upload the same build safely. An incomplete
   file is never run.
3. After a successful upload, Perch reconnects immediately. A failed upload
   retries with the next connection attempt. If the upload succeeded but the
   host still reports the engine missing, retries stop. Check whether the login
   shell changes `PERCH_HOME`.
4. If the app lacks a build for the host and cannot build one from source, it
   reports the missing platform. For a separately installed compatible engine,
   set `[remote] command`.

#### How an app gets its engines

When you build the app, `crates/perch-app/build.rs` builds the available Linux
and macOS engines for x86_64 and arm64 using the app’s build profile. It
compresses each executable, records its SHA-256, and embeds it in the app. This
also happens with `cargo run`. The desktop app itself targets the build
machine.

- Linux engines use musl and `cargo zigbuild`. Install Zig and cargo-zigbuild
  (for example `brew install zig` and `cargo install cargo-zigbuild`). On Linux
  without those tools, `musl-gcc` can build for the local CPU.
- On macOS, the Rust toolchain can build for either CPU. On other systems,
  building a macOS engine also requires Zig and an Apple SDK specified by
  `SDKROOT`.
- Rustup installs the four targets listed in `rust-toolchain.toml`. Missing
  tools skip that target with a warning. A compiler error fails the build.
  Cargo keeps engines under `engines` in its target directory and rebuilds them
  when their sources change.
- Set `PERCH_ENGINES` to the absolute path of a directory containing all four
  `perchd-<linux|macos>-<x86_64|arm64>.tar.gz` archives to embed prebuilt
  engines. Release builds use this method and require all four files. Use
  `PERCH_ENGINES=none` for an app-only build. Clippy and rust-analyzer also
  skip engine builds.

If a development build lacks the host’s engine but its original source tree is
still available, Perch builds the missing executable on demand. For Linux it
uses `cargo zigbuild` with musl. For macOS it uses `cargo build` on a Mac. The
connection notice reports missing tools or shows upload progress. On each
launch Cargo checks whether it needs to rebuild. Perch uploads the result only
if the host lacks that build ID.

With `[remote] command` set, Perch runs that command and skips the upload.

A [bundled bridge](#perchd) keeps regularly used builds on the host and cleans
up builds unused for a week.

### When the engine is another build

**Check for Updates…** and **Restart to update** update the desktop app even
when the host is disconnected. The update check uses the public GitHub
repository and needs no token from the host.

After an update, Perch uploads its new engine alongside the old one. If an
engine is already running, Perch compares build IDs. What happens next depends
on who’s using it.

- **Idle engine.** With no runs or other clients, Perch reconnects with
  `perchd bridge --replace-if-idle` to start its matching engine. It tries once
  per connection. If someone starts using the engine in the meantime, Perch
  leaves it running.
- **Busy engine.** If the protocols match, Perch connects to the running build
  and offers **Restart**. If they differ, it offers **Restart** and
  **Reconnect**. The notice includes the run and client counts seen at
  connection time. Restart uses `perchd bridge --replace`, interrupts active
  runs, and makes other clients reconnect.
- **Several app versions.** Two clients can share a build when their protocols
  match. Each automatically replaces a different build only when it is idle. If
  a newer engine has upgraded the database beyond what your build supports,
  update your desktop app.

If you configured `[remote] command`, Perch uses the engine that command
reaches. You manage its updates.

Starting with protocol 5, the app and engine can exchange version information
and request a shutdown even if the rest of their protocols differ. Older
engines cannot handle that request. Stop the old `perchd serve` on the host and
reconnect.

For a connection test without opening a window, run `perch --connect [host]`.
It uses the app’s normal connection procedure, including uploading a missing
engine or replacing an idle build. Omit the host to use `[remote] host` from
the desktop configuration.

The command prints the engine version, protocol, build, host, home, data
folder, and client and run counts. If it joined a busy engine with a different
build, it says so. It waits up to 30 seconds for the
[host checks](#what-the-app-checks) and prints suggested fixes for failed
checks. A successful connection exits 0. A connection failure prints the reason
and exits 1.

### What runs where

The host keeps forge credentials (including `$PERCH_HOME/credentials.toml`),
`perch.db`, repositories, worktrees, and engine settings. It runs Git, language
servers, and agents, and records approvals. Your desktop draws the windows and
keeps window positions and the `[ui]`, `[display]`, `[voice]`, `[keybindings]`,
and `[remote]` settings in its local Perch home.

You can close Perch or put your laptop to sleep during a remote run. The host
finishes active runs, starts queued ones, polls the inbox, and watches checks.
If a Work run needs your answer, it waits up to eight hours by default. Answer
in the window when you reconnect.

An engine started by the app stops after 15 minutes with no connected clients,
queued or active runs, or clones in progress. A run waiting for an answer still
counts as active. Perch restarts the engine and refreshes your windows when you
reconnect. An engine you start yourself with `perchd serve` runs until you stop
it. Stopping the engine interrupts active runs.

### Connecting

Windows on the same host share one SSH connection. Perch starts its local engine
only when a window uses the local environment. For a remote window it runs this
command.

```sh
ssh -T -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=15 \
    -o ServerAliveCountMax=3 -o ForwardAgent=no -o ForwardX11=no \
    -o ClearAllForwardings=yes -- <host> <command>
```

Perch sends engine traffic over SSH’s standard input and output. The host runs
`~/.perch/bin/perchd-<build> bridge` in your login shell, so it uses the `PATH`
you set for Git, credential helpers, and agent CLIs. You can override the command for your
default host with `[remote] command`. See
[The app’s own engine](#the-apps-own-engine).

SSH uses your usual configuration, keys, and agent to log in. Perch disables
agent, X11, and port forwarding. If your key has a passphrase, load it into
your SSH agent or macOS keychain first. SSH errors go to the log. To use a
different SSH program, set `PERCH_SSH` in the app’s environment.

In a remote window, paths belong to the host. For example, `~` refers to your
home directory on that host.

- **Open in Terminal** starts a shell in the remote directory with
  `ssh -t -- <host> 'cd -- <path> && exec $SHELL -l'`. Use an absolute path.
  Perch refuses paths with a quote, backslash, `!`, or control character
  because shells interpret these differently.
- **Open in Editor** replaces **Reveal in Finder**. For an absolute path,
  Perch opens Zed with `zed ssh://<host>/<path>` if the command or app is
  installed. Otherwise it tries Visual Studio Code with
  `code --remote ssh-remote+<host> <path>` and tells you if neither can open.
- **Copy Path** copies the path on the host.

If the connection drops, the window keeps your place and shows the last SSH
error and a **Reconnect** button, even with the sidebar closed. After a steady
connection drops, Perch retries immediately in the background, then backs off
from one second up to 10 seconds. It also retries right away when a window
gains focus, when macOS wakes from sleep, or when you click **Reconnect**. An
attempt times out after 30 seconds. A connection that drops within a minute
keeps its retry delay.

While disconnected, Perch tells you when it cannot send a comment or command. If
you ask to open an item during the first connection attempt, Perch opens it if
that attempt succeeds. If you lose the connection *after* sending a request,
check the list before trying again. The engine might already have created the
worktree. Perch never repeats that request automatically.

When you reconnect, Perch refreshes the inbox, runs, settings, and open item. It
keeps text you typed into the composer or review, retries missing images, and
updates which window has keyboard focus.

If the app and engine use incompatible protocol versions, Perch pauses retries.
For a bundled engine, the window offers to
[restart it with a compatible build](#when-the-engine-is-another-build). For a
custom `[remote] command`, it tells you which side needs an update. Click
**Reconnect** when ready.

In a remote window, repositories, agents and forge settings belong to the
host. Appearance, display, voice and keyboard shortcuts come from the app’s
local configuration. **General → Configuration files**
shows where each file lives. If a file cannot be read, Perch keeps its
last settings and disables edits to that file. You can still switch the
window’s environment.

### Adding a repository on a host

In a remote window, choose **Add repository…** to open **Settings →
Repositories**. The host uses the accounts configured in its own
**Settings → General → Source forges**.

- **Clone a repository.** Enter a repository URL for GitHub.com, GitLab.com, or
  any configured host. You can also enter `owner/name` for GitHub.com,
  `gitlab.com/group/project` for GitLab.com, or `account:path` to select an
  account explicitly. For example, `work:platform/services/api` selects the
  GitLab account named `work` for a project in a subgroup. The engine clones
  into the directory under **Clone into** (`clone_root`, which defaults to
  your home directory). It can reuse an existing clone of the same repository.
- **Use an existing clone.** Enter its path on the host, starting with `/` or
  `~/`.

Press Enter or click **Add**. Perch keeps your entry while the clone runs and
shows any error so you can correct it.

### Limits

- If you set `[remote] command`, you manage engine updates. When Perch reports
  an incompatible protocol version, install the matching `perchd` on the host
  and restart it.
- Use a Linux or macOS host. Windows hosts are unsupported.

## Development

```sh
cargo test --workspace
cargo run -p perch-app
```

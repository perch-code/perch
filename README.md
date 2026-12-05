# Perch

I built Perch because I kept switching between a pull request in my browser,
a definition in my editor, and a conversation with a coding agent.

Perch brings those into one native app for macOS and Linux. Open a pull
request or GitLab merge request, follow a changed function to its callers,
and leave feedback on the diff. You can also ask an agent about the same
line. Its answer stays in Perch until you choose what to share.

<img src="docs/screenshot.png" width="720" alt="Perch showing a pull request's code, a review thread, callers of a function, and the inbox">

## Connect your repositories

You can work with repositories from several hosts in the same window.

| Where your code lives | Where to start |
| --- | --- |
| GitHub.com or GitHub Enterprise Server | Open a notification in **Inbox**, or find a pull request or issue in **Browse**. Draft line comments and submit them with your review. |
| GitLab.com or self-managed GitLab | Open a to-do in **Inbox**, or find a merge request or issue in **Browse**. Review a diff, submit inline drafts, and resolve discussions. Subgroups are supported. |
| Bitbucket Cloud or Bitbucket Data Center (experimental) | Select a repository in **Browse** to find its pull requests and inspect build statuses. Cloud also supports approvals and requests for changes. Use Bitbucket itself to merge. |
| A local Git checkout | Add its folder to work on a branch or review a worktree with an agent. |

## Install and open your first review

Install Git on the machine with your checkout. The desktop app runs on
Apple Silicon and Intel Macs, and on x86_64 and arm64 Linux with glibc 2.35+
and GTK 3.

```sh
curl -fsSL https://perch.chat/install.sh | sh
```

1. Launch **Perch** from Applications on macOS, or run `perch` on Linux.
2. Connect your account. For GitHub.com, Perch can use an existing
   `gh auth login`. For another host or account, open **Settings → General →
   Source forges**, add the account, and specify its host and credential source.
3. In **Settings → Repositories**, add your checkout or enter a repository
   URL. If you use two accounts on the same host, enter `account:path` to
   choose one explicitly, for example `work:platform/services/api` for a
   GitLab project.
4. Select the repository in **Browse** and open a change. Read the discussion
   in **Conversation**, then switch to **Code** to inspect the diff or explore
   the rest of the branch.

The installer also adds a launcher in `~/.local/bin`. For manual downloads,
agent CLI versions, and language server setup, see the
[Field Guide installation chapter](https://perch.chat/guide/install.html).

## Work with coding agents

Ask Claude Code, Codex, Gemini (via `agy`), or OpenCode to explain a change,
review a diff, or work on a branch in its own Git worktree. Sign in to the
agent CLI on the machine with the checkout. That can be your desktop or an
SSH host running Perch’s engine. Review agent findings locally, then select
the comments you want to send to the author.

- [Field Guide](https://perch.chat/guide/) · [Review your first pull request](https://perch.chat/guide/first-review.html) · [Work on an SSH host](https://perch.chat/guide/remote-engine.html)
- [Configuration and account examples](docs/configuration.md) · [Building from source and running local forge fixtures](DEVELOPER.md)
- [Project homepage](https://perch.chat/) · [Apache 2.0 license](LICENSE)

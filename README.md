# Perch

I got tired of flipping between github.com, VS Code, and Claude/Codex, so I
made Perch to combine them into one native application.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/screenshot.png">
  <img src="docs/perch-demo-small.webp" width="896" alt="Perch’s Git inbox, threaded discussions, agent chat and reviews, IDE navigation with LSP, worktrees, and SSH environments">
</picture>

## Connect your repositories

You can work with repositories from several hosts in the same window.
Compare supported actions in the [forge capability matrix](docs/reference.md#forge-capability-matrix).

| Where your code lives | Where to start |
| --- | --- |
| GitHub.com or GitHub Enterprise Server | Open a notification in **Inbox**, or find a pull request or issue in **Browse**. Draft line comments and submit them with your review. |
| GitLab.com or self-managed GitLab | Open a to-do in **Inbox**, or find a merge request or issue in **Browse**. Review a diff, submit inline drafts, and resolve discussions. Subgroups are supported. |
| Bitbucket Cloud or Bitbucket Data Center | Find your PRs in **Browse → Yours** or **Review requested**. Read discussions and build statuses, submit a review, and merge. Data Center 9.x and later can also queue eligible PRs for auto-merge. |
| A local Git checkout | Add its folder to work on a branch or review a worktree with an agent. |

## Install and open your first review

Install Git on the machine with your checkout. The desktop app runs on
Apple Silicon and Intel Macs, and on x86_64 and arm64 Linux with glibc 2.35+
and GTK 3.

```sh
curl -fsSL https://perch.chat/install.sh | sh
```

1. Launch **Perch** from Applications on macOS, or run `perch` on Linux.
2. Open **Settings → General → Source forges**. Perch picks up GitHub.com
   and GitLab.com logins from `gh` and `glab` on the engine’s machine. For
   GitHub Enterprise or self-hosted GitLab, choose **Connect** beside a
   detected CLI host. To use an access token, choose **Use token…** on a
   public account or add a forge account and select its preset.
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

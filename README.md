# Perch

I got tired of flipping between github.com, VS Code, and Claude/Codex, so I
made Perch to combine them into one native application.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/screenshot.png">
  <img src="docs/perch-demo-small.webp" width="896" alt="Perch demo showing the inbox, code navigation, agent reviews, and Git worktrees">
</picture>

- [Review code](https://perch.chat/guide/first-review.html) across GitHub,
  GitLab, and Bitbucket. Jump from a changed function to its callers and back.
- [Ask an agent](https://perch.chat/guide/agents.html) about a line, or have
  Claude and Codex review the same diff. You choose which comments to post.
- [Start from an issue](https://perch.chat/guide/first-branch.html). Give an
  agent its own Git worktree, check its changes, and open a pull request.

## Install

Perch runs on macOS (Apple Silicon or Intel) and Linux (x86_64 or arm64,
glibc 2.35+, GTK 3). Install Git on the machine with your checkout.

```sh
curl -fsSL https://perch.chat/install.sh | sh
```

## Get started

Open **Perch** from Applications on macOS or run `perch` on Linux.

Perch uses your `gh` and `glab` logins for GitHub.com and GitLab.com.
For Bitbucket, self-hosted servers, or
[access tokens](https://perch.chat/guide/authentication.html), go to
**Settings → General → Source forges**.

- **Open a review.** Press `Cmd-O` (`Ctrl-O` on Linux) and paste a pull request
  or merge request URL. Switch to **Code** to see the diff.
- **Add a repository.** In **Settings → Repositories**, choose a local folder
  or paste a URL to clone it.
- **Use an agent (optional).** [Set up the CLI](https://perch.chat/guide/install.html#tools)
  for Claude Code, Codex, Gemini (`agy`), or OpenCode where your code lives.

---

[Field Guide](https://perch.chat/guide/) ·
[Supported hosts and features](docs/reference.md#forge-capability-matrix) ·
[SSH setup](https://perch.chat/guide/remote-engine.html) ·
[Configuration](docs/configuration.md)

## License

Perch is licensed under the [Apache License 2.0](LICENSE).

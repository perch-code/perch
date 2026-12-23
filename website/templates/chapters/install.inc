<h2 id="install">1. Get the desktop app</h2>
<p>Install Git, then run this command in your terminal or download an archive below.</p>
$install_command
<dl class="downloads">
  <div>
    <dt>macOS</dt>
    <dd><a href="https://github.com/perch-code/perch/releases/latest/download/Perch-macos-arm64.tar.gz" aria-label="Download for macOS, Apple silicon">Apple silicon</a></dd>
    <dd><a href="https://github.com/perch-code/perch/releases/latest/download/Perch-macos-x86_64.tar.gz" aria-label="Download for macOS, Intel">Intel</a></dd>
  </div>
  <div>
    <dt>Linux</dt>
    <dd><a href="https://github.com/perch-code/perch/releases/latest/download/Perch-linux-x86_64.tar.gz" aria-label="Download for Linux, x86_64">x86_64</a></dd>
    <dd><a href="https://github.com/perch-code/perch/releases/latest/download/Perch-linux-arm64.tar.gz" aria-label="Download for Linux, ARM64">ARM64</a></dd>
  </div>
</dl>
<p>On macOS, the installer puts the signed and notarized <code>Perch.app</code> in <code>/Applications</code>. On Linux, it installs Perch in <code>~/.local/share/perch</code>. Linux requires glibc 2.35 or later, GTK 3, and ALSA.</p>
<p>Both installers create a launcher at <code>~/.local/bin/perch</code>. Set <code>PERCH_NO_MODIFY_PATH=1</code> if you manage your shell’s <code>PATH</code> yourself.</p>
<p class="note"><b>Using SSH?</b> Install Perch on your desktop, then <a href="remote-engine.html#setting-up-a-host">set up the host</a> where your code lives.</p>

<h2 id="sign-in">2. Connect your forge account</h2>
<p>Launch Perch from Applications on macOS or run <code>perch</code> on Linux. If no account is signed in yet, Perch shows CLI sign-in commands and a <b>Source forge settings…</b> button.</p>
<ul>
<li><b>GitHub.com.</b> Run <code>gh auth login</code> on the machine running Perch’s engine using the <a href="https://cli.github.com/">GitHub CLI</a>, or set <code>GITHUB_TOKEN</code> or <code>GH_TOKEN</code>. Perch picks up a CLI login on its next poll.</li>
<li><b>GitLab.com.</b> Run <code>glab auth login</code> on the engine’s machine, or set <code>GITLAB_TOKEN</code> or <code>GITLAB_ACCESS_TOKEN</code>. Perch picks up a CLI login on its next poll.</li>
<li><b>GitHub Enterprise or self-hosted GitLab.</b> Sign in on the engine with <code>gh auth login --hostname &lt;host&gt;</code> or <code>glab auth login --hostname &lt;host&gt;</code>. Open <b>Settings → General → Source forges</b> and choose <b>Connect</b> beside the detected host, or choose <b>Add…</b> and select its preset.</li>
<li><b>Use an access token.</b> Choose <b>Use token…</b> beside an unconfigured public account, or choose <b>Add…</b> under <b>Add a forge account</b> and select a preset. Under <b>Access token</b>, use <b>Create token ↗</b> to create a token and paste it in (saved to <code>$PERCH_HOME/credentials.toml</code> on the engine). For Bitbucket Cloud, enter your Atlassian account email if you use a personal API token.</li>
</ul>
<p>For token lookup, where pasted tokens are stored, and required permissions, see <a href="authentication.html">Authentication</a>. For multiple accounts on one host, custom endpoints, and sample config files, see <a href="configuration.html#source-forges">Source forges</a>.</p>

<h2 id="repositories">3. Add your repository</h2>
<p>Press <kbd>Cmd-,</kbd> (<kbd>Ctrl-,</kbd> on Linux) and choose <b>Repositories</b>. Enter a repository URL to clone it, or choose the folder of an existing checkout. To select a specific account, enter its ID followed by the project path, for example <code>work-gitlab:team/subgroup/service</code>. You can also add a local-only repository by its folder.</p>
<figure class="plate-frame">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../img/guide/inbox-dark.png">
    <img src="../img/guide/inbox-light.png" width="319" height="338" loading="lazy" alt="Inbox tab selected beside Worktrees and Browse, above a list of GitHub notifications">
  </picture>
</figure>
<p><b>Inbox</b> collects GitHub notifications and GitLab To-Dos. For a Bitbucket pull request, choose <b>Browse → Review requested</b> or paste its URL into <b>Open…</b>. See the <a href="authentication.html#forge-capability-matrix">forge capability matrix</a> for the actions available on each account.</p>

<h2 id="tools">4. Set up optional tools</h2>
<p>Agents are optional. To use one, sign in on the machine with your checkout.</p>
<ul>
<li><a href="https://claude.com/claude-code">Claude Code</a> <code>2.1.223+</code> (on Linux, also install <code>bubblewrap</code> and <code>socat</code> for Claude Code's sandbox)</li>
<li><a href="https://github.com/openai/codex">Codex CLI</a> <code>0.155.1+</code></li>
<li><a href="https://antigravity.google/docs/cli/reference">Antigravity CLI</a> (<code>agy</code>) <code>1.5.5+</code></li>
<li>OpenCode <code>2.3.0+</code> (uses a separate Perch profile. See <a href="configuration.html#opencode">OpenCode setup</a>)</li>
</ul>
<p>For <a href="code-navigation.html">code navigation</a>, Perch offers to install a language server when you need one. It supports Rust, Go, TypeScript, JavaScript, Java, and Python. On external PRs it <a href="configuration.html#work-language-servers-and-appearance">asks before starting a Rust or Java server</a>.</p>

<h2 id="next">What to do next</h2>
<p>Choose your repository under <b>Browse</b> (<kbd>Ctrl-3</kbd> on macOS, <kbd>Alt-3</kbd> on Linux). Then try a walkthrough.</p>
<div class="next-steps">
  <a href="first-review.html">
    <b>Review your first pull request →</b>
    <span>Read the diff, ask a question, and post feedback.</span>
  </a>
  <a href="first-branch.html">
    <b>Start work on an issue →</b>
    <span>Give an agent an issue and review its changes on a new branch.</span>
  </a>
</div>

<h2 id="updates">Staying up to date</h2>
<p>Perch checks for updates in the background. Click <b>Restart to update</b> when a release is ready.</p>

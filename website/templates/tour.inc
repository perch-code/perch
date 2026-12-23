<main id="main-content">
  <section class="hero" aria-labelledby="hero-title">
    <div class="wrap">
      <div class="hero-copy">
        <h1 id="hero-title">$heading</h1>
        <p>$intro</p>
        <div class="hero-actions">
          <a class="button primary" href="guide/install.html">
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v12m-5-5 5 5 5-5M4 16v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3"/></svg>
            Install Perch
          </a>
          <a class="button" href="https://github.com/perch-code/perch">
            <img class="icon" src="img/github.svg" alt="">
            View source
          </a>
        </div>
        <div class="compatibility">
          <span>Works with</span>
          <ul class="forges" aria-label="Supported platforms">
            <li><img class="icon" src="img/github.svg" alt="">GitHub</li>
            <li><img class="icon" src="img/gitlab.svg" alt="">GitLab</li>
            <li><img class="icon" src="img/bitbucket.svg" alt="">Bitbucket</li>
          </ul>
        </div>
      </div>
    </div>
    <img class="wren" src="img/wren-pine.webp" width="1536" height="1024" alt="" fetchpriority="high"
      srcset="img/wren-pine-small.webp 768w, img/wren-pine.webp 1536w"
      sizes="(max-width: 46rem) min(87vw, 26rem), min(45vw, 47rem)">
  </section>

  <section id="features" class="tour wrap" aria-label="Explore Perch">
    <div class="tour-controls">
      <div class="tour-tabs" role="group" aria-label="Features">
        <a href="#tour-overview"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="6" cy="5" r="2.5"/><circle cx="6" cy="19" r="2.5"/><circle cx="18" cy="19" r="2.5"/><path d="M6 8v8m12 0V8a3 3 0 0 0-3-3h-4m3-3-3 3 3 3"/></svg>Overview</a>
        <a href="#tour-thread"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M20 14a3 3 0 0 1-3 3H9l-6 4V6a3 3 0 0 1 3-3h11a3 3 0 0 1 3 3zM7 8h9M7 12h5"/></svg>Inline chat</a>
        <a href="#tour-code"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m7 7-5 5 5 5M17 7l5 5-5 5M14 4l-4 16"/></svg>Code navigation</a>
        <a href="#tour-review"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 13c4.8-.9 6-2.5 7-8 1 5.5 2.2 7.1 7 8-4.8.9-6 2.5-7 8-1-5.5-2.2-7.1-7-8Zm15-11v6m-3-3h6M19 17v4m-2-2h4"/></svg>Agent reviews</a>
        <a href="#tour-issue"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="6" cy="5" r="2.5"/><circle cx="6" cy="19" r="2.5"/><circle cx="18" cy="6" r="2.5"/><path d="M6 8v8m12-7.5c0 5.5-12 1-12 8"/></svg>Worktrees</a>
        <a href="#tour-agents"><svg viewBox="0 0 24 24" aria-hidden="true"><rect x="4" y="7" width="16" height="13" rx="3"/><path d="M2 12v3m20-3v3M12 7V3H9m0 9v2m6-2v2"/></svg>Agent setup</a>
        <a href="#tour-environment"><svg viewBox="0 0 24 24" aria-hidden="true"><rect x="2" y="4" width="20" height="16" rx="3"/><path d="m6 9 3 3-3 3m6 0h5"/></svg>Remote SSH</a>
      </div>
      <div class="appearance" role="group" aria-label="Screenshot appearance" hidden>
        <button type="button" value="light" aria-label="Light screenshots" title="Light screenshots">
          <svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"/></svg>
        </button>
        <button type="button" value="dark" aria-label="Dark screenshots" title="Dark screenshots">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M21 13A9 9 0 0 1 11 3 9 9 0 1 0 21 13Z"/></svg>
        </button>
      </div>
    </div>
    <div class="tour-panel" id="tour-overview">
      <a class="tour-still" title="Open full screenshot" href="img/tour/overview-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/overview-dark.webp">
          <img src="img/tour/overview-light.webp" width="2760" height="1760" alt="Perch with the GitHub inbox, an inline Rust review thread, and the file tree.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Review a pull request</h2>
        <p>Paste a pull request or merge request URL to open it in Perch. Read comments alongside the lines they refer to and draft your replies as you go.</p>
        <a href="guide/first-review.html">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
    <div class="tour-panel" id="tour-thread">
      <a class="tour-still" title="Open full screenshot" href="img/tour/thread-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/thread-dark.webp">
          <img src="img/tour/thread-light.webp" width="2760" height="1760" loading="lazy" alt="Two developers, Claude, and Codex discuss snapshot retention in one inline thread.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Ask about a line</h2>
        <p>Ask Claude about a change, then bring Codex into the same thread. Their replies stay in Perch until you choose to share them.</p>
        <a href="guide/posting.html#review-threads-and-perch-only-replies">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
    <div class="tour-panel" id="tour-code">
      <a class="tour-still" title="Open full screenshot" href="img/tour/code-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/code-dark.webp">
          <img src="img/tour/code-light.webp" width="2760" height="1760" loading="lazy" alt="The SlateDB repository tree beside the Rust editor, with the callers of start_compaction_job open below.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Follow a function beyond the diff</h2>
        <p>Jump to its definition, see who calls it, and go back to your review without losing your place.</p>
        <a href="guide/code-navigation.html">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
    <div class="tour-panel" id="tour-review">
      <a class="tour-still" title="Open full screenshot" href="img/tour/review-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/review-dark.webp">
          <img src="img/tour/review-light.webp" width="2760" height="1760" loading="lazy" alt="The Review menu with Claude and Codex checked, each with its own model and effort setting.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Get a second opinion</h2>
        <p>Ask several agents to review the same changes. Their findings arrive as drafts you can edit, post, or discard.</p>
        <a href="guide/worktree-reviews.html">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
    <div class="tour-panel" id="tour-issue">
      <a class="tour-still" title="Open full screenshot" href="img/tour/issue-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/issue-dark.webp">
          <img src="img/tour/issue-light.webp" width="2760" height="1760" loading="lazy" alt="The Create worktree confirmation above SlateDB issue 2233.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Start work from an issue</h2>
        <p>Give an agent its own Git worktree. Check the changes alongside the original issue before opening a pull request.</p>
        <a href="guide/first-branch.html">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
    <div class="tour-panel" id="tour-agents">
      <a class="tour-still" title="Open full screenshot" href="img/tour/agents-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/agents-dark.webp">
          <img src="img/tour/agents-light.webp" width="2760" height="1760" loading="lazy" alt="Perch’s Agents settings show the executables and models for the four supported agents.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Bring your coding agents</h2>
        <p>Connect Claude Code, Codex, Gemini through Antigravity, or OpenCode. Set a default agent and choose which models to use.</p>
        <a href="guide/install.html#tools">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
    <div class="tour-panel" id="tour-environment">
      <a class="tour-still" title="Open full screenshot" href="img/tour/environment-light.webp">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="img/tour/environment-dark.webp">
          <img src="img/tour/environment-light.webp" width="2760" height="1760" loading="lazy" alt="The account menu with the current computer selected and two saved SSH hosts.">
        </picture>
      </a>
      <div class="tour-caption">
        <h2>Work over SSH</h2>
        <p>Keep Perch on your desktop while Git, language servers, and agents run on the machine where your code lives.</p>
        <a href="guide/remote-engine.html">Read the guide <span aria-hidden="true">→</span></a>
      </div>
    </div>
  </section>
</main>

//! `perch --ask`: a question run from the terminal, with the prompt the
//! app would build, so the builder and the parser can be checked without
//! a window.

use perch_core::Anchor;
use perch_engine::ask::{
    backend_for, discover_with_scrub, first_prompt, load_display, run_spec, PromptInput,
};

/// `perch --ask [--print-prompt] owner/repo#N [path:start-end] "question"`.
///
/// Opens the worktree, builds the prompt exactly as the app would, runs it,
/// and prints each event on its own line, then the answer. How the prompt
/// and the parser get checked without a window. With `--print-prompt` it
/// prints the prompt and the files of the discussion's directory and runs
/// nothing.
pub fn run(args: &[String]) {
    let print_only = args.iter().any(|a| a == "--print-prompt");
    let args: Vec<&String> = args.iter().filter(|a| *a != "--print-prompt").collect();
    let (target, anchor, question) = match args.as_slice() {
        [target, anchor, question] => (*target, Some(anchor.as_str()), *question),
        [target, question] => (*target, None, *question),
        _ => {
            eprintln!(
                "usage: perch --ask [--print-prompt] <repo#N|project!N|URL> [path:start-end] \"question\""
            );
            std::process::exit(2);
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    if let Err(e) = runtime.block_on(ask(target, anchor, question, print_only)) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn ask(
    target: &str,
    anchor: Option<&str>,
    question: &str,
    print_only: bool,
) -> Result<(), String> {
    use perch_core::config::{data_dir, home_dir};
    use perch_core::Side;
    use perch_git::{Preparer, Store};

    let drivers = perch_forges::default_drivers();
    let mut config = perch_engine::repos::load_resolved_async(&drivers).await;
    let parsed = crate::cli_checkout::target(target, &config, &drivers).await?;
    let (id, number) = (parsed.repo, parsed.number);
    let hard_scrub = config.forge_token_env();
    for problem in discover_with_scrub(&mut config.agent, &hard_scrub).await {
        eprintln!("note: {problem}");
    }
    let (forge, transport) =
        perch_engine::forges::cli_forge_for_repo(&config, &drivers, &id).await?;
    let root = data_dir().ok_or("no data dir")?;
    let worktrees_dir = config.worktrees_dir_in(&root, &home_dir());
    let store = Store::new(root.clone()).with_worktrees_dir(worktrees_dir);
    let preparer = Preparer::new(store, None)
        .with_transport(&id, transport)
        .map_err(|e| e.to_string())?;

    // A number is a pull request or an issue; the forge says which. An issue
    // is asked about from the repository's home checkout, with no anchor.
    let pr_key = perch_core::SubjectKey::new(id.clone(), perch_core::ItemKind::PullRequest, number);
    let kind = crate::cli_checkout::subject_kind(forge.as_ref(), &id, number, parsed.kind).await?;
    let (pr, issue, checkout) = match kind {
        perch_core::ItemKind::PullRequest => {
            let pr = forge
                .fetch_change_request(&pr_key)
                .await
                .map_err(|e| e.to_string())?;
            let checkout = crate::cli_checkout::checkout(
                &config,
                &drivers,
                forge.as_ref(),
                &preparer,
                &id,
                &pr,
            )
            .await?;
            (Some(pr), None, checkout)
        }
        perch_core::ItemKind::Issue => {
            let issue_key =
                perch_core::SubjectKey::new(id.clone(), perch_core::ItemKind::Issue, number);
            let issues = forge
                .issues()
                .ok_or_else(|| format!("{} does not support issues", forge.id()))?;
            let view = issues
                .fetch_issue_view(&issue_key)
                .await
                .map_err(|e| e.to_string())?;
            let bare = preparer
                .ensure_bare(&id, |_| {})
                .await
                .map_err(|e| e.to_string())?;
            let default = preparer
                .default_branch(&id)
                .await
                .map_err(|e| e.to_string())?;
            let home = preparer
                .ensure_home(&id, &default)
                .await
                .map_err(|e| e.to_string())?;
            let head = preparer
                .git()
                .run(
                    Some(&home),
                    ["rev-parse", "HEAD"],
                    std::time::Duration::from_secs(30),
                )
                .await
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let checkout = perch_git::Checkout {
                worktree: home,
                bare,
                branch: default,
                merge_base: head.clone(),
                head_sha: head,
                stale: None,
            };
            (None, Some(view), checkout)
        }
    };
    // The discussion, as the app keeps it: a pull request's in full with
    // its checks, an issue's from its comments.
    let discussion = match (&pr, &issue) {
        (Some(_), _) => forge.fetch_discussion(&pr_key).await.ok(),
        (None, Some(view)) => view.discussion.clone().or_else(|| {
            Some(perch_core::Discussion {
                opened_at: view.issue.created_at,
                body: view.issue.body.clone(),
                ..Default::default()
            })
        }),
        (None, None) => None,
    };
    let body = match &pr {
        Some(_) => discussion
            .as_ref()
            .map(|d| d.body.clone())
            .unwrap_or_default(),
        None => String::new(),
    };
    let checks = match &pr {
        Some(_) => forge
            .fetch_change_overview(&pr_key)
            .await
            .ok()
            .map(|overview| overview.checks),
        None => None,
    };

    // The anchor, and the file as the editor would show it.
    let (anchor, file) = match anchor {
        Some(spec) if pr.is_some() => {
            let (path, range) = spec.rsplit_once(':').ok_or("anchor is path:start-end")?;
            let (start, end) = match range.split_once('-') {
                Some((a, b)) => (
                    a.parse::<u32>().map_err(|_| "bad line")?,
                    b.parse::<u32>().map_err(|_| "bad line")?,
                ),
                None => {
                    let n = range.parse::<u32>().map_err(|_| "bad line")?;
                    (n, n)
                }
            };
            let anchor = Anchor {
                path: path.to_string(),
                start_line: start,
                line: end,
                side: Side::Right,
                commit_sha: checkout.head_sha.clone(),
            };
            let file = load_display(
                &preparer,
                &checkout,
                &perch_git::Scope::Branch,
                &checkout.head_sha,
                path,
            )
            .await?;
            (Some(anchor), Some(file))
        }
        Some(_) => return Err("an anchor needs a change request".into()),
        None => (None, None),
    };

    let opener = pr
        .as_ref()
        .map(|pr| pr.author_login.clone())
        .or(issue.as_ref().map(|v| v.issue.author_login.clone()))
        .unwrap_or_default();
    let archive = discussion.as_ref().map(|d| {
        perch_engine::context::archive(
            d,
            target,
            &checkout.head_sha,
            &opener,
            checks.as_ref(),
            Some(forge.kind()),
        )
    });
    let dir =
        perch_engine::context::root(&root).join(format!("ask-{}", perch_core::comments::new_id()));
    let dir = match &archive {
        Some(archive) => match perch_engine::context::write_files(archive, &dir) {
            Ok(()) => Some(dir),
            Err(message) => {
                eprintln!("note: {message}");
                None
            }
        },
        None => None,
    };
    let section = archive
        .as_ref()
        .map(|a| perch_engine::context::for_first(a, anchor.as_ref(), None, dir.as_deref()).0);

    let backend = backend_for(&config.agent, &config.agent.model);
    let mut read_dirs = vec![perch_engine::context::root(&root)];
    let (knowledge_dir, external_knowledge_dirs) = {
        let repo = id.clone();
        let kind = if pr.is_some() {
            perch_core::ItemKind::PullRequest
        } else {
            perch_core::ItemKind::Issue
        };
        let cwd = checkout.worktree.clone();
        let mut read_dirs = read_dirs.clone();
        let config = config.clone();
        tokio::task::spawn_blocking(move || {
            let mode = perch_agent::Mode::Ask;
            let archive = perch_engine::backend::cached_knowledge_dir(&root, &repo, kind, number)
                .filter(|dir| perch_agent::can_add_read_dir(backend, &cwd, &read_dirs, dir, &mode));
            read_dirs.extend(archive.iter().cloned());
            let external = perch_engine::backend::external_knowledge_dirs(
                &root, &config, &repo, backend, &cwd, &read_dirs, &mode,
            );
            (archive, external)
        })
        .await
        .unwrap_or_default()
    };
    let prompt = first_prompt(&PromptInput {
        forge_kind: Some(forge.kind()),
        pull_request: pr.as_ref(),
        issue: issue.as_ref().map(|v| {
            (
                &v.issue,
                discussion.as_ref().map_or(&[][..], |d| &d.comments),
            )
        }),
        body: Some(&body),
        anchor: anchor.as_ref(),
        file: file.as_ref(),
        outdated: false,
        review_context: None,
        question,
        history: &[],
        discussion: section.as_deref(),
        knowledge_dir: knowledge_dir.as_deref(),
        external_knowledge_dirs: &external_knowledge_dirs,
        since: None,
    });
    println!(
        "--- system ---\n{}\n--- user ---\n{}",
        prompt.system.as_deref().unwrap_or(""),
        prompt.user
    );
    if print_only {
        if let Some(dir) = &dir {
            println!("--- {} ---", dir.display());
            for (path, size) in listing(dir) {
                println!("{path}  {size} bytes");
            }
        }
        return Ok(());
    }
    println!("--- run ---");

    let effort =
        perch_agent::Effort::parse(config.agent.effort_for(backend.name())).unwrap_or_default();
    let mut spec = run_spec(
        &config.agent,
        backend,
        &config.agent.model,
        effort,
        checkout.worktree.clone(),
        &prompt,
        None,
        perch_agent::Mode::Ask,
    );
    read_dirs.extend(knowledge_dir);
    read_dirs.extend(external_knowledge_dirs);
    spec.read_dirs = read_dirs;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let env = perch_engine::providers::agent_env_config(&config, backend)
        .resolve_async()
        .await?;
    let run = perch_agent::Run::spawn_with_env(spec, &env, tx).map_err(|e| e.to_string())?;

    let mut answer = Vec::new();
    while let Some(event) = rx.recv().await {
        println!("{event:?}");
        match event {
            perch_agent::RunEvent::Text(t) => answer.push(t),
            perch_agent::RunEvent::Started { .. }
            | perch_agent::RunEvent::Progress { .. }
            | perch_agent::RunEvent::Steered(_)
            | perch_agent::RunEvent::ApprovalsChanged(_)
            | perch_agent::RunEvent::ToolCall { .. }
            | perch_agent::RunEvent::ToolResult { .. }
            | perch_agent::RunEvent::PermissionDenied { .. }
            | perch_agent::RunEvent::Report { .. }
            | perch_agent::RunEvent::Approval { .. }
            | perch_agent::RunEvent::Usage { .. }
            | perch_agent::RunEvent::Finished { .. }
            | perch_agent::RunEvent::Failed { .. }
            | perch_agent::RunEvent::Stopped { .. } => {}
        }
    }
    match run.wait().await {
        perch_agent::RunOutcome::Finished { .. } => {
            println!("--- answer ---\n{}", answer.join("\n\n"));
            Ok(())
        }
        perch_agent::RunOutcome::Failed { message, .. } => Err(message),
        perch_agent::RunOutcome::Stopped { .. } => Err("Stopped".into()),
    }
}

/// Every file under `dir`, by its path relative to it, with its size.
fn listing(dir: &std::path::Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => pending.push(path),
                Ok(meta) => {
                    let relative = path.strip_prefix(dir).unwrap_or(&path);
                    out.push((relative.to_string_lossy().into_owned(), meta.len()));
                }
                Err(_) => {}
            }
        }
    }
    out.sort();
    out
}

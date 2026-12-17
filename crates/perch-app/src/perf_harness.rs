//! End-to-end headless GPU pixel-verification and per-phase benchmark harness
//! for Perch UI.
//!
//! Run with:
//! `PERCH_PERF_MODE=record PERCH_PERF_DIR=/tmp/perch-baselines` to capture RGBA8 baselines.
//! `PERCH_PERF_MODE=verify PERCH_PERF_DIR=/tmp/perch-baselines` to assert 0-pixel-diff & timings.
//! `PERCH_PERF_MODE=bench` to print timings without reading or writing PNGs.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use floem::headless::{FrameTimings, HeadlessHarness, TestRoot};
use floem::reactive::{RwSignal, SignalGet, SignalUpdate};
use floem::views::Decorators;
use perch_core::{
    Anchor, Author, CheckStatus, CommentMessage, CommentThread, Discussion, IssueComment, Item,
    ItemCheckout, ItemSubject, PullEvent, PullEventKind, PullRequest, ReactionGroup, ReactionKind,
    Reactions, Reason, RepoKey, Repository, Review, ReviewDecision, RunOwner, RunRecord, RunStatus,
    RunStep, Side, Subject, SubjectKind, Thread, ThreadOrigin,
};
use perch_git::{ChangeStatus, ChangedFile, Scope, TreeEntry};

use crate::items::SidebarTab;
use crate::review::model::{ItemTab, Layout, Phase, ReviewState};
use crate::state::AppState;
use crate::theme::{self, Appearance};

fn snap_dir() -> PathBuf {
    std::env::var_os("PERCH_PERF_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("perch-perf-baselines"))
}

fn at(s: &str) -> jiff::Timestamp {
    s.parse().unwrap()
}

fn repo() -> RepoKey {
    "criccomini/perch".parse().unwrap()
}

fn make_pr(number: u64, title: &str, merged: bool) -> PullRequest {
    PullRequest {
        number,
        title: title.into(),
        author_account: None,
        author_login: if number.is_multiple_of(2) {
            "chris"
        } else {
            "rohan"
        }
        .into(),
        author_avatar_url: String::new(),
        head_sha: format!("deadbeef{number:04}"),
        head_ref: format!("feat/change-{number}"),
        base_sha: "000011112222".into(),
        base_ref: "main".into(),
        draft: number.is_multiple_of(7),
        merged,
        state: if merged { "closed" } else { "open" }.into(),
        additions: (number * 17 % 400) as u32 + 5,
        deletions: (number * 11 % 150) as u32 + 2,
        changed_files: 12,
        repo: repo(),
        html_url: format!("https://github.com/criccomini/perch/pull/{number}"),
        diff_refs: None,
        head_repo: None,
        updated_at: Some(at("2026-09-18T11:30:00Z")),
        review_requested: number.is_multiple_of(3),
        checks: Some(match number % 3 {
            0 => CheckStatus::Success,
            1 => CheckStatus::Pending,
            _ => CheckStatus::Failure,
        }),
        review_decision: match number % 4 {
            0 => Some(ReviewDecision::Approved),
            1 => Some(ReviewDecision::ChangesRequested),
            _ => None,
        },
        merged_at: merged.then(|| at("2026-09-17T15:00:00Z")),
        merged_by: merged.then(|| "rohan".into()),
        closed_at: merged.then(|| at("2026-09-17T15:00:00Z")),
        requested_reviewers: vec![],
        milestone: None,
        labels: vec![],
        assignees: vec![],
    }
}

fn make_sidebar_items(count: usize) -> Vec<Item> {
    let base_ts = at("2026-09-18T11:00:00Z");
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let num = 57 + i as u64;
        let mut item = Item::new(&repo(), base_ts);
        item.id = if i == 0 {
            "wt".into()
        } else {
            format!("wt-{i}")
        };
        if i < 4 {
            item.pinned_at = Some(at("2026-09-18T10:00:00Z"));
        }
        item.subject = Some(ItemSubject::PullRequest(make_pr(
            num,
            &format!("Optimize pipeline stage #{num} for lower frame latency and memory"),
            i % 5 == 4,
        )));
        item.checkout = Some(ItemCheckout {
            branch: format!("perch/pr-{num}"),
            base_ref: "main".into(),
            head_sha: format!("deadbeef{num:04}"),
            path: PathBuf::from(format!("/tmp/wt-{i}")),
            owned: true,
            on_disk: true,
            churn: Some(((i * 19 % 300) as u32 + 4, (i * 7 % 100) as u32 + 1)),
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        items.push(item);
    }
    items
}

fn make_notifications(count: usize) -> Vec<Thread> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let num = 100 + i as u64;
        out.push(Thread {
            id: format!("notif-{i}"),
            forge: None,
            unread: !i.is_multiple_of(3),
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: (i < 2).then(|| at("2026-09-18T09:00:00Z")),
            reason: if i.is_multiple_of(2) {
                Reason::ReviewRequested
            } else {
                Reason::Comment
            },
            updated_at: at("2026-09-18T11:15:00Z"),
            last_read_at: None,
            subject: Subject {
                title: format!("Review request #{num}: refactor layout engine hot path"),
                url: Some(format!(
                    "https://api.github.com/repos/criccomini/perch/pulls/{num}"
                )),
                latest_comment_url: None,
                kind: SubjectKind::PullRequest,
            },
            repository: Repository {
                key: repo(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            check_verdict: None,
            snoozed_until: None,
        });
    }
    out
}

fn make_long_description() -> String {
    let mut s = String::from("## Overview\n\nThis pull request optimizes the rendering pipeline across layout, style resolution, and paint traversal.\n\n### Highlights\n\n");
    for i in 1..=18 {
        s.push_str(&format!(
            "- Stage {i}: reduced allocations in `src/manifest.rs` and `src/engine.rs` by caching layout rects and avoiding redundant hash lookups (see [PR #57](https://github.com/criccomini/perch/pull/57)).\n"
        ));
    }
    s.push_str("\n```rust\nfn fast_path(x: usize) -> usize {\n    let mut acc = 0;\n    for i in 0..x {\n        acc += i.wrapping_mul(3);\n    }\n    acc\n}\n```\n\n> [!NOTE]\n> Every single pixel stays identical across Light and Dark modes.\n");
    s
}

fn make_rich_discussion() -> Discussion {
    let mut comments = Vec::new();
    for i in 1..=14u64 {
        let mut reactions = Vec::new();
        if i.is_multiple_of(2) {
            reactions.push(ReactionGroup {
                kind: ReactionKind::ThumbsUp,
                count: (i % 5) as u32 + 1,
                viewer_reacted: i.is_multiple_of(4),
                reactors: vec!["chris".into(), "rohan".into()],
            });
        }
        comments.push(IssueComment {
            remote_id: Some(perch_core::RemoteId::new(format!("IC_{i}"))),
            handle: None,
            reactions: Reactions { groups: reactions },
            id: i,
            user: if i.is_multiple_of(2) {
                "chris"
            } else {
                "rohan"
            }
            .into(),
            user_avatar_url: String::new(),
            body: format!(
                "Comment #{i}: checked `compute_layout()` and `paint_visual_node()` in `src/manifest.rs`.\n\n\
                 - Verified clip intersection preserves rounded borders\n\
                 - Verified scrollbar alignment at 1400x900\n\n\
                 ```rust\nlet delta = viewport.y0 + line_height * {i}.0;\n```"
            ),
            created_at: at(&format!("2026-09-15T{:02}:00:00Z", 8 + (i % 12))),
            updated_at: None,
            html_url: format!("https://github.com/criccomini/perch/pull/57#issuecomment-{i}"),
            viewer_can_delete: false,
            viewer_can_update: false,
        });
    }

    let reviews = vec![
        Review {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            id: 901,
            user: "chris".into(),
            user_avatar_url: String::new(),
            body: "Looks very solid overall. Left a few inline notes on `src/manifest.rs` and `src/engine.rs`.".into(),
            state: "COMMENTED".into(),
            submitted_at: Some(at("2026-09-16T10:30:00Z")),
            html_url: String::new(),
        },
        Review {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            id: 902,
            user: "rohan".into(),
            user_avatar_url: String::new(),
            body: "Approved after verifying all pixel tests pass.".into(),
            state: "APPROVED".into(),
            submitted_at: Some(at("2026-09-16T14:40:00Z")),
            html_url: String::new(),
        },
    ];

    let events = vec![
        PullEvent::new(PullEventKind::Opened, at("2026-09-14T14:02:00Z"), "rohan"),
        PullEvent::new(PullEventKind::Ready, at("2026-09-15T09:00:00Z"), "rohan"),
        PullEvent::new(PullEventKind::Draft, at("2026-09-16T08:00:00Z"), "rohan"),
    ];

    Discussion {
        viewer_can_update: false,
        remote_id: None,
        handle: None,
        reactions: Reactions {
            groups: vec![ReactionGroup {
                kind: ReactionKind::Rocket,
                count: 3,
                viewer_reacted: true,
                reactors: vec!["chris".into()],
            }],
        },
        opened_at: Some(at("2026-09-14T14:02:00Z")),
        body: make_long_description(),
        comments,
        reviews,
        review_comments: vec![],
        events,
        review_threads: vec![],
    }
}

fn make_threads() -> Vec<CommentThread> {
    let mut threads = Vec::new();
    for i in 0..10usize {
        let path = if i < 7 {
            "src/manifest.rs"
        } else {
            "src/engine.rs"
        };
        let line = 25 + (i as u32) * 35;
        let tid = format!("t{i}");
        let run = RunRecord {
            id: format!("r{i}"),
            owner: RunOwner::Discussion {
                item_id: "wt".into(),
                thread_id: tid.clone(),
                request_id: format!("q{i}"),
            },
            backend: "claude-code".into(),
            model: "sonnet".into(),
            effort: "high".into(),
            session_id: Some("sess".into()),
            status: RunStatus::Completed,
            cost_usd: Some(0.02),
            duration_ms: Some(9_000),
            steps: vec![
                RunStep {
                    summary: format!("Read {path}"),
                    ok: true,
                    note: false,
                    pending: false,
                    user: false,
                },
                RunStep {
                    summary: "Checked callers".into(),
                    ok: true,
                    note: false,
                    pending: false,
                    user: false,
                },
            ],
            error: None,
            started_at: Some(at("2026-09-16T13:00:00Z")),
            ended_at: Some(at("2026-09-16T13:00:09Z")),
            ..RunRecord::default()
        };
        threads.push(CommentThread {
            id: tid.clone(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: Some(Anchor {
                path: path.into(),
                start_line: line,
                line: line + 3,
                side: Side::Right,
                commit_sha: "deadbeef0057".into(),
            }),
            outdated: false,
            resolved: i == 9,
            can_resolve: false,
            created_at: at(&format!("2026-09-16T13:{:02}:00Z", i * 4)),
            messages: vec![
                CommentMessage {
                    id: format!("m{i}-a"),
                    thread_id: tid.clone(),
                    origin: ThreadOrigin::Local,
                    author: Author::User,
                    body: format!("Can we avoid allocating inside this loop on line {line}?"),
                    created_at: at(&format!("2026-09-16T13:{:02}:00Z", i * 4)),
                    run: None,
                    remote_id: None,
                    handle: None,
                    html_url: None,
                    diff_hunk: None,
                    reactions: Default::default(),
                },
                CommentMessage {
                    id: format!("m{i}-b"),
                    thread_id: tid.clone(),
                    origin: ThreadOrigin::Local,
                    author: Author::Agent {
                        backend: "claude-code".into(),
                        model: "sonnet".into(),
                    },
                    body: format!(
                        "Yes — reusing the scratch buffer across iterations removes the per-row allocation on line {line} without changing any output."
                    ),
                    created_at: at(&format!("2026-09-16T13:{:02}:09Z", i * 4)),
                    run: Some(Box::new(run)),
                    remote_id: None,
                    handle: None,
                    html_url: None,
                    diff_hunk: None,
                    reactions: Default::default(),
                },
            ],
        });
    }
    threads
}

fn make_rust_file_pair(blocks: usize, seed: usize) -> (String, String) {
    let mut head = String::new();
    let mut base = String::new();
    for b in 0..blocks {
        let block_common = format!(
            "/// Handles pipeline stage {b} for module {seed}.\n\
             pub fn stage_{seed}_{b}(input: &[u64], offset: usize) -> u64 {{\n\
                 let mut total = offset as u64;\n\
                 for (idx, value) in input.iter().enumerate() {{\n"
        );
        head.push_str(&block_common);
        base.push_str(&block_common);
        if b.is_multiple_of(3) {
            base.push_str("        let scaled = value.wrapping_mul(idx as u64 + 1);\n");
            base.push_str("        total = total.wrapping_add(scaled);\n");
            head.push_str("        let scaled = value.wrapping_mul((idx as u64) + 2);\n");
            head.push_str("        let masked = scaled ^ 0x55AA_33CC;\n");
            head.push_str("        total = total.wrapping_add(masked);\n");
        } else {
            head.push_str("        total = total.wrapping_add(*value ^ (idx as u64));\n");
            base.push_str("        total = total.wrapping_add(*value ^ (idx as u64));\n");
        }
        let tail = "    }\n    total\n}\n\n";
        head.push_str(tail);
        base.push_str(tail);
    }
    (head, base)
}

fn make_tree_and_changed() -> (Vec<TreeEntry>, Vec<ChangedFile>) {
    let mut tree = vec![TreeEntry::new("src", true)];
    let mut changed = vec![
        ChangedFile {
            path: "src/manifest.rs".into(),
            old_path: None,
            status: ChangeStatus::Modified,
            additions: 120,
            deletions: 60,
            binary: false,
            head_blob: Some("blob-manifest".into()),
        },
        ChangedFile {
            path: "src/engine.rs".into(),
            old_path: None,
            status: ChangeStatus::Modified,
            additions: 90,
            deletions: 45,
            binary: false,
            head_blob: Some("blob-engine".into()),
        },
    ];
    tree.push(TreeEntry::new("src/manifest.rs", false));
    tree.push(TreeEntry::new("src/engine.rs", false));
    for dir in 0..10 {
        let d = format!("src/mod_{dir:02}");
        tree.push(TreeEntry::new(d.clone(), true));
        for f in 0..18 {
            let p = format!("{d}/file_{f:02}.rs");
            tree.push(TreeEntry::new(p.clone(), false));
            if f < 4 {
                changed.push(ChangedFile {
                    path: p,
                    old_path: None,
                    status: ChangeStatus::Modified,
                    additions: (f as u32 + 1) * 3,
                    deletions: f as u32,
                    binary: false,
                    head_blob: Some(format!("blob-{dir}-{f}")),
                });
            }
        }
    }
    (tree, changed)
}

struct Fixture {
    harness: HeadlessHarness,
    app: AppState,
    state: ReviewState,
    zoom: RwSignal<f64>,
}

fn build_fixture() -> (Fixture, Duration) {
    theme::set_appearance(Appearance::Light);
    let t0 = Instant::now();
    let root = TestRoot::new();
    let app = AppState::new();
    app.now.set(at("2026-09-18T12:00:00Z"));
    let sidebar_items = make_sidebar_items(100);
    let open_item = sidebar_items[0].clone();
    app.items.set(sidebar_items);
    app.notifications.set(make_notifications(60));
    app.open_item.set(Some(open_item.id.clone()));
    app.item_filters.update(|f| f.tab = SidebarTab::Worktrees);
    app.drawer_open.set(true);

    let state = ReviewState::new();
    let pr = match &open_item.subject {
        Some(ItemSubject::PullRequest(pr)) => pr.clone(),
        _ => unreachable!(),
    };
    let discussion = make_rich_discussion();
    let (tree, changed) = make_tree_and_changed();

    let (head1, base1) = make_rust_file_pair(90, 1);
    let file1 = Arc::new(crate::backend::build_loaded_file(
        "src/manifest.rs".into(),
        head1,
        base1,
        Some(ChangeStatus::Modified),
        false,
        Scope::Branch,
        "blob-manifest".into(),
    ));
    let (head2, base2) = make_rust_file_pair(90, 2);
    let file2 = Arc::new(crate::backend::build_loaded_file(
        "src/engine.rs".into(),
        head2,
        base2,
        Some(ChangeStatus::Modified),
        false,
        Scope::Branch,
        "blob-engine".into(),
    ));

    state.item.set(Some(Arc::new(open_item)));
    state.ready.set(true);
    state.set_phase(Phase::Ready);
    state.pull_request.set(Some(Arc::new(pr)));
    state.install_reactions(discussion.reactions_by_id());
    state.discussion.set(Some(Arc::new(discussion)));
    state.comment_threads.set(Arc::new(make_threads()));
    state.changed_files.set(Arc::new(changed));
    state.tree.set(Arc::new(tree));
    state.open_tab("src/manifest.rs");
    state.finish_load("src/manifest.rs", file1);
    state.open_tab("src/engine.rs");
    state.finish_load("src/engine.rs", file2);
    state.open_tab("src/manifest.rs");
    state.tab.set(ItemTab::Conversation);
    state.composer_autofocus.set(false);

    let backend = Rc::new(crate::backend::Backend::detached());
    let zoom = RwSignal::new(1.0_f64);
    let view = crate::ui::app_view(app, state, backend).window_scale(move || zoom.get());
    let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
    harness
        .enable_headless_vger()
        .expect("headless VgerRenderer requires Vulkan GPU");
    harness.rebuild();
    harness.paint();
    let mount_dur = t0.elapsed();
    (
        Fixture {
            harness,
            app,
            state,
            zoom,
        },
        mount_dur,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PerfMode {
    Record,
    Verify,
    Bench,
}

fn check_or_record_snapshot(
    harness: &mut HeadlessHarness,
    dir: &Path,
    name: &str,
    expected_size: (u32, u32),
    mode: PerfMode,
    failures: &mut Vec<String>,
) {
    if mode == PerfMode::Bench {
        return;
    }
    let (w, h, rgba) = harness
        .render_to_rgba()
        .expect("render_to_rgba returned None");
    assert_eq!((w, h), expected_size, "unexpected snapshot size for {name}");
    std::fs::create_dir_all(dir).unwrap();
    let png_path = dir.join(format!("{name}.png"));
    if mode == PerfMode::Record {
        let img = image::RgbaImage::from_raw(w, h, rgba).expect("valid rgba image");
        img.save(&png_path).expect("save baseline png");
        println!("[SNAP RECORD] {name} ({w}x{h}) -> {}", png_path.display());
    } else {
        let expected = image::open(&png_path)
            .unwrap_or_else(|e| panic!("missing baseline {}: {e}", png_path.display()))
            .to_rgba8();
        assert_eq!((expected.width(), expected.height()), (w, h));
        let exp_raw = expected.as_raw();
        let mut diff_pixels = 0usize;
        let mut max_channel_diff = 0u8;
        let mut first_diff = None;
        for px in 0..(w as usize * h as usize) {
            let i = px * 4;
            let dr = rgba[i].abs_diff(exp_raw[i]);
            let dg = rgba[i + 1].abs_diff(exp_raw[i + 1]);
            let db = rgba[i + 2].abs_diff(exp_raw[i + 2]);
            let da = rgba[i + 3].abs_diff(exp_raw[i + 3]);
            let m = dr.max(dg).max(db).max(da);
            if m > 0 {
                diff_pixels += 1;
                max_channel_diff = max_channel_diff.max(m);
                if first_diff.is_none() {
                    let x = px % w as usize;
                    let y = px / w as usize;
                    first_diff = Some((
                        x,
                        y,
                        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]],
                        [exp_raw[i], exp_raw[i + 1], exp_raw[i + 2], exp_raw[i + 3]],
                    ));
                }
            }
        }
        if diff_pixels > 0 {
            let actual_path = dir.join(format!("{name}.actual.png"));
            image::RgbaImage::from_raw(w, h, rgba)
                .unwrap()
                .save(&actual_path)
                .unwrap();
            let msg = format!(
                "[PIXEL DIFF] {name}: {diff_pixels} pixels differ (max_delta={max_channel_diff}), first={first_diff:?}, saved {}",
                actual_path.display()
            );
            println!("{msg}");
            failures.push(msg);
        } else {
            println!("[SNAP EXACT 0-DIFF] {name} ({w}x{h})");
        }
    }
}

fn print_timings(label: &str, frames: usize, t: FrameTimings) {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let f = frames.max(1) as f64;
    println!(
        "{:<28} | {:>7.2} ms/fr (total {:>7.1} ms) | ev:{:>5.2} upd:{:>5.2} sty:{:>5.2} taf:{:>5.2} bsy:{:>5.2} bcm:{:>5.2} pord:{:>5.2} pcpu:{:>5.2} gpu:{:>5.2} | nodes:{:>5}",
        label,
        ms(t.total) / f,
        ms(t.total),
        ms(t.event_dispatch) / f,
        ms(t.update_messages) / f,
        ms(t.style) / f,
        ms(t.taffy_layout) / f,
        ms(t.box_tree_sync) / f,
        ms(t.box_tree_commit) / f,
        ms(t.paint_order) / f,
        ms(t.paint_cpu) / f,
        ms(t.gpu_finish) / f,
        t.painted_nodes / frames.max(1),
    );
}

#[test]
#[ignore]
fn perch_ui_perf_and_pixel_suite() {
    let mode_str = std::env::var("PERCH_PERF_MODE").unwrap_or_else(|_| "verify".into());
    let mode = match mode_str.as_str() {
        "record" => PerfMode::Record,
        "bench" => PerfMode::Bench,
        _ => PerfMode::Verify,
    };
    let dir = snap_dir();
    let mut failures = Vec::new();
    println!(
        "=== Perch UI Perf & Pixel Suite (mode={mode_str}, dir={}) ===",
        dir.display()
    );

    let (mut fx, mount_dur) = build_fixture();
    println!(
        "initial_mount_and_first_gpu_frame: {:.2} ms",
        mount_dur.as_secs_f64() * 1000.0
    );

    // Warm up GPU clocks and glyph atlas before steady-state benchmarks.
    for _ in 0..10 {
        let _ = fx.harness.paint_timed();
    }

    // 1. Snapshot: Conversation Light (top)
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "01_conversation_light",
        (1400, 900),
        mode,
        &mut failures,
    );

    // 2. Benchmark: Pure Conversation repaint
    let mut sum = FrameTimings::default();
    for _ in 0..20 {
        sum += fx.harness.paint_timed();
    }
    print_timings("conv_pure_paint (20x)", 20, sum);

    // 3. Benchmark: Sidebar hover sweep (30 pointer moves over sidebar rows)
    let mut sum = FrameTimings::default();
    for i in 0..30 {
        let y = 130.0 + (i % 12) as f64 * 48.0;
        sum += fx.harness.pointer_move_timed(120.0, y);
    }
    print_timings("sidebar_hover_sweep (30x)", 30, sum);
    // Deterministic hover position for snapshot
    fx.harness.pointer_move(120.0, 226.0);
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "04_sidebar_hovered_light",
        (1400, 900),
        mode,
        &mut failures,
    );

    // Move pointer off sidebar
    fx.harness.pointer_move(700.0, 300.0);
    fx.harness.rebuild();

    // 4. Benchmark: Sidebar scroll (30 frames)
    let mut sum = FrameTimings::default();
    for _ in 0..30 {
        sum += fx.harness.scroll_down_timed(120.0, 400.0, 24.0);
    }
    print_timings("sidebar_scroll (30x)", 30, sum);
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "05_sidebar_scrolled_light",
        (1400, 900),
        mode,
        &mut failures,
    );

    // 5. Benchmark: Conversation hover sweep (30 moves)
    let mut sum = FrameTimings::default();
    for i in 0..30 {
        let x = 520.0 + (i % 10) as f64 * 35.0;
        let y = 200.0 + (i / 10) as f64 * 120.0;
        sum += fx.harness.pointer_move_timed(x, y);
    }
    print_timings("conv_hover_sweep (30x)", 30, sum);

    // 6. Benchmark: Conversation scroll (30 frames)
    let mut sum = FrameTimings::default();
    for _ in 0..30 {
        sum += fx.harness.scroll_down_timed(700.0, 450.0, 32.0);
    }
    print_timings("conv_scroll (30x)", 30, sum);
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "02_conversation_scrolled",
        (1400, 900),
        mode,
        &mut failures,
    );

    // 7. Benchmark: Cmd/Ctrl modifier key taps (20 cycles)
    let mut sum = FrameTimings::default();
    for _ in 0..20 {
        fx.app.shortcut_modifier_changed(true);
        sum += fx.harness.update_and_paint_timed();
        fx.app.shortcut_modifier_changed(false);
        sum += fx.harness.update_and_paint_timed();
    }
    print_timings("cmd_key_taps (40x)", 40, sum);

    // 8. Snapshot: Conversation Dark
    theme::set_appearance(Appearance::Dark);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "03_conversation_dark",
        (1400, 900),
        mode,
        &mut failures,
    );
    theme::set_appearance(Appearance::Light);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();

    // 9. Benchmark: Tab switch Conversation <-> Code (6 switches)
    let mut sum = FrameTimings::default();
    for i in 0..6 {
        let next = if i % 2 == 0 {
            ItemTab::Code
        } else {
            ItemTab::Conversation
        };
        fx.state.tab.set(next);
        sum += fx.harness.update_and_paint_timed();
    }
    print_timings("tab_switch_conv_code (6x)", 6, sum);

    // Switch to Code for Code snapshots & benchmarks
    fx.state.tab.set(ItemTab::Code);
    fx.harness.rebuild();
    let _ = fx.harness.paint_timed();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "06_code_stacked_light",
        (1400, 900),
        mode,
        &mut failures,
    );

    // 10. Benchmark: Code stacked scroll (30 frames)
    let mut sum = FrameTimings::default();
    for _ in 0..30 {
        sum += fx.harness.scroll_down_timed(700.0, 450.0, 32.0);
    }
    print_timings("code_stacked_scroll (30x)", 30, sum);
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "07_code_stacked_scrolled",
        (1400, 900),
        mode,
        &mut failures,
    );

    // 11. Benchmark: Code hover sweep (30 moves across gutter & lines)
    let mut sum = FrameTimings::default();
    for i in 0..30 {
        let x = if i % 2 == 0 { 320.0 } else { 550.0 };
        let y = 160.0 + (i % 15) as f64 * 22.0;
        sum += fx.harness.pointer_move_timed(x, y);
    }
    print_timings("code_hover_sweep (30x)", 30, sum);

    // 12. Benchmark: Code file tab switch (6 switches)
    let mut sum = FrameTimings::default();
    for i in 0..6 {
        let path = if i % 2 == 0 {
            "src/engine.rs"
        } else {
            "src/manifest.rs"
        };
        fx.state.open_tab(path);
        sum += fx.harness.update_and_paint_timed();
    }
    print_timings("code_file_tab_switch (6x)", 6, sum);

    fx.state.open_tab("src/engine.rs");
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "09_code_file2_light",
        (1400, 900),
        mode,
        &mut failures,
    );

    // 13. Split view snapshot & scroll benchmark
    fx.state.open_tab("src/manifest.rs");
    fx.state.layout.set(Layout::Split);
    fx.harness.rebuild();
    let _ = fx.harness.paint_timed();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "08_code_split_light",
        (1400, 900),
        mode,
        &mut failures,
    );

    let mut sum = FrameTimings::default();
    for _ in 0..30 {
        sum += fx.harness.scroll_down_timed(850.0, 450.0, 32.0);
    }
    print_timings("code_split_scroll (30x)", 30, sum);

    // Dark mode code snapshot
    fx.state.layout.set(Layout::Stacked);
    theme::set_appearance(Appearance::Dark);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "10_code_dark",
        (1400, 900),
        mode,
        &mut failures,
    );
    theme::set_appearance(Appearance::Light);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();

    // 14. Inbox tab snapshot & hover sweep (wait for 100ms button background transition to settle)
    fx.app.item_filters.update(|f| f.tab = SidebarTab::Inbox);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "11_inbox_light",
        (1400, 900),
        mode,
        &mut failures,
    );
    let mut sum = FrameTimings::default();
    for i in 0..20 {
        let y = 130.0 + (i % 10) as f64 * 48.0;
        sum += fx.harness.pointer_move_timed(120.0, y);
    }
    print_timings("inbox_hover_sweep (20x)", 20, sum);

    // 15. Window resize benchmark (10 frames)
    fx.state.tab.set(ItemTab::Conversation);
    fx.harness.rebuild();
    let mut sum = FrameTimings::default();
    for i in 0..10 {
        let w = 1400.0 - (i as f64) * 20.0;
        sum += fx.harness.resize_and_paint_timed(w, 900.0);
    }
    print_timings("window_resize_conv (10x)", 10, sum);

    // 16. Streaming agent update benchmark (30 token/step updates on Conversation)
    fx.harness.set_size(1400.0, 900.0);
    fx.harness.rebuild();
    let mut sum = FrameTimings::default();
    for step in 0..30usize {
        fx.state.comment_threads.update(|threads| {
            let list = Arc::make_mut(threads);
            if let Some(t) = list.first_mut() {
                if let Some(msg) = t.messages.last_mut() {
                    msg.body.push_str(" token");
                    if let Some(run) = msg.run.as_mut() {
                        run.steps.push(RunStep {
                            summary: format!("Analyzed chunk {step}"),
                            ok: true,
                            note: false,
                            pending: false,
                            user: false,
                        });
                    }
                }
            }
        });
        sum += fx.harness.update_and_paint_timed();
    }
    print_timings("streaming_agent (30x)", 30, sum);

    // 17. Multi-scale GPU snapshots: 75% zoom (1x), 2x HiDPI (100%), and 75% zoom + 2x HiDPI.
    fx.state.tab.set(ItemTab::Code);
    fx.state.layout.set(Layout::Split);
    fx.zoom.set(0.75);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "12_code_zoom_75",
        (1400, 900),
        mode,
        &mut failures,
    );

    fx.zoom.set(1.0);
    fx.harness.set_scale(2.0);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "13_code_hidpi_2x",
        (2800, 1800),
        mode,
        &mut failures,
    );

    fx.state.tab.set(ItemTab::Conversation);
    fx.zoom.set(0.75);
    fx.harness.rebuild();
    std::thread::sleep(Duration::from_millis(120));
    fx.harness.rebuild();
    check_or_record_snapshot(
        &mut fx.harness,
        &dir,
        "14_conv_zoom_75_hidpi_2x",
        (2800, 1800),
        mode,
        &mut failures,
    );

    // Restore scale & zoom
    fx.zoom.set(1.0);
    fx.harness.set_scale(1.0);
    fx.harness.rebuild();

    if !failures.is_empty() {
        panic!(
            "Pixel verification failed ({} snapshots):\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

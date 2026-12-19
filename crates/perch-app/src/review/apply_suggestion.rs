//! Apply suggestion under a suggested change on an open pull request, as
//! github.com has it. The button opens a popover holding the commit's
//! message, `Update <path>` to start with and a description if the
//! reader wants one; Commit changes commits the change on the pull
//! request's head branch and resolves the thread, as github.com does.
//!
//! The popover hangs under the button over the window, as a menu does,
//! and is as modal: a press outside puts it away, the wheel does not
//! scroll what is under it, and it keeps the keyboard until it goes.
//! While the commit is out it stays, and says why if GitHub refuses.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use floem::event::EventPropagation;
use floem::kurbo::{Rect, Size};
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack, TextInput};
use floem::{AnyView, View, ViewId};
use perch_core::{CommentThread, Side};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::markdown::Foot;
use crate::review::model::ReviewState;
use crate::review::suggestion::{headline_for, Commit, Original};
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{self, action_button, icon_action, prose_editor};

/// The popover's width, GitHub's.
const WIDTH: f64 = 400.0;
/// The least room kept between the popover and the window's edge.
const EDGE: f64 = 8.0;
/// Between the button and the popover.
const GAP: f64 = 4.0;

/// The foot under a suggested change in a message of `thread` that is on
/// GitHub. None where Apply suggestion can never be pressed: a thread off
/// the head's lines, an outdated one, or one whose lines are not known.
pub fn foot(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
) -> Option<Foot> {
    let anchor = thread.anchor.clone()?;
    if thread.outdated || anchor.side != Side::Right {
        return None;
    }
    let thread_id = thread.id.clone();
    Some(Foot::new(move |original, lines| {
        bar(
            app,
            state,
            backend.clone(),
            thread_id.clone(),
            anchor.path.clone(),
            original,
            lines,
        )
    }))
}

/// Why Apply suggestion is off, as github.com words it, or `None` when
/// it can be pressed.
fn refusal(
    app: AppState,
    state: ReviewState,
    thread_id: &str,
    unchanged: bool,
) -> Option<&'static str> {
    if unchanged {
        Some("This suggestion is invalid because no changes were made to the code.")
    } else if state.offline.get() {
        Some("The forge is unavailable while Perch is offline.")
    } else if state.is_resolved(thread_id) {
        Some("This suggestion has been applied or marked resolved.")
    } else if !may_push_head(app, state) {
        Some("You can't push to the source branch, so its suggestions can't be committed.")
    } else {
        None
    }
}

/// Whether the reader may commit to the pull request's head: their own
/// pull request, or one GitHub says they may push to, which on a fork
/// needs its author to allow edits by maintainers. Until GitHub has said,
/// the button stays on, and GitHub's own refusal is shown if it comes.
fn supports_commit(state: ReviewState) -> bool {
    state.supports(
        perch_forge::ForgeCapabilities::SUGGESTIONS
            | perch_forge::ForgeCapabilities::REMOTE_FILE_COMMIT,
    )
}

fn may_push_head(app: AppState, state: ReviewState) -> bool {
    if state
        .pull_request
        .with(|p| p.as_ref().is_some_and(|pr| pr.head_sha.is_empty()))
    {
        return false;
    }
    let can_push = state.pull_request_overview.with(|overview| {
        overview.as_ref().map_or_else(
            || {
                state
                    .forge_kind()
                    .is_none_or(perch_core::ForgeKind::has_unique_logins)
            },
            |overview| overview.viewer_can_push_head(),
        )
    });
    can_push
        || state.pull_request.with(|p| {
            p.as_ref().is_some_and(|p| {
                app.account_for_repo(&p.repo).is_some_and(|viewer| {
                    viewer.matches_author(&p.author_login, p.author_account.as_deref())
                })
            })
        })
}

/// The row under the lines with Apply suggestion at its end, while the
/// pull request is open.
fn bar(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    path: String,
    original: Original,
    lines: Vec<String>,
) -> AnyView {
    let unchanged = lines == original.lines;
    let open = Memo::new(move |_| {
        supports_commit(state)
            && state
                .pull_request
                .with(|p| p.as_ref().is_some_and(|p| p.is_open() && !p.merged))
    });
    let refused_id = thread_id.clone();
    let refused = Memo::new(move |_| refusal(app, state, &refused_id, unchanged));
    let seed = Commit {
        thread_id,
        headline: headline_for(&path),
        path,
        original,
        lines,
        body: String::new(),
    };
    dyn_container(
        move || open.get().then(|| refused.get()),
        move |shown| {
            let Some(refused) = shown else {
                return Empty::new().into_any();
            };
            let trigger = Rc::new(Cell::new(None::<ViewId>));
            let (backend, seed, at) = (backend.clone(), seed.clone(), trigger.clone());
            let button = action_button(
                || "Apply suggestion".to_string(),
                "apply-suggestion",
                false,
                move || refused.is_none(),
                move || {
                    if let Some(trigger) = at.get() {
                        open_popover(state, backend.clone(), trigger, seed.clone());
                    }
                },
            );
            trigger.set(Some(button.id()));
            let button = match refused {
                Some(why) => crate::review::cards::tip(button, why.to_string()).into_any(),
                None => button.into_any(),
            };
            Stack::horizontal((Empty::new().style(|s| s.flex_grow(1.0_f32)), button))
                .debug_name("suggestion-foot")
                .style(|s| {
                    s.width_full()
                        .items_center()
                        .padding(8.0)
                        .border_top(1.0)
                        .border_color(theme::border_muted())
                })
                .into_any()
        },
    )
    .style(|s| s.width_full())
    .into_any()
}

/// The popover while it is up: its overlay, and whether a commit from it
/// is out, which keeps it up.
struct Open {
    overlay: ViewId,
    scope: Scope,
    busy: Box<dyn Fn() -> bool>,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

/// Whether the popover is up.
#[cfg(test)]
pub fn is_open() -> bool {
    OPEN.with(|open| open.borrow().is_some())
}

/// Put the popover away, unless its commit is out.
pub fn close() {
    let busy = OPEN.with(|open| open.borrow().as_ref().is_some_and(|o| (o.busy)()));
    if !busy {
        remove();
    }
}

fn remove() {
    if let Some(open) = OPEN.with(|open| open.borrow_mut().take()) {
        open.overlay.clear_focus();
        floem::action::remove_overlay(open.overlay);
    }
}

/// Let go of the popover when `window`, which has it up, closes. floem
/// disposes a closing window's signals without removing its views, so the
/// popover's own cleanup never runs; left here, the next popover would
/// remove it from another window and reach the closed window's review.
pub fn window_closed(window: floem::window::WindowId) {
    let open = OPEN.with(|open| {
        let mut open = open.borrow_mut();
        if open
            .as_ref()
            .is_some_and(|o| o.overlay.window_id() == Some(window))
        {
            open.take()
        } else {
            None
        }
    });
    if let Some(open) = open {
        open.scope.dispose();
    }
}

/// Where a popover `size` big goes under `trigger`, its right edge at
/// the trigger's, in a window `window` big: above it without room below.
fn place(trigger: Rect, size: Size, window: Size) -> (f64, f64) {
    let x = (trigger.x1 - size.width)
        .min(window.width - EDGE - size.width)
        .max(EDGE);
    let below = trigger.y1 + GAP;
    let above = trigger.y0 - GAP - size.height;
    let y = if below + size.height <= window.height - EDGE {
        below
    } else if above >= EDGE {
        above
    } else {
        // The draft or the voice setup prompt grew past the space on
        // either side. Let the popover cover its button to keep it in view.
        (window.height - EDGE - size.height).max(EDGE)
    };
    (x, y)
}

fn open_popover(state: ReviewState, backend: Rc<Backend>, trigger: ViewId, seed: Commit) {
    crate::ui::menu::close();
    remove();
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    let rect = trigger.get_visual_rect_no_clip();
    let scope = Scope::new();
    let token = scope.enter(|| RwSignal::new(None::<u64>));
    let busy = move || {
        token.try_get_untracked().flatten().is_some_and(|t| {
            state
                .suggestion_commits
                .try_with_untracked(|c| matches!(c.and_then(|c| c.get(&t)), Some(None)))
        })
    };
    let view = scope.enter(|| popover(state, backend, item_id, rect, seed, token, scope));
    let overlay = floem::action::add_overlay(view);
    OPEN.with(|open| {
        *open.borrow_mut() = Some(Open {
            overlay,
            scope,
            busy: Box::new(busy),
        })
    });
}

fn popover(
    state: ReviewState,
    backend: Rc<Backend>,
    item_id: String,
    trigger: Rect,
    seed: Commit,
    token: RwSignal<Option<u64>>,
    scope: Scope,
) -> impl View {
    let headline = RwSignal::new(seed.headline.clone());
    let body = RwSignal::new(String::new());
    let answer = move || {
        token
            .get()
            .and_then(|t| state.suggestion_commits.with(|c| c.get(&t).cloned()))
    };
    let pending = move || matches!(answer(), Some(None));
    // Committed: the popover goes, and the thread resolves under it.
    Effect::new(move |_| {
        if matches!(answer(), Some(Some(Ok(())))) {
            remove();
        }
    });
    let commit: Rc<dyn Fn()> = Rc::new(move || {
        let text = headline.get_untracked();
        if !supports_commit(state) || Effect::untrack(pending) || text.trim().is_empty() {
            return;
        }
        let commit = Commit {
            headline: text,
            body: body.get_untracked(),
            ..seed.clone()
        };
        if let Some(old) = token.get_untracked() {
            state.forget_suggestion_commit(old);
        }
        let sent = backend.commit_suggestion(&item_id, commit);
        state.start_suggestion_commit(sent);
        token.set(Some(sent));
    });

    let title = Label::new("Apply suggestion").style(|s| {
        s.font_size(theme::TEXT_BODY)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .flex_grow(1.0_f32)
            .selectable(false)
    });
    let close_button = icon_action(
        SidebarIcon::Close,
        "apply-suggestion-close",
        move || !pending(),
        close,
    );
    let heading = Stack::horizontal((title, close_button)).style(|s| {
        s.width_full()
            .items_center()
            .padding_left(14.0)
            .padding_right(8.0)
            .padding_vert(8.0)
            .border_bottom(1.0)
            .border_color(theme::border_muted())
    });

    let enter_commit = commit.clone();
    let headline_input = TextInput::new(headline)
        .placeholder("Commit message")
        .debug_name("apply-suggestion-headline")
        // Enter commits, as on github.com; the box would take it itself.
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if key.code == Code::Enter && key.modifiers.is_empty() {
                enter_commit();
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .style(move |s| {
            s.width_full()
                .height(30.0)
                .font_size(theme::TEXT_BODY)
                .padding_horiz(8.0)
                .background(theme::canvas())
                .border(1.0)
                .border_color(theme::border())
                .border_radius(theme::RADIUS)
                .focus(|s| s.border_color(theme::accent()))
                .set_disabled(pending())
        });
    let headline_id = headline_input.id();

    let editor = prose_editor("", "Add an optional extended description\u{2026}", None);
    let key_commit = commit.clone();
    let editor = editor
        .pre_command(move |cmd| {
            use floem::views::editor::command::CommandExecuted;
            if crate::review::threads::cmd_enter(&cmd) {
                key_commit();
                return CommandExecuted::Yes;
            }
            CommandExecuted::No
        })
        .update(move |update| {
            if let Some(editor) = update.editor {
                body.set(editor.doc().text().to_string());
            }
        })
        .style(move |s| {
            s.size_full()
                .font_family(theme::FONT_STACK.to_string())
                .font_size(theme::TEXT_BODY)
                .set_disabled(pending())
        })
        .debug_name("apply-suggestion-description");
    let description = crate::voice::editor_box(
        editor,
        || (theme::COMPOSER_MIN_HEIGHT, theme::COMPOSER_GROWN_HEIGHT),
        pending,
    );

    let error = dyn_container(
        move || match answer() {
            Some(Some(Err(message))) => Some(message),
            _ => None,
        },
        |message| widgets::error_line(message, "apply-suggestion-error"),
    )
    .style(|s| s.width_full());

    let button_commit = commit.clone();
    let controls = Stack::horizontal((
        Empty::new().style(|s| s.flex_grow(1.0_f32)),
        action_button(
            move || {
                if pending() {
                    "Committing\u{2026}".to_string()
                } else {
                    "Commit changes".to_string()
                }
            },
            "apply-suggestion-commit",
            true,
            move || !pending() && !headline.with(|h| h.trim().is_empty()),
            move || button_commit(),
        ),
    ))
    .style(|s| s.width_full().items_center());

    let form = Stack::vertical((headline_input, description, error, controls))
        .style(|s| s.flex_col().width_full().gap(10.0).padding(14.0));

    let measured = RwSignal::new(None::<Size>);
    let window = RwSignal::new(Size::ZERO);
    let panel =
        Container::new(Stack::vertical((heading, form)).style(|s| s.flex_col().width_full()));
    let panel_id = panel.id();
    let panel = panel
        .on_event_stop(el::PointerDown, |_, _| {})
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            let size = panel_id.get_layout_rect().size();
            if size.width > 0.0 && size.height > 0.0 && measured.get_untracked() != Some(size) {
                measured.set(Some(size));
            }
        })
        .debug_name("apply-suggestion-popover")
        .style(move |s| {
            let s = s
                .absolute()
                .flex_col()
                .width(WIDTH)
                .apply(crate::ui::menu::surface(floem::style::Style::new()));
            match measured.get() {
                Some(size) if window.get().width > 0.0 => {
                    let (x, y) = place(trigger, size, window.get());
                    s.inset_left(x).inset_top(y)
                }
                // Laid out once in the corner to be measured, where the
                // pointer must not find it.
                _ => s.inset_left(0.0).inset_top(0.0).pointer_events_none(),
            }
        });

    let asked = Cell::new(false);
    let root = Container::new(panel);
    let root_id = root.id();
    root.on_event_stop(el::PointerDown, |_, _| close())
        .on_event_stop(el::PointerWheel, |_, _| {})
        // This overlay is outside the main window view's key handlers.
        .on_event_with_config(
            el::KeyDown,
            floem::context::EventCallbackConfig {
                phases: floem::context::Phases::CAPTURE_AND_TARGET,
            },
            move |_, key: &KeyboardEvent| {
                if crate::voice::key_down(root_id, key) {
                    EventPropagation::Stop
                } else {
                    EventPropagation::Continue
                }
            },
        )
        .on_event_with_config(
            el::KeyUp,
            floem::context::EventCallbackConfig {
                phases: floem::context::Phases::CAPTURE_AND_TARGET,
            },
            move |_, key: &KeyboardEvent| {
                if crate::voice::key_up(root_id, key) {
                    EventPropagation::Stop
                } else {
                    EventPropagation::Continue
                }
            },
        )
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if key.code == Code::Escape && key.modifiers.is_empty() {
                close();
            } else if key.code == Code::Enter && key.modifiers == crate::ui::OS_MOD {
                commit();
            }
            // Nothing typed here reaches the window's keys.
            EventPropagation::Stop
        })
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            let size = root_id.get_layout_rect().size();
            if size.width > 0.0 && window.get_untracked() != size {
                window.set(size);
            }
            if !asked.replace(true) {
                headline_id.request_focus();
            }
        })
        .on_cleanup(move || {
            if let Some(t) = token.try_get_untracked().flatten() {
                state.forget_suggestion_commit(t);
            }
            scope.dispose();
        })
        .debug_name("apply-suggestion")
        .style(|s| {
            s.inset(0.0)
                .font_family(theme::FONT_STACK.to_string())
                .font_size(theme::TEXT_META)
                .font_weight(theme::weight_body())
                .color(theme::fg())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use perch_core::{
        Anchor, Author, CommentMessage, Item, ItemSubject, PullRequest, ThreadOrigin,
    };

    use crate::backend::Command;
    use crate::review::threads::ThreadFace;
    use crate::state::AppState;
    use crate::ui::tests::key;

    fn named(id: ViewId, name: &str) -> Option<ViewId> {
        if id.debug_name().split_whitespace().any(|part| part == name) {
            return Some(id);
        }
        id.children().into_iter().find_map(|c| named(c, name))
    }

    fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
    }

    fn click(harness: &mut HeadlessHarness, name: &str) {
        let id = named(harness.root_id(), name).unwrap_or_else(|| panic!("no {name}"));
        let at = id.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        settle(harness);
    }

    fn pull() -> PullRequest {
        PullRequest {
            number: 12,
            title: "Fix".into(),
            html_url: "https://github.com/acme/repo/pull/12".into(),
            author_account: None,
            author_login: "drive-by".into(),
            author_avatar_url: String::new(),
            head_sha: "head-7".into(),
            head_ref: "fix".into(),
            base_sha: "base".into(),
            base_ref: "main".into(),
            draft: false,
            merged: false,
            state: "open".into(),
            additions: 1,
            deletions: 0,
            changed_files: 1,
            repo: "acme/repo".parse().unwrap(),
            diff_refs: None,
            head_repo: Some("drive-by/repo".parse().unwrap()),
            updated_at: None,
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        }
    }

    /// A pull request with one thread from GitHub whose comment suggests
    /// `body` on line 40, which its hunk has as `let c = 2;`.
    fn state_with_suggestion(body: &str) -> ReviewState {
        let mut item = Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-7".into();
        item.subject = Some(ItemSubject::PullRequest(pull()));
        let state = ReviewState::new();
        state.item.set(Some(Arc::new(item)));
        state.pull_request.set(Some(Arc::new(pull())));
        let at: jiff::Timestamp = "2026-09-20T09:00:00Z".parse().unwrap();
        let thread = CommentThread {
            id: "t1".into(),
            worktree_id: "wt".into(),
            origin: ThreadOrigin::Remote,
            remote: Some(perch_core::RemoteThread {
                id: perch_core::RemoteId::new("gh:rc:7"),
                root_comment_id: perch_core::RemoteId::new("gh:rc:7"),
                reply_handle: Some(perch_core::RemoteHandle::new("PRRT_1")),
                remote_state: Some(perch_core::ThreadRemoteState {
                    resolve_handle: Some(perch_core::RemoteHandle::new("PRRT_1")),
                    outdated: false,
                    resolved: false,
                    can_resolve: true,
                }),
            }),
            anchor: Some(Anchor {
                path: "src/manifest.rs".into(),
                start_line: 40,
                line: 40,
                side: Side::Right,
                commit_sha: "head-7".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: true,
            created_at: at,
            messages: vec![CommentMessage {
                id: "m1".into(),
                thread_id: "t1".into(),
                origin: ThreadOrigin::Remote,
                author: Author::RemoteUser("rohan".into()),
                body: body.into(),
                created_at: at,
                run: None,
                remote_id: Some(perch_core::RemoteId::new("gh:rc:7")),
                handle: Some(perch_core::RemoteHandle::new("PRRC_7")),
                html_url: None,
                diff_hunk: Some("@@ -39,2 +39,2 @@\n a\n-b\n+let c = 2;".into()),
                reactions: Default::default(),
            }],
        };
        state.comment_threads.set(Arc::new(vec![thread]));
        state
    }

    /// Apply suggestion opens the popover with GitHub's message; Commit
    /// changes sends the change against the lines it replaces and waits;
    /// a refusal is said in the popover, which stays, and a commit puts
    /// it away.
    #[test]
    fn apply_suggestion_commits_from_its_popover() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_suggestion("```suggestion\nlet c = 3;\n```");
        let (backend, mut commands) = Backend::recording();
        let view = crate::review::threads::messages_view(
            app,
            state,
            Rc::new(backend),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);

        click(&mut harness, "apply-suggestion");
        assert!(is_open(), "the popover opens");
        let headline = named(harness.root_id(), "apply-suggestion-headline").expect("no headline");
        assert!(
            harness.is_focused(headline),
            "the message takes the keyboard"
        );
        let popover = named(harness.root_id(), "apply-suggestion-popover").unwrap();
        let button = named(harness.root_id(), "apply-suggestion").unwrap();
        let mic = named(popover, "voice-mic")
            .unwrap()
            .get_visual_rect_no_clip();
        let (panel, under) = (
            popover.get_visual_rect_no_clip(),
            button.get_visual_rect_no_clip(),
        );
        assert_eq!(
            panel.x1.round(),
            under.x1.round(),
            "hung from the button's right edge"
        );
        assert!(panel.y0 >= under.y1, "under the button");
        assert!(panel.contains(mic.center()));

        // Enter in the message commits, as on github.com.
        harness.dispatch_event(key(
            Code::Enter,
            Key::Named(NamedKey::Enter),
            Modifiers::empty(),
        ));
        settle(&mut harness);
        let token = match commands.try_recv() {
            Ok(Command::CommitSuggestion {
                item_id,
                token,
                commit,
            }) => {
                assert_eq!(item_id, "item-7");
                assert_eq!(
                    commit,
                    Commit {
                        thread_id: "t1".into(),
                        path: "src/manifest.rs".into(),
                        original: Original {
                            first: 40,
                            lines: vec!["let c = 2;".into()]
                        },
                        lines: vec!["let c = 3;".into()],
                        headline: "Update src/manifest.rs".into(),
                        body: String::new(),
                    }
                );
                token
            }
            other => panic!("nothing committed: {other:?}"),
        };
        // Out: a press outside does not put it away.
        harness.click(5.0, 5.0);
        settle(&mut harness);
        assert!(is_open(), "kept while the commit is out");

        state.settle_suggestion_commit(
            token,
            Err("The lines this suggestion replaces have changed".into()),
        );
        settle(&mut harness);
        assert!(
            named(harness.root_id(), "apply-suggestion-error").is_some(),
            "the refusal is said"
        );
        assert!(is_open());

        click(&mut harness, "apply-suggestion-commit");
        let token = match commands.try_recv() {
            Ok(Command::CommitSuggestion { token, .. }) => token,
            other => panic!("not sent again: {other:?}"),
        };
        state.settle_suggestion_commit(token, Ok(()));
        settle(&mut harness);
        assert!(!is_open(), "committed, it goes");
        assert!(named(harness.root_id(), "apply-suggestion-popover").is_none());
    }

    #[test]
    fn applying_a_gitlab_offset_suggestion_sends_the_displayed_range() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_suggestion("```suggestion:-1+0\nreplacement\n```").with_forges(app);
        use perch_forge::{ForgeAuthStatus, ForgeCapabilities as Cap, ForgeSummary};
        let repo = perch_core::RepoKey::new("gitlab.com", "acme/repo").unwrap();
        let mut mr = pull();
        mr.repo = repo.clone();
        mr.head_repo = Some(repo.clone());
        mr.html_url = "https://gitlab.com/acme/repo/-/merge_requests/12".into();
        state.pull_request.set(Some(Arc::new(mr.clone())));
        state.item.update(|item| {
            let item = Arc::make_mut(item.as_mut().unwrap());
            item.repo = repo;
            item.subject = Some(ItemSubject::PullRequest(mr));
        });
        app.forges.set(vec![ForgeSummary {
            id: perch_core::ForgeId::new("lab").unwrap(),
            kind: perch_core::ForgeKind::GitLab,
            host: "gitlab.com".into(),
            web_base_path: None,
            plain_http: false,
            capabilities: Cap::SUGGESTIONS | Cap::REMOTE_FILE_COMMIT,
            experimental: false,
            auth_status: ForgeAuthStatus::Connected { viewer: None },
            viewer_identity: None,
        }]);
        let (backend, mut commands) = Backend::recording();
        let view = crate::review::threads::messages_view(
            app,
            state,
            Rc::new(backend),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);
        click(&mut harness, "apply-suggestion");
        click(&mut harness, "apply-suggestion-commit");
        let Command::CommitSuggestion { commit, token, .. } = commands.try_recv().unwrap() else {
            panic!("expected a suggestion commit");
        };
        assert_eq!(commit.original.first, 39);
        assert_eq!(commit.original.lines, ["a", "let c = 2;"]);
        assert_eq!(commit.lines, ["replacement"]);
        state.settle_suggestion_commit(token, Ok(()));
        settle(&mut harness);
    }

    #[test]
    fn github_offset_fences_have_no_apply_action() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_suggestion("```suggestion:-1+0\nreplacement\n```");
        let view = crate::review::threads::messages_view(
            app,
            state,
            Rc::new(Backend::detached()),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);
        assert!(named(harness.root_id(), "apply-suggestion").is_none());
    }

    /// The overlay takes the keyboard itself, including the dictation
    /// shortcut and the Escape that dismisses voice setup.
    #[test]
    fn dictation_in_the_suggestion_description_keeps_the_popover_open() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_suggestion("```suggestion\nlet c = 3;\n```");
        let (backend, mut commands) = Backend::recording();
        let view = crate::review::threads::messages_view(
            app,
            state,
            Rc::new(backend),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);
        click(&mut harness, "apply-suggestion");
        let dictate = || {
            key(
                Code::KeyD,
                Key::Character("D".into()),
                crate::ui::OS_MOD | Modifiers::SHIFT,
            )
        };
        // The single-line commit title has focus initially.
        harness.dispatch_event(dictate());
        settle(&mut harness);
        assert!(named(harness.root_id(), "voice-download").is_none());
        click(&mut harness, "apply-suggestion-description");
        harness.dispatch_event(dictate());
        settle(&mut harness);
        assert!(named(harness.root_id(), "voice-download").is_some());
        harness.dispatch_event(key(
            Code::Escape,
            Key::Named(NamedKey::Escape),
            Modifiers::empty(),
        ));
        settle(&mut harness);
        assert!(named(harness.root_id(), "voice-download").is_none());
        assert!(is_open());
        // A press outside still puts it away without committing.
        harness.click(5.0, 790.0);
        settle(&mut harness);
        assert!(!is_open());
        assert!(commands.try_recv().is_err(), "nothing sent");
    }

    /// A window that closes with the popover up lets go of it, so the next
    /// popover, in another window, does not reach the closed one's review.
    #[test]
    fn closing_the_window_lets_go_of_its_popover() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_suggestion("```suggestion\nlet c = 3;\n```");
        let (backend, _commands) = Backend::recording();
        let view = crate::review::threads::messages_view(
            app,
            state,
            Rc::new(backend),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);
        click(&mut harness, "apply-suggestion");
        assert!(is_open());
        window_closed(harness.window_id());
        assert!(!is_open());
        close();
        // A real window closes without removing its views; dropping the
        // harness would remove them, running the editor's cleanup on the
        // popover's disposed signals.
        std::mem::forget(harness);
    }

    /// No change, or a thread resolved, leaves the button off; a closed
    /// pull request, or an outdated thread, has none.
    #[test]
    fn apply_suggestion_is_off_or_gone_where_github_has_it_so() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_suggestion("```suggestion\nlet c = 2;\n```");
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let view = crate::review::threads::messages_view(
            app,
            state,
            backend.clone(),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);
        click(&mut harness, "apply-suggestion");
        assert!(!is_open(), "no change: off");
        assert!(commands.try_recv().is_err());

        let root = TestRoot::new();
        let fork = state_with_suggestion("```suggestion\nlet c = 3;\n```");
        let overview = |maintainer_can_modify| perch_core::PullRequestOverview {
            head_sha: "h".into(),
            mergeable: perch_core::MergeableState::Mergeable,
            merge_state: perch_core::MergeState::Clean,
            review_decision: None,
            viewer_can_merge_as_admin: false,
            viewer_can_merge: None,
            viewer_can_update_change: None,
            viewer_permission: Some(perch_core::RepositoryPermission::Admin),
            allowed_merge_methods: Default::default(),
            checks: perch_core::Checks {
                state: perch_core::CheckState::Passing,
                url: None,
                runs: Vec::new(),
            },
            squash_message: Default::default(),
            merge_message: Default::default(),
            cross_repository: true,
            maintainer_can_modify,
        };
        fork.pull_request_overview
            .set(Some(Arc::new(overview(false))));
        let view = crate::review::threads::messages_view(
            app,
            fork,
            backend.clone(),
            "t1".into(),
            ThreadFace::Card,
        );
        let mut fork_harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut fork_harness);
        click(&mut fork_harness, "apply-suggestion");
        assert!(!is_open(), "a fork closed to maintainers: off");
        app.viewer.set(Some((
            fork.pull_request
                .with_untracked(|p| p.as_ref().unwrap().author_login.clone()),
            String::new(),
        )));
        settle(&mut fork_harness);
        click(&mut fork_harness, "apply-suggestion");
        assert!(is_open(), "the reader's own fork: on");
        app.viewer.set(None);
        fork_harness.click(5.0, 790.0);
        settle(&mut fork_harness);
        fork.pull_request_overview
            .set(Some(Arc::new(overview(true))));
        settle(&mut fork_harness);
        click(&mut fork_harness, "apply-suggestion");
        assert!(is_open(), "a fork open to maintainers: on");
        fork_harness.click(5.0, 790.0);
        settle(&mut fork_harness);
        assert!(commands.try_recv().is_err());

        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        settle(&mut harness);
        assert!(
            named(harness.root_id(), "apply-suggestion").is_none(),
            "closed: gone"
        );

        let root = TestRoot::new();
        let state = state_with_suggestion("```suggestion\nlet c = 3;\n```");
        state
            .comment_threads
            .update(|t| Arc::make_mut(t)[0].outdated = true);
        let view = crate::review::threads::messages_view(
            app,
            state,
            backend,
            "t1".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 1000.0, 800.0);
        settle(&mut harness);
        assert!(named(harness.root_id(), "suggested-change").is_some());
        assert!(
            named(harness.root_id(), "apply-suggestion").is_none(),
            "outdated: gone"
        );
    }

    #[test]
    fn the_popover_hangs_under_the_button_from_its_right_edge() {
        let window = Size::new(1000.0, 800.0);
        let size = Size::new(400.0, 240.0);
        let button = Rect::new(700.0, 100.0, 820.0, 130.0);
        assert_eq!(place(button, size, window), (420.0, 134.0));
        let near_left = Rect::new(20.0, 100.0, 140.0, 130.0);
        assert_eq!(place(near_left, size, window).0, EDGE, "kept in the window");
        let low = Rect::new(700.0, 700.0, 820.0, 730.0);
        assert_eq!(
            place(low, size, window),
            (420.0, 456.0),
            "above without room below"
        );
        let middle = Rect::new(700.0, 370.0, 820.0, 400.0);
        let grown = Size::new(400.0, 420.0);
        assert_eq!(
            place(middle, grown, window).1 + grown.height,
            window.height - EDGE
        );
    }
}

//! Opening a pull request from a worktree of the reader's own, on
//! Conversation over the description, where a pull request has Checks
//! and Merge.
//!
//! Folded, one line: how many commits the branch has past its base, how
//! many files are uncommitted, and a button. Unfolded, the form: title,
//! description, base, Draft, and whether to commit the uncommitted files
//! first, which it does unless told not to.
//! What is typed is kept per item in `AppState` until Perch quits or the
//! pull request opens, so folding, or opening another item, loses
//! nothing. The backend does the pushing and the opening
//! (`backend::open_pull`) and says how far it got.

use std::rc::Rc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::style::{FlexWrap, LengthAuto};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack, TextInput};
use perch_core::Item;

use crate::backend::{Backend, OpenStep, PullRequestReadiness};
use crate::icons::SidebarIcon;
use crate::review::model::{AgentChoice, ReviewState};
use crate::review::threads::{resizable_editor_box, resize_cursor_sheet, Grip};
use crate::review::timeline::count_of;
use crate::review::{cards, draft_writer};
use crate::state::{AppState, Checked};
use crate::theme;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::widgets::{self, action_button, checkbox, clickable, prose_editor, sidebar_glyph};

/// What the reader has put into one branch's form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestDraft {
    pub title: String,
    pub body: String,
    /// The base picked from the chip; `None` goes into the branch's own.
    pub base: Option<String>,
    /// An explicit writer for this branch, retained when the form is folded.
    pub writer: Option<AgentChoice>,
    pub draft: bool,
    /// The reader unticked committing the uncommitted files.
    pub leave_uncommitted: bool,
    pub unfolded: bool,
    /// Perch's fills have been put in, which happens once.
    pub filled: bool,
    /// The reader has typed in the title or the description since Perch
    /// last put text there.
    pub title_typed: bool,
    pub body_typed: bool,
    /// Rises when the text is replaced from outside the form, so the form
    /// is built again around the new text.
    pub generation: u64,
}

/// Whether the reader has typed into the item's form.
pub(crate) fn typed(app: AppState, item_id: &str) -> bool {
    app.pull_request_drafts.with_untracked(|drafts| {
        drafts
            .get(item_id)
            .is_some_and(|d| d.title_typed || d.body_typed)
    })
}

/// Put an agent's title and description into the item's form.
pub(crate) fn take_description(app: AppState, item_id: &str, title: String, body: String) {
    update_draft(app, item_id, |draft| {
        draft.title = title;
        draft.body = body;
        draft.title_typed = false;
        draft.body_typed = false;
        draft.filled = true;
        draft.generation += 1;
    });
}

/// Whether the item is a branch a pull request could be opened from: no
/// subject, a worktree on disk, a repository on GitHub.
pub(crate) fn is_branch(item: &Item) -> bool {
    item.subject.is_none()
        && !item.repo.is_local()
        && item.checkout.as_ref().is_some_and(|c| c.on_disk)
}

fn branch_id(state: ReviewState) -> Option<String> {
    state
        .item
        .with(|i| i.as_ref().filter(|i| is_branch(i)).map(|i| i.id.clone()))
}

fn draft_of(app: AppState, item_id: &str) -> PullRequestDraft {
    app.pull_request_drafts
        .with_untracked(|drafts| drafts.get(item_id).cloned().unwrap_or_default())
}

fn update_draft(app: AppState, item_id: &str, change: impl FnOnce(&mut PullRequestDraft)) {
    app.pull_request_drafts.update(|drafts| {
        change(drafts.entry(item_id.to_string()).or_default());
    });
}

/// The branch's readiness when it has arrived and is good.
fn ready(state: ReviewState) -> Option<PullRequestReadiness> {
    state
        .pull_readiness
        .with(|r| r.as_ref().and_then(|r| r.as_ref().ok()).cloned())
}

/// Why the pull request can't be opened now, in the words the form uses.
/// `None` when it can.
pub(crate) fn refusal(app: AppState, state: ReviewState, title: &str) -> Option<String> {
    let item_id = branch_id(state)?;
    let readiness = state.pull_readiness.with(|r| r.clone());
    let readiness = match readiness {
        None => return Some("Reading the branch…".into()),
        Some(Err(message)) => return Some(message),
        Some(Ok(readiness)) => readiness,
    };
    if readiness.cross_repository
        && !state.supports(perch_forge::ForgeCapabilities::CROSS_REPO_CHANGE_REQUEST)
    {
        return Some(format!(
            "This forge does not support cross-repository {}s.",
            state.presentation().change_request_name()
        ));
    }
    let working = app.agent_runs.with(|runs| {
        runs.iter().any(|run| {
            run.item_id.as_deref() == Some(item_id.as_str())
                && run.mode == perch_core::RunMode::Work
                && run.status.is_active()
        })
    });
    if working {
        return Some("A Work run is running here. Wait for the run to finish.".into());
    }
    match readiness.head_branch.as_deref() {
        None => {
            return Some(format!(
                "The worktree's HEAD is detached, not on {}.",
                readiness.branch
            ))
        }
        Some(on) if on != readiness.branch => {
            return Some(format!(
                "The worktree is on {on}, not {}.",
                readiness.branch
            ))
        }
        Some(_) => {}
    }
    if readiness.base == readiness.branch {
        return Some(format!(
            "A {} needs a base other than its own branch.",
            state.presentation().change_request_name()
        ));
    }
    if readiness.ahead == 0 && !commits_dirt(app, &item_id, &readiness) {
        return Some(format!(
            "{} has nothing {} doesn't.",
            readiness.branch, readiness.base
        ));
    }
    if title.trim().is_empty() {
        return Some(format!(
            "The {} needs a title.",
            state.presentation().change_request_name()
        ));
    }
    None
}

/// Whether opening commits the uncommitted files first: there are some,
/// and the reader hasn't unticked it.
fn commits_dirt(app: AppState, item_id: &str, readiness: &PullRequestReadiness) -> bool {
    readiness.dirty_files > 0
        && !app
            .pull_request_drafts
            .with(|drafts| drafts.get(item_id).is_some_and(|d| d.leave_uncommitted))
}

/// What the branch has to propose: its commits past the base, and the
/// files not committed yet.
fn standing(readiness: &PullRequestReadiness) -> String {
    let files = count_of(readiness.dirty_files as usize, "file", "files");
    match (readiness.ahead, readiness.dirty_files) {
        (0, 0) => String::new(),
        (0, _) => format!("{files} uncommitted, no commits past {}", readiness.base),
        (ahead, dirty) => {
            let commits = count_of(ahead as usize, "commit", "commits");
            let ahead = format!("{commits} ahead of {}", readiness.base);
            if dirty == 0 {
                ahead
            } else {
                format!("{ahead}, {files} uncommitted")
            }
        }
    }
}

/// Ask the backend for the branch's pull-request readiness whenever the
/// branch, its head, its dirt or the picked base changes.
pub(crate) fn watch_readiness(app: AppState, state: ReviewState, backend: &Rc<Backend>) {
    let asked = Memo::new(move |_| {
        let item = state.item.with(|i| {
            i.as_ref().filter(|i| is_branch(i)).map(|i| {
                let head = i
                    .checkout
                    .as_ref()
                    .map(|c| c.head_sha.clone())
                    .unwrap_or_default();
                (i.id.clone(), head)
            })
        })?;
        let base = app
            .pull_request_drafts
            .with(|drafts| drafts.get(&item.0).and_then(|d| d.base.clone()));
        Some((item.0, item.1, state.dirty.get(), base))
    });
    let ask_backend = backend.clone();
    Effect::new(move |_| {
        if let Some((item_id, _, _, base)) = asked.get() {
            ask_backend.pull_request_readiness(&item_id, base.as_deref());
        }
    });
}

/// The branch's item id when the pull-request surface is shown: a branch on a
/// remote forge with commits past its base or uncommitted files, or whose form
/// is already unfolded or submitting.
pub(crate) fn shown_item(app: AppState, state: ReviewState) -> Option<String> {
    let item_id = branch_id(state)?;
    let unfolded = app
        .pull_request_drafts
        .with(|drafts| drafts.get(&item_id).is_some_and(|d| d.unfolded));
    let has_commits = state.pull_readiness.with(|r| {
        r.as_ref()
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|r| (r.ahead > 0 || r.dirty_files > 0) && r.base != r.branch)
    });
    (unfolded || has_commits || state.pull_step.with(Option::is_some)).then_some(item_id)
}

/// What the branch has to propose, ready for display.
pub(crate) fn standing_text(state: ReviewState) -> String {
    ready(state).map(|r| standing(&r)).unwrap_or_default()
}

/// The button label while opening a pull request is under way.
pub(crate) fn step_label(step: OpenStep) -> &'static str {
    match step {
        OpenStep::Checking => "Checking…",
        OpenStep::Committing => "Committing…",
        OpenStep::Pushing => "Pushing…",
        OpenStep::Opening => "Opening…",
    }
}

/// The surface, on a branch that has something to propose. Nothing on
/// anything else.
pub fn surface(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // Asked again when the branch, its head, its dirt or the picked base
    // changes: the count, the warnings and the refusals all follow.
    watch_readiness(app, state, &backend);

    // Shown from the first readiness that finds commits past the base or
    // uncommitted files, and kept while the form is open, so a base
    // picked with nothing past it says so rather than taking the form
    // away.
    let shown = Memo::new(move |_| {
        let item_id = shown_item(app, state)?;
        let (unfolded, generation) = app.pull_request_drafts.with(|drafts| {
            drafts
                .get(&item_id)
                .map_or((false, 0), |d| (d.unfolded, d.generation))
        });
        Some((item_id, unfolded, generation))
    });

    dyn_container(
        move || shown.get(),
        move |shown| {
            let Some((item_id, unfolded, _)) = shown else {
                return Empty::new().into_any();
            };
            let content = if unfolded {
                form(app, state, backend.clone(), item_id).into_any()
            } else {
                folded(app, state, backend.clone(), item_id).into_any()
            };
            let container = Container::new(content)
                .debug_name("open-pull-request")
                .style(|s| {
                    s.width_full()
                        .margin_top(theme::CONVERSATION_ENTRY_PADDING)
                        .background(theme::canvas())
                        .border(1.0)
                        .border_color(theme::border())
                        .border_radius(theme::RADIUS_LG)
                });
            if unfolded {
                let id = container.id();
                let laid_out = Rc::new(std::cell::Cell::new(false));
                let effect_laid_out = laid_out.clone();
                Effect::new(move |_| {
                    if state.pull_reveal.get() && effect_laid_out.get() {
                        state.pull_reveal.set(false);
                        id.scroll_to(None);
                    }
                });
                container
                    .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
                        laid_out.set(true);
                        if state.pull_reveal.get_untracked() {
                            state.pull_reveal.set(false);
                            id.scroll_to(None);
                        }
                    })
                    .into_any()
            } else {
                container.into_any()
            }
        },
    )
    .style(|s| s.width_full())
}

fn heading(state: ReviewState) -> impl IntoView {
    Stack::horizontal((
        sidebar_glyph(SidebarIcon::PullRequest, theme::fg_muted)
            .style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32)),
        Label::derived(move || state.presentation().change_request_title().to_string()).style(
            |s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .selectable(false)
                    .flex_shrink(0.0_f32)
            },
        ),
    ))
    .style(|s| s.items_center().gap(8.0).flex_shrink(0.0_f32))
}

/// One line: what the branch has, and the way into the form.
fn folded(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    item_id: String,
) -> impl IntoView {
    Stack::horizontal((
        heading(state),
        Label::derived(move || standing_text(state))
            .debug_name("open-pull-request-ahead")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_subtle())
                    .selectable(false)
                    .text_ellipsis()
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
            }),
        action_button(
            move || format!("Open {}…", state.presentation().change_request_name()),
            "open-pull-request-unfold",
            false,
            || true,
            move || unfold(app, state, &backend, &item_id),
        ),
    ))
    .style(|s| {
        s.width_full()
            .items_center()
            .gap(8.0)
            .padding_horiz(16.0)
            .padding_vert(10.0)
    })
}

/// Open the form, filling it the first time from what the backend read.
pub(crate) fn unfold(app: AppState, state: ReviewState, backend: &Backend, item_id: &str) {
    let readiness = ready(state);
    update_draft(app, item_id, |draft| {
        if !draft.filled {
            if let Some(readiness) = &readiness {
                draft.title = readiness.title.clone();
                draft.body = readiness.body.clone();
                draft.generation += 1;
                draft.filled = true;
            }
        }
        draft.unfolded = true;
    });
    state.pull_error.set(None);
    backend.pull_request_bases(item_id);
}

/// Unfold the form and bring it into view on Conversation, switching from Code
/// first when needed. Used when opening from the bar's details.
pub(crate) fn open_and_reveal(app: AppState, state: ReviewState, backend: &Backend, item_id: &str) {
    unfold(app, state, backend, item_id);
    if state.tab.get_untracked() != crate::review::model::ItemTab::Conversation {
        state.conversation_scroll.set(0.0);
        state.show_tab(crate::review::model::ItemTab::Conversation);
    }
    state.pull_reveal.set(true);
}

fn fold(app: AppState, item_id: &str) {
    update_draft(app, item_id, |draft| draft.unfolded = false);
}

/// The base the form goes into: the one picked, else the branch's own.
fn base_of(app: AppState, state: ReviewState, item_id: &str) -> Option<String> {
    app.pull_request_drafts
        .with(|drafts| drafts.get(item_id).and_then(|d| d.base.clone()))
        .or_else(|| ready(state).map(|r| r.base))
}

fn form(app: AppState, state: ReviewState, backend: Rc<Backend>, item_id: String) -> impl IntoView {
    let start = draft_of(app, &item_id);
    let title = RwSignal::new(start.title.clone());
    {
        let item_id = item_id.clone();
        Effect::new(move |_| {
            let text = title.get();
            if draft_of(app, &item_id).title != text {
                update_draft(app, &item_id, |draft| {
                    draft.title = text;
                    draft.title_typed = true;
                });
            }
        });
    }
    let pending =
        Memo::new(move |_| state.pull_step.with(Option::is_some) || state.describing.get());
    let can_submit =
        Memo::new(move |_| !pending.get() && refusal(app, state, &title.get()).is_none());
    let submit: Rc<dyn Fn()> = {
        let (backend, item_id) = (backend.clone(), item_id.clone());
        Rc::new(move || {
            if pending.get_untracked() || refusal(app, state, &title.get_untracked()).is_some() {
                return;
            }
            let Some(base) = base_of(app, state, &item_id) else {
                return;
            };
            let commit = ready(state).is_some_and(|r| commits_dirt(app, &item_id, &r));
            let draft = draft_of(app, &item_id);
            state.pull_error.set(None);
            state.pull_step.set(Some(OpenStep::Checking));
            backend.create_pull_request(
                &item_id,
                &draft.title,
                &draft.body,
                &base,
                draft.draft && state.supports(perch_forge::ForgeCapabilities::DRAFT_TOGGLE),
                commit,
            );
        })
    };

    let title_input = TextInput::new(title)
        .placeholder("Title")
        .debug_name("open-pull-request-title")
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
                .set_disabled(pending.get())
        });

    let body = body_editor(app, state, backend.clone(), item_id.clone(), submit.clone());

    let header = Stack::horizontal((heading(state), writer(app, state, backend, item_id.clone())))
        .style(|s| {
            s.width_full()
                .items_center()
                .gap(12.0)
                .flex_wrap(FlexWrap::Wrap)
        });

    let cancel_id = item_id.clone();
    let controls = Stack::horizontal((
        base_chip(app, state, item_id.clone()),
        action_button(
            || "Cancel".to_string(),
            "open-pull-request-cancel",
            false,
            move || !pending.get(),
            move || fold(app, &cancel_id),
        )
        .style(|s| s.margin_left(LengthAuto::Auto).border(0.0)),
        action_button(
            move || match state.pull_step.get() {
                Some(step) => step_label(step).to_string(),
                None => format!("Open {}", state.presentation().change_request_name()),
            },
            "open-pull-request-submit",
            true,
            move || can_submit.get(),
            move || submit(),
        ),
    ))
    .style(|s| {
        s.width_full()
            .items_center()
            .gap(8.0)
            .border_top(1.0)
            .border_color(theme::border_muted())
            .padding_top(12.0)
    });

    let escape_id = item_id.clone();
    Stack::vertical((
        header,
        title_input,
        body,
        options(app, state, item_id.clone()),
        notes(app, state, title, item_id.clone()),
        offer(app, state, item_id),
        error_line(state),
        controls,
        resize_cursor_sheet(pull_body_grip(state)),
    ))
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        if key.code == Code::Escape && key.modifiers.is_empty() && !pending.get_untracked() {
            fold(app, &escape_id);
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(|s| s.flex_col().width_full().gap(10.0).padding(16.0))
}

/// The description: a composer's box going to GitHub, so `@` offers
/// people, and files as code spans.
fn body_editor(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    item_id: String,
    submit: Rc<dyn Fn()>,
) -> impl IntoView {
    use floem::views::editor::command::CommandExecuted;

    use crate::review::threads::cmd_enter;

    let editor = prose_editor(
        draft_of(app, &item_id).body,
        "Description",
        Some(state.next_token()),
    );
    let mentioner = crate::review::mention::attach(app, state, backend, editor.editor(), |path| {
        format!("`{path}` ")
    });
    let focus_mentioner = mentioner.clone();
    let blur_mentioner = mentioner.clone();
    let key_mentioner = mentioner.clone();
    let tabs = crate::review::markdown_toolbar::Tabs::new(editor.editor(), move || {
        state.pull_step.with(Option::is_some)
    });
    let key_tabs = tabs.clone();
    let editor = editor
        .pre_command(move |cmd| {
            if cmd_enter(&cmd) {
                submit();
                return CommandExecuted::Yes;
            }
            CommandExecuted::No
        })
        .update(move |update| {
            if let Some(editor) = update.editor {
                let text = editor.doc().text().to_string();
                app.pull_request_drafts.update(|drafts| {
                    let draft = drafts.entry(item_id.clone()).or_default();
                    draft.body = text;
                    draft.body_typed = true;
                });
            }
        })
        .on_event_cont(el::FocusGained, move |_, _| focus_mentioner.focus(true))
        .on_event_cont(el::FocusLost, move |_, _| blur_mentioner.focus(false))
        .on_event_with_config(
            el::KeyDown,
            floem::context::EventCallbackConfig {
                phases: floem::context::Phases::CAPTURE,
            },
            move |_, key: &KeyboardEvent| {
                if key_mentioner.key(key) || key_tabs.key(key, state) {
                    EventPropagation::Stop
                } else {
                    EventPropagation::Continue
                }
            },
        )
        .style(move |s| {
            s.size_full()
                .font_family(theme::FONT_STACK.to_string())
                .font_size(theme::TEXT_BODY)
                .set_disabled(state.pull_step.with(Option::is_some))
        })
        .debug_name("open-pull-request-body")
        .on_cleanup(move || mentioner.cleanup());
    tabs.view(
        state,
        resizable_editor_box(pull_body_grip(state), editor, true),
        theme::PULL_BODY_MAX_HEIGHT,
    )
}

/// The description's box, which opens about as tall as GitHub's and
/// drags taller, as a comment's does.
fn pull_body_grip(state: ReviewState) -> Grip {
    Grip {
        height: state.pull_body_height,
        resizing: state.pull_body_resizing,
        opens_at: theme::PULL_BODY_HEIGHT,
        grows_to: theme::PULL_BODY_GROWN_HEIGHT,
        shortest: theme::COMPOSER_MIN_HEIGHT,
        tallest: theme::PULL_BODY_MAX_HEIGHT,
    }
}

/// Select a writer for this draft, start generation, or stop an ongoing run.
fn writer(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    item_id: String,
) -> impl IntoView {
    let selected_id = item_id.clone();
    let selected = Memo::new(move |_| {
        let explicit = app.pull_request_drafts.with(|drafts| {
            drafts
                .get(&selected_id)
                .and_then(|draft| draft.writer.clone())
        });
        draft_writer::choice(app, state, explicit)
    });
    let choose_id = item_id.clone();
    let stop_backend = backend.clone();
    let stop_id = item_id.clone();
    draft_writer::Writer {
        app,
        debug: "open-pull-request-write",
        selected,
        writing: state.describing,
    }
    .view(
        move || state.pull_step.with(Option::is_none),
        move |choice| update_draft(app, &choose_id, |draft| draft.writer = Some(choice)),
        move |choice| {
            let Some(base) = base_of(app, state, &item_id) else {
                return;
            };
            state.describing.set(true);
            state.description_error.set(None);
            state.description_offer.set(None);
            backend.write_pull_request_description(&item_id, &base, choice);
        },
        move || stop_backend.stop_pull_request_description(&stop_id),
    )
    .style(|s| s.margin_left(LengthAuto::Auto))
}

/// An agent's answer waiting because the reader had typed: Replace takes
/// it, Keep leaves what they wrote.
fn offer(app: AppState, state: ReviewState, item_id: String) -> impl IntoView {
    let shown = move || state.description_offer.with(Option::is_some);
    Stack::horizontal((
        Label::derived(|| {
            "The title and description are written. Replace what you wrote?".to_string()
        })
        .style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg())
                .text_wrap()
                .min_width(0.0)
                .flex_grow(1.0_f32)
        }),
        action_button(
            || "Keep mine".to_string(),
            "open-pull-request-keep",
            false,
            || true,
            move || state.description_offer.set(None),
        ),
        action_button(
            || "Replace".to_string(),
            "open-pull-request-replace",
            false,
            || true,
            move || {
                if let Some((title, body)) = state.description_offer.get_untracked() {
                    state.description_offer.set(None);
                    take_description(app, &item_id, title, body);
                }
            },
        ),
    ))
    .debug_name("open-pull-request-offer")
    .style(move |s| {
        s.width_full()
            .items_center()
            .gap(8.0)
            .apply_if(!shown(), |s| s.hide())
    })
}

/// The branch name yields room to the actions. Hover for the full name.
fn base_chip(app: AppState, state: ReviewState, item_id: String) -> impl IntoView {
    let label_id = item_id.clone();
    let name = move || base_of(app, state, &label_id).unwrap_or_else(|| "Select branch".into());
    let menu = move || base_menu(app, state, item_id.clone());
    let branch = Label::derived(name.clone()).style(|s| {
        s.font_size(theme::TEXT_BADGE)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .min_width(0.0)
            .text_ellipsis()
            .selectable(false)
    });
    Stack::horizontal((
        sidebar_glyph(SidebarIcon::Branch, theme::fg_muted).style(|s| {
            s.size(13.0, 13.0)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
        Label::new("Base").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .selectable(false)
                .pointer_events_none()
                .flex_shrink(0.0_f32)
        }),
        cards::tip_on_overflow(branch, name),
        sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_muted).style(|s| {
            s.size(11.0, 11.0)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
    ))
    .dropdown(menu)
    .style(|s| {
        clickable(s)
            .items_center()
            .min_width(0.0)
            .gap(5.0)
            .height(30.0)
            .padding_horiz(9.0)
            .background(theme::canvas())
            .border(1.0)
            .border_color(theme::border())
            .border_radius(theme::RADIUS)
            .keyboard_navigable()
            .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
            .hover(|s| s.background(theme::canvas_hover()))
    })
    .debug_name("open-pull-request-base")
}

fn base_menu(app: AppState, state: ReviewState, item_id: String) -> Menu {
    let current = base_of(app, state, &item_id);
    let own = ready(state).and_then(|r| r.default_base);
    let mut menu = Menu::new();
    match state.pull_bases.get_untracked() {
        None => {
            menu = menu.item("Listing branches…", |item| item.enabled(false));
        }
        Some(Err(message)) => {
            menu = menu.item(message, |item| item.enabled(false));
        }
        Some(Ok(bases)) => {
            for base in bases {
                let checked = current.as_deref() == Some(base.as_str());
                let (item_id, picked) = (item_id.clone(), base.clone());
                let own = own.clone();
                menu = menu.item(base, move |item| {
                    item.checked(checked).action(move || {
                        let pick = base_pick(own.as_deref(), &picked);
                        update_draft(app, &item_id, |draft| draft.base = pick);
                    })
                });
            }
        }
    }
    menu
}

/// What picking `picked` stores as the draft's base. The branch's own
/// base is no pick at all, so the form follows it if the branch moves.
/// `own` is the branch's default, not the base the readiness was asked
/// against, which is the current pick once there is one.
fn base_pick(own: Option<&str>, picked: &str) -> Option<String> {
    (own != Some(picked)).then(|| picked.to_string())
}

fn uncommitted_files(count: u32) -> String {
    count_of(count as usize, "uncommitted file", "uncommitted files")
}

/// Only show the options that apply to this worktree and forge.
fn options(app: AppState, state: ReviewState, item_id: String) -> impl IntoView {
    let dirty = Memo::new(move |_| ready(state).map_or(0, |r| r.dirty_files));
    let supports_draft = move || state.supports(perch_forge::ForgeCapabilities::DRAFT_TOGGLE);
    let commit = option_box(
        app,
        item_id.clone(),
        move || format!("Commit {}", uncommitted_files(dirty.get())),
        |draft| !draft.leave_uncommitted,
        |draft| draft.leave_uncommitted = !draft.leave_uncommitted,
    )
    .debug_name("open-pull-request-commit")
    .style(move |s| s.apply_if(dirty.get() == 0, |s| s.hide()));
    let draft = option_box(
        app,
        item_id,
        || "Open as draft".to_string(),
        |draft| draft.draft,
        |draft| draft.draft = !draft.draft,
    )
    .debug_name("open-pull-request-draft")
    .style(move |s| s.apply_if(!supports_draft(), |s| s.hide()));
    Stack::horizontal((commit, draft)).style(move |s| {
        s.width_full()
            .items_center()
            .col_gap(20.0)
            .row_gap(4.0)
            .flex_wrap(FlexWrap::Wrap)
            .apply_if(dirty.get() == 0 && !supports_draft(), |s| s.hide())
    })
}

fn option_box(
    app: AppState,
    item_id: String,
    label: impl Fn() -> String + 'static,
    checked: fn(&PullRequestDraft) -> bool,
    toggle: fn(&mut PullRequestDraft),
) -> impl IntoView {
    let checked_id = item_id.clone();
    let toggle = move || update_draft(app, &item_id, toggle);
    let row = Stack::horizontal((
        checkbox(
            move || {
                if app
                    .pull_request_drafts
                    .with(|drafts| drafts.get(&checked_id).is_some_and(checked))
                {
                    Checked::Full
                } else {
                    Checked::Empty
                }
            },
            toggle.clone(),
        ),
        Label::derived(label).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg())
                .selectable(false)
        }),
    ));
    widgets::on_press(row, toggle).style(|s| {
        s.items_center()
            .gap(2.0)
            .margin_left(-5.0)
            .border_radius(theme::RADIUS)
    })
}

/// A warning that stops nothing, and the reason Open pull request is off.
fn notes(
    app: AppState,
    state: ReviewState,
    title: RwSignal<String>,
    item_id: String,
) -> impl IntoView {
    let dirty = Memo::new(move |_| {
        ready(state)
            .filter(|r| r.dirty_files > 0 && !commits_dirt(app, &item_id, r))
            .map(|r| {
                format!(
                    "{} won't be in the {}.",
                    uncommitted_files(r.dirty_files),
                    state.presentation().change_request_name()
                )
            })
    });
    let refused = Memo::new(move |_| {
        if state.pull_step.with(Option::is_some) {
            return None;
        }
        refusal(app, state, &title.get())
    });
    Stack::vertical((
        Label::derived(move || dirty.get().unwrap_or_default())
            .debug_name("open-pull-request-dirty")
            .style(move |s| {
                s.font_size(theme::TEXT_META)
                    .text_wrap()
                    .color(theme::alert_warning())
                    .apply_if(dirty.with(Option::is_none), |s| s.hide())
            }),
        Label::derived(move || refused.get().unwrap_or_default())
            .debug_name("open-pull-request-refusal")
            .style(move |s| {
                s.font_size(theme::TEXT_META)
                    .text_wrap()
                    .color(theme::fg_muted())
                    .apply_if(refused.with(Option::is_none), |s| s.hide())
            }),
    ))
    .style(move |s| {
        s.flex_col().width_full().gap(4.0).apply_if(
            dirty.with(Option::is_none) && refused.with(Option::is_none),
            |s| s.hide(),
        )
    })
}

fn error_line(state: ReviewState) -> impl IntoView {
    let error = Memo::new(move |_| {
        state
            .pull_error
            .get()
            .or_else(|| state.description_error.get())
    });
    dyn_container(
        move || error.get(),
        |message| widgets::error_line(message, "open-pull-request-error"),
    )
    .style(move |s| {
        s.width_full()
            .apply_if(error.with(Option::is_none), |s| s.hide())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Command;
    use floem::headless::{HeadlessHarness, TestRoot};
    use perch_core::ItemCheckout;
    use std::sync::Arc;

    fn named(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
        if id.debug_name().split_whitespace().any(|part| part == name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    fn find(id: floem::ViewId, text: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(text) {
            return Some(id);
        }
        id.children().into_iter().find_map(|c| find(c, text))
    }

    fn click(harness: &mut HeadlessHarness, name: &str) {
        let id = named(harness.root_id(), name).unwrap_or_else(|| panic!("no view {name}"));
        let center = id.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        harness.rebuild();
        harness.paint();
    }

    fn settle(harness: &mut HeadlessHarness) {
        harness.rebuild();
        harness.paint();
    }

    fn branch() -> Item {
        let mut item = Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-7".into();
        item.name = Some("Fix the fence".into());
        item.checkout = Some(ItemCheckout {
            branch: "feature".into(),
            base_ref: "main".into(),
            head_sha: "head-7".into(),
            path: "/tmp/perch-open-pull-test".into(),
            owned: false,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    fn readiness(ahead: u32) -> PullRequestReadiness {
        PullRequestReadiness {
            cross_repository: false,
            branch: "feature".into(),
            base: "main".into(),
            default_base: Some("main".into()),
            ahead,
            dirty_files: 0,
            head_branch: Some("feature".into()),
            title: "Add the gate".into(),
            body: "Because the fence had none.".into(),
        }
    }

    fn pull() -> perch_core::PullRequest {
        perch_core::PullRequest {
            number: 12,
            title: "Add the gate".into(),
            html_url: "https://github.com/acme/repo/pull/12".into(),
            author_account: None,
            author_login: "me".into(),
            author_avatar_url: String::new(),
            head_sha: "head-7".into(),
            head_ref: "feature".into(),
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
            head_repo: Some("acme/repo".parse().unwrap()),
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

    fn state_on(item: Item) -> ReviewState {
        let state = ReviewState::new();
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state
    }

    fn commands_of(commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<Command> {
        std::iter::from_fn(|| commands.try_recv().ok()).collect()
    }

    #[test]
    fn the_surface_asks_and_shows_only_on_a_branch_with_commits_past_its_base() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 600.0);
        settle(&mut harness);

        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::PullRequestReadiness { item_id, base: None } if item_id == "item-7"
        )));
        assert!(
            named(harness.root_id(), "open-pull-request").is_none(),
            "nothing read yet"
        );

        state.pull_readiness.set(Some(Ok(readiness(0))));
        settle(&mut harness);
        assert!(
            named(harness.root_id(), "open-pull-request").is_none(),
            "nothing to propose"
        );

        state.pull_readiness.set(Some(Ok(readiness(3))));
        settle(&mut harness);
        assert!(named(harness.root_id(), "open-pull-request").is_some());
        assert!(find(harness.root_id(), "3 commits ahead of main").is_some());

        // A branch that became a pull request has Merge there instead.
        let mut pulled = branch();
        pulled.subject = Some(perch_core::ItemSubject::PullRequest(pull()));
        state.item.set(Some(Arc::new(pulled)));
        settle(&mut harness);
        assert!(named(harness.root_id(), "open-pull-request").is_none());
    }

    #[test]
    fn uncommitted_files_alone_show_the_surface_and_are_committed_unless_unticked() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 700.0);
        state.pull_readiness.set(Some(Ok(PullRequestReadiness {
            dirty_files: 5,
            ..readiness(0)
        })));
        settle(&mut harness);
        assert!(find(
            harness.root_id(),
            "5 files uncommitted, no commits past main"
        )
        .is_some());

        click(&mut harness, "open-pull-request-unfold");
        assert!(find(harness.root_id(), "Commit 5 uncommitted files").is_some());
        assert_eq!(refusal(app, state, "Title"), None);
        commands_of(&mut commands);
        click(&mut harness, "open-pull-request-submit");
        let sent = commands_of(&mut commands);
        assert!(
            sent.iter()
                .any(|c| matches!(c, Command::CreatePullRequest { commit: true, .. })),
            "{sent:?}"
        );

        // Unticked, a branch with no commits has nothing to propose.
        state.pull_step.set(None);
        click(&mut harness, "open-pull-request-commit");
        assert!(draft_of(app, "item-7").leave_uncommitted);
        assert_eq!(
            refusal(app, state, "Title"),
            Some("feature has nothing main doesn't.".into())
        );
        assert!(find(harness.root_id(), "won't be in the pull request").is_some());
    }

    #[test]
    fn the_form_fills_once_and_opens_with_what_it_holds() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 700.0);
        state.pull_readiness.set(Some(Ok(readiness(1))));
        settle(&mut harness);

        click(&mut harness, "open-pull-request-unfold");
        assert!(commands_of(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::PullRequestBases { item_id } if item_id == "item-7")));
        let draft = draft_of(app, "item-7");
        assert_eq!(draft.title, "Add the gate");
        assert_eq!(draft.body, "Because the fence had none.");
        assert!(named(harness.root_id(), "open-pull-request-title").is_some());

        // Typed text isn't filled over: fold, change what the backend
        // reads, unfold.
        update_draft(app, "item-7", |d| d.title = "My title".into());
        click(&mut harness, "open-pull-request-cancel");
        assert!(named(harness.root_id(), "open-pull-request-title").is_none());
        let mut later = readiness(2);
        later.title = "Fix the fence".into();
        state.pull_readiness.set(Some(Ok(later)));
        settle(&mut harness);
        click(&mut harness, "open-pull-request-unfold");
        assert_eq!(draft_of(app, "item-7").title, "My title");

        let draft = named(harness.root_id(), "open-pull-request-draft").unwrap();
        draft.request_focus();
        harness.rebuild();
        harness.dispatch_event(crate::ui::tests::key(
            Code::Space,
            Key::Character(" ".into()),
            Modifiers::empty(),
        ));
        assert!(draft_of(app, "item-7").draft);
        state
            .pull_bases
            .set(Some(Ok(vec!["main".into(), "develop".into()])));
        click(&mut harness, "open-pull-request-base");
        click(&mut harness, "menu-row:develop");
        assert_eq!(draft_of(app, "item-7").base.as_deref(), Some("develop"));
        commands_of(&mut commands);
        state.pull_readiness.set(Some(Ok(PullRequestReadiness {
            base: "develop".into(),
            ..readiness(2)
        })));
        settle(&mut harness);
        click(&mut harness, "open-pull-request-submit");
        let sent = commands_of(&mut commands);
        assert!(
            sent.iter().any(|c| matches!(
                c,
                Command::CreatePullRequest { item_id, title, body, base, draft: true, commit: false }
                    if item_id == "item-7" && title == "My title"
                        && body == "Because the fence had none." && base == "develop"
            )),
            "{sent:?}"
        );
        assert_eq!(state.pull_step.get_untracked(), Some(OpenStep::Checking));
        assert!(find(harness.root_id(), "Checking…").is_some());

        // Neither half of the writer is available while submitting.
        click(&mut harness, "open-pull-request-write-model");
        assert!(!crate::ui::menu::is_open());
        click(&mut harness, "open-pull-request-write");
        assert!(!state.describing.get());

        // A second press while it runs sends nothing.
        click(&mut harness, "open-pull-request-submit");
        assert!(commands_of(&mut commands)
            .iter()
            .all(|c| !matches!(c, Command::CreatePullRequest { .. })));
    }

    #[test]
    fn a_running_work_run_a_switched_branch_and_an_empty_title_refuse() {
        let _root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        state.pull_readiness.set(Some(Ok(readiness(1))));
        assert_eq!(refusal(app, state, "Title"), None);
        assert_eq!(
            refusal(app, state, " "),
            Some("The pull request needs a title.".into())
        );

        let mut elsewhere = readiness(1);
        elsewhere.head_branch = Some("other".into());
        state.pull_readiness.set(Some(Ok(elsewhere)));
        assert_eq!(
            refusal(app, state, "Title"),
            Some("The worktree is on other, not feature.".into())
        );
        let mut detached = readiness(1);
        detached.head_branch = None;
        state.pull_readiness.set(Some(Ok(detached)));
        assert!(refusal(app, state, "Title").unwrap().contains("detached"));

        state.pull_readiness.set(Some(Ok(readiness(1))));
        let at: jiff::Timestamp = "2026-09-20T09:00:00Z".parse().unwrap();
        let run = crate::ui::agents::model::AgentRunSummary {
            id: "run".into(),
            item_id: Some("item-7".into()),
            thread_id: Some("t".into()),
            review_attempt_id: None,
            repository: "acme/repo".into(),
            worktree: "/tmp/perch-open-pull-test".into(),
            purpose: crate::ui::agents::model::AgentRunPurpose::Question,
            request: "work".into(),
            backend: "claude-code".into(),
            model: "model".into(),
            effort: "high".into(),
            mode: perch_core::RunMode::Work,
            status: crate::ui::agents::model::AgentRunStatus::Running,
            terminal_reason: None,
            queue_position: None,
            queued_at: at,
            started_at: Some(at),
            ended_at: None,
            latest_activity: None,
            steps: Arc::new(Vec::new()),
            response: String::new(),
            response_truncated: false,
            error: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            retry_of: None,
            source_available: true,
            last_event_sequence: 0,
        };
        app.agent_runs.set(Arc::new(vec![run]));
        assert_eq!(
            refusal(app, state, "Title"),
            Some("A Work run is running here. Wait for the run to finish.".into())
        );
    }

    #[test]
    fn opening_a_fork_requires_cross_repository_support() {
        let _root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch()).with_forges(app);
        let mut ready = readiness(1);
        ready.cross_repository = true;
        state.pull_readiness.set(Some(Ok(ready)));
        assert_eq!(refusal(app, state, "Title"), None);
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::empty(),
        ));
        assert_eq!(
            refusal(app, state, "Title").as_deref(),
            Some("This forge does not support cross-repository pull requests.")
        );
        state.pull_readiness.set(Some(Ok(readiness(1))));
        assert_eq!(refusal(app, state, "Title"), None);
    }

    #[test]
    fn uncommitted_files_left_out_warn_and_do_not_refuse() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let view = surface(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 700.0);
        state.pull_readiness.set(Some(Ok(PullRequestReadiness {
            dirty_files: 4,
            ..readiness(1)
        })));
        settle(&mut harness);
        assert!(find(
            harness.root_id(),
            "1 commit ahead of main, 4 files uncommitted"
        )
        .is_some());
        click(&mut harness, "open-pull-request-unfold");
        assert!(find(harness.root_id(), "won't be in the pull request").is_none());
        click(&mut harness, "open-pull-request-commit");
        assert!(find(
            harness.root_id(),
            "4 uncommitted files won't be in the pull request."
        )
        .is_some());
        assert_eq!(refusal(app, state, "Title"), None);
    }

    #[test]
    fn an_opened_pull_request_takes_the_draft_and_a_failure_keeps_it() {
        let _root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        update_draft(app, "item-7", |d| d.title = "Kept".into());
        state.pull_step.set(Some(OpenStep::Pushing));

        app.apply_with_review(
            crate::backend::Event::OpenPullRequestFailed {
                item_id: "item-7".into(),
                message: "Couldn't push".into(),
            },
            state,
        );
        assert_eq!(state.pull_step.get_untracked(), None);
        assert_eq!(
            state.pull_error.get_untracked().as_deref(),
            Some("Couldn't push")
        );
        assert_eq!(draft_of(app, "item-7").title, "Kept");

        app.apply_with_review(
            crate::backend::Event::PullRequestOpened {
                item_id: "item-7".into(),
                number: 12,
                notice: Some("#12 was already open on this branch.".into()),
            },
            state,
        );
        assert_eq!(state.pull_error.get_untracked(), None);
        assert_eq!(draft_of(app, "item-7"), PullRequestDraft::default());
        assert_eq!(
            app.notice().as_deref(),
            Some("#12 was already open on this branch.")
        );
    }

    fn written(title: &str, body: &str) -> crate::backend::Event {
        crate::backend::Event::PullRequestDescription {
            item_id: "item-7".into(),
            outcome: crate::backend::DescriptionOutcome::Written {
                title: title.into(),
                body: body.into(),
            },
        }
    }

    #[test]
    fn the_draft_writer_uses_the_local_model_and_effort_after_reopening() {
        use perch_agent::{Backend as Cli, Effort};
        let root = TestRoot::new();
        let app = AppState::new();
        app.agent
            .update(|agent| agent.codex.models = vec!["gpt-6.1-sol".into()]);
        let state = state_on(branch());
        let last = (Cli::ClaudeCode, "sonnet".to_owned(), Effort::Low);
        state.agent_last.set(Some(last.clone()));
        let (backend, mut commands) = Backend::recording();
        let mut ui = HeadlessHarness::new_with_size(
            root,
            surface(app, state, Rc::new(backend)),
            1100.,
            800.,
        );
        state.pull_readiness.set(Some(Ok(readiness(1))));
        settle(&mut ui);
        click(&mut ui, "open-pull-request-unfold");
        let writer = |ui: &HeadlessHarness| named(ui.root_id(), "open-pull-request-write").unwrap();
        assert!(find(writer(&ui), "Label: \"Sonnet\"").is_some());
        let open_menu = |ui: &mut HeadlessHarness| {
            let at = named(ui.root_id(), "open-pull-request-write-model")
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            ui.pointer_down(at.x, at.y);
            settle(ui);
            ui.pointer_up(1., 1.);
            settle(ui);
        };
        let choose = |ui: &mut HeadlessHarness, row: &str| {
            let at = find(ui.root_id(), &format!("menu-row:{row}"))
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            ui.click(at.x, at.y);
            settle(ui);
        };
        let arrow = named(ui.root_id(), "open-pull-request-write-model").unwrap();
        arrow.request_focus();
        ui.rebuild();
        ui.dispatch_event(crate::ui::tests::key(
            Code::ArrowDown,
            Key::Named(NamedKey::ArrowDown),
            Modifiers::empty(),
        ));
        settle(&mut ui);
        choose(&mut ui, "Codex");
        choose(&mut ui, "Sol 6.1");
        open_menu(&mut ui);
        choose(&mut ui, "Effort");
        choose(&mut ui, "High");
        assert!(!state.describing.get());
        assert!(commands_of(&mut commands)
            .iter()
            .all(|command| !matches!(command, Command::WritePullRequestDescription { .. })));
        assert_eq!(state.agent_last.get_untracked(), Some(last));
        assert!(draft_of(app, "other-item").writer.is_none());
        click(&mut ui, "open-pull-request-cancel");
        state.agent_last.set(None);
        click(&mut ui, "open-pull-request-unfold");
        assert!(find(writer(&ui), "Label: \"Sol 6.1\"").is_some());
        assert!(find(writer(&ui), "Label: \"High\"").is_some());
        writer(&ui).request_focus();
        ui.rebuild();
        ui.dispatch_event(crate::ui::tests::key(
            Code::Enter,
            Key::Named(NamedKey::Enter),
            Modifiers::empty(),
        ));
        settle(&mut ui);
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c, Command::WritePullRequestDescription {
                item_id, base, backend: Cli::Codex, model, effort: Effort::High,
            } if item_id == "item-7" && base == "main" && model == "gpt-6.1-sol"
        )));
        assert!(named(ui.root_id(), "open-pull-request-write-model").is_none());
        assert!(named(ui.root_id(), "open-pull-request-write").is_none());
        assert!(find(ui.root_id(), "Writing with Sol 6.1…").is_some());
        click(&mut ui, "open-pull-request-write-stop");
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c, Command::StopPullRequestDescription { item_id } if item_id == "item-7"
        )));
        app.apply_with_review(
            crate::backend::Event::PullRequestDescription {
                item_id: "item-7".into(),
                outcome: crate::backend::DescriptionOutcome::Stopped,
            },
            state,
        );
        settle(&mut ui);
        assert!(find(writer(&ui), "Label: \"High\"").is_some());
        assert!(named(ui.root_id(), "open-pull-request-write-stop").is_none());
    }

    #[test]
    fn an_agents_description_fills_an_untouched_form_and_asks_over_typed_text() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 900.0, 700.0);
        state.pull_readiness.set(Some(Ok(readiness(2))));
        settle(&mut harness);
        click(&mut harness, "open-pull-request-unfold");
        assert!(!typed(app, "item-7"), "Perch's own fill is not typing");
        let writer = named(harness.root_id(), "open-pull-request-write").unwrap();
        assert!(find(writer, "Write with").is_some());
        assert!(find(writer, "Label: \"Opus\"").is_some());

        commands_of(&mut commands);
        click(&mut harness, "open-pull-request-write");
        assert!(state.describing.get_untracked());
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::WritePullRequestDescription { item_id, base, .. }
                if item_id == "item-7" && base == "main"
        )));
        assert!(find(harness.root_id(), "Writing with Opus…").is_some());

        app.apply_with_review(written("Agent title", "Agent body"), state);
        settle(&mut harness);
        assert!(!state.describing.get_untracked());
        let draft = draft_of(app, "item-7");
        assert_eq!(
            (draft.title.as_str(), draft.body.as_str()),
            ("Agent title", "Agent body")
        );
        assert!(named(harness.root_id(), "open-pull-request-title").is_some());

        // Typed over: the next answer waits for the reader.
        update_draft(app, "item-7", |d| {
            d.body = "Mine".into();
            d.body_typed = true;
        });
        app.apply_with_review(written("Second", "Second body"), state);
        settle(&mut harness);
        assert_eq!(draft_of(app, "item-7").body, "Mine");
        assert_eq!(
            state.description_offer.get_untracked(),
            Some(("Second".into(), "Second body".into()))
        );
        click(&mut harness, "open-pull-request-replace");
        assert_eq!(draft_of(app, "item-7").body, "Second body");
        assert!(!typed(app, "item-7"));
        assert_eq!(state.description_offer.get_untracked(), None);

        // A failure says why and leaves the text.
        app.apply_with_review(
            crate::backend::Event::PullRequestDescription {
                item_id: "item-7".into(),
                outcome: crate::backend::DescriptionOutcome::Failed("No claude".into()),
            },
            state,
        );
        settle(&mut harness);
        assert_eq!(draft_of(app, "item-7").body, "Second body");
        assert!(find(harness.root_id(), "No claude").is_some());
    }

    #[test]
    fn the_form_fits_a_narrow_column() {
        for width in [480.0, 845.0] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_on(branch());
            let view = surface(app, state, Rc::new(Backend::detached()));
            let mut harness = HeadlessHarness::new_with_size(root, view, width, 700.0);
            state.pull_readiness.set(Some(Ok(PullRequestReadiness {
                dirty_files: 2,
                ..readiness(2)
            })));
            settle(&mut harness);
            click(&mut harness, "open-pull-request-unfold");
            let form = named(harness.root_id(), "open-pull-request").unwrap();
            let outer = harness.get_layout_rect(form);
            assert!(
                outer.x1 <= width + 0.5,
                "the form spills past {width}: {outer:?}"
            );
            let bounds = |name: &str| {
                let id = named(form, &format!("open-pull-request-{name}")).unwrap();
                let rect = id.get_visual_rect_no_clip();
                assert!(
                    rect.x0 >= outer.x0 && rect.x1 <= outer.x1 + 0.5,
                    "{name} spills past {width}: {rect:?}"
                );
                assert!(rect.width() > 20.0, "{name} squeezed at {width}: {rect:?}");
                rect
            };
            let title = bounds("title");
            assert_eq!(bounds("write").x1, bounds("write-model").x0);
            assert!(bounds("write").y1 <= title.y0);
            assert_eq!(bounds("draft").center().y, bounds("commit").center().y);
            let submit = bounds("submit");
            assert_eq!(bounds("base").center().y, submit.center().y);
            assert_eq!(bounds("cancel").center().y, submit.center().y);
            assert_eq!(submit.x1, title.x1);

            update_draft(app, "item-7", |d| {
                d.base = Some(format!("release/{}", "long-name".repeat(12)));
            });
            state.describing.set(true);
            settle(&mut harness);
            assert!(bounds("write-stop").y1 <= title.y0);
            assert!(bounds("base").x1 <= bounds("cancel").x0);
            assert_eq!(bounds("submit"), submit);

            let model = format!("custom/{}", "long-name".repeat(12));
            app.agent.update(|a| a.codex.models.push(model.clone()));
            state.agent_last.set(Some((
                perch_agent::Backend::Codex,
                model.clone(),
                perch_agent::Effort::High,
            )));
            state.describing.set(false);
            settle(&mut harness);
            let label = find(form, &model).unwrap().get_visual_rect_no_clip();
            assert!(label.x1 <= bounds("write").x1);
            assert_eq!(bounds("write").x1, bounds("write-model").x0);
        }
    }

    /// The description opens about as tall as GitHub's, and its grip
    /// drags it taller, as a comment's does, and keeps the height.
    #[test]
    fn the_description_opens_tall_and_drags_taller() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let view = surface(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 1200.0);
        state.pull_readiness.set(Some(Ok(readiness(2))));
        settle(&mut harness);
        click(&mut harness, "open-pull-request-unfold");

        let text_box = named(harness.root_id(), "open-pull-request-body")
            .and_then(|body| body.parent())
            .expect("the description's box");
        let height = move || text_box.get_size().expect("laid out").height;
        assert_eq!(height(), theme::PULL_BODY_HEIGHT);

        let grip = find(harness.root_id(), "composer resize handle").expect("the grip");
        let center = grip.get_visual_rect_no_clip().center();
        harness.pointer_down(center.x, center.y);
        harness.pointer_move(center.x, center.y + 150.0);
        assert!(state.pull_body_resizing.get());
        harness.pointer_up(center.x, center.y + 150.0);
        settle(&mut harness);
        assert!(!state.pull_body_resizing.get());
        assert_eq!(
            state.pull_body_height.get(),
            Some(theme::PULL_BODY_HEIGHT + 150.0)
        );
        assert_eq!(height(), theme::PULL_BODY_HEIGHT + 150.0);
        assert_eq!(
            state.composer_height.get(),
            None,
            "a comment's box is its own"
        );
    }

    #[test]
    fn picking_a_base_compares_against_the_branchs_default_not_the_current_pick() {
        // The readiness for a `develop` pick reports `develop` as its base,
        // but the branch's own base is still `main`.
        let picked = PullRequestReadiness {
            base: "develop".into(),
            ..readiness(2)
        };
        let own = picked.default_base.as_deref();
        assert_eq!(
            base_pick(own, "develop"),
            Some("develop".into()),
            "re-picking the checked base keeps it"
        );
        assert_eq!(base_pick(own, "main"), None, "the default is no pick");
        assert_eq!(
            base_pick(None, "main"),
            Some("main".into()),
            "an unknown default makes every base a pick"
        );
    }

    #[test]
    fn unrelated_agent_progress_does_not_repaint_unfolded_form() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on(branch());
        let (backend, _commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 700.0);
        state.pull_readiness.set(Some(Ok(readiness(2))));
        settle(&mut harness);
        click(&mut harness, "open-pull-request-unfold");
        harness.clear_paint_request();

        let run = perch_core::RunRecord {
            id: "other-run".into(),
            owner: perch_core::RunOwner::Discussion {
                item_id: "other-item".into(),
                thread_id: "t-other".into(),
                request_id: "r-other".into(),
            },
            backend: "claude-code".into(),
            model: "sonnet".into(),
            effort: "high".into(),
            original_request: "Explain".into(),
            status: perch_core::RunStatus::Running,
            queued_at: "2026-09-20T09:00:00Z".parse().unwrap(),
            started_at: Some("2026-09-20T09:00:01Z".parse().unwrap()),
            latest_activity: Some("Reading".into()),
            last_event_sequence: 1,
            ..perch_core::RunRecord::default()
        };
        app.update_agent_run(&run);
        harness.rebuild();
        assert!(!harness.paint_requested());
    }

    #[test]
    fn the_draft_writer_validates_and_clamps_stale_choices_against_live_agent_config() {
        use perch_agent::{Backend as Cli, Effort};
        let root = TestRoot::new();
        let app = AppState::new();
        app.agent.update(|agent| {
            agent.codex.models = vec!["gpt-6.1-sol".into()];
            agent.codex.efforts.insert(
                "gpt-6.1-sol".into(),
                ["low", "medium", "high"].map(String::from).to_vec(),
            );
        });
        let state = state_on(branch());
        state
            .agent_last
            .set(Some((Cli::ClaudeCode, "sonnet".into(), Effort::Low)));
        update_draft(app, "item-7", |draft| {
            draft.writer = Some((Cli::Codex, "gpt-6.1-sol".into(), Effort::High));
            draft.unfolded = true;
        });
        let (backend, mut commands) = Backend::recording();
        let mut ui = HeadlessHarness::new_with_size(
            root,
            surface(app, state, Rc::new(backend)),
            1100.,
            800.,
        );
        state.pull_readiness.set(Some(Ok(readiness(1))));
        settle(&mut ui);
        let writer = |ui: &HeadlessHarness| named(ui.root_id(), "open-pull-request-write").unwrap();
        assert!(find(writer(&ui), "Label: \"Sol 6.1\"").is_some());
        assert!(find(writer(&ui), "Label: \"High\"").is_some());

        // Narrowing efforts clamps the displayed and dispatched effort immediately.
        app.agent.update(|agent| {
            agent
                .codex
                .efforts
                .insert("gpt-6.1-sol".into(), vec!["low".into(), "medium".into()]);
        });
        settle(&mut ui);
        assert!(find(writer(&ui), "Label: \"Medium\"").is_some());
        click(&mut ui, "open-pull-request-write");
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::WritePullRequestDescription {
                backend: Cli::Codex,
                model,
                effort: Effort::Medium,
                ..
            } if model == "gpt-6.1-sol"
        )));
        state.describing.set(false);
        settle(&mut ui);

        // Removing the saved writer's model falls back to agent_last, then defaults.
        app.agent.update(|agent| agent.codex.models.clear());
        settle(&mut ui);
        assert!(find(writer(&ui), "Label: \"Sonnet\"").is_some());
        assert!(find(writer(&ui), "Label: \"Low\"").is_some());

        state
            .agent_last
            .set(Some((Cli::Codex, "missing-model".into(), Effort::Ultra)));
        settle(&mut ui);
        assert!(find(writer(&ui), "Label: \"Opus\"").is_some());
        click(&mut ui, "open-pull-request-write");
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::WritePullRequestDescription {
                backend: Cli::ClaudeCode,
                model,
                ..
            } if model == "opus"
        )));
    }
}

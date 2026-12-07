//! Closing a pull request as an issue, for a pull request that found a
//! real bug but isn't worth merging, and opening an issue from one
//! already closed without merging.
//!
//! Close as issue… beside Close pull request, or Convert to issue… in a
//! closed pull request's state menu, unfolds a form on Conversation,
//! over the description: the issue's title and body, and the comment the
//! pull request gets. An agent can write the issue from the pull request
//! into the form. What is typed is kept per item in `AppState` until
//! Perch quits or the issue opens. Nothing goes to GitHub until the
//! button, and then the backend opens the issue, comments and, for an
//! open pull request, closes it (`backend::close_as_issue`).

use std::rc::Rc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack, TextInput};
use floem::AnyView;

use crate::backend::Backend;
use crate::review::draft_writer;
use crate::review::model::{AgentChoice, ReviewState};
use crate::review::threads::{resizable_editor_box, resize_cursor_sheet, Grip};
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{self, action_button, editor_box, prose_editor};

/// What the comment says until the reader changes it. `{issue}` becomes
/// the new issue's number.
pub const DEFAULT_COMMENT: &str =
    "Thanks for finding this. I've opened {issue} for the bug, so I'm closing this pull request.";

/// Why a form that closes can't, once its pull request has closed without
/// merging, and where to go instead.
const CLOSED_REFUSAL: &str =
    "This change is closed. Convert to issue… in its state menu opens the issue without closing.";

/// What the comment says on a pull request already closed, until the
/// reader changes it.
pub const DEFAULT_CLOSED_COMMENT: &str =
    "Thanks for finding this. I've opened {issue} for the bug.";

/// The comment the form starts with, for a form that closes the pull
/// request or one that leaves it closed.
fn default_comment(closes: bool, forge: Option<perch_core::ForgeKind>) -> &'static str {
    if closes {
        forge
            .map(perch_core::ForgeKind::close_as_issue_default_comment)
            .unwrap_or(DEFAULT_COMMENT)
    } else {
        DEFAULT_CLOSED_COMMENT
    }
}

/// What the reader has put into one pull request's form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueDraft {
    pub title: String,
    pub body: String,
    pub comment: String,
    /// A model and effort explicitly picked for this item's issue draft.
    pub writer: Option<AgentChoice>,
    pub unfolded: bool,
    /// The form closes the pull request as the issue opens. It doesn't
    /// for one closed already, which it was unfolded on.
    pub closes: bool,
    /// Perch's fills have been put in, which happens once.
    pub filled: bool,
    /// The reader has typed in the title or the body since Perch last put
    /// text there.
    pub title_typed: bool,
    pub body_typed: bool,
    /// Rises when the text is replaced from outside the form, so the form
    /// is built again around the new text.
    pub generation: u64,
}

/// Whether the reader has typed into the item's title or body.
pub(crate) fn typed(app: AppState, item_id: &str) -> bool {
    app.issue_drafts.with_untracked(|drafts| {
        drafts
            .get(item_id)
            .is_some_and(|d| d.title_typed || d.body_typed)
    })
}

/// Put an agent's title and body into the item's form.
pub(crate) fn take_draft(app: AppState, item_id: &str, title: String, body: String) {
    update_draft(app, item_id, |draft| {
        draft.title = title;
        draft.body = body;
        draft.title_typed = false;
        draft.body_typed = false;
        draft.filled = true;
        draft.generation += 1;
    });
}

fn draft_of(app: AppState, item_id: &str) -> IssueDraft {
    app.issue_drafts
        .with_untracked(|drafts| drafts.get(item_id).cloned().unwrap_or_default())
}

fn update_draft(app: AppState, item_id: &str, change: impl FnOnce(&mut IssueDraft)) {
    app.issue_drafts.update(|drafts| {
        change(drafts.entry(item_id.to_string()).or_default());
    });
}

/// The open item's id and its pull request's number, when it is a pull
/// request.
fn pull_of(state: ReviewState) -> Option<(String, u64)> {
    let item_id = state.item.with(|i| i.as_ref().map(|i| i.id.clone()))?;
    let number = state.pull_request.with(|p| p.as_ref().map(|p| p.number))?;
    Some((item_id, number))
}

/// Open the form, filling it the first time from the pull request: its
/// title, a body that says where the bug was found, and the comment. An
/// open pull request's form closes it; a closed one's only opens the
/// issue. Unfolded the other way than it was, what was typed stays, but
/// a comment left as it started takes the other way's.
pub fn unfold(app: AppState, state: ReviewState, item_id: &str) {
    if !state.supports(perch_forge::ForgeCapabilities::ISSUES) {
        return;
    }
    let pull = state.pull_request.with_untracked(|p| {
        p.as_ref()
            .map(|p| (p.title.clone(), p.number, p.is_open() && !p.merged))
    });
    let Some((title, number, closes)) = pull else {
        return;
    };
    update_draft(app, item_id, |draft| {
        if !draft.filled {
            draft.title = title;
            draft.body = crate::backend::with_found_in("", number, state.forge_kind());
            draft.comment = default_comment(closes, state.forge_kind()).to_string();
            draft.closes = closes;
            draft.filled = true;
            draft.generation += 1;
        } else if draft.closes != closes {
            if draft.comment == default_comment(draft.closes, state.forge_kind()) {
                draft.comment = default_comment(closes, state.forge_kind()).to_string();
            }
            draft.closes = closes;
            draft.generation += 1;
        }
        draft.unfolded = true;
    });
    state.issue_error.set(None);
}

fn fold(app: AppState, item_id: &str) {
    update_draft(app, item_id, |draft| draft.unfolded = false);
}

/// Why the issue can't be opened now, in the words the form uses. `None`
/// when it can. A form that `closes` the pull request needs it open; one
/// closed since without merging is pointed at Convert to issue….
pub(crate) fn refusal(state: ReviewState, closes: bool, title: &str) -> Option<String> {
    if !state.supports(perch_forge::ForgeCapabilities::ISSUES) {
        return Some("Issues are unavailable on this forge.".into());
    }
    if state.offline.get() {
        return Some(format!(
            "{} is unavailable while Perch is offline.",
            state.forge_name()
        ));
    }
    let (open, merged) = state.pull_request.with(|p| {
        p.as_ref()
            .map_or((false, false), |p| (p.is_open() && !p.merged, p.merged))
    });
    if closes && !open {
        return Some(if merged {
            format!(
                "This {} is no longer open.",
                state.presentation().change_request_name()
            )
        } else {
            CLOSED_REFUSAL.into()
        });
    }
    if title.trim().is_empty() {
        return Some("The issue needs a title.".into());
    }
    None
}

/// The form, while it is unfolded on a pull request. Nothing otherwise.
pub fn surface(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let shown = Memo::new(move |_| {
        let (item_id, number) = pull_of(state)?;
        let (unfolded, generation) = app.issue_drafts.with(|drafts| {
            drafts
                .get(&item_id)
                .map_or((false, 0), |d| (d.unfolded, d.generation))
        });
        (unfolded || state.issue_closing.get()).then_some((item_id, number, generation))
    });
    dyn_container(
        move || shown.get(),
        move |shown| {
            let Some((item_id, number, _)) = shown else {
                return Empty::new().into_any();
            };
            Container::new(form(app, state, backend.clone(), item_id, number))
                .debug_name("close-as-issue")
                .style(|s| {
                    s.width_full()
                        .margin_top(theme::CONVERSATION_ENTRY_PADDING)
                        .background(theme::canvas())
                        .border(1.0)
                        .border_color(theme::border())
                        .border_radius(theme::RADIUS_LG)
                })
                .into_any()
        },
    )
    .style(|s| s.width_full())
}

fn form(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    item_id: String,
    number: u64,
) -> impl IntoView {
    let start = draft_of(app, &item_id);
    let closes = start.closes;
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
    let pending = move || state.issue_closing.get() || state.issue_drafting.get();
    let submit: Rc<dyn Fn()> = {
        let (backend, item_id) = (backend.clone(), item_id.clone());
        Rc::new(move || {
            if floem::reactive::Effect::untrack(|| {
                pending() || refusal(state, closes, &title.get_untracked()).is_some()
            }) {
                return;
            }
            let draft = draft_of(app, &item_id);
            state.issue_error.set(None);
            state.issue_closing.set(true);
            backend.close_as_issue(
                &item_id,
                &draft.title,
                &draft.body,
                &draft.comment,
                draft.closes,
            );
        })
    };

    let title_input = TextInput::new(title)
        .placeholder("Title")
        .debug_name("close-as-issue-title")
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

    let body_id = item_id.clone();
    let body = markdown_box(
        app,
        state,
        backend.clone(),
        start.body,
        "Describe the bug",
        "close-as-issue-body",
        submit.clone(),
        move |text| {
            update_draft(app, &body_id, |draft| {
                draft.body = text;
                draft.body_typed = true;
            })
        },
        move |editor| resizable_editor_box(body_grip(state), editor, true),
        theme::PULL_BODY_MAX_HEIGHT,
    );

    let comment_id = item_id.clone();
    let comment = markdown_box(
        app,
        state,
        backend.clone(),
        start.comment,
        "No comment",
        "close-as-issue-comment",
        submit.clone(),
        move |text| update_draft(app, &comment_id, |draft| draft.comment = text),
        |editor| {
            editor_box(
                editor,
                || (theme::COMPOSER_MIN_HEIGHT, theme::COMPOSER_GROWN_HEIGHT),
                true,
            )
        },
        theme::COMPOSER_MAX_HEIGHT,
    );

    let controls = {
        let (item_id, submit) = (item_id.clone(), submit.clone());
        let cancel_id = item_id.clone();
        Stack::horizontal((
            writer(app, state, backend.clone(), item_id.clone()),
            Empty::new().style(|s| s.flex_grow(1.0_f32)),
            action_button(
                || "Cancel".to_string(),
                "close-as-issue-cancel",
                false,
                move || !pending(),
                move || fold(app, &cancel_id),
            ),
            action_button(
                move || match (state.issue_closing.get(), closes) {
                    (true, true) => state.presentation().closing_change_label().to_owned(),
                    (true, false) => "Opening…".to_string(),
                    (false, true) => "Open issue and close".to_string(),
                    (false, false) => "Open issue".to_string(),
                },
                "close-as-issue-submit",
                true,
                move || !pending() && refusal(state, closes, &title.get()).is_none(),
                move || submit(),
            ),
        ))
        .style(|s| {
            s.width_full()
                .items_center()
                .gap(8.0)
                .flex_wrap(floem::taffy::FlexWrap::Wrap)
        })
    };

    let escape_id = item_id.clone();
    let reference = perch_core::ItemKind::PullRequest.reference(state.forge_kind(), number);
    Stack::vertical((
        heading(if closes {
            format!("Close {reference} as an issue")
        } else {
            format!("Open an issue from {reference}")
        }),
        title_input,
        body,
        heading(format!("Comment on {reference}")),
        comment,
        note(move || {
            if closes {
                "{issue} becomes the new issue's number. With no comment, the change just closes."
            } else {
                "{issue} becomes the new issue's number. With no comment, only the issue opens."
            }
            .to_string()
        }),
        refused(state, closes, title),
        offer(app, state, item_id.clone()),
        error_line(state),
        controls,
        resize_cursor_sheet(body_grip(state)),
    ))
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        if key.code == Code::Escape && key.modifiers.is_empty() && !pending() {
            fold(app, &escape_id);
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(|s| s.flex_col().width_full().gap(10.0).padding(16.0))
}

fn heading(text: String) -> impl IntoView {
    Label::derived(move || text.clone()).style(|s| {
        s.font_size(theme::TEXT_META)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg())
            .selectable(false)
    })
}

fn note(text: impl Fn() -> String + 'static) -> impl IntoView {
    Label::derived(text).style(|s| {
        s.font_size(theme::TEXT_META)
            .color(theme::fg_subtle())
            .text_wrap()
            .min_width(0.0)
    })
}

/// Why the button is off, while it is.
fn refused(state: ReviewState, closes: bool, title: RwSignal<String>) -> impl IntoView {
    let reason = move || {
        if state.issue_closing.get() {
            return None;
        }
        refusal(state, closes, &title.get())
    };
    Label::derived(move || reason().unwrap_or_default())
        .debug_name("close-as-issue-refusal")
        .style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_subtle())
                .apply_if(reason().is_none(), |s| s.hide())
        })
}

/// A box of Markdown going to GitHub, so `@` offers people, and files as
/// code spans, under Write, Preview and the text styles. `boxed` puts the
/// editor in its box, which Preview takes the place of, up to `tallest`.
/// `Cmd-Enter` submits the form.
#[allow(clippy::too_many_arguments)]
fn markdown_box<B: IntoView + 'static>(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    text: String,
    placeholder: &str,
    debug: &'static str,
    submit: Rc<dyn Fn()>,
    on_text: impl Fn(String) + 'static,
    boxed: impl FnOnce(AnyView) -> B,
    tallest: f64,
) -> impl IntoView {
    use floem::views::editor::command::CommandExecuted;

    use crate::review::threads::cmd_enter;

    let editor = prose_editor(text, placeholder, Some(state.next_token()));
    let mentioner = crate::review::mention::attach(app, state, backend, editor.editor(), |path| {
        format!("`{path}` ")
    });
    let focus_mentioner = mentioner.clone();
    let blur_mentioner = mentioner.clone();
    let key_mentioner = mentioner.clone();
    let tabs = crate::review::markdown_toolbar::Tabs::new(editor.editor(), move || {
        state.issue_closing.get()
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
                on_text(editor.doc().text().to_string());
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
                .set_disabled(state.issue_closing.get())
        })
        .debug_name(debug)
        .on_cleanup(move || mentioner.cleanup());
    tabs.view(state, boxed(editor.into_any()), tallest)
}

/// The body's box, which opens as tall as a pull request description's
/// and drags taller.
fn body_grip(state: ReviewState) -> Grip {
    Grip {
        height: state.issue_body_height,
        resizing: state.issue_body_resizing,
        opens_at: theme::PULL_BODY_HEIGHT,
        grows_to: theme::PULL_BODY_GROWN_HEIGHT,
        shortest: theme::COMPOSER_MIN_HEIGHT,
        tallest: theme::PULL_BODY_MAX_HEIGHT,
    }
}

/// The item's writing model and the running draft's Stop control.
fn writer(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    item_id: String,
) -> impl IntoView {
    let read_id = item_id.clone();
    let selected = Memo::new(move |_| {
        let writer = app
            .issue_drafts
            .with(|drafts| drafts.get(&read_id).and_then(|d| d.writer.clone()));
        draft_writer::choice(app, state, writer)
    });
    let choose_id = item_id.clone();
    let enabled = move || !state.issue_drafting.get() && !state.issue_closing.get();
    let stop_backend = backend.clone();
    let stop_id = item_id.clone();
    Stack::horizontal((
        draft_writer::picker(
            app,
            "close-as-issue-write-model",
            selected,
            move |choice| update_draft(app, &choose_id, |d| d.writer = Some(choice)),
            enabled,
        ),
        action_button(
            move || {
                if state.issue_drafting.get() {
                    return "Writing…".to_string();
                }
                format!("Write with {}", selected.get().0.label())
            },
            "close-as-issue-write",
            false,
            enabled,
            move || {
                state.issue_drafting.set(true);
                state.issue_draft_error.set(None);
                state.issue_draft_offer.set(None);
                backend.write_issue_draft(&item_id, selected.get_untracked());
            },
        ),
        action_button(
            || "Stop".to_string(),
            "close-as-issue-write-stop",
            false,
            || true,
            move || stop_backend.stop_issue_draft(&stop_id),
        )
        .style(move |s| s.apply_if(!state.issue_drafting.get(), |s| s.hide())),
    ))
    .style(|s| s.items_center().gap(6.0))
}

/// An agent's issue waiting because the reader had typed: Replace takes
/// it, Keep leaves what they wrote.
fn offer(app: AppState, state: ReviewState, item_id: String) -> impl IntoView {
    let shown = move || state.issue_draft_offer.with(Option::is_some);
    Stack::horizontal((
        Label::derived(|| "The issue is written. Replace what you wrote?".to_string()).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg())
                .min_width(0.0)
                .flex_grow(1.0_f32)
        }),
        action_button(
            || "Keep mine".to_string(),
            "close-as-issue-keep",
            false,
            || true,
            move || state.issue_draft_offer.set(None),
        ),
        action_button(
            || "Replace".to_string(),
            "close-as-issue-replace",
            false,
            || true,
            move || {
                if let Some((title, body)) = state.issue_draft_offer.get_untracked() {
                    state.issue_draft_offer.set(None);
                    take_draft(app, &item_id, title, body);
                }
            },
        ),
    ))
    .debug_name("close-as-issue-offer")
    .style(move |s| {
        s.width_full()
            .items_center()
            .gap(8.0)
            .apply_if(!shown(), |s| s.hide())
    })
}

fn error_line(state: ReviewState) -> impl IntoView {
    dyn_container(
        move || {
            state
                .issue_error
                .get()
                .or_else(|| state.issue_draft_error.get())
        },
        |message| widgets::error_line(message, "close-as-issue-error"),
    )
    .style(|s| s.width_full())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Command, DescriptionOutcome, Event};
    use floem::headless::{HeadlessHarness, TestRoot};
    use perch_core::{Item, ItemSubject, PullRequest};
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
        settle(harness);
    }

    fn settle(harness: &mut HeadlessHarness) {
        harness.rebuild();
        harness.paint();
    }

    fn pull() -> PullRequest {
        PullRequest {
            number: 12,
            title: "Fix the crash on empty manifests".into(),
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

    fn state_on_pull() -> ReviewState {
        let mut item = Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-7".into();
        item.subject = Some(ItemSubject::PullRequest(pull()));
        let state = ReviewState::new();
        state.item.set(Some(Arc::new(item)));
        state.pull_request.set(Some(Arc::new(pull())));
        state.ready.set(true);
        state
    }

    fn commands_of(commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<Command> {
        std::iter::from_fn(|| commands.try_recv().ok()).collect()
    }

    #[test]
    fn the_form_shows_once_unfolded_and_fills_from_the_pull_request_once() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let view = surface(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 900.0);
        settle(&mut harness);
        assert!(named(harness.root_id(), "close-as-issue").is_none());

        unfold(app, state, "item-7");
        settle(&mut harness);
        assert!(named(harness.root_id(), "close-as-issue").is_some());
        assert!(find(harness.root_id(), "Close #12 as an issue").is_some());
        assert!(find(harness.root_id(), "Comment on #12").is_some());
        let draft = draft_of(app, "item-7");
        assert_eq!(draft.title, "Fix the crash on empty manifests");
        assert_eq!(draft.body, "Found in #12.");
        assert_eq!(draft.comment, DEFAULT_COMMENT);
        assert!(!typed(app, "item-7"), "Perch's own fill is not typing");

        // Folded and unfolded again, what was there stays.
        update_draft(app, "item-7", |d| d.comment = "Closing.".into());
        click(&mut harness, "close-as-issue-cancel");
        assert!(named(harness.root_id(), "close-as-issue").is_none());
        unfold(app, state, "item-7");
        settle(&mut harness);
        assert_eq!(draft_of(app, "item-7").comment, "Closing.");
    }

    /// The form's boxes take typing: `a` typed there is an `a`, not the
    /// window's key that opens a composer and takes the keyboard.
    #[test]
    fn the_boxes_keep_the_keys_the_window_would_take() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        state.set_phase(crate::review::model::Phase::Ready);
        unfold(app, state, "item-7");
        let view = crate::ui::app_view(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        settle(&mut harness);

        let form = named(harness.root_id(), "close-as-issue").expect("no form");
        let title = named(form, "close-as-issue-title").expect("no title box");
        title.scroll_to(None);
        settle(&mut harness);
        let rect = title.get_visual_rect_no_clip();
        harness.click(rect.x1 - 4.0, rect.center().y);
        settle(&mut harness);
        let body = find(form, "Editor View").expect("no body box");
        for text_box in [title, body] {
            if text_box == body {
                body.request_focus();
                settle(&mut harness);
            }
            assert!(
                harness.is_focused(text_box),
                "{} is not focused",
                text_box.debug_name()
            );
            for (ch, code) in [
                ("b", Code::KeyB),
                ("a", Code::KeyA),
                ("c", Code::KeyC),
                ("k", Code::KeyK),
            ] {
                harness.dispatch_event(floem::event::Event::Key(KeyboardEvent {
                    state: KeyState::Down,
                    key: Key::Character(ch.into()),
                    code,
                    location: Default::default(),
                    modifiers: Modifiers::empty(),
                    repeat: false,
                    is_composing: false,
                }));
                settle(&mut harness);
            }
            assert!(
                state.composer.with(Option::is_none),
                "`a` opened a composer"
            );
            assert!(
                harness.is_focused(text_box),
                "{} lost the keyboard",
                text_box.debug_name()
            );
        }
        assert_eq!(
            draft_of(app, "item-7").title,
            "Fix the crash on empty manifestsback"
        );
        assert!(draft_of(app, "item-7").body.contains("back"));
    }

    #[test]
    fn the_button_sends_the_form_and_the_answer_settles_it() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 900.0);
        unfold(app, state, "item-7");
        update_draft(app, "item-7", |d| {
            d.title = "Empty manifests crash the loader".into();
            d.body = "It panics.\n\nFound in #12.".into();
        });
        settle(&mut harness);
        commands_of(&mut commands);

        click(&mut harness, "close-as-issue-submit");
        let sent = commands_of(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [Command::CloseAsIssue { item_id, title, body, comment, close: true }]
                    if item_id == "item-7"
                        && title == "Empty manifests crash the loader"
                        && body == "It panics.\n\nFound in #12."
                        && comment == DEFAULT_COMMENT
            ),
            "{sent:?}"
        );
        assert!(state.issue_closing.get_untracked());
        assert!(find(harness.root_id(), "Closing…").is_some());
        click(&mut harness, "close-as-issue-submit");
        assert!(commands_of(&mut commands).is_empty(), "nothing goes twice");

        // A refusal keeps the text and says why.
        app.apply_with_review(
            Event::ClosedAsIssue {
                item_id: "item-7".into(),
                result: Err("GitHub could not open the issue: gone".into()),
            },
            state,
        );
        settle(&mut harness);
        assert!(!state.issue_closing.get_untracked());
        assert!(find(harness.root_id(), "GitHub could not open the issue").is_some());
        assert_eq!(
            draft_of(app, "item-7").title,
            "Empty manifests crash the loader"
        );

        // Once the issue is open the text is spent and the form goes.
        app.apply_with_review(
            Event::ClosedAsIssue {
                item_id: "item-7".into(),
                result: Ok(58),
            },
            state,
        );
        settle(&mut harness);
        assert_eq!(state.issue_error.get_untracked(), None);
        assert_eq!(draft_of(app, "item-7"), IssueDraft::default());
        assert!(named(harness.root_id(), "close-as-issue").is_none());
    }

    #[test]
    fn an_empty_title_a_closed_pull_request_and_offline_refuse() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 900.0);
        unfold(app, state, "item-7");
        update_draft(app, "item-7", |d| d.title = "  ".into());
        settle(&mut harness);
        commands_of(&mut commands);

        assert_eq!(
            refusal(state, true, "  ").as_deref(),
            Some("The issue needs a title.")
        );
        assert!(find(harness.root_id(), "The issue needs a title.").is_some());
        click(&mut harness, "close-as-issue-submit");
        assert!(commands_of(&mut commands).is_empty());

        state.offline.set(true);
        assert!(refusal(state, true, "Bug").unwrap().contains("offline"));
        assert!(refusal(state, false, "Bug").unwrap().contains("offline"));
        state.offline.set(false);
        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        assert_eq!(refusal(state, true, "Bug").as_deref(), Some(CLOSED_REFUSAL));
        assert_eq!(
            refusal(state, false, "Bug"),
            None,
            "a form that leaves it closed"
        );
        let mut merged = pull();
        merged.state = "closed".into();
        merged.merged = true;
        state.pull_request.set(Some(Arc::new(merged)));
        assert_eq!(
            refusal(state, true, "Bug").as_deref(),
            Some("This pull request is no longer open.")
        );
    }

    fn close_pull(state: ReviewState) {
        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
    }

    /// On a closed pull request the form opens the issue and comments,
    /// and says it closes nothing.
    #[test]
    fn a_closed_pull_requests_form_opens_the_issue_without_closing() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        close_pull(state);
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 900.0);
        unfold(app, state, "item-7");
        settle(&mut harness);
        assert!(find(harness.root_id(), "Open an issue from #12").is_some());
        assert!(find(harness.root_id(), "Close #12 as an issue").is_none());
        assert!(find(harness.root_id(), "only the issue opens").is_some());
        let draft = draft_of(app, "item-7");
        assert!(!draft.closes);
        assert_eq!(draft.title, "Fix the crash on empty manifests");
        assert_eq!(draft.body, "Found in #12.");
        assert_eq!(draft.comment, DEFAULT_CLOSED_COMMENT);
        assert!(find(harness.root_id(), "no longer open").is_none());
        commands_of(&mut commands);

        click(&mut harness, "close-as-issue-submit");
        let sent = commands_of(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [Command::CloseAsIssue { item_id, comment, close: false, .. }]
                    if item_id == "item-7" && comment == DEFAULT_CLOSED_COMMENT
            ),
            "{sent:?}"
        );
        assert!(find(harness.root_id(), "Opening…").is_some());
    }

    /// A form unfolded to close, on a pull request closed since, unfolds
    /// again to open the issue alone, keeping the typing and swapping a
    /// comment left as it started.
    #[test]
    fn unfolding_the_other_way_keeps_the_typing_and_swaps_an_untouched_comment() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let view = surface(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 760.0, 900.0);
        unfold(app, state, "item-7");
        update_draft(app, "item-7", |d| d.title = "Typed".into());
        settle(&mut harness);
        assert!(draft_of(app, "item-7").closes);

        close_pull(state);
        settle(&mut harness);
        assert!(find(harness.root_id(), "Convert to issue… in its state menu").is_some());
        unfold(app, state, "item-7");
        settle(&mut harness);
        let draft = draft_of(app, "item-7");
        assert!(!draft.closes);
        assert_eq!(draft.title, "Typed");
        assert_eq!(draft.comment, DEFAULT_CLOSED_COMMENT);
        assert!(find(harness.root_id(), "Open an issue from #12").is_some());
        assert!(find(harness.root_id(), "This pull request is closed.").is_none());

        // A comment the reader wrote stays as they wrote it.
        update_draft(app, "item-7", |d| d.comment = "Mine.".into());
        state.pull_request.set(Some(Arc::new(pull())));
        unfold(app, state, "item-7");
        let draft = draft_of(app, "item-7");
        assert!(draft.closes);
        assert_eq!(draft.comment, "Mine.");
    }

    fn written(title: &str, body: &str) -> Event {
        Event::IssueDraft {
            item_id: "item-7".into(),
            outcome: DescriptionOutcome::Written {
                title: title.into(),
                body: body.into(),
            },
        }
    }

    #[test]
    fn the_issue_writer_uses_its_own_model_and_effort_after_reopening() {
        use perch_agent::{Backend as Cli, Effort};

        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let config = perch_core::AgentConfig {
            codex: perch_core::CodexConfig {
                models: vec!["gpt-6.1-sol".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        app.agent.set(config.clone());
        let last = (Cli::ClaudeCode, "sonnet".to_string(), Effort::Medium);
        state.agent_last.set(Some(last.clone()));
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 900.0, 900.0);
        unfold(app, state, "item-7");
        settle(&mut harness);
        let open_picker = |harness: &mut HeadlessHarness| {
            let button = named(harness.root_id(), "close-as-issue-write-model").unwrap();
            let at = button.get_visual_rect_no_clip().center();
            harness.pointer_down(at.x, at.y);
            settle(harness);
            harness.pointer_up(1.0, 1.0);
            settle(harness);
        };
        let row = |harness: &mut HeadlessHarness, text: &str| {
            let id = find(harness.root_id(), text).unwrap_or_else(|| panic!("no menu row {text}"));
            let at = id.get_visual_rect_no_clip().center();
            harness.click(at.x, at.y);
            settle(harness);
        };
        open_picker(&mut harness);
        row(&mut harness, "menu-row:Codex");
        row(&mut harness, "menu-row:Sol 6.1");
        open_picker(&mut harness);
        row(&mut harness, "menu-row:Effort");
        row(&mut harness, "menu-row:High");

        click(&mut harness, "close-as-issue-cancel");
        unfold(app, state, "item-7");
        settle(&mut harness);
        assert!(find(harness.root_id(), "Write with Codex").is_some());
        click(&mut harness, "close-as-issue-write");
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::WriteIssueDraft { item_id, backend: Cli::Codex, model, effort: Effort::High }
                if item_id == "item-7" && model == "gpt-6.1-sol"
        )));
        app.apply_with_review(written("Issue", "Details"), state);
        let mut next = state.item.get_untracked().unwrap().as_ref().clone();
        next.id = "item-8".into();
        state.item.set(Some(Arc::new(next)));
        unfold(app, state, "item-8");
        settle(&mut harness);
        assert!(find(harness.root_id(), "Write with Claude").is_some());
        click(&mut harness, "close-as-issue-write");
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::WriteIssueDraft { item_id, backend: Cli::ClaudeCode, model, effort: Effort::Medium }
                if item_id == "item-8" && model == "sonnet"
        )));
        assert_eq!(state.agent_last.get_untracked(), Some(last));
        assert_eq!(app.agent.get_untracked(), config);
    }

    #[test]
    fn an_agents_issue_fills_an_untouched_form_and_asks_over_typed_text() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let (backend, mut commands) = Backend::recording();
        let view = surface(app, state, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 900.0, 900.0);
        unfold(app, state, "item-7");
        settle(&mut harness);
        assert!(find(harness.root_id(), "Write with Claude").is_some());

        commands_of(&mut commands);
        click(&mut harness, "close-as-issue-write");
        assert!(state.issue_drafting.get_untracked());
        assert!(commands_of(&mut commands).iter().any(|c| matches!(
            c,
            Command::WriteIssueDraft { item_id, .. } if item_id == "item-7"
        )));
        assert!(find(harness.root_id(), "Writing…").is_some());
        click(&mut harness, "close-as-issue-submit");
        assert!(
            commands_of(&mut commands).is_empty(),
            "no closing while it writes"
        );

        app.apply_with_review(written("Agent title", "Agent body"), state);
        settle(&mut harness);
        assert!(!state.issue_drafting.get_untracked());
        let draft = draft_of(app, "item-7");
        assert_eq!(
            (draft.title.as_str(), draft.body.as_str()),
            ("Agent title", "Agent body")
        );
        assert_eq!(
            draft.comment, DEFAULT_COMMENT,
            "the comment is the reader's"
        );

        // Typed over: the next answer waits for the reader.
        update_draft(app, "item-7", |d| {
            d.body = "Mine".into();
            d.body_typed = true;
        });
        app.apply_with_review(written("Second", "Second body"), state);
        settle(&mut harness);
        assert_eq!(draft_of(app, "item-7").body, "Mine");
        click(&mut harness, "close-as-issue-keep");
        assert_eq!(draft_of(app, "item-7").body, "Mine");
        app.apply_with_review(written("Third", "Third body"), state);
        settle(&mut harness);
        click(&mut harness, "close-as-issue-replace");
        assert_eq!(draft_of(app, "item-7").body, "Third body");
        assert!(!typed(app, "item-7"));

        // A failure says why and leaves the text.
        app.apply_with_review(
            Event::IssueDraft {
                item_id: "item-7".into(),
                outcome: DescriptionOutcome::Failed("No claude".into()),
            },
            state,
        );
        settle(&mut harness);
        assert_eq!(draft_of(app, "item-7").body, "Third body");
        assert!(find(harness.root_id(), "No claude").is_some());
    }

    fn all(id: floem::ViewId, text: &str, found: &mut Vec<floem::ViewId>) {
        if id.debug_name().contains(text) {
            found.push(id);
        }
        for child in id.children() {
            all(child, text, found);
        }
    }

    fn nth(harness: &HeadlessHarness, text: &str, n: usize) -> floem::ViewId {
        let mut found = Vec::new();
        all(harness.root_id(), text, &mut found);
        found[n]
    }

    fn shown(harness: &HeadlessHarness, id: floem::ViewId) -> bool {
        harness.get_layout_rect(id).height() > 0.0
    }

    /// The body and the comment each have Write, Preview and the styles,
    /// as the composer has, and each bar works on its own box.
    #[test]
    fn both_boxes_have_the_styles_and_their_own_preview() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_on_pull();
        let view = surface(app, state, Rc::new(Backend::detached()));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 1000.0);
        unfold(app, state, "item-7");
        settle(&mut harness);
        let mut bars = Vec::new();
        all(harness.root_id(), "composer-format:bold", &mut bars);
        assert_eq!(bars.len(), 2, "one bar over each box");

        // The comment's Bold styles the comment and leaves the body.
        let before = draft_of(app, "item-7");
        let bold = nth(&harness, "composer-format:bold", 1);
        let center = bold.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        settle(&mut harness);
        let after = draft_of(app, "item-7");
        assert_eq!(after.comment.len(), before.comment.len() + 4);
        assert!(after.comment.contains("**"));
        assert_eq!(after.body, before.body);

        // The body's Preview draws the body and leaves the comment's box.
        let preview = nth(&harness, "composer-tab:Preview", 0);
        let center = preview.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        settle(&mut harness);
        assert!(shown(&harness, nth(&harness, "composer-preview", 0)));
        assert!(!shown(&harness, nth(&harness, "composer editor box", 0)));
        assert!(shown(
            &harness,
            named(harness.root_id(), "close-as-issue-comment").unwrap()
        ));
        assert!(find(harness.root_id(), "Found in").is_some());
    }

    #[test]
    fn the_form_fits_a_narrow_column() {
        for width in [480.0, 845.0] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_on_pull();
            let view = surface(app, state, Rc::new(Backend::detached()));
            let mut harness = HeadlessHarness::new_with_size(root, view, width, 900.0);
            unfold(app, state, "item-7");
            settle(&mut harness);
            let form = named(harness.root_id(), "close-as-issue").unwrap();
            let outer = harness.get_layout_rect(form);
            assert!(
                outer.x1 <= width + 0.5,
                "the form spills past {width}: {outer:?}"
            );
            for name in [
                "close-as-issue-title",
                "close-as-issue-body",
                "close-as-issue-comment",
                "close-as-issue-write",
                "close-as-issue-cancel",
                "close-as-issue-submit",
            ] {
                let id = named(harness.root_id(), name).unwrap();
                let rect = id.get_visual_rect_no_clip();
                assert!(
                    rect.x1 <= outer.x1 + 0.5,
                    "{name} spills past {width}: {rect:?}"
                );
                assert!(rect.width() > 20.0, "{name} squeezed at {width}: {rect:?}");
            }
        }
    }
}

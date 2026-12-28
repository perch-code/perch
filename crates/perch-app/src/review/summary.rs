//! The summary at the top of Conversation, and the details in the bar.
//!
//! Conversation gives the title the full column. A single status in the
//! byline opens the checks, review decision and merge information. The
//! repository and number in the window bar open the item's other actions
//! on both tabs, independently of the code navigation drawer.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalUpdate, SignalWith};
use floem::style::{CursorStyle, LengthAuto, TextOverflow};
use floem::text::{OverflowWrap, WordBreakStrength};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};
use perch_cache::WorkGrantRecord;
use perch_core::{CheckState, Checks, Item, ItemKind, ItemSubject, MentionableUser, SubjectState};

pub(crate) use perch_engine::review::summary::closes;

use crate::backend::{Backend, StateChange};
use crate::icons::{self, SidebarIcon};
use crate::keymap::{self, Action};
use crate::review::cards::{
    avatar_url_for, clamped, edit_action, more_button, tip, tip_with, track_hover, verdict_glyph,
    More,
};
use crate::review::header::close_details;
use crate::review::model::ReviewState;
use crate::review::start_work::can_start_work;
use crate::review::threads::{
    cmd_enter, resizable_editor_box, resize_cursor_sheet, send_button, Grip,
};
use crate::state::AppState;
use crate::theme;
use crate::timefmt;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::notifications::{self, InboxStanding};
use crate::ui::widgets::{
    action_button, action_button_with_icon, avatar, badge_box, badge_text, clickable,
    copy_to_clipboard, icon_button, name_label, on_link_press, open_in_browser, sidebar_glyph,
    state_glyph, worktree_menu, Name,
};
use crate::ui::OpenIn;

/// Whether the description's head says what the item is, rather than the
/// summary's line: pull requests and issues use their GitHub description card.
fn head_in_description(state: ReviewState) -> bool {
    state.pull_request.with(Option::is_some) || state.issue.with(Option::is_some)
}

/// The block at the top of the page: the notices, then the line, unless
/// the item has a description, whose head says it. Hidden rather than
/// empty when there is nothing to say, so what follows it starts at the
/// top.
pub fn summary(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let author = Memo::new(move |_| github_data(state).author);
    let in_card = Memo::new(move |_| head_in_description(state));
    let has_worktree_summary = Memo::new(move |_| {
        state.item.with(|item| {
            item.as_ref()
                .is_some_and(|item| item.subject.is_none() && item.checkout.is_some())
        })
    });
    let shown = Memo::new(move |_| {
        state.historical_review.with(Option::is_some)
            || notice_text(state).is_some()
            || (!in_card.get()
                && (has_worktree_summary.get()
                    || !repo_of(state).is_empty()
                    || churn_of(state).is_some()
                    || author.with(Option::is_some)))
    });
    // Asked as the item opens, so the details have them when they open.
    ask(app, state, &backend, false);
    Stack::vertical((
        notices(app, state, backend.clone()),
        dyn_container(
            move || in_card.get(),
            move |in_card| {
                if in_card {
                    Empty::new().into_any()
                } else {
                    worktree_summary(app, state, author, backend.clone()).into_any()
                }
            },
        )
        .style(move |s| s.width_full().apply_if(in_card.get(), |s| s.hide())),
    ))
    .debug_name("item summary")
    .style(move |s| {
        // Over the description, a notice is a card's gap from it; a local
        // worktree summary ends with its own hairline; the line alone heads
        // the page, and keeps a title's room under it.
        let under = if in_card.get() || has_worktree_summary.get() {
            theme::CARD_GAP
        } else {
            theme::CONVERSATION_TITLE_GAP
        };
        s.flex_col()
            .width_full()
            .padding_bottom(under)
            .apply_if(!shown.get(), |s| s.hide())
    })
}

/// Every bare worktree has an editable local summary at the top of
/// Conversation. Drawn as the description card is on a pull request or
/// issue: the title with its hover `⋯` menu, the summary line under it,
/// the clamped markdown body (swapping to the composer box while editing),
/// and the hairline foot.
fn worktree_summary(
    app: AppState,
    state: ReviewState,
    author: Memo<Option<(String, String, Option<jiff::Timestamp>)>>,
    backend: Rc<Backend>,
) -> impl IntoView {
    let summary = Memo::new(move |_| {
        state.item.with(|item| {
            let item = item.as_ref()?;
            if item.subject.is_some() || item.checkout.is_none() {
                return None;
            }
            Some((
                item.id.clone(),
                item.title().to_owned(),
                item.worktree_description.clone().unwrap_or_default(),
            ))
        })
    });
    dyn_container(
        move || summary.get(),
        move |summary| {
            let Some((id, title, description)) = summary else {
                return line(app, state, author, backend.clone()).into_any();
            };
            let hovered = RwSignal::new(false);
            let editing = RwSignal::new(false);
            let whole = RwSignal::new(false);
            let title_draft = RwSignal::new(title.clone());
            let body_draft = RwSignal::new(description.clone());
            let title_focused = Rc::new(Cell::new(false));
            let body_focused = Rc::new(Cell::new(false));
            let sync_focus: Rc<dyn Fn()> = {
                let title_focused = title_focused.clone();
                let body_focused = body_focused.clone();
                Rc::new(move || {
                    state
                        .composer_focused
                        .set(title_focused.get() || body_focused.get());
                })
            };
            let start_edit: Rc<dyn Fn()> = {
                let title = title.clone();
                let description = description.clone();
                Rc::new(move || {
                    title_draft.set(title.clone());
                    body_draft.set(description.clone());
                    editing.set(true);
                })
            };
            let save: Rc<dyn Fn()> = {
                let backend = backend.clone();
                let id = id.clone();
                Rc::new(move || {
                    let next_title = title_draft.get_untracked();
                    if next_title.trim().is_empty() {
                        return;
                    }
                    let next_body = body_draft.get_untracked().trim_end().to_string();
                    backend.edit_worktree_summary(id.clone(), next_title, next_body);
                    editing.set(false);
                })
            };

            let title_row = {
                let title = title.clone();
                let start_edit = start_edit.clone();
                let save = save.clone();
                let title_focused = title_focused.clone();
                let sync_focus = sync_focus.clone();
                dyn_container(
                    move || editing.get(),
                    move |edit| {
                        if edit {
                            let gained_flag = title_focused.clone();
                            let gained_sync = sync_focus.clone();
                            let lost_flag = title_focused.clone();
                            let lost_sync = sync_focus.clone();
                            let gone_flag = title_focused.clone();
                            let gone_sync = sync_focus.clone();
                            let save = save.clone();
                            floem::views::TextInput::new(title_draft)
                                .placeholder("Title")
                                .debug_name("worktree-summary-title")
                                .on_event_cont(el::FocusGained, move |_, _| {
                                    gained_flag.set(true);
                                    gained_sync();
                                })
                                .on_event_cont(el::FocusLost, move |_, _| {
                                    lost_flag.set(false);
                                    lost_sync();
                                })
                                .on_cleanup(move || {
                                    if gone_flag.replace(false) {
                                        gone_sync();
                                    }
                                })
                                .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
                                    if key.code == Code::Escape && key.modifiers.is_empty() {
                                        editing.set(false);
                                        return EventPropagation::Stop;
                                    }
                                    if matches!(key.code, Code::Enter | Code::NumpadEnter)
                                        && (key.modifiers.meta() || key.modifiers.ctrl())
                                    {
                                        save();
                                        return EventPropagation::Stop;
                                    }
                                    EventPropagation::Continue
                                })
                                .style(|s| {
                                    s.width_full()
                                        .height(TITLE_LINE)
                                        .font_size(theme::TEXT_BODY)
                                        .font_weight(theme::weight_emphasis())
                                        .padding_horiz(10.0)
                                        .background(theme::canvas())
                                        .border(1.0)
                                        .border_color(theme::border())
                                        .border_radius(theme::RADIUS)
                                        .focus(|s| s.border_color(theme::accent()))
                                })
                                .into_any()
                        } else {
                            let title = title.clone();
                            let start_edit = start_edit.clone();
                            Stack::horizontal((
                                Label::new(title).debug_name("item heading").style(|s| {
                                    s.font_size(theme::TEXT_ITEM_TITLE)
                                        .font_weight(theme::weight_strong())
                                        .line_height(
                                            (TITLE_LINE / theme::TEXT_ITEM_TITLE as f64) as f32,
                                        )
                                        .color(theme::fg())
                                        .text_wrap()
                                        .flex_grow(1.0_f32)
                                        .flex_basis(0.0)
                                        .min_width(0.0)
                                }),
                                Container::new(
                                    more_button(
                                        state,
                                        hovered,
                                        More {
                                            edit: Some(edit_action(|| true, start_edit)),
                                            ..More::default()
                                        },
                                    )
                                    .style(|s| s.margin_right(-4.0)),
                                )
                                .style(|s| {
                                    s.height(TITLE_LINE)
                                        .min_width(ACTIONS_WIDTH)
                                        .items_center()
                                        .justify_end()
                                        .flex_shrink(0.0_f32)
                                }),
                            ))
                            .debug_name("title row")
                            .style(|s| s.items_start().width_full().min_width(0.0).col_gap(16.0))
                            .into_any()
                        }
                    },
                )
                .style(|s| s.width_full())
            };

            let body_shown = {
                let body_view = if description.trim().is_empty() {
                    Label::derived(|| "No description.".to_string())
                        .style(|s| s.font_size(theme::TEXT_BODY).color(theme::fg_subtle()))
                        .into_any()
                } else {
                    crate::review::markdown::render_document(&description, state).into_any()
                };
                clamped(state, body_view, whole, || None)
                    .style(move |s| s.width_full().apply_if(editing.get(), |s| s.hide()))
            };

            let body_editor = {
                let backend = backend.clone();
                let save = save.clone();
                let body_focused = body_focused.clone();
                let sync_focus = sync_focus.clone();
                dyn_container(
                    move || editing.get(),
                    move |edit| {
                        if edit {
                            worktree_summary_editor(
                                app,
                                state,
                                backend.clone(),
                                title_draft,
                                body_draft,
                                editing,
                                save.clone(),
                                body_focused.clone(),
                                sync_focus.clone(),
                            )
                            .into_any()
                        } else {
                            Empty::new().into_any()
                        }
                    },
                )
                .debug_name("comment-editor")
                .style(move |s| s.width_full().apply_if(!editing.get(), |s| s.hide()))
            };

            track_hover(
                Stack::vertical((
                    title_row,
                    line(app, state, author, backend.clone())
                        .style(|s| s.margin_top(theme::DESCRIPTION_BYLINE_GAP)),
                    Stack::vertical((body_shown, body_editor)).style(|s| {
                        s.flex_col()
                            .width_full()
                            .margin_top(theme::DESCRIPTION_BODY_GAP)
                    }),
                    Empty::new().debug_name("description foot").style(|s| {
                        s.width_full()
                            .height(1.0)
                            .margin_top(theme::DESCRIPTION_FOOT)
                            .background(theme::border_muted())
                    }),
                ))
                .debug_name("worktree-summary")
                .style(|s| s.flex_col().width_full()),
                hovered,
            )
            .into_any()
        },
    )
}

/// The inline composer for editing a worktree's local description, styled
/// like `threads::composer_view` on a pull request description: Write and
/// Preview tabs with markdown formatting tools and a close button, a
/// resizable editor with `@`-mentions, and the primary Save button.
#[allow(clippy::too_many_arguments)]
fn worktree_summary_editor(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    title_draft: RwSignal<String>,
    body_draft: RwSignal<String>,
    editing: RwSignal<bool>,
    save: Rc<dyn Fn()>,
    body_focused: Rc<Cell<bool>>,
    sync_focus: Rc<dyn Fn()>,
) -> impl IntoView {
    use floem::views::editor::command::CommandExecuted;
    use floem::views::editor::core::cursor::{Cursor, CursorAffinity, CursorMode};
    use floem::views::editor::core::selection::Selection;

    let initial = body_draft.get_untracked();
    let editor = crate::ui::widgets::prose_editor(
        initial.clone(),
        "Add a description…",
        Some(state.next_token()),
    );
    let mentioner = crate::review::mention::attach(app, state, backend, editor.editor(), |path| {
        format!("`{path}` ")
    });
    let focus_mentioner = mentioner.clone();
    let blur_mentioner = mentioner.clone();
    let key_mentioner = mentioner.clone();
    let tabs = crate::review::markdown_toolbar::Tabs::new(editor.editor(), || false);
    let key_tabs = tabs.clone();

    if !initial.is_empty() {
        let end = editor.editor().doc().text().len();
        editor.editor().cursor.set(Cursor::new(
            CursorMode::Insert(Selection::caret(end, CursorAffinity::Backward)),
            None,
            None,
        ));
    }

    let inner = editor.editor().editor_view_id;
    let asked = Rc::new(Cell::new(false));
    let key_save = save.clone();
    let gained_flag = body_focused.clone();
    let gained_sync = sync_focus.clone();
    let lost_flag = body_focused.clone();
    let lost_sync = sync_focus.clone();
    let gone_flag = body_focused;
    let gone_sync = sync_focus;

    let editor = editor
        .pre_command(move |cmd| {
            if cmd_enter(&cmd) {
                key_save();
                return CommandExecuted::Yes;
            }
            CommandExecuted::No
        })
        .update(move |update| {
            if let Some(editor) = update.editor {
                body_draft.set(editor.doc().text().to_string());
            }
        })
        .on_event_cont(el::FocusGained, move |_, _| {
            gained_flag.set(true);
            gained_sync();
            focus_mentioner.focus(true);
        })
        .on_event_cont(el::FocusLost, move |_, _| {
            lost_flag.set(false);
            lost_sync();
            blur_mentioner.focus(false);
        })
        .on_event_with_config(
            el::KeyDown,
            floem::context::EventCallbackConfig {
                phases: floem::context::Phases::CAPTURE,
            },
            move |_, key: &KeyboardEvent| {
                if key_mentioner.key(key) || key_tabs.key(key, state) {
                    return EventPropagation::Stop;
                }
                if key.code == Code::Escape && key.modifiers.is_empty() {
                    editing.set(false);
                    return EventPropagation::Stop;
                }
                EventPropagation::Continue
            },
        )
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if asked.replace(true) {
                return;
            }
            if state.composer_autofocus.get_untracked() {
                if let Some(id) = inner.get_untracked() {
                    id.request_focus();
                }
            }
        })
        .on_cleanup(move || {
            mentioner.cleanup();
            if gone_flag.replace(false) {
                gone_sync();
            }
        })
        .style(|s| {
            s.size_full()
                .font_family(theme::FONT_STACK.to_string())
                .font_size(theme::TEXT_BODY)
        });

    let close = icon_button(
        || SidebarIcon::Close,
        theme::fg_subtle,
        move || {
            editing.set(false);
        },
    )
    .debug_name("composer-close")
    .style(|s| s.size(theme::THREAD_MENU, theme::THREAD_MENU));

    let save_button = send_button(|| "Save".to_string(), save)
        .debug_name("composer-send")
        .style(move |s| {
            let empty = title_draft.with(|t| t.trim().is_empty());
            s.apply_if(empty, |s| {
                s.background(theme::fg_subtle())
                    .cursor(CursorStyle::Default)
                    .hover(|s| s.background(theme::fg_subtle()))
            })
        });

    let footer = Stack::horizontal((Empty::new().style(|s| s.flex_grow(1.0_f32)), save_button))
        .debug_name("composer-edit-footer")
        .style(|s| {
            s.items_center()
                .width_full()
                .gap(6.0)
                .margin_top(theme::COMPOSER_GAP)
        });

    Stack::vertical((
        tabs.view_titled(
            state,
            resizable_editor_box(Grip::composer(state), editor, false),
            theme::COMPOSER_MAX_HEIGHT,
            Empty::new(),
            close,
        ),
        footer,
        resize_cursor_sheet(Grip::composer(state)),
    ))
    .debug_name("composer-box")
    .style(|s| {
        s.flex_col()
            .width_full()
            .padding_horiz(12.0)
            .padding_vert(theme::COMPOSER_GAP)
            .border(1.0)
            .border_radius(14.0)
            .background(theme::canvas_subtle())
            .border_color(theme::border_muted())
    })
}

/// The title and metadata above the description tabs.
pub fn card_head(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let author = Memo::new(move |_| github_data(state).author);
    Stack::vertical((
        Stack::horizontal((item_title(state),))
            .debug_name("title row")
            .style(|s| s.width_full().min_width(0.0)),
        Stack::horizontal((
            dyn_container(
                move || author.get(),
                move |author| match author {
                    Some(author) => author_view(app, author, true).into_any(),
                    None => Empty::new().into_any(),
                },
            )
            .style(move |s| {
                s.min_width(0.0)
                    .apply_if(author.with(Option::is_none), |s| s.hide())
            }),
            state_pill(app, state, backend.clone(), true),
            status_group(state, backend),
            churn(state).debug_name("byline churn"),
        ))
        .debug_name("description byline")
        .style(|s| {
            s.items_center()
                .width_full()
                .min_width(0.0)
                .min_height(26.0)
                .flex_wrap(floem::taffy::FlexWrap::Wrap)
                .col_gap(8.0)
                .row_gap(4.0)
                .margin_top(theme::DESCRIPTION_BYLINE_GAP)
        }),
    ))
    .debug_name("description head")
    .style(|s| s.flex_col().width_full().min_width(0.0))
}

/// The title's line box: a third over its size, as a heading's.
const TITLE_LINE: f64 = 32.0;
/// The local title reserves room for its edit and menu buttons.
const ACTIONS_WIDTH: f64 = 48.0;

/// The pull request's or the issue's title, whole, wrapped over as many
/// lines as it takes.
fn item_title(state: ReviewState) -> impl IntoView {
    let title = move || {
        state
            .pull_request
            .with(|p| p.as_ref().map(|p| p.title.clone()))
            .or_else(|| state.issue.with(|i| i.as_ref().map(|i| i.title.clone())))
            .unwrap_or_default()
    };
    Label::derived(title)
        .debug_name("item heading")
        .style(move |s| {
            s.font_size(theme::TEXT_ITEM_TITLE)
                .font_weight(theme::weight_strong())
                .line_height((TITLE_LINE / theme::TEXT_ITEM_TITLE as f64) as f32)
                .color(theme::fg())
                .text_wrap()
                .flex_grow(1.0_f32)
                .flex_basis(0.0)
                .min_width(0.0)
                .apply_if(title().is_empty(), |s| s.hide())
        })
}

/// What the details ask the backend for as an item opens.
#[derive(Clone, Copy)]
struct Asked {
    /// The repository's grants, on an item that takes Work runs.
    grants: Memo<Vec<WorkGrantRecord>>,
    /// Who the item can be assigned to, when the reader may assign.
    assignable: Memo<Option<Arc<Vec<MentionableUser>>>>,
    /// Repository labels the reader may apply to the item.
    label_choices: Memo<Option<Arc<Vec<perch_core::LabelChoice>>>>,
    /// Who an open pull request can request a review from, when the
    /// reader may request reviewers.
    requestable_reviewers: Memo<Option<Arc<Vec<MentionableUser>>>>,
}

fn request_target(state: ReviewState) -> Option<(perch_core::RepoKey, u64)> {
    let open_pull = |pr: &perch_core::PullRequest| {
        (pr.state.eq_ignore_ascii_case("open") && !pr.merged).then(|| (pr.repo.clone(), pr.number))
    };

    if !state.supports(perch_forge::ForgeCapabilities::REQUEST_REVIEWERS) {
        return None;
    }
    if let Some(result) = state
        .pull_request
        .with(|pr| pr.as_ref().map(|pr| open_pull(pr)))
    {
        return result;
    }
    state
        .item
        .with(|item| match item.as_ref()?.subject.as_ref()? {
            perch_core::ItemSubject::PullRequest(pr) => open_pull(pr),
            perch_core::ItemSubject::Issue(_) => None,
        })
}

fn ask(app: AppState, state: ReviewState, backend: &Rc<Backend>, refresh_labels: bool) -> Asked {
    // The repository's grants, on an item that takes Work runs: asked for
    // as the item opens, and kept as the backend sends them.
    let work_repo = Memo::new(move |_| {
        let viewer = app
            .review_repo(state)
            .and_then(|repo| app.account_for_repo(&repo));
        state.item.with(|item| {
            item.as_ref()
                .filter(|item| crate::items::work_allowed(item, viewer.as_ref()))
                .map(|item| item.repo.clone())
        })
    });
    {
        let backend = backend.clone();
        floem::reactive::Effect::new(move |_| {
            if let Some(repo) = work_repo.get() {
                backend.list_grants(&repo);
            }
        });
    }
    let grants = Memo::new(move |_| {
        work_repo
            .get()
            .map(|repo| {
                state
                    .grants
                    .with(|all| all.get(&repo).cloned().unwrap_or_default())
            })
            .unwrap_or_default()
    });
    // Who the item can be assigned to, when the reader may assign: asked
    // as an issue or a pull request opens, since whoever took part in it
    // can be as well as the repository's assignable users.
    let assign_item = Memo::new(move |_| {
        if !state.supports(perch_forge::ForgeCapabilities::ASSIGNEES) {
            return None;
        }
        state.subject_key()
    });
    {
        let backend = backend.clone();
        floem::reactive::Effect::new(move |_| {
            if let Some(key) = assign_item.get() {
                backend.assignable_users(&key.repo, key.number, key.kind);
            }
        });
    }
    let assignable = Memo::new(move |_| {
        assign_item.get().and_then(|key| {
            state
                .assignable
                .with(|all| all.get(&key).cloned().flatten())
        })
    });
    // Repository labels the reader may apply: prefetched once per repository
    // when an item opens so details open without pop-in, and refreshed when
    // details open so newly added repository labels appear.
    let label_target = Memo::new(move |_| {
        if state.offline.get() || !state.supports(perch_forge::ForgeCapabilities::LABELS) {
            return None;
        }
        state.subject_key()
    });
    let label_repo = Memo::new(move |_| label_target.get().map(|key| key.repo));
    {
        let backend = backend.clone();
        floem::reactive::Effect::new(move |_| {
            if let Some(repo) = label_repo.get() {
                let cached = state
                    .label_choices
                    .with_untracked(|all| all.contains_key(&repo));
                if refresh_labels || !cached {
                    if let Some(key) = label_target.get_untracked() {
                        backend.label_choices(key);
                    }
                }
            }
        });
    }
    let label_choices = Memo::new(move |_| {
        let repo = label_repo.get()?;
        state
            .label_choices
            .with(|all| all.get(&repo).cloned().flatten())
    });
    // Who an open pull request can request a review from, when the reader
    // may request reviewers: asked as an open pull request opens.
    let request_item = Memo::new(move |_| request_target(state));
    {
        let backend = backend.clone();
        floem::reactive::Effect::new(move |_| {
            if let Some((repo, number)) = request_item.get() {
                backend.requestable_reviewers(&repo, number);
            }
        });
    }
    let requestable_reviewers = Memo::new(move |_| {
        request_item.get().and_then(|key| {
            state
                .requestable_reviewers
                .with(|all| all.get(&key).cloned().flatten())
        })
    });
    Asked {
        grants,
        assignable,
        label_choices,
        requestable_reviewers,
    }
}

/// State, branch and worktree actions, forge metadata, linked work, then inbox actions.
/// Only rows with a value or an available action take up space.
pub(crate) fn details(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let data = Memo::new(move |_| github_data(state));
    let Asked {
        grants,
        assignable,
        label_choices,
        requestable_reviewers,
    } = ask(app, state, &backend, true);
    // Asked when details open too, so a branch worked on from Code has its
    // Pull request row ready.
    crate::review::open_pull::watch_readiness(app, state, &backend);
    let open_pull_shown =
        Memo::new(move |_| crate::review::open_pull::shown_item(app, state).is_some());
    let standing = Memo::new(move |_| {
        state.item.with(|item| {
            item.as_deref()
                .and_then(|item| notifications::standing(app, item))
        })
    });
    let has_git = Memo::new(move |_| {
        !branches_text(state).is_empty()
            || checkout_on_disk(state).is_some()
            || starts_work(state)
            || open_pull_shown.get()
    });
    let has_meta = Memo::new(move |_| {
        data.with(|d| d.has_details())
            || grants.with(|g| !g.is_empty())
            || assignable.with(Option::is_some)
            || label_choices.with(Option::is_some)
            || requestable_reviewers.with(Option::is_some)
    });
    let linked = Memo::new(move |_| {
        state.item.with(|parent| {
            let Some(parent) = parent else {
                return Vec::new();
            };
            app.items.with(|items| {
                items
                    .iter()
                    .filter(|item| item.from_item_id.as_ref() == Some(&parent.id))
                    .map(|item| (item.clone(), item.title() == parent.given_title()))
                    .collect()
            })
        })
    });
    let has_linked = Memo::new(move |_| linked.with(|items| !items.is_empty()));
    let has_inbox = Memo::new(move |_| standing.with(Option::is_some));
    let has_details = move || has_git.get() || has_meta.get() || has_linked.get();
    let rows_shown = Memo::new(move |_| has_details() || has_inbox.get());
    let shown = Memo::new(move |_| {
        rows_shown.get() || subject_state(state).is_some() || url_of(app, state).is_some()
    });
    let inbox_backend = backend.clone();
    let open_pull_backend = backend.clone();
    let request_backend = backend.clone();
    let grants_backend = backend.clone();
    let assign_backend = backend.clone();
    let closes_backend = backend.clone();
    let open_backend = backend.clone();
    let git_rows = Stack::vertical((
        row(
            SidebarIcon::Branch,
            "Branch",
            move || !branches_text(state).is_empty(),
            Stack::horizontal((
                tip_with(branches(state), move || branches_text(state))
                    .style(|s| s.min_width(0.0).flex_grow(1.0_f32)),
                copy_branch_button(state),
            ))
            .style(|s| s.items_center().width_full().min_width(0.0).col_gap(2.0)),
        ),
        row(
            SidebarIcon::Folder,
            "Worktree",
            move || checkout_on_disk(state).is_some() || starts_work(state),
            Stack::horizontal((
                directory(app, state, backend.clone()),
                divergence(state),
                push_button(app, state, backend.clone()),
                update_button(state, backend.clone()),
                rebase_button(state, backend.clone()),
                start_work_button(app, state),
            ))
            .style(|s| {
                s.items_center()
                    .width_full()
                    .min_width(0.0)
                    .flex_wrap(floem::taffy::FlexWrap::Wrap)
                    .col_gap(theme::SUMMARY_GAP)
                    .row_gap(4.0)
            }),
        ),
        row_with_name(
            SidebarIcon::PullRequest,
            "Pull request",
            move || state.presentation().change_request_title().to_string(),
            move || open_pull_shown.get(),
            open_pull_row(app, state, open_pull_backend),
        ),
    ))
    .style(move |s| {
        s.flex_col()
            .width_full()
            .apply_if(!has_git.get(), |s| s.hide())
    });
    let meta_rows = Stack::vertical((
        // Shown with nobody in it too when the reader may request
        // reviewers, for the Request menu.
        dyn_row(
            SidebarIcon::Unread,
            "Reviewers",
            move || {
                (
                    data.with(|d| d.reviewers.clone()),
                    requestable_reviewers.with(Option::is_some),
                )
            },
            |(reviewers, may_request)| !reviewers.is_empty() || *may_request,
            move |(reviewers, may_request)| {
                let nobody = reviewers.is_empty();
                Stack::horizontal((
                    reviewers_view(app, reviewers)
                        .style(move |s| s.min_width(0.0).apply_if(nobody, |s| s.hide())),
                    request_reviewer_button(state, request_backend.clone(), requestable_reviewers)
                        .style(move |s| {
                            s.apply_if(nobody, |s| s.width_full())
                                .apply_if(!may_request, |s| s.hide())
                        }),
                ))
                .style(|s| {
                    s.items_center()
                        .width_full()
                        .flex_wrap(floem::taffy::FlexWrap::Wrap)
                        .gap(10.0)
                        .min_width(0.0)
                })
            },
        ),
        // Shown with nobody in it too when the reader may assign, for
        // the Assign menu. Kept beside Reviewers so icon-only rows stay
        // aligned before the labeled metadata rows.
        dyn_row(
            SidebarIcon::Person,
            "Assignees",
            move || {
                (
                    data.with(|d| d.assignees.clone()),
                    assignable.with(Option::is_some),
                )
            },
            |(logins, may_assign)| !logins.is_empty() || *may_assign,
            move |(logins, may_assign)| {
                let nobody = logins.is_empty();
                Stack::horizontal((
                    assignees(app, state, logins, assignable)
                        .style(move |s| s.min_width(0.0).apply_if(nobody, |s| s.hide())),
                    assign_button(app, state, assign_backend.clone(), assignable).style(move |s| {
                        s.apply_if(nobody, |s| s.width_full())
                            .apply_if(!may_assign, |s| s.hide())
                    }),
                ))
                .style(|s| {
                    s.items_center()
                        .width_full()
                        .flex_wrap(floem::taffy::FlexWrap::Wrap)
                        .gap(10.0)
                        .min_width(0.0)
                })
            },
        ),
        row(
            SidebarIcon::Tag,
            "Labels",
            move || data.with(|d| !d.labels.is_empty()) || label_choices.with(Option::is_some),
            labels_row(state, data, label_choices, backend.clone()),
        ),
        dyn_row(
            SidebarIcon::Check,
            "Work may",
            move || grants.get(),
            |g| !g.is_empty(),
            move |grants| grants_button(app, grants_backend.clone(), grants),
        ),
        dyn_row(
            SidebarIcon::Milestone,
            "Milestone",
            move || data.with(|d| d.milestone.clone()),
            Option::is_some,
            |name| milestone(name.unwrap_or_default()),
        ),
        dyn_row(
            SidebarIcon::Issue,
            "Closes",
            move || data.with(|d| d.closes.clone()),
            |c| !c.is_empty(),
            move |closes| {
                let backend = closes_backend.clone();
                let Some(repo) = state
                    .item
                    .with(|i| i.as_ref().map(|i| i.subject_repo().clone()))
                else {
                    return Empty::new().into_any();
                };
                chips(closes, move |n| {
                    let (backend, repo) = (backend.clone(), repo.clone());
                    let preview_url = state.target_web_url(
                        &repo,
                        &perch_forge::WebUrlTarget::Subject(perch_core::SubjectKey::new(
                            repo.clone(),
                            ItemKind::Issue,
                            n,
                        )),
                    );
                    let open = move |open_in| {
                        if open_in == OpenIn::NewWindow {
                            return crate::windows::open_subject(app, &repo, ItemKind::Issue, n);
                        }
                        close_details(state, false);
                        // By number rather than by row: the issue may
                        // have no item yet, and the backend makes one.
                        let navigation_id = backend.open_subject(&repo, ItemKind::Issue, n);
                        app.begin_open("Reading the issue", navigation_id);
                    };
                    let chip = chip(
                        format!("#{n}"),
                        theme::badge_bg,
                        theme::fg_muted,
                        Some(Rc::new(open)),
                    );
                    match preview_url {
                        Some(url) => crate::ui::link_preview::with_link_preview(
                            chip,
                            crate::review::linked_text::Target::Url(url),
                        )
                        .into_any(),
                        None => chip.into_any(),
                    }
                })
                .into_any()
            },
        ),
    ))
    .style(move |s| {
        s.flex_col()
            .width_full()
            .apply_if(!has_meta.get(), |s| s.hide())
    });
    let linked_work = Stack::vertical((
        Label::new("Linked work").style(|s| {
            s.font_size(theme::TEXT_SECTION)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg_muted())
                .padding_vert(4.0)
                .selectable(false)
        }),
        dyn_container(
            move || linked.get(),
            move |items| {
                Stack::vertical_from_iter(items.into_iter().map(|(item, same_title)| {
                    linked_item(app, state, open_backend.clone(), item, same_title)
                }))
                .style(|s| s.width_full())
            },
        )
        .style(|s| s.width_full()),
    ))
    .debug_name("summary row Linked work")
    .style(move |s| s.width_full().apply_if(!has_linked.get(), |s| s.hide()));
    let inbox_row = dyn_row(
        SidebarIcon::Inbox,
        "Inbox",
        move || standing.get(),
        Option::is_some,
        move |standing| match standing {
            Some(standing) => inbox(app, state, inbox_backend.clone(), standing).into_any(),
            None => Empty::new().into_any(),
        },
    );
    let rows = Stack::vertical((
        git_rows,
        details_divider(move || has_git.get() && has_meta.get()),
        meta_rows,
        details_divider(move || (has_git.get() || has_meta.get()) && has_linked.get()),
        linked_work,
        details_divider(move || has_details() && has_inbox.get()),
        inbox_row,
    ))
    .debug_name("details rows")
    .style(move |s| {
        s.flex_col()
            .width_full()
            .padding_horiz(14.0)
            .padding_vert(6.0)
            .apply_if(!rows_shown.get(), |s| s.hide())
    });
    Stack::vertical((head(app, state, backend, move || rows_shown.get()), rows))
        .debug_name("item details")
        .style(move |s| {
            s.flex_col()
                .width_full()
                .apply_if(!shown.get(), |s| s.hide())
        })
}

// ---------------------------------------------------------------------
// What can be done with the item
// ---------------------------------------------------------------------

/// A control in the details that Tab reaches, with a ring while it has
/// the keyboard: Enter or Space presses it, or drops its menu down.
fn reached_by_tab(s: floem::style::Style) -> floem::style::Style {
    s.keyboard_navigable()
        .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
}

/// A round glyph in the details that does one thing, with a tip saying
/// what, and the key for it. Tab reaches it, and Enter or Space presses
/// it then.
fn glyph_button(
    glyph: SidebarIcon,
    name: &'static str,
    says: impl Fn() -> String + Clone + 'static,
    act: impl Fn() + 'static,
) -> impl IntoView {
    tip_with(
        icon_button(move || glyph, theme::fg_muted, act)
            .into_view()
            .style(reached_by_tab),
        says,
    )
    .debug_name(name)
    .style(|s| s.flex_shrink(0.0_f32))
}

/// State and freshness share the first row with the forge links.
fn head(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    rows: impl Fn() -> bool + 'static,
) -> impl IntoView {
    let page = move || crate::review::header::page(app, state);
    let has_page = Memo::new(move |_| url_of(app, state).is_some());
    Stack::horizontal((
        state_pill(app, state, backend.clone(), false),
        Empty::new().style(|s| s.flex_grow(1.0_f32)),
        as_of_view(
            app,
            state,
            backend,
            Memo::new(move |_| state.fetched_at.with(Option::is_some)),
        ),
        glyph_button(
            SidebarIcon::External,
            "open on github",
            move || {
                let label = format!("Open on {}", state.forge_name());
                keymap::tip(&label, Action::OpenInBrowser)
            },
            move || {
                close_details(state, true);
                if let Some(url) = page() {
                    open_in_browser(&url);
                }
            },
        )
        .style(move |s| s.apply_if(!has_page.get(), |s| s.hide())),
        glyph_button(
            SidebarIcon::Link,
            "copy link",
            || keymap::tip("Copy Link", Action::CopyLink),
            move || {
                close_details(state, true);
                if let Some(url) = page() {
                    copy_to_clipboard(url);
                }
            },
        )
        .style(move |s| s.apply_if(!has_page.get(), |s| s.hide())),
    ))
    .debug_name("details head")
    .style(move |s| {
        s.items_center()
            .width_full()
            .height(HEAD_HEIGHT)
            .padding_left(14.0)
            .padding_right(8.0)
            .col_gap(2.0)
            .border_color(theme::border_muted())
            .apply_if(rows(), |s| s.border_bottom(1.0))
            .apply_if(subject_state(state).is_none() && !has_page.get(), |s| {
                s.hide()
            })
    })
}

/// The details' first line: a glyph button's height and room around it.
const HEAD_HEIGHT: f64 = 46.0;

/// Copy Branch Name, beside the branches: the pull request's head, or the
/// checkout's branch.
fn copy_branch_button(state: ReviewState) -> impl IntoView {
    glyph_button(
        SidebarIcon::Copy,
        "copy branch name",
        || keymap::tip("Copy Branch Name", Action::CopyBranchName),
        move || {
            close_details(state, true);
            if let Some(branch) = crate::review::header::open_branch_name(state) {
                copy_to_clipboard(branch);
            }
        },
    )
}

/// Whether Start Work is offered on the open item: see `can_start_work`.
fn starts_work(state: ReviewState) -> bool {
    state
        .item
        .with(|item| item.as_deref().is_some_and(can_start_work))
}

/// Start Work, on the Worktree row of an item with no worktree on disk.
/// One with a worktree has it in the worktree's menu.
fn start_work_button(app: AppState, state: ReviewState) -> impl IntoView {
    let shown = Memo::new(move |_| starts_work(state) && checkout_on_disk(state).is_none());
    tip_with(
        row_button(
            None,
            || "Start Work".to_string(),
            "start-work",
            || true,
            move || {
                close_details(state, false);
                crate::review::header::start_work(app, state);
            },
        ),
        || keymap::tip("Start work in a new worktree", Action::StartWork),
    )
    .style(move |s| s.apply_if(!shown.get(), |s| s.hide()))
}

/// One destination per row. Start Work seeds the new worktree with the
/// parent's title, so the branch alone often says which item will open.
fn linked_item(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    item: Item,
    same_title: bool,
) -> impl IntoView {
    let line = |text: String| {
        Label::new(text).style(|s| {
            s.width_full()
                .min_width(0.0)
                .font_size(theme::TEXT_META)
                .color(theme::fg())
                .line_height(1.35)
                .text_overflow(TextOverflow::Wrap {
                    overflow_wrap: OverflowWrap::Anywhere,
                    word_break: WordBreakStrength::Normal,
                })
        })
    };
    let mut lines = Vec::new();
    let title = item.title();
    let glyph = if let Some(subject) = &item.subject {
        let status = subject.subject_state();
        let forge = app.forge_kind_for_repo(subject.repo());
        let reference = subject.kind().reference(forge, subject.number());
        lines.push(line(format!("{reference}  {title}")));
        state_glyph(status, move || icons::state_color(status)).into_any()
    } else {
        let branch = item.branch().unwrap_or_default();
        let named = !same_title && title != branch;
        if named || branch.is_empty() {
            lines.push(line(title.to_owned()));
        }
        if !branch.is_empty() {
            lines.push(line(branch.to_owned()).style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .font_family(theme::CODE_FONT_STACK.to_string())
                    .apply_if(named, |s| s.color(theme::fg_muted()))
            }));
        }
        sidebar_glyph(SidebarIcon::Branch, theme::fg_muted).into_any()
    };
    let text = Stack::vertical_from_iter(lines).style(|s| {
        s.flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_width(0.0)
            .gap(2.0)
            .pointer_events_none()
    });
    let row = Stack::horizontal((
        glyph.style(|s| {
            s.size(theme::SUMMARY_GLYPH, theme::SUMMARY_GLYPH)
                .margin_top(2.0)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
        text,
        sidebar_glyph(SidebarIcon::ChevronRight, theme::fg_subtle).style(|s| {
            s.size(10.0, 10.0)
                .align_self(floem::taffy::AlignItems::CENTER)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
    ))
    .debug_name(format!("linked item:{}", item.id));
    on_link_press(row, move |open_in| {
        open_in.item(app, &item, |item| {
            close_details(state, false);
            crate::ui::open_item(app, state, &backend, item, crate::ui::ItemOpen::Row);
        });
    })
    .style(|s| {
        // Let the hover fill extend past the icon without shifting it out
        // of the column shared by the other rows.
        s.items_start()
            .margin_left(-6.0)
            .padding_left(6.0)
            .min_height(theme::SUMMARY_ROW)
            .padding_vert(7.0)
            .padding_right(5.0)
            .col_gap(10.0)
            .border_radius(theme::RADIUS)
            .hover(|s| s.background(theme::canvas_hover()))
    })
}

/// Open pull request, on the Pull request row of a local worktree with commits
/// or uncommitted files to propose: the button and how far the branch stands
/// past its base, mirroring the folded surface on Conversation.
fn open_pull_row(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let standing = Memo::new(move |_| crate::review::open_pull::standing_text(state));
    Stack::horizontal((
        row_button(
            None,
            move || match state.pull_step.get() {
                Some(step) => crate::review::open_pull::step_label(step).to_string(),
                None => format!("Open {}…", state.presentation().change_request_name()),
            },
            "details-open-pull-request",
            move || state.pull_step.with(Option::is_none),
            move || {
                let Some(item_id) = floem::reactive::Effect::untrack(|| {
                    crate::review::open_pull::shown_item(app, state)
                }) else {
                    return;
                };
                close_details(state, false);
                crate::review::open_pull::open_and_reveal(app, state, &backend, &item_id);
            },
        ),
        Label::derived(move || standing.get())
            .debug_name("details-open-pull-request-ahead")
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_subtle())
                    .selectable(false)
                    .flex_shrink(0.0_f32)
                    .max_width_full()
                    .text_ellipsis()
                    .apply_if(standing.with(String::is_empty), |s| s.hide())
            }),
    ))
    .style(|s| {
        s.width_full()
            .items_center()
            .min_width(0.0)
            .flex_wrap(floem::taffy::FlexWrap::Wrap)
            .col_gap(8.0)
            .row_gap(4.0)
            .padding_vert(3.0)
    })
}

/// A button on a row of the details: a form's button at a chip's height.
fn row_button(
    icon: Option<SidebarIcon>,
    label: impl Fn() -> String + 'static,
    id: &'static str,
    enabled: impl Fn() -> bool + 'static,
    act: impl Fn() + 'static,
) -> impl IntoView {
    match icon {
        Some(icon) => action_button_with_icon(move || icon, label, id, false, enabled, act)
            .style(|s| s.height(26.0).border(0.0).padding_horiz(6.0))
            .into_any(),
        None => action_button(label, id, false, enabled, act)
            .style(|s| s.height(26.0).border(0.0).padding_horiz(6.0))
            .into_any(),
    }
}

/// A chip on a row of the details that drops `menu` down: its word and a
/// chevron, with an optional leading glyph.
fn menu_chip(
    icon: Option<SidebarIcon>,
    label: impl Into<String>,
    name: &'static str,
    menu: impl Fn() -> Menu + 'static,
) -> impl IntoView {
    let glyph = match icon {
        Some(icon) => sidebar_glyph(icon, theme::fg_muted)
            .style(|s| {
                s.size(13.0, 13.0)
                    .margin_right(5.0)
                    .flex_shrink(0.0_f32)
                    .pointer_events_none()
            })
            .into_any(),
        None => Empty::new().style(|s| s.hide()).into_any(),
    };
    let label = label.into();
    Stack::horizontal((
        glyph,
        Label::derived(move || label.clone()).style(|s| {
            s.font_size(theme::TEXT_META)
                .flex_grow(1.0_f32)
                .color(theme::fg())
                .text_ellipsis()
                .min_width(0.0)
                .pointer_events_none()
        }),
        sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle).style(|s| {
            s.size(10.0, 10.0)
                .margin_left(5.0)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
    ))
    .dropdown(menu)
    .debug_name(name)
    .style(|s| {
        reached_by_tab(s)
            .items_center()
            .height(26.0)
            .padding_horiz(5.0)
            .border_radius(theme::RADIUS)
            .max_width_full()
            .min_width(0.0)
            .selectable(false)
            .hover(|s| {
                s.background(theme::canvas_hover())
                    .cursor(CursorStyle::Pointer)
            })
    })
}

/// The Inbox row: what the inbox's own row about the item offers. While
/// the inbox has it, Done, Snooze on a notification of GitHub's, and the
/// rest in a menu. Once it was put away, where it went and Move to
/// Inbox.
fn inbox(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    standing: InboxStanding,
) -> impl IntoView {
    let open = move || state.item.get_untracked();
    let (notification, away) = match standing {
        InboxStanding::Here { notification, .. } => (notification, None),
        InboxStanding::Done => (false, Some("Done".to_string())),
        InboxStanding::Snoozed(until) => (
            false,
            Some(match until {
                Some(until) => format!(
                    "Snoozed until {}",
                    timefmt::ahead(until, app.now.get_untracked())
                ),
                None => "Snoozed".to_string(),
            }),
        ),
    };
    let Some(away) = away else {
        let done_backend = backend.clone();
        let snooze_backend = backend.clone();
        return Stack::horizontal((
            tip_with(
                row_button(
                    Some(SidebarIcon::Check),
                    || "Done".to_string(),
                    "inbox-done",
                    || true,
                    move || {
                        // Done closes the item it is about, and the
                        // details with it.
                        close_details(state, false);
                        if let Some(item) = open() {
                            notifications::done_item(app, &done_backend, &item);
                        }
                    },
                ),
                || keymap::tip("Mark Done", Action::MarkDone),
            ),
            menu_chip(
                Some(SidebarIcon::Clock),
                "Snooze",
                "inbox-snooze",
                move || match open() {
                    Some(item) => notifications::snooze_menu_of(app, snooze_backend.clone(), &item),
                    None => Menu::new(),
                },
            )
            .style(move |s| s.apply_if(!notification, |s| s.hide())),
            crate::ui::nav_row::menu_button(
                SidebarIcon::Ellipsis,
                "inbox-more",
                move || match open() {
                    Some(item) => notifications::more_menu_of(app, backend.clone(), &item),
                    None => Menu::new(),
                },
            )
            .into_view()
            .style(reached_by_tab)
            .style(move |s| {
                let has_actions = !notification
                    || state.item.with(|item| {
                        item.as_ref().is_some_and(|item| {
                            use perch_forge::ForgeCapabilities as Cap;
                            app.forge_routing()
                                .capabilities(item.subject_repo())
                                .intersects(
                                    Cap::NOTIFICATION_UNREAD | Cap::NOTIFICATION_UNSUBSCRIBE,
                                )
                        })
                    });
                s.margin_left(LengthAuto::Auto)
                    .apply_if(!has_actions, |s| s.hide())
            }),
        ))
        .style(|s| s.items_center().width_full().min_width(0.0).col_gap(6.0))
        .into_any();
    };
    Stack::horizontal((
        Label::derived(move || away.clone())
            .debug_name("inbox-away")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .text_ellipsis()
                    .min_width(0.0)
                    .selectable(false)
            }),
        row_button(
            Some(SidebarIcon::Undo),
            || "Move to Inbox".to_string(),
            "inbox-restore",
            || true,
            move || {
                if let Some(item) = open() {
                    notifications::move_to_inbox(app, &backend, &item);
                }
            },
        ),
    ))
    .style(|s| s.items_center().min_width(0.0).col_gap(10.0))
    .into_any()
}

// ---------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------

/// One row: a glyph and its name in a column of their own, then the
/// value beside them. A value that wraps, reviewers or labels past the
/// column's edge, makes its row taller, and the name stays on the first
/// line. Hidden rather than empty when there is nothing, so the rows
/// above and below close up.
fn row(
    glyph: SidebarIcon,
    name: &'static str,
    present: impl Fn() -> bool + 'static,
    value: impl IntoView + 'static,
) -> impl IntoView {
    row_with_name(glyph, name, move || name.to_string(), present, value)
}

fn details_divider(shown: impl Fn() -> bool + 'static) -> impl IntoView {
    Empty::new().debug_name("details divider").style(move |s| {
        s.width_full()
            .height(1.0)
            .margin_vert(6.0)
            .background(theme::border_muted())
            .apply_if(!shown(), |s| s.hide())
    })
}

const ICON_COLUMN: f64 = 24.0;

fn row_with_name(
    glyph: SidebarIcon,
    debug_name: &'static str,
    label: impl Fn() -> String + 'static,
    present: impl Fn() -> bool + 'static,
    value: impl IntoView + 'static,
) -> impl IntoView {
    let icon_only = matches!(
        glyph,
        SidebarIcon::Branch
            | SidebarIcon::Folder
            | SidebarIcon::Unread
            | SidebarIcon::Person
            | SidebarIcon::Tag
    );
    let footer = glyph == SidebarIcon::Inbox;
    Stack::horizontal((
        Stack::horizontal((
            sidebar_glyph(glyph, theme::fg_subtle).style(|s| {
                s.size(theme::SUMMARY_GLYPH, theme::SUMMARY_GLYPH)
                    .margin_right(10.0)
                    .flex_shrink(0.0_f32)
            }),
            Label::derived(label).style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .selectable(false)
                    .apply_if(icon_only, |s| s.hide())
            }),
        ))
        .debug_name(format!("summary name {debug_name}"))
        .style(move |s| {
            s.width(if icon_only {
                ICON_COLUMN
            } else {
                theme::SUMMARY_NAME_WIDTH
            })
            .apply_if(footer, |s| s.hide())
            .height(theme::SUMMARY_ROW)
            .items_center()
            .flex_shrink(0.0_f32)
        }),
        Container::new(value).style(|s| {
            s.min_height(theme::SUMMARY_ROW)
                .items_center()
                .flex_grow(1.0_f32)
                .min_width(0.0)
        }),
    ))
    .debug_name(format!("summary row {debug_name}"))
    .style(move |s| {
        s.items_start()
            .width_full()
            .apply_if(!present(), |s| s.hide())
    })
}

/// A row whose value is built again when what it shows changes: the
/// reviewers, the labels, and the rest of what GitHub says.
fn dyn_row<T: Clone + PartialEq + 'static, V: IntoView + 'static>(
    glyph: SidebarIcon,
    name: &'static str,
    data: impl Fn() -> T + Copy + 'static,
    present: impl Fn(&T) -> bool + Copy + 'static,
    value: impl Fn(T) -> V + 'static,
) -> impl IntoView {
    row(
        glyph,
        name,
        move || present(&data()),
        dyn_container(data, move |data| value(data).into_any())
            .style(|s| s.width_full().min_width(0.0)),
    )
}

/// The summary's one line, on a worktree of the reader's own, which has
/// no description to say what it is: its repository, who opened it, and
/// the lines added and removed, then at its end the checks, as the
/// description's status group says them. The rest of what there is to say
/// is in the item bar's details. One with no GitHub remote has its churn
/// alone.
fn line(
    app: AppState,
    state: ReviewState,
    author: Memo<Option<(String, String, Option<jiff::Timestamp>)>>,
    backend: Rc<Backend>,
) -> impl IntoView {
    let present = move || {
        !repo_of(state).is_empty() || churn_of(state).is_some() || author.with(Option::is_some)
    };
    Stack::horizontal((
        repo_label(app, state),
        dyn_container(
            move || author.get(),
            move |author| match author {
                Some(author) => author_view(app, author, false).into_any(),
                None => Empty::new().into_any(),
            },
        )
        .style(move |s| {
            s.min_width(0.0)
                .apply_if(author.with(Option::is_none), |s| s.hide())
        }),
        churn(state),
        // What is left of the line, so the checks end it.
        Empty::new().style(|s| s.flex_grow(1.0_f32)),
        status_group(state, backend),
    ))
    .debug_name("summary line")
    .style(move |s| {
        s.items_center()
            .width_full()
            .min_width(0.0)
            .min_height(theme::SUMMARY_ROW)
            .flex_wrap(floem::taffy::FlexWrap::Wrap)
            .col_gap(theme::SUMMARY_GAP)
            .apply_if(!present(), |s| s.hide())
    })
}

/// The repository and number, which open the item on GitHub when it has
/// a page there.
fn repo_label(app: AppState, state: ReviewState) -> impl IntoView {
    Label::derived(move || repo_of(state))
        .debug_name("repository line")
        .on_event_stop(el::Click, move |_, _| {
            if let Some(url) = url_of(app, state) {
                open_in_browser(&url);
            }
        })
        .style(move |s| {
            let opens = url_of(app, state).is_some();
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .selectable(false)
                .flex_shrink(0.0_f32)
                .apply_if(repo_of(state).is_empty(), |s| s.hide())
                // Underlined under the pointer, as a name is.
                .apply_if(opens, crate::ui::widgets::underlined_link)
        })
}

/// How long ago the open pull request or issue was fetched from GitHub:
/// `"as of just now"`, `"as of 15m ago"`, `"as of 3h ago"`.
fn as_of_text(when: jiff::Timestamp, now: jiff::Timestamp) -> String {
    match timefmt::short(when, now).as_str() {
        "now" => "as of just now".to_string(),
        short => format!("as of {short} ago"),
    }
}

/// How fresh the item is, and a small refresh button right beside it.
fn as_of_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    has_fetched: Memo<bool>,
) -> impl IntoView {
    let text = Memo::new(move |_| {
        state
            .fetched_at
            .get()
            .map(|at| as_of_text(at, app.now.get()))
            .unwrap_or_default()
    });
    let refreshing = Memo::new(move |_| state.item_refreshing.get());
    let refresh = tip_with(
        Container::new(dyn_container(
            move || refreshing.get(),
            move |turning| {
                if turning {
                    crate::review::run_view::turning_arrow(theme::fg_muted)
                        .style(|s| s.size(13.0, 13.0))
                        .into_any()
                } else {
                    sidebar_glyph(SidebarIcon::Refresh, theme::fg_subtle)
                        .style(|s| s.size(13.0, 13.0))
                        .into_any()
                }
            },
        ))
        .debug_name("as of refresh")
        .on_event_stop(el::Click, move |_, _| {
            if state.item_refreshing.get_untracked() {
                return;
            }
            crate::review::refresh(app, state, &backend);
        })
        .style(move |s| {
            let s = reached_by_tab(s)
                .size(20.0, 20.0)
                .items_center()
                .justify_center()
                .border_radius(10.0)
                .flex_shrink(0.0_f32);
            if refreshing.get() {
                s
            } else {
                clickable(s).hover(|s| s.background(theme::badge_bg()))
            }
        }),
        || keymap::tip("Refresh", Action::Refresh),
    );
    Stack::horizontal((
        Label::derived(move || text.get())
            .debug_name("as of label")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_subtle())
                    .selectable(false)
                    .flex_shrink(0.0_f32)
            }),
        refresh,
    ))
    .debug_name("as of group")
    .style(move |s| {
        s.items_center()
            .col_gap(3.0)
            .flex_shrink(0.0_f32)
            .apply_if(!has_fetched.get(), |s| s.hide())
    })
}

/// The repository and number, as the sidebar's rows say them. A worktree of
/// the reader's own is its repository alone, and one with no GitHub
/// remote has no slug worth a word: the sidebar's heading already says
/// which repository it is.
fn repo_line(item: &Item, forge: Option<perch_core::ForgeKind>) -> String {
    match &item.subject {
        Some(ItemSubject::PullRequest(pr)) => {
            format!(
                "{} {}",
                pr.repo.display_name(),
                ItemKind::PullRequest.reference(forge, pr.number)
            )
        }
        Some(ItemSubject::Issue(issue)) => {
            format!("{} #{}", issue.repo.display_name(), issue.number)
        }
        None if item.repo.is_local() => String::new(),
        None => item.repo.display_name().to_owned(),
    }
}

fn repo_of(state: ReviewState) -> String {
    state.item.with(|i| {
        i.as_deref()
            .map(|item| repo_line(item, state.forge_kind()))
            .unwrap_or_default()
    })
}

/// The pull request's or the issue's page, which the repository line
/// opens. A branch has none.
fn url_of(app: AppState, state: ReviewState) -> Option<String> {
    state
        .item
        .with(|i| i.as_deref().and_then(|i| crate::ui::items::web_url(app, i)))
}

/// A commit as a base reads as its short hash; a branch as its name.
fn short_ref(base: &str) -> String {
    if base.len() == 40 && base.chars().all(|c| c.is_ascii_hexdigit()) {
        base[..7].to_string()
    } else {
        base.to_string()
    }
}

/// The state of what is open, as the sidebar's glyphs draw it.
pub(crate) fn subject_state(state: ReviewState) -> Option<SubjectState> {
    state
        .pull_request
        .with(|p| p.as_ref().map(|p| p.subject_state()))
        .or_else(|| state.issue.with(|i| i.as_ref().map(|i| i.subject_state())))
}

/// The word in the state pill.
fn state_word(state: SubjectState, forge: perch_core::ForgeKind) -> &'static str {
    match state {
        SubjectState::PrOpen | SubjectState::IssueOpen => "Open",
        SubjectState::PrDraft => "Draft",
        SubjectState::PrMerged => "Merged",
        SubjectState::PrClosed => forge.change_closed_label(),
        SubjectState::IssueClosed => "Closed",
        SubjectState::IssueNotPlanned => "Not planned",
    }
}

/// The legacy viewer belongs to the ambient public GitHub session. A named
/// account (including on github.com) must use its own verified identity.
fn viewer_authored(
    app: AppState,
    repo: &perch_core::RepoKey,
    author: &str,
    account: Option<&perch_core::BitbucketAccount>,
) -> bool {
    // Target-project permissions govern fork MRs on forges where author fallback is off.
    app.repo_supports(
        repo,
        perch_forge::ForgeCapabilities::AUTHOR_CAN_UPDATE_CHANGE,
    ) && app
        .account_for_repo(repo)
        .is_some_and(|reader| reader.matches_author(author, account))
}

fn may_update_pull(
    app: AppState,
    state: ReviewState,
    pull: &perch_core::PullRequest,
    allow_triage: bool,
) -> bool {
    use perch_core::RepositoryPermission;
    state.pull_request_overview.with(|overview| {
        if let Some(granted) = overview.as_ref().and_then(|v| v.viewer_can_update_change) {
            return granted;
        }
        let permission = overview.as_ref().and_then(|v| v.viewer_permission);
        matches!(
            permission,
            Some(
                RepositoryPermission::Write
                    | RepositoryPermission::Maintain
                    | RepositoryPermission::Admin
            )
        ) || (allow_triage && permission == Some(RepositoryPermission::Triage))
            || viewer_authored(
                app,
                &pull.repo,
                &pull.author_login,
                pull.author_account.as_deref(),
            )
    })
}

pub(crate) fn may_set_draft(app: AppState, state: ReviewState) -> bool {
    state.supports(perch_forge::ForgeCapabilities::DRAFT_TOGGLE)
        && !state.offline.get()
        && state.historical_review.with(Option::is_none)
        && state.pull_request.with(|pull| {
            pull.as_ref().is_some_and(|pull| {
                pull.is_open() && !pull.merged && may_update_pull(app, state, pull, false)
            })
        })
}

pub(crate) fn may_change_state(app: AppState, state: ReviewState) -> bool {
    if state.offline.get() || state.historical_review.with(Option::is_some) {
        return false;
    }
    if state.pull_request.with(Option::is_some) {
        return state.pull_request.with(|pull| {
            pull.as_ref().is_some_and(|pull| {
                !pull.merged
                    && state.supports(if pull.is_open() {
                        perch_forge::ForgeCapabilities::CHANGE_CLOSE
                    } else {
                        perch_forge::ForgeCapabilities::CHANGE_REOPEN
                    })
                    && may_update_pull(app, state, pull, true)
            })
        });
    }
    if !state.supports(perch_forge::ForgeCapabilities::ISSUES) {
        return false;
    }
    let (closable, reopenable) = (state.issue_closable.get(), state.issue_reopenable.get());
    state.issue.with(|issue| {
        issue.as_ref().is_some_and(|issue| {
            if issue.is_open() {
                closable
                    .unwrap_or_else(|| viewer_authored(app, &issue.repo, &issue.author_login, None))
            } else {
                reopenable.unwrap_or(false)
            }
        })
    })
}

/// Convert the pull request to a draft, or mark it ready for review, as
/// the state pill's menu and the merge box do.
pub(crate) fn set_draft(state: ReviewState, backend: &Backend, draft: bool) {
    if !state.supports(perch_forge::ForgeCapabilities::DRAFT_TOGGLE) {
        return;
    }
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    state.draft_pending.set(Some(draft));
    backend.set_draft(&item_id, draft);
}

/// Close or reopen the pull request or the issue, as the state pill's
/// menu and the duplicate search under it do.
pub(crate) fn change_state(state: ReviewState, backend: &Backend, change: StateChange) {
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    state.state_pending.set(Some(change));
    backend.change_state(&item_id, change);
}

/// The state pill's menu: what the state can become. An open pull
/// request converts to a draft and a draft is marked ready, when the
/// reader may; either closes, and a closed one reopens or unfolds the
/// form that opens an issue from it. An open issue
/// closes in GitHub's three ways, the last by a search for the issue it
/// repeats, and a closed one reopens. A change under way is the one row,
/// greyed.
fn state_menu(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    subject: SubjectState,
    may: (bool, bool),
    pill: floem::ViewId,
) -> Menu {
    let (may_draft, may_state) = may;
    let pending = match (
        state.draft_pending.get_untracked(),
        state.state_pending.get_untracked(),
    ) {
        (Some(false), _) => Some("Marking ready for review\u{2026}"),
        (Some(true), _) => Some("Converting to draft\u{2026}"),
        (_, Some(StateChange::ClosePullRequest)) => {
            Some(state.presentation().closing_change_label())
        }
        (_, Some(StateChange::Reopen)) => Some("Reopening\u{2026}"),
        (_, Some(_)) => Some("Closing\u{2026}"),
        (None, None) => None,
    };
    if let Some(label) = pending {
        return Menu::new().item(label, |item| item.enabled(false));
    }
    let change = |label: &'static str, change: StateChange| {
        let backend = backend.clone();
        move |menu: Menu| {
            menu.item(label, move |item| {
                item.action(move || change_state(state, &backend, change))
            })
        }
    };
    let mut menu = Menu::new();
    match subject {
        SubjectState::PrOpen | SubjectState::PrDraft => {
            if may_draft {
                let draft = subject == SubjectState::PrOpen;
                let label = if draft {
                    "Convert to draft"
                } else {
                    "Ready for review"
                };
                let backend = backend.clone();
                menu = menu.item(label, move |item| {
                    item.action(move || set_draft(state, &backend, draft))
                });
            }
            if may_state {
                if may_draft {
                    menu = menu.separator();
                }
                menu = change(
                    state.presentation().close_change_label(),
                    StateChange::ClosePullRequest,
                )(menu);
            }
        }
        SubjectState::PrClosed if may_state => {
            menu = change(
                state.presentation().reopen_change_label(),
                StateChange::Reopen,
            )(menu);
            if !state.supports(perch_forge::ForgeCapabilities::ISSUES) {
                return menu;
            }
            menu = menu
                .separator()
                .item("Convert to issue\u{2026}", move |item| {
                    item.action(move || {
                        let item_id = state
                            .item
                            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()));
                        if let Some(item_id) = item_id {
                            close_details(state, false);
                            state.show_tab(crate::review::model::ItemTab::Conversation);
                            crate::review::close_as_issue::unfold(app, state, &item_id);
                        }
                    })
                });
        }
        SubjectState::IssueOpen if may_state => {
            use perch_core::IssueCloseReason;
            if state.supports(perch_forge::ForgeCapabilities::ISSUE_CLOSE_REASONS) {
                menu = change(
                    "Close as completed",
                    StateChange::CloseIssue(IssueCloseReason::Completed),
                )(menu);
                menu = change(
                    "Close as not planned",
                    StateChange::CloseIssue(IssueCloseReason::NotPlanned),
                )(menu);
                menu = menu.item("Close as duplicate\u{2026}", move |item| {
                    item.action(move || {
                        let anchor = pill.get_visual_rect_no_clip();
                        close_details(state, false);
                        crate::review::close_menu::search_duplicate(state, anchor);
                    })
                });
            } else {
                menu = change(
                    "Close issue",
                    StateChange::CloseIssue(IssueCloseReason::Completed),
                )(menu);
            }
        }
        SubjectState::IssueClosed | SubjectState::IssueNotPlanned if may_state => {
            menu = change("Reopen issue", StateChange::Reopen)(menu);
        }
        _ => {}
    }
    menu
}

/// The byline and Details share the same state menu. The byline colours
/// the word as well as the icon and omits Open unless it offers an action.
fn state_pill(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    byline: bool,
) -> impl IntoView {
    // The overview, and the write access it says the reader has, is read
    // again on each refresh. What it said is kept meanwhile, so the menu
    // does not go for the moment of each one.
    type Changeable = (Option<(perch_core::RepoKey, u64)>, (bool, bool));
    let changeable = Memo::new(move |prev: Option<&Changeable>| {
        let pull = state
            .pull_request
            .with(|p| p.as_ref().map(|p| (p.repo.clone(), p.number)));
        let reading = state.pull_request_overview_loading.get()
            && state.pull_request_overview.with(Option::is_none)
            && !state.offline.get()
            && state.historical_review.with(Option::is_none);
        let kept = |pick: fn(&(bool, bool)) -> bool| {
            pull.as_ref().is_some_and(|(repo, _)| {
                app.repo_supports(
                    repo,
                    perch_forge::ForgeCapabilities::AUTHOR_CAN_UPDATE_CHANGE,
                )
            }) && prev.is_some_and(|(was, may)| pick(may) && reading && *was == pull)
        };
        let may_draft = state.supports(perch_forge::ForgeCapabilities::DRAFT_TOGGLE)
            && (kept(|may| may.0) || may_set_draft(app, state));
        let may_state = kept(|may| may.1) || may_change_state(app, state);
        (pull, (may_draft, may_state))
    });
    let key = Memo::new(move |_| {
        let subject = subject_state(state)?;
        let (may_draft, may_state) = changeable.with(|(_, may)| *may);
        let may_draft =
            may_draft && matches!(subject, SubjectState::PrOpen | SubjectState::PrDraft);
        let may_state = may_state
            && match subject {
                SubjectState::PrClosed => {
                    state.supports(perch_forge::ForgeCapabilities::CHANGE_REOPEN)
                }
                SubjectState::PrOpen | SubjectState::PrDraft => {
                    state.supports(perch_forge::ForgeCapabilities::CHANGE_CLOSE)
                }
                SubjectState::PrMerged => false,
                _ => true,
            };
        let open = matches!(subject, SubjectState::PrOpen | SubjectState::IssueOpen);
        (!byline || !open || may_draft || may_state).then_some((subject, (may_draft, may_state)))
    });
    let (glyph, text, chevron) = if byline {
        (13.0, theme::TEXT_META, 10.0)
    } else {
        (14.0, theme::TEXT_BADGE, 12.0)
    };
    dyn_container(
        move || key.get(),
        move |key| match key {
            Some((subject, may)) => {
                let changes = may.0 || may.1;
                let color = move || icons::state_color(subject);
                let pill = Stack::horizontal((
                    state_glyph(subject, color).style(move |s| {
                        s.size(glyph, glyph)
                            .flex_shrink(0.0_f32)
                            .margin_right(if byline {
                                4.0
                            } else {
                                theme::PROPERTY_GLYPH_GAP
                            })
                            .pointer_events_none()
                    }),
                    Label::derived(move || state_word(subject, state.presentation()).to_string())
                        .style(move |s| {
                            s.font_size(text)
                                .font_weight(theme::weight_emphasis())
                                .color(if byline { color() } else { theme::fg_muted() })
                                .selectable(false)
                                .pointer_events_none()
                        }),
                    sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle).style(move |s| {
                        s.size(chevron, chevron)
                            .margin_left(4.0)
                            .flex_shrink(0.0_f32)
                            .pointer_events_none()
                            .apply_if(!changes, |s| s.hide())
                    }),
                ))
                .debug_name(if byline { "byline state" } else { "state pill" })
                .style(move |s| {
                    s.items_center()
                        .height(theme::PROPERTY_HEIGHT)
                        .apply_if(!byline, |s| s.padding_left(8.0).padding_right(6.0))
                        .apply_if(byline && changes, |s| s.padding_horiz(4.0))
                        .border_radius(theme::RADIUS)
                        .flex_shrink(0.0_f32)
                        .apply_if(changes, |s| {
                            reached_by_tab(s).hover(|s| {
                                s.background(theme::canvas_hover())
                                    .cursor(CursorStyle::Pointer)
                            })
                        })
                });
                if changes {
                    let backend = backend.clone();
                    let id = pill.view_id();
                    pill.dropdown(move || state_menu(app, state, backend.clone(), subject, may, id))
                        .into_any()
                } else {
                    pill.into_any()
                }
            }
            None => Empty::new().into_any(),
        },
    )
    .style(move |s| {
        s.flex_shrink(0.0_f32)
            .apply_if(key.with(Option::is_none), |s| s.hide())
    })
}

/// How the head's checks stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Passing,
    Failing,
    Running,
}

/// What the checks' glyph says under the pointer: the verdict, its
/// words, and how many passed beside a failure.
#[derive(Debug, Clone, PartialEq)]
struct ChecksLine {
    verdict: Verdict,
    text: String,
    passed: Option<usize>,
}

impl ChecksLine {
    /// The words whole, as `clippy failed · 13 passed`.
    fn words(&self) -> String {
        match self.passed {
            Some(n) => format!("{} · {n} passed", self.text),
            None => self.text.clone(),
        }
    }
}

/// The checks' line for `checks`: the check that failed by name, or
/// how many did, with how many passed beside it; how many passed when all
/// did; running as it is. Each check is counted when GitHub has listed
/// them, as the live overview does; the cached rollup has only its
/// verdict and the run that failed. None when there is no verdict to
/// give.
fn checks_line_of(checks: &Checks, label: &str) -> Option<ChecksLine> {
    let mut failed: Vec<&str> = Vec::new();
    for check in checks.runs.iter().filter(|c| c.state.is_failing()) {
        // A workflow run on both push and pull_request fails twice under
        // one name, and is one name here.
        if !failed.contains(&check.name.as_str()) {
            failed.push(&check.name);
        }
    }
    let passed = checks.runs.iter().filter(|c| c.state.is_passing()).count();
    let running = checks.runs.iter().any(|c| c.state.is_pending());
    let line = |verdict, text: String, passed| {
        Some(ChecksLine {
            verdict,
            text,
            passed,
        })
    };
    let beside = (passed > 0).then_some(passed);
    match failed.as_slice() {
        [] => {}
        [one] => return line(Verdict::Failing, format!("{one} failed"), beside),
        many => return line(Verdict::Failing, format!("{} failed", many.len()), beside),
    }
    if let CheckState::Failing { workflow } = &checks.state {
        let text = if workflow.is_empty() {
            format!("{label} failed")
        } else {
            format!("{workflow} failed")
        };
        return line(Verdict::Failing, text, beside);
    }
    if running || checks.state == CheckState::Running {
        return line(Verdict::Running, format!("{label} running"), None);
    }
    if checks.state == CheckState::Passing || passed > 0 {
        let text = if passed > 0 {
            format!("{passed} passed")
        } else {
            format!("{label} passed")
        };
        return line(Verdict::Passing, text, None);
    }
    None
}

/// The checks' line for the open item, from the live overview's
/// checks once they have come, else the cached rollup. Tracked.
fn checks_line_now(state: ReviewState) -> Option<ChecksLine> {
    crate::review::merge::current_checks(state)
        .and_then(|checks| checks_line_of(&checks, state.presentation().checks_label()))
}

/// The tallest the checks' menu grows before its rows scroll: some
/// fifteen checks, which most heads have fewer than.
const CHECKS_MENU_HEIGHT: f64 = 440.0;

/// How one of the status group's properties stands: green, yellow or
/// red.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Tone {
    Good,
    Waiting,
    Bad,
}

impl Tone {
    fn ink(self) -> fn() -> floem::peniko::Color {
        match self {
            Tone::Good => theme::open,
            Tone::Waiting => theme::draft_yellow,
            Tone::Bad => theme::closed,
        }
    }
}

/// What a status shows: its colour, and the whole of its words, which
/// are under the pointer where the bar says the short of them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Standing {
    tone: Tone,
    says: String,
}

impl Standing {
    fn new(tone: Tone, says: impl Into<String>) -> Self {
        Standing {
            tone,
            says: says.into(),
        }
    }
}

/// The checks' glyph and how it stands: a check, a cross, or the turning
/// arrow the checks' menu gives a run in progress.
fn checks_standing(line: &ChecksLine) -> (SidebarIcon, Standing) {
    let (icon, tone) = match line.verdict {
        Verdict::Passing => (SidebarIcon::Check, Tone::Good),
        Verdict::Failing => (SidebarIcon::Close, Tone::Bad),
        Verdict::Running => (SidebarIcon::Refresh, Tone::Waiting),
    };
    (icon, Standing::new(tone, line.words()))
}

/// GitHub's overview of the pull request while it is open: once it is
/// merged or closed there is nothing left to be ready for. None until the
/// live overview has come.
fn open_overview(state: ReviewState) -> Option<Arc<perch_core::PullRequestOverview>> {
    let pull = state.pull_request.get()?;
    if !pull.is_open() || pull.merged {
        return None;
    }
    state.pull_request_overview.get()
}

/// How the review stands on an open pull request: approved, still
/// needed, or changes asked for. None where GitHub gives no decision, a
/// repository that asks for no review.
fn review_standing(state: ReviewState) -> Option<Standing> {
    use perch_core::ReviewDecision;

    Some(match open_overview(state)?.review_decision? {
        ReviewDecision::Approved => Standing::new(Tone::Good, "Approved"),
        ReviewDecision::ReviewRequested => Standing::new(Tone::Waiting, "Needs approval"),
        ReviewDecision::ChangesRequested => Standing::new(Tone::Bad, "Changes requested"),
    })
}

/// Who has reviewed the pull request, under the pointer on how the
/// review stands: those whose approval stands, then those asking for
/// changes, as the Reviewers row marks them. Nothing until the
/// discussion has come, or while nobody has done either.
///
/// The discussion is read apart from the overview that says how the
/// review stands, and can be the older of the two: one that names nobody
/// who approved an approved pull request, or nobody asking for the
/// changes asked for, says nothing rather than name whoever it knew of.
fn review_said(state: ReviewState) -> String {
    use perch_core::ReviewDecision;

    let decision = open_overview(state).and_then(|overview| overview.review_decision);
    let author = state
        .pull_request
        .with(|pull| pull.as_ref().map(|pull| pull.author_login.clone()))
        .unwrap_or_default();
    state.discussion.with(|discussion| {
        let Some(discussion) = discussion else {
            return String::new();
        };
        let verdicts = verdicts(&discussion.reviews, &author);
        // A review GitHub gives no login for names nobody.
        let by = |verdict: &str| -> Vec<&str> {
            verdicts
                .iter()
                .filter(|(user, theirs)| *theirs == verdict && !user.is_empty())
                .map(|(user, _)| *user)
                .collect()
        };
        let (approved, asking) = (by("APPROVED"), by("CHANGES_REQUESTED"));
        let accounted = match decision {
            Some(ReviewDecision::Approved) => !approved.is_empty(),
            Some(ReviewDecision::ChangesRequested) => !asking.is_empty(),
            Some(ReviewDecision::ReviewRequested) | None => true,
        };
        if !accounted {
            return String::new();
        }
        [("Approved by", approved), ("Changes requested by", asking)]
            .into_iter()
            .filter(|(_, who)| !who.is_empty())
            .map(|(said, who)| format!("{said} {}", crate::ui::widgets::listed(&who)))
            .collect::<Vec<_>>()
            .join("\n")
    })
}

/// Whether an open pull request merges cleanly into its base. None while
/// GitHub is still working it out.
fn merge_standing(state: ReviewState) -> Option<Standing> {
    use perch_core::{MergeState, MergeableState};

    let overview = open_overview(state)?;
    let base = state
        .pull_request
        .with(|pull| pull.as_ref().map(|pull| pull.base_ref.clone()))
        .unwrap_or_default();
    // As the merge box decides it: either of GitHub's words for conflicts.
    let conflicting = overview.mergeable == MergeableState::Conflicting
        || overview.merge_state == MergeState::Dirty;
    if conflicting {
        Some(Standing::new(Tone::Bad, format!("Conflicts with {base}")))
    } else if overview.mergeable == MergeableState::Mergeable {
        Some(Standing::new(
            Tone::Good,
            format!("No conflicts with {base}"),
        ))
    } else {
        None
    }
}

/// The menu also names the base branch.
fn merge_word(tone: Tone) -> &'static str {
    if tone == Tone::Bad {
        "Conflicts"
    } else {
        "No conflicts"
    }
}

/// A blocker takes precedence over pending work, then successful checks.
/// At equal severity prefer a review decision over a count of checks.
fn primary_status(
    review: Option<Standing>,
    checks: Option<Standing>,
    merge: Option<Standing>,
) -> Option<Standing> {
    [review, checks, merge]
        .into_iter()
        .flatten()
        .min_by_key(|status| match status.tone {
            Tone::Bad => 0,
            Tone::Waiting => 1,
            Tone::Good => 2,
        })
}

fn status_group(state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let checks = Memo::new(move |_| {
        checks_line_now(state).map(|line| (checks_standing(&line), line.text.clone()))
    });
    let review = kept_while_reading(state, move || {
        review_standing(state).map(|standing| (standing, review_said(state)))
    });
    let merge = kept_while_reading(state, move || {
        let resolves = crate::review::merge::may_merge(state)
            && !state
                .pull_request
                .with(|pull| pull.as_ref().is_some_and(|pull| pull.draft));
        merge_standing(state).map(|standing| (standing, resolves))
    });
    let status = Memo::new(move |_| {
        primary_status(
            review.get().map(|(standing, _)| standing),
            checks
                .get()
                .map(|((_, standing), text)| Standing::new(standing.tone, text)),
            merge
                .get()
                .map(|(standing, _)| Standing::new(standing.tone, merge_word(standing.tone))),
        )
    });
    let menu = move || {
        let mut menu = Menu::new();
        if let Some((standing, reviewers)) = review.get_untracked() {
            menu = menu.item(standing.says, |item| {
                let item = item
                    .icon(SidebarIcon::Unread)
                    .icon_tint(standing.tone.ink())
                    .enabled(false);
                if reviewers.is_empty() {
                    item
                } else {
                    item.note(reviewers)
                }
            });
        }
        let requestable = floem::reactive::Effect::untrack(|| {
            let key = request_target(state)?;
            state
                .requestable_reviewers
                .with(|all| all.get(&key).cloned().flatten())
        });
        if let Some(users) = requestable {
            menu = menu.submenu("Request review", |_| {
                reviewer_choices(state, backend.clone(), users).icon(SidebarIcon::Unread)
            });
        }
        if let Some((standing, resolves)) = merge.get_untracked() {
            let opens = resolves && standing.tone == Tone::Bad;
            menu = menu.item(standing.says, |item| {
                item.icon(SidebarIcon::Merge)
                    .icon_tint(standing.tone.ink())
                    .enabled(opens)
                    .action(move || crate::review::merge_button::open(state))
            });
        }
        if let Some(((icon, check), _)) = checks.get_untracked() {
            if !menu.is_empty() {
                menu = menu
                    .item(check.says, |item| {
                        item.icon(icon).icon_tint(check.tone.ink()).enabled(false)
                    })
                    .separator();
            }
            return checks_menu(state, menu);
        }
        menu
    };
    Stack::horizontal((
        Empty::new().style(move |s| {
            let tone =
                status.with(|status| status.as_ref().map(|v| v.tone).unwrap_or(Tone::Waiting));
            s.size(7.0, 7.0)
                .border_radius(4.0)
                .background(tone.ink()())
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
        Label::derived(move || status.get().map(|s| s.says).unwrap_or_default()).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .selectable(false)
                .text_ellipsis()
                .min_width(0.0)
                .pointer_events_none()
        }),
        sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle).style(|s| {
            s.size(10.0, 10.0)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
    ))
    .dropdown(menu)
    .debug_name("status group")
    .style(move |s| {
        reached_by_tab(s)
            .items_center()
            .min_width(0.0)
            .max_width(240.0)
            .height(26.0)
            .padding_horiz(6.0)
            .gap(6.0)
            .border_radius(theme::RADIUS)
            .hover(|s| {
                s.background(theme::canvas_hover())
                    .cursor(CursorStyle::Pointer)
            })
            .apply_if(status.with(Option::is_none), |s| s.hide())
    })
}

/// Where a check comes in the menu: what failed first, then what is still
/// running or waiting, then what passed, then the rest, skipped or of no
/// verdict.
fn check_rank(state: perch_core::CheckRunState) -> u8 {
    if state.is_failing() {
        0
    } else if state.is_pending() {
        1
    } else if state.is_passing() {
        2
    } else {
        3
    }
}

/// The forge's checks page for the head: the rollup's own link, else the
/// change request's checks or pipelines page.
fn checks_page(state: ReviewState, checks: Option<&Checks>) -> Option<String> {
    checks
        .and_then(|checks| checks.url.clone())
        .filter(|url| !url.is_empty())
        .or_else(|| {
            state.pull_request.with_untracked(|pull| {
                let pull = pull.as_ref()?;
                let subject = perch_core::SubjectKey::new(
                    pull.repo.clone(),
                    perch_core::ItemKind::PullRequest,
                    pull.number,
                );
                state
                    .target_web_url(
                        &pull.repo,
                        &perch_forge::WebUrlTarget::SubjectChecks(subject),
                    )
                    .or_else(|| {
                        let url = pull.html_url.trim_end_matches('/');
                        (!url.is_empty()).then(|| url.to_owned())
                    })
            })
        })
}

/// The menu the checks' glyph opens: every check, failed first, then running, then
/// passed, each with its glyph, its name and how it stands or how long it
/// took; picking one opens its run on github.com. A long list scrolls in
/// the menu. Last, the checks page on GitHub. Before GitHub has listed
/// the checks, the cached rollup has only its verdict, and the menu says
/// so over the way to GitHub.
fn checks_menu(state: ReviewState, menu: Menu) -> Menu {
    let checks = floem::reactive::Effect::untrack(|| crate::review::merge::current_checks(state));
    let page = checks_page(state, checks.as_deref());
    let mut menu = menu.max_height(CHECKS_MENU_HEIGHT);
    match checks.as_deref() {
        Some(checks) if !checks.runs.is_empty() => {
            let mut runs = checks.runs.clone();
            runs.sort_by_key(|check| check_rank(check.state));
            for check in runs {
                let (icon, ink) = crate::review::merge::check_icon(check.state);
                let status = crate::review::merge::check_status_label(&check);
                let url = check
                    .url
                    .clone()
                    .filter(|url| !url.is_empty())
                    .or_else(|| page.clone());
                menu = menu.item(crate::review::merge::check_label(&check), move |item| {
                    item.icon(icon)
                        .icon_tint(ink)
                        .icon_turns(icon == SidebarIcon::Refresh)
                        .detail(status)
                        .enabled(url.is_some())
                        .action(move || {
                            if let Some(url) = &url {
                                open_in_browser(url);
                            }
                        })
                });
            }
        }
        _ => {
            let loading = state.pull_request_overview_loading.get_untracked();
            let name = state.presentation().checks_label().to_lowercase();
            let says = if loading {
                format!("Loading the list of {name}…")
            } else {
                format!("The list of {name} hasn't loaded")
            };
            menu = menu.item(says, |item| item.enabled(false));
        }
    }
    if let Some(page) = page {
        // Under the list, in sight however long it runs.
        menu = menu.footer().item(
            format!(
                "Open {} on {}",
                state.presentation().checks_label().to_lowercase(),
                state.forge_name()
            ),
            move |item| {
                item.icon(SidebarIcon::External)
                    .action(move || open_in_browser(&page))
            },
        );
    }
    menu
}

/// Each reviewer's standing verdict on the pull request, in the order
/// they first gave one: their last, except that a comment after an
/// approval or a request for changes leaves that standing, as on GitHub.
/// The author's own comments are not reviews of it, and a pending review
/// is not given yet. The Reviewers row draws these.
fn verdicts<'a>(reviews: &'a [perch_core::Review], author: &str) -> Vec<(&'a str, &'a str)> {
    let mut reviews: Vec<_> = reviews
        .iter()
        .filter(|r| r.state != "PENDING" && r.user != author)
        .collect();
    reviews.sort_by_key(|r| r.submitted_at);
    let mut verdicts: Vec<(&str, &str)> = Vec::new();
    for r in reviews {
        match verdicts.iter_mut().find(|(user, _)| *user == r.user) {
            Some(mark) if r.state == "COMMENTED" && mark.1 != "COMMENTED" => {}
            Some(mark) => mark.1 = &r.state,
            None => verdicts.push((&r.user, &r.state)),
        }
    }
    verdicts
}

/// `read`, kept as it was for the same pull request while the overview
/// is read again: the overview is None meanwhile, and nothing should go
/// for the moment of each refresh. The state pill keeps its menu so, and
/// the bar its Merge.
pub(crate) fn kept_while_reading<T: Clone + PartialEq + 'static>(
    state: ReviewState,
    read: impl Fn() -> T + 'static,
) -> Memo<T> {
    let kept = Memo::new(
        move |prev: Option<&(Option<(perch_core::RepoKey, u64)>, T)>| {
            let pull = state
                .pull_request
                .with(|p| p.as_ref().map(|p| (p.repo.clone(), p.number)));
            // Only while it is open: one merged or closed meanwhile has
            // nothing left to keep.
            let open = state
                .pull_request
                .with(|p| p.as_ref().is_some_and(|p| p.is_open() && !p.merged));
            let reading = state.pull_request_overview_loading.get()
                && state.pull_request_overview.with(Option::is_none);
            let value = read();
            match prev {
                Some((was, kept)) if reading && open && *was == pull => (pull, kept.clone()),
                _ => (pull, value),
            }
        },
    );
    Memo::new(move |_| kept.with(|(_, value)| value.clone()))
}

/// `head → base`, for a pull request or a checkout.
fn branches_text(state: ReviewState) -> String {
    state
        .pull_request
        .with(|p| {
            p.as_ref()
                .map(|p| format!("{} → {}", p.head_ref, p.base_ref))
        })
        .or_else(|| {
            state.item.with(|i| {
                i.as_ref()
                    .and_then(|i| i.checkout.as_ref())
                    .map(|c| format!("{} → {}", c.branch, short_ref(&c.base_ref)))
            })
        })
        .unwrap_or_default()
}

fn branches(state: ReviewState) -> impl IntoView {
    Label::derived(move || branches_text(state))
        .debug_name("branches")
        .style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_family(theme::CODE_FONT_STACK.to_string())
                .color(theme::fg_muted())
                .padding_left(5.0)
                .text_ellipsis()
                .min_width(0.0)
                .selectable(false)
        })
}

/// The checkout on disk, if the item has one.
fn checkout_on_disk(state: ReviewState) -> Option<perch_core::ItemCheckout> {
    state.item.with(|item| {
        item.as_ref()
            .and_then(|i| i.checkout.clone())
            .filter(|c| c.on_disk)
    })
}

/// The tip on the worktree's warning: what waits for the reader to trust
/// the code, said once for all of them.
fn held_tip(kinds: &[perch_lsp::ServerKind]) -> String {
    match kinds {
        [] => String::new(),
        [kind] => perch_lsp::Status::Held.describe(*kind),
        _ => {
            let names = kinds
                .iter()
                .map(|kind| kind.name())
                .collect::<Vec<_>>()
                .join(" and ");
            format!("{names} wait for you to trust this code")
        }
    }
}

/// The worktree menu's rows about trusting `item`'s code, with `held` the
/// servers waiting for it: Trust and Start for the item, then, for each
/// server waiting, Always Trust it on everything in the item's repository,
/// and for each one trusted there already, Stop Trusting.
fn trust_rows(
    app: AppState,
    backend: &Rc<Backend>,
    item: &Item,
    held: &[perch_lsp::ServerKind],
) -> Vec<crate::ui::widgets::TrustRow> {
    let mut rows = Vec::new();
    if !held.is_empty() {
        let names = held
            .iter()
            .map(|kind| kind.name())
            .collect::<Vec<_>>()
            .join(" and ");
        let (backend, id) = (backend.clone(), item.id.clone());
        let start =
            Rc::new(move || crate::ui::toast::trust_and_start(app, &backend, &id, Vec::new()));
        rows.push((
            format!("Trust and Start {names}"),
            SidebarIcon::Check,
            start as Rc<dyn Fn()>,
        ));
    }
    let repo = &item.repo;
    for kind in perch_lsp::ServerKind::ALL {
        let trusted = app.trusts_everywhere(repo, kind);
        if !trusted && !held.contains(&kind) {
            continue;
        }
        let (label, icon) = match trusted {
            true => (
                format!("Stop Trusting {} in {}", kind.name(), repo.display_name()),
                SidebarIcon::Stop,
            ),
            false => (
                format!("Always Trust {} in {}", kind.name(), repo.display_name()),
                SidebarIcon::Repository,
            ),
        };
        let (backend, repo) = (backend.clone(), repo.clone());
        let flip = Rc::new(move || backend.trust_server_in_repo(&repo, kind, !trusted));
        rows.push((label, icon, flip as Rc<dyn Fn()>));
    }
    rows
}

/// What the worktree's menu ends with, after the ways to get there: Start
/// Work, where there is something to cut from, then putting the worktree
/// away. A worktree Perch made is removed. The backend closes the review
/// itself when the removal goes through, and the Items event that follows
/// closes the view; a refusal leaves everything as it was, with the
/// reason in the popup. One under a root is the reader's, which Perch
/// never touches: it is hidden from Worktrees instead, as its row's menu
/// does.
fn worktree_actions(
    app: AppState,
    state: ReviewState,
    backend: &Rc<Backend>,
    item: &Item,
    mut menu: Menu,
) -> Menu {
    if can_start_work(item) {
        use crate::review::start_work::{ask, Pending};
        let id = item.id.clone();
        menu = menu.separator().item("Start Work", move |entry| {
            entry
                .icon(SidebarIcon::Branch)
                .accelerator_for(Action::StartWork)
                .action(move || {
                    close_details(state, false);
                    ask(app, Pending::Item(id.clone()));
                })
        });
    }
    let put_away = match item.checkout.as_ref() {
        Some(checkout) if checkout.owned => Some("Remove Worktree"),
        Some(_) if !item.is_archived() => Some("Hide"),
        _ => None,
    };
    if let Some(label) = put_away {
        let (backend, id) = (backend.clone(), item.id.clone());
        menu = menu.separator().item(label, move |entry| {
            entry.icon(SidebarIcon::Archive).action(move || {
                backend.archive_item(&id);
            })
        });
    }
    menu
}

/// Strip Perch's `owner__repo__` prefix from an owned worktree directory name,
/// matching `perch_git::Store`'s branch sanitization.
fn short_worktree_name(dir_name: &str, branch: &str) -> String {
    let mut sanitized = String::with_capacity(branch.len());
    let mut prev_dot = false;
    for ch in branch.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            ch
        } else {
            '-'
        };
        if mapped == '.' && prev_dot {
            sanitized.pop();
            sanitized.push('-');
            prev_dot = false;
        } else {
            prev_dot = mapped == '.';
            sanitized.push(mapped);
        }
    }
    let sanitized = sanitized.trim_matches(['-', '.']);
    if !sanitized.is_empty() && dir_name.ends_with(&format!("__{sanitized}")) {
        sanitized.to_string()
    } else {
        dir_name.to_string()
    }
}

/// The worktree's directory name, and a menu of ways to get there, and
/// of what can be done with it: see `worktree_actions`.
///
/// This is what makes the checkout a place rather than a cache: the name
/// on screen is the name in the Finder and in a shell.
///
/// While a language server waits for the reader to trust the code, a
/// warning sits by the name and the menu starts with Trust and Start, and
/// Always Trust for each server waiting. The toast that asked goes once it
/// is closed; this stays while they wait. A server trusted on everything
/// in the repository has Stop Trusting there instead.
fn directory(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // Read by the warning's style, not the container's key: a key on the
    // statuses would rebuild the chip with every one a server sends.
    let held = Memo::new(move |_| state.lsp_status.with(|s| s.held()));
    dyn_container(
        move || checkout_on_disk(state),
        move |checkout| {
            let Some(checkout) = checkout else {
                return Empty::new().into_any();
            };
            let name = checkout
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let name = if checkout.owned {
                short_worktree_name(&name, &checkout.branch)
            } else {
                name
            };
            let path = checkout.path.clone();
            // Read as the menu opens, for the item open then.
            let menu_backend = backend.clone();
            let actions_backend = backend.clone();
            let trust = move || match state.item.get_untracked() {
                Some(item) => trust_rows(
                    app,
                    &menu_backend,
                    &item,
                    &state.lsp_status.with_untracked(|s| s.held()),
                ),
                None => Vec::new(),
            };
            // The notice's caution colour, as the pill over the rows has it.
            let warning = tip_with(
                sidebar_glyph(SidebarIcon::Warning, theme::notice_fg)
                    .style(|s| s.size(12.0, 12.0).pointer_events_none()),
                move || held.with_untracked(|kinds| held_tip(kinds)),
            );

            let full_path = path.display().to_string();
            let menu = Stack::horizontal((
                Label::derived(move || name.clone()).style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .font_family(theme::CODE_FONT_STACK.to_string())
                        .color(theme::fg_muted())
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_grow(1.0_f32)
                        .pointer_events_none()
                }),
                Container::new(warning)
                    .debug_name("untrusted")
                    .style(move |s| {
                        s.margin_left(6.0)
                            .flex_shrink(0.0_f32)
                            .apply_if(held.with(Vec::is_empty), |s| s.hide())
                    }),
                sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle).style(|s| {
                    s.size(10.0, 10.0)
                        .margin_left(5.0)
                        .flex_shrink(0.0_f32)
                        .pointer_events_none()
                }),
            ))
            .dropdown(move || {
                let menu = worktree_menu(app, path.clone(), trust());
                match state.item.get_untracked() {
                    Some(item) => worktree_actions(app, state, &actions_backend, &item, menu),
                    None => menu,
                }
            })
            .debug_name("worktree menu")
            .style(|s| {
                reached_by_tab(s)
                    .items_center()
                    .width_full()
                    .height(26.0)
                    .padding_horiz(5.0)
                    .border_radius(theme::RADIUS)
                    .min_width(0.0)
                    .selectable(false)
                    .hover(|s| {
                        s.background(theme::canvas_hover())
                            .cursor(CursorStyle::Pointer)
                    })
            });
            tip(menu, full_path)
                .style(|s| s.width_full().min_width(0.0))
                .into_any()
        },
    )
    // Hidden with no worktree, so Start Work starts the row and not a
    // gap after nothing.
    .style(move |s| {
        s.min_width(0.0)
            .flex_grow(1.0_f32)
            .apply_if(checkout_on_disk(state).is_none(), |s| s.hide())
    })
}

/// Lines added and removed on the branch, from the pull request or the
/// checkout.
fn churn_of(state: ReviewState) -> Option<(u32, u32)> {
    state
        .pull_request
        .with(|p| p.as_ref().map(|p| (p.additions, p.deletions)))
        .or_else(|| {
            state.item.with(|i| {
                i.as_ref()
                    .and_then(|i| i.checkout.as_ref())
                    .and_then(|c| c.churn)
            })
        })
}

fn churn(state: ReviewState) -> impl IntoView {
    let has_churn = Memo::new(move |_| churn_of(state).is_some());
    dyn_container(
        move || has_churn.get(),
        move |has| {
            if has {
                churn_labels(
                    move || churn_of(state).map(|c| c.0).unwrap_or(0),
                    move || churn_of(state).map(|c| c.1).unwrap_or(0),
                )
                .into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .style(move |s| {
        s.flex_shrink(0.0_f32)
            .apply_if(!has_churn.get(), |s| s.hide())
    })
}

/// How the worktree stands against the pull request when they're at
/// different commits: `3 unpushed`, `2 behind PR`, both, or that the
/// pull request's head isn't here. Absent when they match.
fn divergence_of(state: ReviewState) -> Option<String> {
    state
        .item
        .with(|i| i.as_ref().and_then(|i| i.divergence()).map(|d| d.label()))
}

fn divergence(state: ReviewState) -> impl IntoView {
    Label::derived(move || divergence_of(state).unwrap_or_default())
        .debug_name("divergence")
        .style(move |s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::draft_yellow())
                .flex_shrink(0.0_f32)
                .selectable(false)
                .apply_if(divergence_of(state).is_none(), |s| s.hide())
        })
}

/// Whether the worktree has commits a pull request the reader may push to
/// lacks, and nothing the pull request has that the worktree doesn't: a
/// push that needs no force.
pub(crate) fn can_push(app: AppState, state: ReviewState) -> bool {
    let viewer = app
        .review_repo(state)
        .and_then(|repo| app.account_for_repo(&repo));
    state.item.with(|item| {
        item.as_ref().is_some_and(|item| {
            state.pull_request_overview.with(|overview| {
                crate::items::may_push_pull(item, viewer.as_ref(), overview.as_deref())
            }) && item
                .divergence()
                .is_some_and(|d| d.ahead.is_some_and(|a| a > 0) && d.behind == Some(0))
        })
    })
}

/// Push the item's branch to its pull request, as Push does here and in
/// the merge box.
pub(crate) fn push(state: ReviewState, backend: &Backend) {
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    state.push_pending.set(true);
    state.push_error.set(None);
    backend.push_branch(&item_id);
}

/// Whether Update branch can bring the worktree to its pull request: the
/// worktree is on the pull request's branch (or is Perch's own review
/// checkout for it) and has nothing the pull request lacks, or the pull
/// request's head isn't here to tell.
pub(crate) fn can_update(state: ReviewState) -> bool {
    let forge = state.forge_kind();
    state.item.with(|item| {
        item.as_ref().is_some_and(|item| {
            (on_pull_branch(item) || is_review_checkout(item, forge))
                && item
                    .divergence()
                    .is_some_and(|d| d.ahead.is_none_or(|a| a == 0))
        })
    })
}

/// Whether Rebase can bring the worktree and its pull request together:
/// the worktree is on the pull request's branch and each has commits the
/// other lacks, so neither Push nor Update branch can.
pub(crate) fn can_rebase(state: ReviewState) -> bool {
    state.item.with(|item| {
        item.as_ref().is_some_and(|item| {
            on_pull_branch(item)
                && item.divergence().is_some_and(|d| {
                    d.ahead.is_some_and(|a| a > 0) && d.behind.is_some_and(|b| b > 0)
                })
        })
    })
}

/// Whether the item's worktree is on disk and on its pull request's branch.
fn on_pull_branch(item: &Item) -> bool {
    item.checkout
        .as_ref()
        .zip(item.pull_request())
        .is_some_and(|(c, pr)| c.on_disk && c.branch == pr.head_ref)
}

/// Whether the item's worktree on disk is Perch's own review checkout
/// (`perch/pr-N` or `perch/mr-N`) in its managed clone.
pub(crate) fn is_review_checkout(item: &Item, forge: Option<perch_core::ForgeKind>) -> bool {
    item.checkout
        .as_ref()
        .zip(item.pull_request())
        .is_some_and(|(c, pr)| {
            c.on_disk
                && c.owned
                && c.source.is_none()
                && c.branch
                    == perch_engine::backend::change_checkout_branch(
                        forge,
                        pr.number,
                        Some(&c.branch),
                    )
        })
}

/// Fetch the pull request's head into the worktree and fast-forward to
/// it, as Update branch does here and in the merge box.
pub(crate) fn update(state: ReviewState, backend: &Backend) {
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    state.update_pending.set(true);
    state.update_error.set(None);
    backend.update_branch(&item_id);
}

/// Replay the worktree's own commits on the pull request's head, as
/// Rebase does here, in the notice and in the merge box. Nothing is
/// pushed: Push does that after.
pub(crate) fn rebase(state: ReviewState, backend: &Backend) {
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    state.rebase_pending.set(true);
    state.update_error.set(None);
    backend.rebase_branch(&item_id);
}

/// Push, beside `3 unpushed`, and what stopped the last one.
fn push_button(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    branch_button(
        state,
        ("Push", "Pushing…", "push-branch"),
        state.push_pending,
        state.push_error,
        move || can_push(app, state),
        move || push(state, &backend),
    )
}

/// Update branch, beside `PR head not fetched` or `2 behind PR`, and what
/// stopped the last one.
fn update_button(state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    branch_button(
        state,
        ("Update branch", "Updating…", "update-branch"),
        state.update_pending,
        state.update_error,
        move || can_update(state),
        move || update(state, &backend),
    )
}

/// Rebase, beside `1 unpushed · 12 behind PR`, and what stopped the last
/// one.
fn rebase_button(state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    branch_button(
        state,
        ("Rebase", "Rebasing…", "rebase-branch"),
        state.rebase_pending,
        state.update_error,
        move || can_rebase(state),
        move || rebase(state, &backend),
    )
}

/// A button on the Branch row that brings the worktree and the pull
/// request together, shown while it can or while it's at it, and the
/// error it last ended in.
fn branch_button(
    state: ReviewState,
    (label, pending_label, id): (&'static str, &'static str, &'static str),
    pending: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    can: impl Fn() -> bool + 'static,
    act: impl Fn() + 'static,
) -> impl IntoView {
    let shown = Memo::new(move |_| can() || pending.get());
    Stack::horizontal((
        crate::ui::widgets::action_button(
            move || {
                if pending.get() {
                    pending_label.to_string()
                } else {
                    label.to_string()
                }
            },
            id,
            false,
            move || !pending.get() && !state.offline.get(),
            act,
        )
        .style(|s| s.height(26.0).border(0.0).padding_horiz(6.0)),
        Label::derived(move || error.get().unwrap_or_default())
            .debug_name(format!("{id}-error"))
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::closed())
                    .min_width(0.0)
                    .text_ellipsis()
                    .apply_if(error.with(Option::is_none), |s| s.hide())
            }),
    ))
    .style(move |s| {
        s.items_center()
            .gap(6.0)
            .min_width(0.0)
            .apply_if(!shown.get(), |s| s.hide())
    })
}

fn churn_labels(
    additions: impl Fn() -> u32 + 'static,
    deletions: impl Fn() -> u32 + 'static,
) -> impl IntoView {
    Stack::horizontal((
        Label::derived(move || format!("+{}", additions())).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::status_added())
        }),
        Label::derived(move || format!("-{}", deletions())).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::status_deleted())
                .margin_left(6.0)
        }),
    ))
    .debug_name("churn")
    .style(|s| s.items_center().flex_shrink(0.0_f32).selectable(false))
}

// ---------------------------------------------------------------------
// The notices over the rows
// ---------------------------------------------------------------------

/// The way back from a retained snapshot, and the notice, on one line
/// over the rows. Hidden when there is neither, so the rows start where
/// the title's gap ends.
fn notices(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let present =
        move || state.historical_review.with(Option::is_some) || notice_text(state).is_some();
    Stack::horizontal((
        snapshot_banner(app, state, backend.clone()),
        notice(app, state, backend),
    ))
    .debug_name("summary notices")
    .style(move |s| {
        s.items_center()
            .width_full()
            .min_width(0.0)
            .col_gap(theme::SUMMARY_GAP)
            .height(theme::SUMMARY_ROW)
            .apply_if(!present(), |s| s.hide())
    })
}

/// `Review #N snapshot · read-only`, and Back to current beside it. Over
/// the rows on Conversation, and in the tab bar on Code.
pub fn snapshot_banner(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    dyn_container(
        move || state.historical_review.get(),
        move |review| match review {
            Some(review) => Stack::horizontal((
                Label::derived(move || {
                    format!("Review #{} snapshot · read-only", review.group.number)
                })
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg_muted())
                        .selectable(false)
                }),
                back_to_current(app, state, backend.clone()),
            ))
            .debug_name("snapshot banner")
            .style(|s| {
                s.height(24.0)
                    .items_center()
                    .gap(7.0)
                    .padding_horiz(8.0)
                    .background(theme::badge_bg())
                    .border_radius(theme::RADIUS)
            })
            .into_any(),
            None => Empty::new().into_any(),
        },
    )
    .style(move |s| {
        s.flex_shrink(0.0_f32)
            .apply_if(state.historical_review.with(Option::is_none), |s| s.hide())
    })
}

/// Back to current: the item as it is now, in place of the snapshot.
pub fn back_to_current(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    Label::derived(|| "Back to current".to_string())
        .on_event_stop(el::Click, move |_, _| {
            if let Some(item_id) = state
                .item
                .with_untracked(|item| item.as_ref().map(|item| item.id.clone()))
            {
                let navigation_id = backend.open_item(&item_id);
                app.begin_item_review(state, "Reading the current files", &item_id, navigation_id);
            }
        })
        .debug_name("back to current")
        .style(|s| {
            clickable(s)
                .height(20.0)
                .items_center()
                .padding_horiz(6.0)
                .font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .background(theme::canvas())
                .border_radius(theme::RADIUS)
                .flex_shrink(0.0_f32)
                .selectable(false)
        })
}

/// Why the files on screen may not be the pull request's latest.
///
/// Three cases, one shape: the pull request moved while the worktree had
/// work in it, it moved while the worktree had commits of its own (the
/// two diverged), or it could not be fetched at all. Diverged offers
/// Rebase; the others offer Check again, which opens the item as a click
/// on its row does: once the work is pushed or discarded, or GitHub
/// answers, that catches up.
///
/// A commit, the index or a run on Code is no case: the language servers
/// are given each file as it shows.
fn notice_text(state: ReviewState) -> Option<String> {
    notice_lines(state).map(|(text, _, _)| text)
}

/// What the notice's button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeAction {
    CheckAgain,
    Rebase,
}

/// The notice, the longer account its tip gives on hover, and its
/// button. The notice is cut from the end, so it leads with what
/// happened.
fn notice_lines(state: ReviewState) -> Option<(String, String, NoticeAction)> {
    let change = state.presentation().change_request_name();
    if let Some(head) = state.stale_head.get() {
        let sha = crate::review::timeline::short_sha(&head);
        let counts = state.item.with(|i| {
            i.as_ref()
                .and_then(|i| i.divergence())
                .and_then(|d| d.ahead.zip(d.behind))
        });
        if let Some((ahead, behind)) = counts.filter(|_| can_rebase(state)) {
            let commits = |n: u32| {
                if n == 1 {
                    "1 commit".to_string()
                } else {
                    format!("{n} commits")
                }
            };
            return Some((
                format!("Not updated to {sha}: branch has diverged"),
                format!(
                    "The {change} has {} this worktree lacks, up to {sha}, \
                     and the worktree has {} the {change} lacks. Neither \
                     can simply move to the other. Rebase puts the worktree's \
                     {} on top of {sha}, here in the worktree; Push then \
                     sends {}.",
                    commits(behind),
                    commits(ahead),
                    if ahead == 1 { "commit" } else { "commits" },
                    if ahead == 1 { "it" } else { "them" },
                ),
                NoticeAction::Rebase,
            ));
        }
        return Some((
            format!("Not updated to {sha}: worktree has local work"),
            format!(
                "New commits were pushed to this {change}, up to {sha}. \
                 Perch left them out because the worktree has uncommitted \
                 changes or commits of its own, and checking them out would \
                 lose that work. The files here are the worktree as it is. \
                 To get the new commits, push or discard that work, then \
                 click Check again."
            ),
            NoticeAction::CheckAgain,
        ));
    }
    if state.offline.get() {
        return Some((
            "Offline; showing the checkout as it was last left".to_string(),
            format!(
                "The forge could not be reached, so the {change} was not \
             fetched. The files here are the worktree as it was last left, \
             and may be behind the {change}. Choose Check again to retry."
            ),
            NoticeAction::CheckAgain,
        ));
    }
    None
}

/// The notice as a pill, over the rows on Conversation and in the tab
/// bar on Code. It gives way, as the branches and the worktree name do:
/// it is a sentence, and its start says what it is about. Check again
/// does not give way. Hidden when there is nothing to say.
pub fn notice(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // It reads the item, which is written far more often than it changes.
    let lines = Memo::new(move |_| notice_lines(state));
    dyn_container(
        move || lines.get(),
        move |lines| {
            let Some((text, why, action)) = lines else {
                return Empty::new().into_any();
            };
            let words = Stack::horizontal((
                sidebar_glyph(SidebarIcon::Warning, theme::notice_fg)
                    .style(|s| s.size(13.0, 13.0).margin_right(6.0).flex_shrink(0.0_f32)),
                Label::derived(move || text.clone()).style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::notice_fg())
                        .text_ellipsis()
                        .min_width(0.0)
                }),
            ))
            .style(|s| s.items_center().min_width(0.0));
            // The tip wraps the words, so it gives way too.
            let words = tip(words, why).style(|s| s.min_width(0.0).flex_shrink(1.0_f32));
            let button = match action {
                NoticeAction::CheckAgain => check_again(app, state, backend.clone()).into_any(),
                NoticeAction::Rebase => rebase_in_notice(state, backend.clone()).into_any(),
            };
            Stack::horizontal((words, button))
                .style(|s| {
                    s.items_center()
                        .height(22.0)
                        .padding_left(9.0)
                        .padding_right(2.0)
                        .max_width(460.0)
                        .min_width(0.0)
                        .background(theme::notice_bg())
                        .border(1.0)
                        .border_color(theme::notice_border())
                        .border_radius(theme::RADIUS)
                        .selectable(false)
                })
                .into_any()
        },
    )
    .debug_name("item notice")
    .style(move |s| {
        s.min_width(0.0)
            .flex_shrink(1.0_f32)
            .apply_if(notice_text(state).is_none(), |s| s.hide())
    })
}

/// Rebase, in the notice of a diverged branch: as Rebase on the Branch
/// row, which shows what stopped it.
fn rebase_in_notice(state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    notice_button(
        move || {
            if state.rebase_pending.get() {
                "Rebasing…"
            } else {
                "Rebase"
            }
            .to_string()
        },
        move || {
            if !state.rebase_pending.get_untracked() && !state.offline.get_untracked() {
                rebase(state, &backend);
            }
        },
    )
    .debug_name("rebase in notice")
}

/// Check again: the item opened again, as a click on its row does, which
/// fetches the pull request and moves a clean worktree to its head.
fn check_again(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    notice_button(
        || "Check again".to_string(),
        move || {
            if let Some(item_id) = state
                .item
                .with_untracked(|item| item.as_ref().map(|item| item.id.clone()))
            {
                let navigation_id = backend.open_item(&item_id);
                app.begin_item_review(
                    state,
                    crate::ui::open_box::reading(ItemKind::PullRequest, state.forge_kind()),
                    &item_id,
                    navigation_id,
                );
            }
        },
    )
    .debug_name("check again")
}

/// The notice's one button, at the end of the pill.
fn notice_button(label: impl Fn() -> String + 'static, act: impl Fn() + 'static) -> Label {
    Label::derived(label)
        .on_event_stop(el::Click, move |_, _| act())
        .style(|s| {
            clickable(s)
                .height(18.0)
                .items_center()
                .margin_left(8.0)
                .padding_horiz(6.0)
                .font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .background(theme::canvas())
                .border_radius(theme::RADIUS)
                .flex_shrink(0.0_f32)
                .selectable(false)
        })
}

// ---------------------------------------------------------------------
// What GitHub says
// ---------------------------------------------------------------------

/// What GitHub says about the item, read once from the signals so the
/// rows rebuild when any of it changes and not when the signals are
/// merely written.
#[derive(Debug, Clone, PartialEq, Default)]
struct GitHubData {
    /// Who opened it, their avatar, and when, once the discussion says.
    author: Option<(String, String, Option<jiff::Timestamp>)>,
    /// Login, avatar, and the state of their latest review if they have
    /// given one.
    reviewers: Vec<(String, String, Option<String>)>,
    labels: Vec<perch_core::Label>,
    assignees: Vec<String>,
    milestone: Option<String>,
    /// The issues a pull request's description says it closes.
    closes: Vec<u64>,
}

impl GitHubData {
    /// Whether GitHub says anything the details have a row for.
    fn has_details(&self) -> bool {
        !(self.reviewers.is_empty()
            && self.labels.is_empty()
            && self.assignees.is_empty()
            && self.milestone.is_none()
            && self.closes.is_empty())
    }
}

fn github_data(state: ReviewState) -> GitHubData {
    let mut data = GitHubData::default();
    if let Some(pr) = state.pull_request.get() {
        let opened = state
            .discussion
            .with(|d| d.as_ref().and_then(|d| d.opened_at));
        data.author = Some((
            pr.author_login.clone(),
            pr.author_avatar_url.clone(),
            opened,
        ))
        .filter(|(login, ..)| !login.is_empty());
        for r in &pr.requested_reviewers {
            data.reviewers
                .push((r.login.clone(), r.avatar_url.clone(), None));
        }
        state.discussion.with(|d| {
            let Some(d) = d else { return };
            for (user, verdict) in verdicts(&d.reviews, &pr.author_login) {
                match data.reviewers.iter_mut().find(|(login, ..)| login == user) {
                    Some(mark) => mark.2 = Some(verdict.to_string()),
                    None => data.reviewers.push((
                        user.to_string(),
                        avatar_url_for(state, user),
                        Some(verdict.to_string()),
                    )),
                }
            }
            if state.supports(perch_forge::ForgeCapabilities::ISSUES) {
                data.closes = closes(&d.body);
            }
        });
        data.milestone = pr.milestone.clone();
        data.labels = pr.labels.clone();
        data.assignees = pr.assignees.clone();
    }
    if let Some(issue) = state.issue.get() {
        data.author = Some((
            issue.author_login.clone(),
            issue.author_avatar_url.clone(),
            issue.created_at,
        ))
        .filter(|(login, ..)| !login.is_empty());
        data.labels = issue.labels.clone();
        data.assignees = issue.assignees.clone();
    }
    data
}

/// Avatar, login, and when it was opened, as the reviewers are drawn; on
/// the description's byline, a size up, the login a step stronger.
fn author_view(
    app: AppState,
    (login, url, opened): (String, String, Option<jiff::Timestamp>),
    byline: bool,
) -> impl IntoView {
    let (text, face) = if byline {
        (theme::TEXT_META, theme::DESCRIPTION_AVATAR)
    } else {
        (theme::TEXT_BADGE, theme::SUMMARY_AVATAR)
    };
    let seed = login.clone();
    // A memo, so the label is set again only when its text changes, not
    // on every tick of the clock.
    let opened_text = Memo::new(move |_| {
        opened
            .map(|at| format!("opened {}", timefmt::relative(at, app.now.get())))
            .unwrap_or_default()
    });
    Stack::horizontal((
        avatar(app, move || url.clone(), face, seed)
            .style(move |s| s.margin_right(if byline { 6.0 } else { 5.0 })),
        name_label(
            move || Name::Login(login.clone()),
            move |s| {
                s.font_size(text)
                    .color(theme::fg_muted())
                    .apply_if(byline, |s| s.font_weight(theme::weight_emphasis()))
            },
        ),
        Label::derived(move || opened_text.get())
            .debug_name("opened")
            .style(move |s| {
                s.font_size(text)
                    .color(theme::fg_subtle())
                    .margin_left(6.0)
                    .selectable(false)
                    .apply_if(opened.is_none(), |s| s.hide())
            }),
    ))
    .debug_name("author")
    .style(|s| s.items_center().min_width(0.0))
}

/// Avatar, login, and the verdict's glyph after it for a review given.
fn reviewers_view(
    app: AppState,
    reviewers: Vec<(String, String, Option<String>)>,
) -> impl IntoView {
    Stack::horizontal_from_iter(reviewers.into_iter().map(move |(login, url, verdict)| {
        let seed = login.clone();
        Stack::horizontal((
            avatar(app, move || url.clone(), theme::SUMMARY_AVATAR, seed)
                .style(|s| s.margin_right(5.0)),
            name_label(
                move || Name::Login(login.clone()),
                |s| s.font_size(theme::TEXT_BADGE).color(theme::fg_muted()),
            ),
            match verdict {
                Some(state) => {
                    let review = perch_core::Review {
                        viewer_can_update: false,
                        remote_id: None,
                        handle: None,
                        reactions: Default::default(),
                        id: 0,
                        user: String::new(),
                        user_avatar_url: String::new(),
                        body: String::new(),
                        state,
                        submitted_at: None,
                        html_url: String::new(),
                    };
                    let (icon, color) = verdict_glyph(&review);
                    sidebar_glyph(icon, color)
                        .style(|s| s.size(12.0, 12.0).margin_left(4.0))
                        .into_any()
                }
                None => Empty::new().into_any(),
            },
        ))
        .style(|s| s.items_center())
    }))
    .style(|s| {
        s.items_center()
            .flex_wrap(floem::taffy::FlexWrap::Wrap)
            .gap(10.0)
    })
}

/// Who has an active review request on the open pull request.
fn requested_reviewers_of(state: ReviewState) -> Vec<perch_core::Reviewer> {
    state.pull_request.with_untracked(|pr| {
        pr.as_ref()
            .map(|pr| pr.requested_reviewers.clone())
            .unwrap_or_default()
    })
}

/// Who has already submitted a review on the pull request (so they can be
/// re-requested easily from the Request menu).
fn past_reviewers_of(state: ReviewState) -> Vec<String> {
    let author = pull_request_author(state).unwrap_or_default();
    state
        .discussion
        .with_untracked(|d| {
            d.as_ref().map(|d| {
                verdicts(&d.reviews, &author)
                    .into_iter()
                    .map(|(user, _)| user.to_string())
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// The pull request's author login, who GitHub forbids requesting to review.
fn pull_request_author(state: ReviewState) -> Option<String> {
    state
        .pull_request
        .with_untracked(|p| p.as_ref().map(|p| p.author_login.clone()))
        .filter(|login| !login.is_empty())
}

/// Request, after the reviewers: a menu of who can be requested to review.
fn request_reviewer_button(
    state: ReviewState,
    backend: Rc<Backend>,
    requestable: Memo<Option<Arc<Vec<MentionableUser>>>>,
) -> impl IntoView {
    menu_chip(None, "Request review", "request reviewer menu", move || {
        reviewer_choices(
            state,
            backend.clone(),
            requestable.get_untracked().unwrap_or_default(),
        )
    })
}

/// Both the status menu and the details use the same permissions, search
/// and optimistic selection behavior.
fn reviewer_choices(
    state: ReviewState,
    backend: Rc<Backend>,
    users: Arc<Vec<MentionableUser>>,
) -> Menu {
    let author = state.pull_request.with_untracked(|p| {
        p.as_ref().map(|pr| {
            pr.author_account
                .as_deref()
                .and_then(perch_core::BitbucketAccount::id)
                .unwrap_or(&pr.author_login)
                .to_owned()
        })
    });
    let item = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| (i.id.clone(), i.subject_repo().clone())));
    let Some((item_id, repo)) = item else {
        return Menu::new();
    };
    let backend = backend.clone();
    let write_backend = backend.clone();
    let target = item_id.clone();
    let set: Rc<dyn Fn(String, bool)> = Rc::new(move |id, request| {
        if state.is_item(&target) {
            write_backend.set_requested_reviewer(&target, &id, request);
        }
    });
    let requested = requested_reviewers_of(state);
    if state
        .forge_kind()
        .is_some_and(perch_core::ForgeKind::supports_workspace_reviewer_search)
    {
        // Keep optimistic selections while changing the search text, until
        // this menu closes and the forge's confirmed reviewers take over.
        let known_reviewers: Rc<
            std::cell::RefCell<std::collections::HashMap<String, perch_core::Reviewer>>,
        > = Rc::new(std::cell::RefCell::new(
            requested
                .iter()
                .map(|user| (user.reviewer_id().to_owned(), user.clone()))
                .collect(),
        ));
        let selected = Rc::new(std::cell::RefCell::new(requested));
        return Menu::search("Search workspace reviewers", move |input| {
            if !state.is_item(&item_id) {
                return Menu::new();
            }
            let matches =
                state
                    .mentions
                    .reviewer_matches(state, backend.clone(), &item_id, &repo, input);
            let empty_text = if matches.is_none() {
                "Searching workspace…"
            } else {
                "No matches"
            };
            let mut candidates = (*users).clone();
            if let Some(matches) = matches {
                candidates.extend(matches.iter().cloned());
            }
            candidates.retain(|user| {
                user.bitbucket_account
                    .as_ref()
                    .and_then(perch_core::BitbucketAccount::id)
                    .is_some()
            });
            {
                let mut known = known_reviewers.borrow_mut();
                for user in &candidates {
                    known.insert(
                        user.reviewer_id().to_owned(),
                        perch_core::Reviewer {
                            login: user.login.clone(),
                            avatar_url: user.avatar_url.clone(),
                            bitbucket_account: user.bitbucket_account.clone(),
                        },
                    );
                }
            }
            let users_for_menu = Rc::new(candidates);
            let known = known_reviewers.clone();
            let selection = selected.clone();
            let set = set.clone();
            let current = selection.borrow().clone();
            let choose = Rc::new(move |id: String, request: bool| {
                let mut selected = selection.borrow_mut();
                selected.retain(|user| user.reviewer_id() != id);
                if request {
                    if let Some(user) = known.borrow().get(&id).cloned() {
                        selected.push(user);
                    }
                }
                set(id, request);
            });
            request_reviewer_menu(
                author.as_deref(),
                &current,
                &[],
                &users_for_menu,
                true,
                choose,
            )
            .empty_text(empty_text)
        });
    }
    request_reviewer_menu(
        author.as_deref(),
        &requested,
        &past_reviewers_of(state),
        &users,
        false,
        set,
    )
}

/// The Request menu: currently requested reviewers first, then past
/// reviewers on the pull request, then GitHub's suggested reviewers and
/// the repository's assignable users, excluding the pull request's
/// author. Each row is checked while currently requested; picking one
/// requests or cancels their review and leaves the menu up for the next.
/// GitHub lets fifteen reviewers be requested at most, so with fifteen
/// the rest are greyed.
fn request_reviewer_menu(
    author: Option<&str>,
    requested: &[perch_core::Reviewer],
    past_reviewers: &[String],
    users: &[MentionableUser],
    cloud: bool,
    set: Rc<dyn Fn(String, bool)>,
) -> Menu {
    let equal = |a: &str, b: &str| {
        if cloud {
            a == b
        } else {
            a.eq_ignore_ascii_case(b)
        }
    };
    let mut people = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let candidates = requested
        .iter()
        .filter(|r| {
            !cloud
                || r.bitbucket_account
                    .as_ref()
                    .and_then(perch_core::BitbucketAccount::id)
                    .is_some()
        })
        .map(|r| (r.reviewer_id(), r.login.as_str()))
        .chain(past_reviewers.iter().map(|s| (s.as_str(), s.as_str())))
        .chain(users.iter().map(|u| (u.reviewer_id(), u.login.as_str())));
    for (id, login) in candidates {
        if id.is_empty()
            || author.is_some_and(|a| equal(a, id))
            || !seen.insert(if cloud {
                id.to_owned()
            } else {
                id.to_ascii_lowercase()
            })
        {
            continue;
        }
        let name = users
            .iter()
            .find(|u| equal(u.reviewer_id(), id))
            .and_then(|u| u.name.clone());
        people.push((id.to_owned(), login.to_owned(), name));
    }
    let mut duplicate_logins = std::collections::HashSet::new();
    if cloud {
        let mut logins = std::collections::HashSet::new();
        for (_, login, _) in &people {
            if !logins.insert(login.to_lowercase()) {
                duplicate_logins.insert(login.to_lowercase());
            }
        }
    }
    let menu = Menu::new()
        .filter("Filter reviewers")
        .most_checked(perch_core::MAX_REVIEWERS);
    people.into_iter().fold(menu, |menu, (id, login, name)| {
        let on = requested.iter().any(|r| equal(r.reviewer_id(), &id));
        let name = if duplicate_logins.contains(&login.to_lowercase()) {
            Some(name.map_or_else(|| id.clone(), |name| format!("{name} · {id}")))
        } else {
            name
        };
        let set = set.clone();
        menu.item(login.clone(), move |item| {
            let item = item
                .checked(on)
                .toggle(move |request| set(id.clone(), request));
            match name {
                Some(name) => item.detail(name),
                None => item,
            }
        })
    })
}

/// Avatar and login of each assignee. GitHub names an assignee by login
/// alone, so the face is whichever one the item already has for them: as
/// its author, a reviewer or a commenter, or in the Assign menu.
fn assignees(
    app: AppState,
    state: ReviewState,
    logins: Vec<String>,
    assignable: Memo<Option<Arc<Vec<MentionableUser>>>>,
) -> impl IntoView {
    Stack::horizontal_from_iter(logins.into_iter().map(move |login| {
        let seed = login.clone();
        let face = login.clone();
        let url = move || {
            // Read untracked there; a comment's face may come later.
            state.discussion.track();
            state.issue_comments.track();
            Some(avatar_url_for(state, &face))
                .filter(|u| !u.is_empty())
                .or_else(|| {
                    assignable.with(|users| {
                        users
                            .as_ref()?
                            .iter()
                            .find(|u| u.login == face)
                            .map(|u| u.avatar_url.clone())
                    })
                })
                .unwrap_or_default()
        };
        Stack::horizontal((
            avatar(app, url, theme::SUMMARY_AVATAR, seed).style(|s| s.margin_right(5.0)),
            name_label(
                move || Name::Login(login.clone()),
                |s| s.font_size(theme::TEXT_BADGE).color(theme::fg_muted()),
            ),
        ))
        .style(|s| s.items_center())
    }))
    .style(|s| {
        s.items_center()
            .flex_wrap(floem::taffy::FlexWrap::Wrap)
            .gap(10.0)
    })
}

/// Who the open issue or pull request is assigned to.
fn assignees_of(state: ReviewState) -> Vec<String> {
    state
        .pull_request
        .with_untracked(|p| p.as_ref().map(|p| p.assignees.clone()))
        .or_else(|| {
            state
                .issue
                .with_untracked(|i| i.as_ref().map(|i| i.assignees.clone()))
        })
        .unwrap_or_default()
}

/// Assign, after the assignees: a menu of who can be.
fn assign_button(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    assignable: Memo<Option<Arc<Vec<MentionableUser>>>>,
) -> impl IntoView {
    menu_chip(None, "Assign", "assign menu", move || {
        let users = assignable.get_untracked().unwrap_or_default();
        let viewer = app.review_viewer(state).map(|(login, _)| login);
        let item_id = state
            .item
            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
            .unwrap_or_default();
        let backend = backend.clone();
        assign_menu(
            viewer.as_deref(),
            &assignees_of(state),
            &users,
            Rc::new(move |login: String, assign: bool| {
                backend.set_assigned(&item_id, &login, assign);
            }),
        )
    })
}

/// The Assign menu: the reader first, then whoever is assigned, then the
/// rest of who may be, in GitHub's order (whoever took part in the item,
/// then the repository's assignable users), each
/// checked while assigned and named after their login. Picking one
/// assigns them or takes them off and leaves the menu up for the next,
/// and the box over them narrows them by login or name. GitHub assigns
/// ten at most, so with ten the rest are greyed.
fn assign_menu(
    viewer: Option<&str>,
    assigned: &[String],
    users: &[MentionableUser],
    set: Rc<dyn Fn(String, bool)>,
) -> Menu {
    let name_of = |login: &str| {
        users
            .iter()
            .find(|u| u.login.eq_ignore_ascii_case(login))
            .and_then(|u| u.name.clone())
    };
    let mut people: Vec<(String, Option<String>)> = Vec::new();
    let candidates = viewer
        .into_iter()
        .chain(assigned.iter().map(String::as_str))
        .chain(users.iter().map(|u| u.login.as_str()));
    for login in candidates {
        if !people.iter().any(|(l, _)| l.eq_ignore_ascii_case(login)) {
            people.push((login.to_string(), name_of(login)));
        }
    }
    let menu = Menu::new()
        .filter("Filter assignees")
        .most_checked(perch_core::MAX_ASSIGNEES);
    people.into_iter().fold(menu, |menu, (login, name)| {
        let on = assigned.iter().any(|a| a.eq_ignore_ascii_case(&login));
        let set = set.clone();
        menu.item(login.clone(), move |item| {
            let item = item
                .checked(on)
                .toggle(move |assign| set(login.clone(), assign));
            match name {
                Some(name) => item.detail(name),
                None => item,
            }
        })
    })
}

/// The tallest the labels picker grows before scrolling: about a dozen
/// labels plus its filter box, so a repository with many labels never
/// stretches over the popover that opened it.
const LABELS_MENU_HEIGHT: f64 = 400.0;

/// Keep the trigger in place as the chips change underneath an open menu.
fn labels_row(
    state: ReviewState,
    data: Memo<GitHubData>,
    choices: Memo<Option<Arc<Vec<perch_core::LabelChoice>>>>,
    backend: Rc<Backend>,
) -> impl IntoView {
    let editable = Memo::new(move |_| choices.with(Option::is_some));
    let applied = Memo::new(move |_| data.with(|d| d.labels.clone()));
    // The chips always show the saved list. The menu reflects a click
    // immediately and follows the saved list again once the write settles.
    let checked = Memo::new(move |_| {
        let mut names = applied.with(|labels| {
            labels
                .iter()
                .map(|l| l.name.to_lowercase())
                .collect::<std::collections::HashSet<_>>()
        });
        state.pending_labels.with(|pending| {
            for (name, (_, add)) in pending {
                if *add {
                    names.insert(name.clone());
                } else {
                    names.remove(name);
                }
            }
        });
        names
    });
    // First-line height (20px) + 3px padding + 3px vertical margin = 32px
    // (`theme::SUMMARY_ROW`), so line 1 stays centered on the leading tag
    // icon even when chips wrap onto multiple lines.
    let first_line = 20.0;
    let contents = Stack::horizontal((
        Container::new(
            Label::new("Labels")
                .debug_name("labels row title")
                .style(move |s| {
                    s.font_size(theme::TEXT_META).color(if editable.get() {
                        theme::fg()
                    } else {
                        theme::fg_muted()
                    })
                }),
        )
        .style(move |s| {
            s.height(first_line)
                .items_center()
                .flex_shrink(0.0_f32)
                .apply_if(!editable.get(), |s| {
                    s.width(theme::SUMMARY_NAME_WIDTH - ICON_COLUMN)
                })
        }),
        dyn_container(
            move || applied.get(),
            |labels| {
                chips(labels, |l| label_chip(l.name, l.color))
                    .style(|s| s.width_full().min_height(20.0))
            },
        )
        .debug_name("labels row chips")
        .style(|s| s.flex_grow(1.0_f32).flex_basis(0.0).min_width(0.0)),
        Container::new(
            sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle).style(|s| s.size(10.0, 10.0)),
        )
        .style(move |s| {
            s.height(first_line)
                .items_center()
                .flex_shrink(0.0_f32)
                .apply_if(!editable.get(), |s| s.hide())
        }),
    ))
    .style(move |s| {
        s.items_start()
            .width_full()
            .gap(if editable.get() { 8.0 } else { 0.0 })
            .pointer_events_none()
    });
    Container::new(contents)
        .debug_name("labels menu")
        .dropdown(move || {
            let Some(available) = choices.get_untracked() else {
                return Menu::new();
            };
            let Some(item) = state.item.get_untracked() else {
                return Menu::new();
            };
            let Some(key) = item.subject.as_ref().map(ItemSubject::key) else {
                return Menu::new();
            };
            let backend = backend.clone();
            labels_menu(
                &applied.get_untracked(),
                &available,
                checked,
                move |name, add| {
                    // The menu has its own scope and can outlive the details.
                    if editable.try_get_untracked() != Some(true)
                        || state.subject_key_untracked().as_ref() != Some(&key)
                    {
                        return;
                    }
                    if let Some(token) = backend.set_label(&item.id, &key, name, add) {
                        state.pending_labels.update(|pending| {
                            pending.insert(name.to_lowercase(), (token, add));
                        });
                    }
                },
            )
        })
        .style(move |s| {
            let edit = editable.get();
            s.width_full()
                .min_width(0.0)
                .min_height(26.0)
                .margin_vert(3.0)
                .padding_horiz(if edit { 5.0 } else { 0.0 })
                .padding_vert(3.0)
                .items_start()
                .border_radius(theme::RADIUS)
                .selectable(false)
                .apply_if(edit, |s| {
                    reached_by_tab(s).hover(|s| {
                        s.background(theme::canvas_hover())
                            .cursor(CursorStyle::Pointer)
                    })
                })
        })
}

/// Keep applied labels first, even if the repository list is out of date.
fn labels_menu(
    applied: &[perch_core::Label],
    available: &[perch_core::LabelChoice],
    checked: Memo<std::collections::HashSet<String>>,
    set: impl Fn(&str, bool) + 'static,
) -> Menu {
    let set = Rc::new(set);
    let mut seen = std::collections::HashSet::new();
    let mut menu = Menu::new()
        .filter("Filter labels")
        .max_height(LABELS_MENU_HEIGHT);
    let description_of = |lower: &str| {
        available
            .iter()
            .find(|choice| choice.name.to_lowercase() == lower)
            .and_then(|choice| choice.description.clone())
    };
    let entries = applied
        .iter()
        .map(|l| (l.name.as_str(), l.color.as_str(), None::<&str>))
        .chain(
            available
                .iter()
                .map(|c| (c.name.as_str(), c.color.as_str(), c.description.as_deref())),
        );
    for (raw_name, color, description) in entries {
        let lower = raw_name.to_lowercase();
        if lower.is_empty() || !seen.insert(lower.clone()) {
            continue;
        }
        let name = raw_name.to_owned();
        let description = description
            .map(str::to_owned)
            .or_else(|| description_of(&lower));
        let swatch = label_rgb(color);
        let set = set.clone();
        menu = menu.item(name.clone(), move |item| {
            let item = item
                .checked_when(move || {
                    checked.try_with(|names| names.is_some_and(|names| names.contains(&lower)))
                })
                .toggle(move |add| set(&name, add));
            let item = match swatch {
                Some([r, g, b]) => item.swatch(floem::peniko::Color::from_rgb8(r, g, b)),
                None => item,
            };
            match description {
                Some(description) => item.detail(description),
                None => item,
            }
        });
    }
    if menu.is_empty() {
        return Menu::new().item("No repository labels", |item| item.enabled(false));
    }
    menu
}

fn milestone(name: String) -> impl IntoView {
    Label::new(name).style(|s| {
        s.font_size(theme::TEXT_BADGE)
            .color(theme::fg_muted())
            .text_ellipsis()
            .max_width(320.0)
    })
}

/// A row of chips, one per item.
fn chips<T: 'static, V: IntoView + 'static>(
    items: Vec<T>,
    chip: impl Fn(T) -> V + 'static,
) -> impl IntoView {
    Stack::horizontal_from_iter(items.into_iter().map(chip)).style(|s| {
        s.items_center()
            .flex_wrap(floem::taffy::FlexWrap::Wrap)
            .gap(4.0)
    })
}

/// A small pill, clickable when it leads somewhere.
fn chip(
    text: String,
    tint: impl theme::Ink,
    ink: impl theme::Ink,
    on_click: Option<Rc<dyn Fn(OpenIn)>>,
) -> impl IntoView {
    let clicks = on_click.is_some();
    Container::new(
        Label::new(text).style(move |s| badge_text(s, ink()).text_ellipsis().max_width(200.0)),
    )
    .on_event_stop(el::Click, move |cx, _| {
        if let Some(on_click) = &on_click {
            on_click(OpenIn::for_click(cx));
        }
    })
    .style(move |s| {
        let base = badge_box(s, tint(), None);
        if clicks {
            clickable(base).hover(|s| s.background(theme::border_muted()))
        } else {
            base.selectable(false)
        }
    })
}

/// The tallest the grants' menu grows before its rows scroll: some
/// fourteen grants. A run with no sandbox asks for every command, so a
/// repository can keep dozens.
const GRANTS_MENU_HEIGHT: f64 = 460.0;

/// The Work may row's words for a repository's grants: the one grant's
/// own words when there is only one, else how many of each kind, as in
/// "commit · 2 hosts · 14 commands". Kinds go by the grant's key, as
/// `approvals::always` makes it.
fn grants_summary(grants: &[WorkGrantRecord]) -> String {
    if let [grant] = grants {
        return crate::review::run_view::single_line(&grant.label);
    }
    // Commit, hosts, commands, edits, tools, then any other.
    let mut counts = [0usize; 6];
    for grant in grants {
        let key = grant.key.as_str();
        let kind = if key == "commit" {
            0
        } else if key.starts_with("network:") {
            1
        } else if key.starts_with("command:") {
            2
        } else if key.starts_with("tool:Edit:") {
            3
        } else if key.starts_with("tool:") {
            4
        } else {
            5
        };
        counts[kind] += 1;
    }
    let names = [
        ("commit", "commit"),
        ("host", "hosts"),
        ("command", "commands"),
        ("edit", "edits"),
        ("tool", "tools"),
        ("other", "others"),
    ];
    counts
        .iter()
        .zip(names)
        .filter(|(count, _)| **count > 0)
        .map(|(&count, (one, many))| match count {
            // A repository has one commit grant at most, so it is not
            // counted.
            _ if one == "commit" => one.to_string(),
            1 => format!("1 {one}"),
            _ => format!("{count} {many}"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Work may, on an item that takes Work runs: what Always kept for its
/// repository, in one line, and a menu of the grants under it.
fn grants_button(
    app: AppState,
    backend: Rc<Backend>,
    grants: Vec<WorkGrantRecord>,
) -> impl IntoView {
    let summary = grants_summary(&grants);
    menu_chip(None, summary, "work may menu", move || {
        let backend = backend.clone();
        grants_menu(
            &grants,
            Rc::new(move |id: String| backend.revoke_grant(&id)),
            Rc::new(move || {
                app.settings
                    .section
                    .set(crate::ui::settings::Section::Repositories);
                crate::ui::settings::show(app, None);
            }),
        )
    })
    // A long command, alone, gives way at the row's end.
    .style(|s| s.min_width(0.0).max_width_full().flex_shrink(1.0_f32))
}

/// The Work may menu: each grant the repository has, oldest first, by
/// what its card said, behind a filter. A grant's × takes it back and
/// leaves the menu up for the next. A long list scrolls in the menu, and
/// Manage in Settings stays under it, for the repository's page, which
/// can take them all back at once.
fn grants_menu(
    grants: &[WorkGrantRecord],
    revoke: Rc<dyn Fn(String)>,
    manage: Rc<dyn Fn()>,
) -> Menu {
    let menu = Menu::new()
        .filter("Filter permissions")
        .max_height(GRANTS_MENU_HEIGHT);
    let menu = grants.iter().fold(menu, |menu, grant| {
        let (id, revoke) = (grant.id.clone(), revoke.clone());
        menu.item(
            crate::review::run_view::single_line(&grant.label),
            move |item| item.removable(move || revoke(id.clone())),
        )
    });
    menu.footer().item("Manage in Settings", move |item| {
        item.action(move || manage())
    })
}

/// A label as GitHub draws it: its colour as a tint behind darker text.
/// Shared with the timeline's label lines, which draw the same pill.
pub(crate) fn label_chip(name: String, color: String) -> impl IntoView {
    let rgb = label_rgb(&color);
    chip(
        name,
        move || label_colors(rgb).0,
        move || label_colors(rgb).1,
        None,
    )
}

/// A label's colour from GitHub's hex for it, or None when it is not one.
fn label_rgb(hex: &str) -> Option<[u8; 3]> {
    if hex.len() != 6 {
        return None;
    }
    let parse = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some([parse(0)?, parse(2)?, parse(4)?])
}

/// GitHub's label colour: a wash of it behind, and a cut of it for the
/// text, so every label reads on the canvas. On light, a light wash and a
/// darker cut; on dark, a dark wash and a lighter one, as GitHub's dark
/// theme draws them.
fn label_colors(rgb: Option<[u8; 3]>) -> (floem::peniko::Color, floem::peniko::Color) {
    let Some([r, g, b]) = rgb else {
        return (theme::badge_bg(), theme::fg_muted());
    };
    let [r, g, b] = [r, g, b].map(f32::from);
    let dark = theme::appearance() == theme::Appearance::Dark;
    // Toward the canvas for the wash, away from it for the text.
    let wash = |c: f32| {
        let canvas = if dark { 24.0 } else { 255.0 };
        (canvas + (c - canvas) * 0.18) as u8
    };
    let ink = |c: f32| {
        if dark {
            (c + (255.0 - c) * 0.45) as u8
        } else {
            (c * 0.55) as u8
        }
    };
    (
        floem::peniko::Color::from_rgb8(wash(r), wash(g), wash(b)),
        floem::peniko::Color::from_rgb8(ink(r), ink(g), ink(b)),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::sync::Arc;

    use floem::kurbo::Rect;

    use crate::review::header::tests::{
        issue_harness, named, open_details, pull_request, pull_request_harness,
        pull_request_harness_with, pull_request_window, rect, within,
    };
    use crate::review::model::ItemTab;

    fn branch_item(repo: &str) -> Item {
        let mut item = Item::new(
            &repo.parse().unwrap(),
            "2026-09-18T09:59:00Z".parse().unwrap(),
        );
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "fence".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/w/fence".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        item
    }

    /// The rows on screen, top to bottom, by name.
    fn rows_shown(harness: &floem::headless::HeadlessHarness) -> Vec<String> {
        fn walk(id: floem::ViewId, out: &mut Vec<(f64, String)>) {
            let name = id.debug_name();
            if let Some(row) = name.split("summary row ").nth(1) {
                let r = id.get_visual_rect_no_clip();
                if r.height() > 0.0 {
                    out.push((r.y0, row.split(" - ").next().unwrap_or(row).to_string()));
                }
            }
            for child in id.children() {
                walk(child, out);
            }
        }
        let mut rows = Vec::new();
        walk(harness.root_id(), &mut rows);
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn the_description_heads_the_page_and_the_summary_is_conversation_s_alone() {
        let (mut harness, _, state) = pull_request_harness();
        // With no notice over it, the description heads the page, with
        // its title and its byline.
        let column = rect(&harness, "conversation column");
        let summary = rect(&harness, "card:description");
        assert_eq!(
            (summary.x0, summary.y0),
            (column.x0, column.y0),
            "the description at {summary:?} is not at the top of the page {column:?}"
        );
        assert_eq!(rect(&harness, "item summary").height(), 0.0);
        assert!(rows_shown(&harness).is_empty());
        let heading = rect(&harness, "item heading");
        let byline = rect(&harness, "description byline");
        assert!(within(heading, summary) && within(byline, summary));
        assert!(heading.y1 <= byline.y0);
        assert_eq!(heading.x0, summary.x0);
        let author = rect(&harness, "author");
        let status = rect(&harness, "status group");
        assert!(within(author, byline) && within(status, byline) && author.x1 <= status.x0);
        assert!(named(harness.root_id(), "state pill").is_none());
        assert!(within(rect(&harness, "byline churn"), byline));
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);
        let details = rect(&harness, "item details");
        let mut last: Option<Rect> = None;
        for (row, value) in [("Branch", "branches"), ("Worktree", "worktree menu")] {
            let r = rect(&harness, &format!("summary row {row}"));
            assert_eq!(r.height(), theme::SUMMARY_ROW, "{row} at {r:?}");
            assert!(within(r, details), "{row} at {r:?} is outside {details:?}");
            if let Some(last) = last {
                assert_eq!(r.y0, last.y1, "{row} at {r:?} does not follow {last:?}");
            }
            last = Some(r);
            let v = rect(&harness, value);
            assert!(within(v, r), "{value} at {v:?} is not in its row {r:?}");
            assert_eq!(
                v.x0,
                r.x0 + ICON_COLUMN,
                "{value} at {v:?} is not after the name column"
            );
        }
        close_details(state, false);

        // Files has none of it: the page is Conversation's alone.
        state.tab.set(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        assert!(named(harness.root_id(), "item summary").is_none());
        assert!(named(harness.root_id(), "properties bar").is_none());
        assert!(named(harness.root_id(), "branches").is_none());
    }

    #[test]
    fn what_github_says_is_rows_of_its_own_and_a_long_value_wraps_under_its_name() {
        let mut pull = pull_request(812);
        // Letters, so no name is found inside another's.
        pull.requested_reviewers = ('a'..='l')
            .map(|letter| perch_core::Reviewer {
                bitbucket_account: None,
                login: format!("reviewer-with-a-long-name-{letter}"),
                avatar_url: String::new(),
            })
            .collect();
        pull.labels = ["enhancement", "tracing", "needs-review"]
            .into_iter()
            .map(|name| perch_core::Label {
                name: name.into(),
                color: "0e8a16".into(),
            })
            .collect();
        pull.assignees = vec!["cadonna".into()];
        pull.milestone = Some("v1.0".into());
        let (mut harness, _, state) = pull_request_harness_with(pull);
        open_details(&mut harness, state);
        assert_eq!(
            rows_shown(&harness),
            [
                "Branch",
                "Worktree",
                "Reviewers",
                "Assignees",
                "Labels",
                "Milestone"
            ]
        );
        // Twelve reviewers do not fit on one line of the details: the row
        // grows to hold them, none is pushed past the edge, and the name
        // stays on the first line.
        let row = rect(&harness, "summary row Reviewers");
        let details = rect(&harness, "item details");
        assert!(
            row.height() > theme::SUMMARY_ROW,
            "the row at {row:?} did not wrap"
        );
        let first = rect(&harness, "reviewer-with-a-long-name-a");
        let last = rect(&harness, "reviewer-with-a-long-name-l");
        assert!(
            last.y0 > first.y1,
            "the last reviewer at {last:?} is on the first line"
        );
        assert!(
            last.x1 <= details.x1,
            "the last reviewer at {last:?} is past the edge"
        );
        assert!(
            last.x0 >= row.x0 + ICON_COLUMN,
            "the last reviewer at {last:?} wrapped under the name"
        );
        let name = rect(&harness, "summary name Reviewers");
        assert_eq!(name.height(), theme::SUMMARY_ROW);
        assert!(name.y0 >= row.y0 && name.y0 <= first.y0 && first.y1 <= name.y1);
        // The rows under it follow it whole.
        let assignees = rect(&harness, "summary row Assignees");
        assert_eq!(assignees.y0, row.y1);
    }

    #[test]
    fn an_issue_has_its_status_and_number_and_nothing_an_issue_cannot_have() {
        let (mut harness, _, state) = issue_harness();
        let byline = rect(&harness, "description byline");
        assert!(rect(&harness, "description-original-tab").height() > 0.0);
        assert!(rect(&harness, "description-summary-tab").height() > 0.0);
        assert!(within(
            rect(&harness, "item reference"),
            rect(&harness, "details-button")
        ));
        assert!(within(rect(&harness, "author"), byline));
        assert_eq!(rect(&harness, "status group").width(), 0.0);
        assert_eq!(rect(&harness, "byline churn").width(), 0.0);
        // The details have no branch and no worktree: its page on
        // GitHub, and Start Work where the worktree would be.
        open_details(&mut harness, state);
        assert!(within(
            rect(&harness, "state pill"),
            rect(&harness, "details head")
        ));
        assert_eq!(rows_shown(&harness), ["Worktree"]);
        assert!(rect(&harness, "details head").height() > 0.0);
        assert!(named(harness.root_id(), "worktree menu").is_none());
        let row = rect(&harness, "summary row Worktree");
        let start = rect(&harness, "start-work");
        assert!(within(start, row), "{start:?} is not on {row:?}");
        assert_eq!(
            start.x0,
            row.x0 + ICON_COLUMN,
            "Start Work at {start:?} is not after the name column"
        );
    }

    #[test]
    fn the_notice_is_over_the_rows_on_conversation_and_in_the_tab_bar_on_files() {
        let (mut harness, _, state) = pull_request_harness();
        assert!(named(harness.root_id(), "item notice").is_some());
        assert_eq!(
            rect(&harness, "item notice").height(),
            0.0,
            "nothing to say yet"
        );

        state.offline.set(true);
        harness.rebuild();
        harness.paint();
        let notice = rect(&harness, "item notice");
        let summary = rect(&harness, "item summary");
        let branch = rect(&harness, "description byline");
        assert!(
            within(notice, summary),
            "{notice:?} is not in the summary {summary:?}"
        );
        assert!(notice.y1 <= branch.y0, "{notice:?} is not over the rows");
        assert_eq!(
            notice.x0, summary.x0,
            "{notice:?} does not start where the rows do"
        );

        state.tab.set(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        let notice = rect(&harness, "item notice");
        let tabs = rect(&harness, "tab strip");
        assert!(
            within(notice, tabs),
            "{notice:?} is not in the tab bar {tabs:?}"
        );
        assert!(notice.width() > 0.0);
        assert_eq!(
            tabs.y0,
            theme::REVIEW_HEADER_HEIGHT,
            "the tabs are right under the bar"
        );

        // Open files take the room the notice leaves, not the notice's.
        let alone = notice.width();
        for i in 0..20 {
            state.open_tab(&format!("src/file-{i}.rs"));
        }
        harness.rebuild();
        harness.paint();
        let notice = rect(&harness, "item notice");
        assert_eq!(
            notice.width(),
            alone,
            "twenty tabs squeezed the notice to {notice:?}"
        );
        assert!(within(notice, rect(&harness, "tab strip")));
    }

    #[test]
    fn check_again_on_a_stale_head_opens_the_pull_request_again() {
        let (mut harness, _, state) = pull_request_harness();
        state.stale_head.set(Some("7e30b27c0ffee".into()));
        harness.rebuild();
        harness.paint();
        let notice = rect(&harness, "item notice");
        let again = rect(&harness, "check again");
        assert!(again.width() > 0.0);
        assert!(within(again, notice), "{again:?} is not in {notice:?}");

        // Twenty tabs squeeze the words, not the button.
        state.tab.set(ItemTab::Code);
        for i in 0..20 {
            state.open_tab(&format!("src/file-{i}.rs"));
        }
        harness.rebuild();
        harness.paint();
        let again_on_code = rect(&harness, "check again");
        assert_eq!(again_on_code.width(), again.width());
        assert!(within(again_on_code, rect(&harness, "item notice")));

        harness.click(again_on_code.center().x, again_on_code.center().y);
        assert!(
            matches!(
                state.preparing.get(),
                crate::review::model::Preparing::Working { ref message, .. }
                    if message == "Reading the pull request"
            ),
            "{:?}",
            state.preparing.get()
        );
    }

    /// A worktree with a commit of its own, left behind a pull request
    /// that moved on: the notice says they diverged and offers Rebase.
    #[test]
    fn a_diverged_branch_is_offered_rebase_not_check_again() {
        let (mut harness, _, state) = pull_request_harness();
        state.item.update(|slot| {
            let mut item = (**slot.as_ref().unwrap()).clone();
            let (pr_ref, pr_head) = item
                .pull_request()
                .map(|pr| (pr.head_ref.clone(), pr.head_sha.clone()))
                .unwrap();
            let c = item.checkout.as_mut().unwrap();
            c.branch = pr_ref;
            c.on_disk = true;
            c.head_sha = "mine".into();
            c.divergence = Some(perch_core::Divergence {
                head: "mine".into(),
                pr_head,
                ahead: 1,
                behind: 12,
            });
            *slot = Some(Arc::new(item));
        });
        state.stale_head.set(Some("2070f3d1c0ffee".into()));
        harness.rebuild();
        harness.paint();

        assert_eq!(
            notice_text(state).as_deref(),
            Some("Not updated to 2070f3d: branch has diverged")
        );
        assert!(named(harness.root_id(), "check again").is_none());
        let rebase = rect(&harness, "rebase in notice");
        assert!(within(rebase, rect(&harness, "item notice")));

        harness.click(rebase.center().x, rebase.center().y);
        assert!(state.rebase_pending.get());
        // The worktree's row in the details has it too.
        open_details(&mut harness, state);
        assert!(rect(&harness, "rebase-branch").width() > 0.0);
    }

    pub(crate) fn snapshot() -> crate::review::model::ReviewGroupSummary {
        let created_at = "2026-09-19T12:00:00Z".parse().unwrap();
        crate::review::model::ReviewGroupSummary {
            group: perch_core::ReviewGroup {
                id: "g1".into(),
                item_id: "pr".into(),
                snapshot_id: "snapshot".into(),
                number: 2,
                status: perch_core::ReviewGroupStatus::Completed,
                new_findings: 0,
                still_present: 0,
                verified_fixed: 0,
                not_verified: 0,
                created_at,
                started_at: Some(created_at),
                ended_at: Some(created_at),
                instructions: None,
            },
            snapshot: perch_core::ReviewSnapshot {
                id: "snapshot".into(),
                item_id: "pr".into(),
                repository: "slatedb/slatedb".into(),
                branch_label: Some("feature".into()),
                requested_base_ref: "main".into(),
                base_tip_sha: "base".into(),
                merge_base_sha: "merge-base".into(),
                head_sha: "head".into(),
                dirty_edits_excluded: false,
                retention_key: "snapshot".into(),
                retained_ref: None,
                manifest_path: None,
                diff_path: None,
                created_at,
                worktree_parent_sha: None,
            },
            attempts: Vec::new(),
        }
    }

    #[test]
    fn a_retained_snapshot_has_its_way_back_on_both_tabs() {
        let (mut harness, _, state) = pull_request_harness();
        state.historical_review.set(Some(snapshot()));
        harness.rebuild();
        harness.paint();
        let banner = rect(&harness, "snapshot banner");
        let back = rect(&harness, "back to current");
        assert!(within(banner, rect(&harness, "item summary")));
        assert!(within(back, banner));

        state.tab.set(ItemTab::Code);
        harness.rebuild();
        harness.paint();
        let back = rect(&harness, "back to current");
        assert!(back.width() > 0.0);
        assert!(
            within(back, rect(&harness, "tab strip")),
            "{back:?} is not in the tab bar"
        );
        // The click asks for the item as it is now, and the view waits on
        // it.
        harness.click(back.center().x, back.center().y);
        assert!(
            matches!(
                state.preparing.get(),
                crate::review::model::Preparing::Working { ref message, .. }
                    if message == "Reading the current files"
            ),
            "{:?}",
            state.preparing.get()
        );
    }

    fn user(login: &str, name: Option<&str>) -> MentionableUser {
        MentionableUser {
            mention_username: None,
            bitbucket_account: None,
            login: login.into(),
            name: name.map(Into::into),
            avatar_url: String::new(),
        }
    }

    #[test]
    fn the_assign_menu_has_the_reader_then_the_assigned_then_the_rest_and_picking_toggles() {
        let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let set: Rc<dyn Fn(String, bool)> = {
            let picked = picked.clone();
            Rc::new(move |login, assign| picked.borrow_mut().push((login, assign)))
        };
        let users = [
            user("agavra", Some("Almog")),
            user("cadonna", None),
            user("criccomini", Some("Chris")),
            user("rohan", None),
        ];
        // Rohan is assigned; Fivo has lost access but stays, to be taken off.
        let assigned = ["rohan".to_string(), "FiV0".to_string()];
        let menu = assign_menu(Some("criccomini"), &assigned, &users, set.clone());
        assert_eq!(
            menu.outline(),
            ["criccomini", "✓ rohan", "✓ FiV0", "agavra", "cadonna"]
        );
        // Each pick flips one, with the menu still up for the next.
        menu.choose("criccomini");
        menu.choose("rohan");
        menu.choose("FiV0");
        menu.choose("rohan");
        assert_eq!(
            *picked.borrow(),
            [
                ("criccomini".to_string(), true),
                ("rohan".to_string(), false),
                ("FiV0".to_string(), false),
                ("rohan".to_string(), true),
            ]
        );
        assert_eq!(
            menu.outline(),
            ["✓ criccomini", "✓ rohan", "FiV0", "agavra", "cadonna"]
        );

        // Ten assigned is GitHub's most: the rest are greyed, and the ten
        // can still be taken off, which frees the rest.
        let ten: Vec<String> = (0..10).map(|n| format!("u{n}")).collect();
        let menu = assign_menu(Some("criccomini"), &ten, &users, set);
        let outline = menu.outline();
        assert_eq!(outline[0], "(criccomini)");
        assert_eq!(outline[1], "✓ u0");
        assert_eq!(outline.last().unwrap(), "(rohan)");
        menu.choose("u0");
        assert_eq!(menu.outline()[0], "criccomini");
    }

    #[test]
    fn the_labels_row_appears_on_an_empty_issue_only_when_the_reader_may_edit() {
        let (mut harness, app, state) = issue_harness();
        open_details(&mut harness, state);
        let key = state.subject_key().unwrap();
        let choices = Arc::new(vec![perch_core::LabelChoice {
            name: "bug".into(),
            color: "d73a4a".into(),
            description: Some("Something isn't working".into()),
        }]);
        let show = |repo, labels| app.apply(crate::backend::Event::LabelChoices { repo, labels });
        let other_repo: perch_core::RepoKey = "other/repo".parse().unwrap();
        show(other_repo, Some(choices.clone()));
        harness.rebuild();
        assert_eq!(rows_shown(&harness), ["Worktree"]);
        show(key.repo.clone(), Some(choices));
        harness.rebuild();
        harness.paint();
        assert_eq!(rows_shown(&harness), ["Worktree", "Labels"]);
        let row = rect(&harness, "summary row Labels");
        let menu = rect(&harness, "labels menu");
        assert!(within(menu, row));
        assert_eq!(menu.x0, row.x0 + ICON_COLUMN);
        assert_eq!(menu.x1, row.x1);
        show(key.repo.clone(), Some(Arc::new(Vec::new())));
        harness.rebuild();
        press(&mut harness, "labels menu");
        assert!(named(harness.root_id(), "menu-row:No repository labels").is_some());
        close_details(state, false);
        assert!(!crate::ui::menu::is_open());
        open_details(&mut harness, state);
        show(key.repo, None);
        harness.rebuild();
        assert_eq!(rows_shown(&harness), ["Worktree"]);
    }

    #[test]
    fn read_only_and_wrapped_labels_rows_keep_their_alignment() {
        let mut pull = pull_request(812);
        pull.milestone = Some("v1.0".into());
        pull.labels = [
            "enhancement",
            "tracing",
            "needs-review",
            "compaction",
            "durability",
            "performance",
        ]
        .into_iter()
        .map(|name| perch_core::Label {
            name: name.into(),
            color: "0e8a16".into(),
        })
        .collect();
        let (mut harness, app, state) = pull_request_harness_with(pull);
        open_details(&mut harness, state);
        let row = rect(&harness, "summary row Labels");
        let milestone_name = rect(&harness, "summary name Milestone");
        let title = rect(&harness, "labels row title");
        let chips_box = rect(&harness, "labels row chips");
        // Read-only labels align with other named metadata rows and keep
        // their title pinned to the first line when chips wrap.
        assert!(row.height() > theme::SUMMARY_ROW);
        assert_eq!(title.x0, milestone_name.x0 + ICON_COLUMN);
        assert_eq!(chips_box.x0, milestone_name.x1);
        assert!(title.y1 <= row.y0 + theme::SUMMARY_ROW);

        // Once editable, the wrapped chips still keep the title on line 1.
        let repo = state.subject_key().unwrap().repo;
        app.apply(crate::backend::Event::LabelChoices {
            repo,
            labels: Some(Arc::new(vec![perch_core::LabelChoice {
                name: "enhancement".into(),
                color: "0e8a16".into(),
                description: None,
            }])),
        });
        harness.rebuild();
        harness.paint();
        let row = rect(&harness, "summary row Labels");
        let title = rect(&harness, "labels row title");
        assert!(row.height() > theme::SUMMARY_ROW);
        assert!(title.y1 <= row.y0 + theme::SUMMARY_ROW);
    }

    #[test]
    fn the_labels_menu_checks_applied_labels_first_and_toggles_one_at_a_time() {
        use crate::backend::{Command, Event};
        let app = AppState::new();
        let label = |name: &str, color: &str| perch_core::Label {
            name: name.into(),
            color: color.into(),
        };
        let choice = |name: &str, color: &str, description: Option<&str>| perch_core::LabelChoice {
            name: name.into(),
            color: color.into(),
            description: description.map(str::to_owned),
        };
        let mut pr = pull_request(812);
        pr.labels = vec![label("bug", "d73a4a"), label("needs review", "0075ca")];
        let (backend, mut commands) = Backend::recording();
        let (mut harness, state) = pull_request_window(app, pr, backend);
        let key = state.subject_key().unwrap();
        // Prefetched once as the item opens so details can render without pop-in.
        assert!(std::iter::from_fn(|| commands.try_recv().ok())
            .any(|c| matches!(c, Command::LabelChoices { key: target } if target == key)));
        open_details(&mut harness, state);
        assert!(std::iter::from_fn(|| commands.try_recv().ok())
            .any(|c| matches!(c, Command::LabelChoices { key: target } if target == key)));
        // The existing labels are visible before the permission check answers.
        let row = named(harness.root_id(), "summary row Labels").unwrap();
        assert!(named(row, "Label: \"bug\"").is_some());
        press(&mut harness, "labels menu");
        assert!(!crate::ui::menu::is_open());
        app.apply(Event::LabelChoices {
            repo: key.repo.clone(),
            labels: Some(Arc::new(vec![
                choice("BUG", "d73a4a", Some("Something isn't working")),
                choice("enhancement", "a2eeef", Some("New feature or request")),
                choice("good first issue", "7057ff", None),
                choice("help wanted", "008672", Some("Extra attention is needed")),
            ])),
        });
        harness.rebuild();
        harness.paint();
        press(&mut harness, "labels menu");
        harness.rebuild();
        harness.paint();
        let filter = named(harness.root_id(), "menu-filter").unwrap();
        assert!(harness.is_focused(filter));
        assert!(named(harness.root_id(), "menu-row:BUG").is_none());
        let bug_row = named(harness.root_id(), "menu-row:bug").unwrap();
        assert!(named(bug_row, "Something isn't working").is_some());
        assert!(!rect(&harness, "menu-check:bug").is_zero_area());
        assert!(!rect(&harness, "menu-check:needs review").is_zero_area());
        assert!(
            rect(&harness, "menu-row:needs review").y1 <= rect(&harness, "menu-row:enhancement").y0
        );
        let mut tokens = Vec::new();
        for (name, add) in [
            ("help wanted", true),
            ("bug", false),
            ("help wanted", false),
        ] {
            let row = rect(&harness, &format!("menu-row:{name}"));
            harness.pointer_move(row.center().x, row.center().y);
            press(&mut harness, &format!("menu-row:{name}"));
            let token = std::iter::from_fn(|| commands.try_recv().ok())
                .find_map(|cmd| match cmd {
                    Command::SetLabel {
                        token,
                        item_id,
                        key: target,
                        name: label,
                        add: on,
                    } if item_id == "pr" && target == key && label == name && on == add => {
                        Some(token)
                    }
                    _ => None,
                })
                .expect("a single-label write for this pull request");
            tokens.push(token);
            assert_eq!(
                !rect(&harness, &format!("menu-check:{name}")).is_zero_area(),
                add
            );
            assert!(harness.is_focused(filter));
        }
        // Keep an existing checks/overview snapshot intact across `LabelsUpdated`.
        let checks = perch_core::Checks {
            state: CheckState::Passing,
            url: None,
            runs: Vec::new(),
        };
        let overview = Arc::new(perch_core::PullRequestOverview {
            head_sha: state.pull_request.get_untracked().unwrap().head_sha.clone(),
            checks: checks.clone(),
            review_decision: None,
            mergeable: perch_core::MergeableState::Mergeable,
            merge_state: perch_core::MergeState::Clean,
            viewer_can_merge_as_admin: false,
            viewer_can_merge: Some(true),
            viewer_can_update_change: None,
            viewer_permission: Some(perch_core::RepositoryPermission::Write),
            allowed_merge_methods: Default::default(),
            auto_merge_allowed: Some(false),
            auto_merge_enabled: false,
            squash_message: Default::default(),
            merge_message: Default::default(),
            cross_repository: false,
            maintainer_can_modify: false,
        });
        state.pull_request_overview.set(Some(overview.clone()));
        state.checks.set(Some(Arc::new(checks)));
        // The first addition landed, but a later click already took it off.
        let mut updated_item = (*state.item.get_untracked().unwrap()).clone();
        let next_labels = vec![
            label("bug", "d73a4a"),
            label("needs review", "0075ca"),
            label("help wanted", "008672"),
        ];
        if let Some(ItemSubject::PullRequest(pr)) = updated_item.subject.as_mut() {
            pr.labels = next_labels.clone();
        }
        app.apply(Event::LabelsUpdated {
            item_id: updated_item.id.clone(),
            item: Arc::new(updated_item),
            key: key.clone(),
            labels: Arc::new(next_labels),
        });
        app.apply(Event::LabelChangeSettled { token: tokens[0] });
        harness.rebuild();
        assert!(rect(&harness, "menu-check:help wanted").is_zero_area());
        assert_eq!(state.pull_request_overview.get_untracked(), Some(overview));
        assert!(state.checks.get_untracked().is_some());
        // A rejected removal settles without an updated snapshot. Its
        // check returns without moving the other checks or closing the menu.
        app.apply(Event::LabelChangeSettled { token: tokens[1] });
        harness.rebuild();
        assert!(!rect(&harness, "menu-check:bug").is_zero_area());
        assert!(rect(&harness, "menu-check:help wanted").is_zero_area());
        assert!(harness.is_focused(filter));
        crate::ui::menu::close();
    }

    #[test]
    fn the_assignees_row_offers_assign_once_github_says_the_reader_may() {
        let (mut harness, _, state) = issue_harness();
        open_details(&mut harness, state);
        assert!(
            !rows_shown(&harness).contains(&"Assignees".to_string()),
            "nobody assigned and no word from GitHub: no row"
        );
        // Read access: still no row.
        state.assignable.update(|all| {
            all.insert(
                perch_core::SubjectKey::new(
                    "slatedb/slatedb".parse().unwrap(),
                    perch_core::ItemKind::Issue,
                    400,
                ),
                None,
            );
        });
        harness.rebuild();
        harness.paint();
        assert!(!rows_shown(&harness).contains(&"Assignees".to_string()));

        state.assignable.update(|all| {
            all.insert(
                perch_core::SubjectKey::new(
                    "slatedb/slatedb".parse().unwrap(),
                    perch_core::ItemKind::Issue,
                    400,
                ),
                Some(Arc::new(vec![user("criccomini", None)])),
            );
        });
        harness.rebuild();
        harness.paint();
        assert!(rows_shown(&harness).contains(&"Assignees".to_string()));
        let row = rect(&harness, "summary row Assignees");
        let button = rect(&harness, "assign menu");
        assert!(
            within(button, row),
            "Assign at {button:?} is outside {row:?}"
        );
        assert_eq!(
            button.x0,
            row.x0 + ICON_COLUMN,
            "with nobody assigned, Assign is where the values start"
        );
    }

    #[test]
    fn an_assignee_has_the_face_the_item_already_has_for_them() {
        let mut pull = pull_request(812);
        pull.author_login = "sgbalogh".into();
        pull.author_avatar_url = "https://avatars/sgbalogh".into();
        pull.assignees = vec!["sgbalogh".into(), "rohan".into(), "nobody".into()];
        let (mut harness, app, state) = pull_request_harness_with(pull);
        let mut png = Vec::new();
        image::RgbaImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let png: Arc<[u8]> = Arc::from(png);
        app.avatars.update(|m| {
            m.insert(
                "https://avatars/sgbalogh".into(),
                crate::state::CachedAvatar {
                    bytes: png.clone(),
                    is_app_avatar: false,
                },
            );
            m.insert(
                "https://avatars/rohan".into(),
                crate::state::CachedAvatar {
                    bytes: png.clone(),
                    is_app_avatar: false,
                },
            );
        });
        // Rohan's face is known only from the Assign menu.
        let mut rohan = user("rohan", None);
        rohan.avatar_url = "https://avatars/rohan".into();
        state.assignable.update(|all| {
            all.insert(
                perch_core::SubjectKey::new(
                    "slatedb/slatedb".parse().unwrap(),
                    perch_core::ItemKind::PullRequest,
                    812,
                ),
                Some(Arc::new(vec![rohan])),
            );
        });
        open_details(&mut harness, state);
        let row = named(harness.root_id(), "summary row Assignees").unwrap();
        let initial = |c: &str| named(row, &format!("Label: {c:?}")).is_some();
        assert!(!initial("S"), "the author's face, as in the Author row");
        assert!(!initial("R"), "the face from the Assign menu");
        assert!(initial("N"), "nobody's face is known: their initial");
    }

    #[test]
    fn who_may_be_assigned_is_asked_as_an_issue_opens() {
        let app = AppState::new();
        let state = ReviewState::new();
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.subject = Some(ItemSubject::Issue(perch_core::Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 2144,
            title: "Linear seek".into(),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: "FiV0".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: None,
            updated_at: now,
            repo: "slatedb/slatedb".parse().unwrap(),
            html_url: None,
        }));
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Issue);
        state.composer_autofocus.set(false);
        let (backend, mut commands) = Backend::recording();
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        let mut asked = false;
        while let Ok(command) = commands.try_recv() {
            asked |= matches!(
                command,
                crate::backend::Command::AssignableUsers { ref repo, number, .. }
                    if repo.display_name() == "slatedb/slatedb" && number == 2144
            );
        }
        assert!(asked, "who may be assigned is asked as the issue opens");
    }

    #[test]
    fn the_request_reviewer_menu_lists_requested_then_past_then_suggested_excluding_author_and_toggles(
    ) {
        let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let set: Rc<dyn Fn(String, bool)> = {
            let picked = picked.clone();
            Rc::new(move |login, request| picked.borrow_mut().push((login, request)))
        };
        let users = [
            user("criccomini", Some("Chris")),
            user("agavra", Some("Almog")),
            user("cadonna", None),
            user("rohan", None),
        ];
        // rohan is currently requested; bob already reviewed earlier and can be re-requested;
        // criccomini is the PR author and must be excluded.
        let reviewer = |login: String| perch_core::Reviewer {
            login,
            bitbucket_account: None,
            avatar_url: String::new(),
        };
        let requested = [reviewer("rohan".into())];
        let past = ["bob".to_string(), "rohan".to_string()];
        let menu = request_reviewer_menu(
            Some("criccomini"),
            &requested,
            &past,
            &users,
            false,
            set.clone(),
        );
        assert_eq!(menu.outline(), ["✓ rohan", "bob", "agavra", "cadonna"]);
        menu.choose("bob");
        menu.choose("rohan");
        menu.choose("agavra");
        assert_eq!(
            *picked.borrow(),
            [
                ("bob".to_string(), true),
                ("rohan".to_string(), false),
                ("agavra".to_string(), true),
            ]
        );
        assert_eq!(menu.outline(), ["rohan", "✓ bob", "✓ agavra", "cadonna"]);

        // Fifteen requested is GitHub's most: the rest are greyed, and unchecking frees them.
        let fifteen: Vec<_> = (0..15).map(|n| reviewer(format!("u{n}"))).collect();
        let menu = request_reviewer_menu(Some("criccomini"), &fifteen, &[], &users, false, set);
        let outline = menu.outline();
        assert_eq!(outline[0], "✓ u0");
        assert_eq!(outline.last().unwrap(), "(rohan)");
        menu.choose("u0");
        assert_eq!(menu.outline().last().unwrap(), "rohan");
    }

    #[test]
    fn cloud_reviewer_menu_updates_results_without_losing_focus_and_selects_by_account() {
        use floem::headless::{HeadlessHarness, TestRoot};
        let root = TestRoot::new();
        let state = ReviewState::new();
        let mut pr = pull_request(42);
        pr.repo = perch_core::RepoKey::new("bitbucket.org", "workspace/repo").unwrap();
        let mut item = Item::new(&pr.repo, "2026-09-18T09:59:00Z".parse().unwrap());
        item.subject = Some(ItemSubject::PullRequest(pr.clone()));
        let item_id = item.id.clone();
        state.item.set(Some(Arc::new(item)));
        state.pull_request.set(Some(Arc::new(pr)));
        let (backend, mut commands) = Backend::recording();
        let button = request_reviewer_button(
            state,
            Rc::new(backend),
            Memo::new(|_| Some(Arc::new(Vec::new()))),
        )
        .style(|s| s.absolute().inset_left(40.).inset_top(20.));
        let mut harness = HeadlessHarness::new_with_size(root, Stack::new((button,)), 600., 400.);
        let settle = |h: &mut HeadlessHarness| {
            for _ in 0..3 {
                h.rebuild();
                h.paint();
            }
        };
        let key = |h: &mut HeadlessHarness, code, key| {
            h.dispatch_event(floem::event::Event::Key(KeyboardEvent {
                state: KeyState::Down,
                code,
                key,
                location: Default::default(),
                modifiers: Modifiers::empty(),
                repeat: false,
                is_composing: false,
            }));
            settle(h);
        };
        settle(&mut harness);
        let point = rect(&harness, "request reviewer menu").center();
        harness.pointer_down(point.x, point.y);
        settle(&mut harness);
        harness.pointer_up(1., 1.);
        settle(&mut harness);
        let input = named(harness.root_id(), "menu-filter").unwrap();
        key(&mut harness, Code::KeyA, Key::Character("a".into()));
        key(&mut harness, Code::KeyL, Key::Character("l".into()));
        let member = |login: &str, id: &str| {
            let mut candidate = user(login, Some("Alice"));
            candidate.bitbucket_account = Some(perch_core::BitbucketAccount {
                account_id: Some(id.into()),
                uuid: None,
            });
            candidate
        };
        state
            .mentions
            .install("a".into(), vec![member("stale", "earlier")]);
        settle(&mut harness);
        assert!(named(harness.root_id(), "menu-row:stale").is_none());
        state.mentions.install(
            "al".into(),
            vec![member("alice", "account-1"), member("alice", "account-2")],
        );
        settle(&mut harness);
        assert!(harness.is_focused(input));
        assert!(named(harness.root_id(), "menu-row:alice").is_some());
        key(
            &mut harness,
            Code::ArrowDown,
            Key::Named(NamedKey::ArrowDown),
        );
        state
            .mentions
            .install("a".into(), vec![member("late stale answer", "stale-again")]);
        settle(&mut harness);
        key(&mut harness, Code::Enter, Key::Named(NamedKey::Enter));
        assert!(commands.try_recv().is_ok_and(
            |cmd| matches!(cmd, crate::backend::Command::SetRequestedReviewer {
            item_id: target, login, request: true
        } if target == item_id && login == "account-2")
        ));
        assert!(harness.is_focused(input));
        key(&mut harness, Code::Escape, Key::Named(NamedKey::Escape));
        assert!(!crate::ui::menu::is_open());
    }

    #[test]
    fn the_reviewers_row_offers_request_on_open_pull_requests_once_github_says_the_reader_may() {
        let mut pull = pull_request(812);
        pull.requested_reviewers.clear();
        let (mut harness, _, state) = pull_request_harness_with(pull);
        open_details(&mut harness, state);
        assert!(
            !rows_shown(&harness).contains(&"Reviewers".to_string()),
            "nobody requested and no word from GitHub: no row"
        );
        // No permission: still no row.
        state.requestable_reviewers.update(|all| {
            all.insert(("slatedb/slatedb".parse().unwrap(), 812), None);
        });
        harness.rebuild();
        harness.paint();
        assert!(!rows_shown(&harness).contains(&"Reviewers".to_string()));

        state.requestable_reviewers.update(|all| {
            all.insert(
                ("slatedb/slatedb".parse().unwrap(), 812),
                Some(Arc::new(vec![user("agavra", Some("Almog"))])),
            );
        });
        harness.rebuild();
        harness.paint();
        assert!(rows_shown(&harness).contains(&"Reviewers".to_string()));
        let row = rect(&harness, "summary row Reviewers");
        let button = rect(&harness, "request reviewer menu");
        assert!(
            within(button, row),
            "Request at {button:?} is outside {row:?}"
        );
        assert_eq!(
            button.x0,
            row.x0 + ICON_COLUMN,
            "with no reviewers yet, Request is where the values start"
        );

        // Once the PR is merged, Request is hidden and the empty row disappears.
        state.pull_request.update(|pr| {
            if let Some(pr) = pr.as_mut() {
                let pr = Arc::make_mut(pr);
                pr.merged = true;
                pr.state = "closed".into();
            }
        });
        harness.rebuild();
        harness.paint();
        assert!(!rows_shown(&harness).contains(&"Reviewers".to_string()));
    }

    #[test]
    fn who_may_be_requested_is_asked_as_an_open_pull_request_opens() {
        let app = AppState::new();
        let state = ReviewState::new();
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.subject = Some(ItemSubject::PullRequest(pull_request(2294)));
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        let (backend, mut commands) = Backend::recording();
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        let mut asked = false;
        while let Ok(command) = commands.try_recv() {
            asked |= matches!(
                command,
                crate::backend::Command::RequestableReviewers { ref repo, number }
                    if repo.display_name() == "slatedb/slatedb" && number == 2294
            );
        }
        assert!(
            asked,
            "who may be requested is asked as an open pull request opens"
        );
    }

    #[test]
    fn a_reviewer_or_an_assignee_is_a_link_to_their_page_on_github() {
        let mut pull = pull_request(812);
        pull.requested_reviewers = vec![
            perch_core::Reviewer {
                bitbucket_account: None,
                login: "agavra".into(),
                avatar_url: String::new(),
            },
            perch_core::Reviewer {
                bitbucket_account: None,
                login: "dependabot[bot]".into(),
                avatar_url: String::new(),
            },
        ];
        pull.assignees = vec!["cadonna".into()];
        let (mut harness, _, state) = pull_request_harness_with(pull);
        open_details(&mut harness, state);
        let opened = crate::ui::widgets::opened;
        opened();
        for (login, url) in [
            ("agavra", "https://github.com/agavra"),
            ("dependabot[bot]", "https://github.com/apps/dependabot"),
            ("cadonna", "https://github.com/cadonna"),
        ] {
            let c = rect(&harness, &format!("name label - Label: {login:?}")).center();
            harness.click(c.x, c.y);
            assert_eq!(opened(), vec![url.to_string()], "{login}");
        }
        // Under the pointer a name shows the underline and the pointer
        // that say it is a link; off it, neither.
        use floem::peniko::Color;
        use floem::style::{BorderBottomColor, Cursor, CursorStyle};
        let id = named(harness.root_id(), "name label - Label: \"agavra\"").unwrap();
        harness.pointer_move(0.0, 0.0);
        harness.recompute_styles();
        let away = harness.get_computed_style(id);
        assert_eq!(away.get(BorderBottomColor), Some(Color::TRANSPARENT.into()));
        assert_eq!(away.get(Cursor), None);
        let c = id.get_visual_rect_no_clip().center();
        harness.pointer_move(c.x, c.y);
        harness.recompute_styles();
        let under = harness.get_computed_style(id);
        assert_eq!(under.get(BorderBottomColor), Some(theme::fg_muted().into()));
        assert_eq!(under.get(Cursor), Some(CursorStyle::Pointer));
    }

    #[test]
    fn linked_work_shows_the_branch_instead_of_repeating_the_issue_title() {
        let (mut harness, app, state) = issue_harness();
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Worktree"]);

        let mut child = branch_item("slatedb/slatedb");
        child.id = "child".into();
        child.worktree_title = Some("Trace reads".into());
        child.checkout.as_mut().unwrap().branch = "perch/issue-400".into();
        child.from_item_id = Some("issue".into());
        app.items.set(vec![child]);
        harness.rebuild();
        harness.paint();
        assert_eq!(rows_shown(&harness), ["Worktree", "Linked work"]);
        let link = named(harness.root_id(), "linked item:child").unwrap();
        assert!(named(link, "Trace reads").is_none());
        let row = link.get_visual_rect_no_clip();
        let branch = named(link, "perch/issue-400")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(row.height(), theme::SUMMARY_ROW);
        assert!(within(branch, row));
        let worktree = rect(&harness, "summary row Worktree");
        assert_eq!(branch.x0, worktree.x0 + ICON_COLUMN);
        assert!(row.x0 <= worktree.x0 && row.x1 >= worktree.x1);
        // The far end of the row is part of the same link.
        harness.click(row.x1 - 5.0, row.center().y);
        assert!(!state.details_open.get());
        assert_eq!(app.open_item.get().as_deref(), Some("child"));
    }

    #[test]
    fn linked_work_wraps_long_names_and_opens_the_focused_item() {
        let (mut harness, app, state) = pull_request_harness();
        let mut child = branch_item("slatedb/slatedb");
        child.from_item_id = Some("pr".into());
        child.id = "local".into();
        let title = "A clone can't read its parent if the parent has been moved";
        child.name = Some(title.into());
        let branch = "x".repeat(80);
        child.checkout.as_mut().unwrap().branch = branch.clone();
        let mut pull = pull_request(834);
        pull.repo = "gitlab.com/group/project".parse().unwrap();
        let mut linked = Item::new(&pull.repo, child.created_at);
        linked.id = "mr".into();
        linked.subject = Some(ItemSubject::PullRequest(pull));
        linked.from_item_id = Some("pr".into());
        app.items.set(vec![child, linked]);
        open_details(&mut harness, state);
        let section = rect(&harness, "summary row Linked work");
        let first = named(harness.root_id(), "linked item:local").unwrap();
        let title = named(first, title).unwrap().get_visual_rect_no_clip();
        let branch = named(first, &branch).unwrap().get_visual_rect_no_clip();
        let row = first.get_visual_rect_no_clip();
        assert!(within(title, section) && within(branch, section));
        assert!(within(title, row) && within(branch, row));
        assert!(title.height() > 24.0 && branch.height() > 24.0);
        assert!(title.y1 <= branch.y0);

        let next = named(harness.root_id(), "linked item:mr").unwrap();
        assert!(named(next, "!834").is_some());
        let second = next.get_visual_rect_no_clip();
        assert!(within(second, rect(&harness, "item details")) && second.y0 >= row.y1);
        first.request_focus();
        harness.rebuild();
        harness.dispatch_event(crate::ui::tests::key(
            Code::Tab,
            Key::Named(NamedKey::Tab),
            Modifiers::empty(),
        ));
        assert!(harness.is_focused(next));
        harness.dispatch_event(crate::ui::tests::key(
            Code::Enter,
            Key::Named(NamedKey::Enter),
            Modifiers::empty(),
        ));
        assert!(!state.details_open.get());
        assert_eq!(app.open_item.get().as_deref(), Some("mr"));
    }

    #[test]
    fn the_repository_line_names_the_slug_and_number_unless_the_repository_is_local() {
        assert_eq!(
            repo_line(&branch_item("slatedb/slatedb"), None),
            "slatedb/slatedb"
        );
        assert_eq!(repo_line(&branch_item("local/notes"), None), "");
        assert_eq!(
            repo_line(&branch_item("Local/notes"), None),
            "",
            "the owner in any case"
        );

        let mut pull = branch_item("slatedb/slatedb");
        pull.subject = Some(ItemSubject::PullRequest(pull_request(812)));
        assert_eq!(repo_line(&pull, None), "slatedb/slatedb #812");
        assert_eq!(
            repo_line(&pull, Some(perch_core::ForgeKind::GitLab)),
            "slatedb/slatedb !812"
        );
    }

    /// Click the middle of the view named `name`.
    fn press(harness: &mut floem::headless::HeadlessHarness, name: &str) {
        let at = rect(harness, name).center();
        harness.click(at.x, at.y);
        harness.rebuild();
        harness.paint();
    }

    /// The details start with a line naming the item, with its page on
    /// GitHub and its link at the end; the branch's name is copied from
    /// the Branch row. Each puts the details away, as a menu's row does.
    #[test]
    fn the_details_open_and_copy_the_page_and_copy_the_branch() {
        let (mut harness, _, state) = pull_request_harness();
        let page = "https://github.com/slatedb/slatedb/pull/812";
        open_details(&mut harness, state);
        let details = rect(&harness, "item details");
        let head = rect(&harness, "details head");
        assert_eq!(head.y0, details.y0, "the line is not on top");
        assert!(within(rect(&harness, "state pill"), head));
        let branch = rect(&harness, "summary row Branch");
        assert!(head.y1 <= branch.y0, "{head:?} is not over {branch:?}");
        for name in ["open on github", "copy link"] {
            let r = rect(&harness, name);
            assert!(within(r, head), "{name} at {r:?} is not on {head:?}");
        }
        let copy = rect(&harness, "copy branch name");
        assert!(within(copy, branch), "{copy:?} is not on {branch:?}");
        assert!(rect(&harness, "branches").x1 <= copy.x0);

        crate::ui::widgets::opened();
        crate::ui::widgets::copied();
        press(&mut harness, "open on github");
        assert_eq!(crate::ui::widgets::opened(), [page]);
        assert!(!state.details_open.get(), "the details stayed");

        open_details(&mut harness, state);
        press(&mut harness, "copy link");
        assert_eq!(crate::ui::widgets::copied(), [page]);
        assert!(!state.details_open.get(), "the details stayed");

        open_details(&mut harness, state);
        press(&mut harness, "copy branch name");
        assert_eq!(crate::ui::widgets::copied(), ["feature"]);
        assert!(!state.details_open.get(), "the details stayed");

        // A worktree of the reader's own is nowhere on GitHub: no line,
        // and its branch is still copied.
        let mut branch = branch_item("slatedb/slatedb");
        branch.id = "branch".into();
        state.pull_request.set(None);
        state.item.set(Some(Arc::new(branch)));
        open_details(&mut harness, state);
        assert_eq!(rect(&harness, "details head").height(), 0.0);
        press(&mut harness, "copy branch name");
        assert_eq!(crate::ui::widgets::copied(), ["fence"]);
    }

    /// Start Work is on the Worktree row: a button where there is no
    /// worktree, and in the worktree's menu where there is one.
    #[test]
    fn start_work_is_on_the_worktree_row() {
        let (mut harness, app, state) = issue_harness();
        open_details(&mut harness, state);
        press(&mut harness, "start-work");
        assert!(app.start_work_confirm.with(Option::is_some));
        assert!(!state.details_open.get(), "the details stayed");

        // With a worktree, the row is the worktree's, and its menu has
        // Start Work.
        let (mut harness, _, state) = pull_request_harness();
        open_details(&mut harness, state);
        assert!(rect(&harness, "worktree menu").width() > 0.0);
        assert_eq!(rect(&harness, "start-work").width(), 0.0);
    }

    /// The worktree's menu ends with Start Work and with putting the
    /// worktree away: Perch's own is removed, the reader's is hidden.
    #[test]
    fn the_worktree_menu_starts_work_and_puts_the_worktree_away() {
        use crate::backend::Command;
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let menu = |item: &Item| {
            let menu = worktree_menu(app, "/w".into(), Vec::new());
            worktree_actions(app, state, &backend, item, menu)
        };
        let ends = |item: &Item| menu(item).outline()[4..].to_vec();

        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        assert_eq!(
            ends(&item),
            ["—", "Start Work", "—", "Remove Worktree"],
            "a worktree Perch made"
        );
        menu(&item).choose("Start Work");
        assert!(app.start_work_confirm.with(Option::is_some));
        menu(&item).choose("Remove Worktree");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::ArchiveItem { id, .. }) if id == "branch"
        ));

        // The reader's own checkout is hidden, not removed, and one
        // hidden already has nothing left to do.
        item.checkout.as_mut().unwrap().owned = false;
        assert_eq!(ends(&item), ["—", "Start Work", "—", "Hide"]);
        menu(&item).choose("Hide");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::ArchiveItem { id, .. }) if id == "branch"
        ));
        item.archived_at = Some("2026-09-20T12:00:00Z".parse().unwrap());
        assert!(ends(&item).is_empty(), "{:?}", ends(&item));

        // A merged pull request has nothing to cut from.
        let mut merged = pull_request(812);
        merged.merged = true;
        let mut item = branch_item("slatedb/slatedb");
        item.subject = Some(ItemSubject::PullRequest(merged));
        assert_eq!(ends(&item), ["—", "Remove Worktree"]);
    }

    /// A notification about pull request `number` of slatedb/slatedb.
    fn thread(id: &str, number: u64) -> perch_core::Thread {
        use perch_core::{Reason, Repository, Subject, SubjectKind, Thread};
        Thread {
            id: id.into(),
            forge: None,
            unread: false,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Mention,
            updated_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            last_read_at: None,
            subject: Subject {
                title: "Fence".into(),
                kind: SubjectKind::PullRequest,
                url: Some(format!(
                    "https://api.github.com/repos/slatedb/slatedb/pulls/{number}"
                )),
                latest_comment_url: None,
            },
            repository: Repository {
                key: "slatedb/slatedb".parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        }
    }

    /// The Inbox row is what the inbox's own row about the item offers:
    /// Done, Snooze and the rest while the inbox has it, Move to Inbox
    /// once it was put away, and no row for an item the inbox never had.
    #[test]
    fn the_inbox_row_marks_the_item_done_and_moves_it_back() {
        use crate::backend::Command;
        let app = AppState::new();
        app.notifications.set(vec![thread("10", 812)]);
        let (backend, mut commands) = Backend::recording();
        let (mut harness, state) = pull_request_window(app, pull_request(812), backend);
        let mut sent = move || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|command| match command {
                    Command::DoneNotification { thread_id, .. } => Some(("done", thread_id)),
                    Command::RestoreNotification { thread_id } => Some(("restore", thread_id)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree", "Inbox"]);
        let row = rect(&harness, "summary row Inbox");
        let mut last = row.x0;
        for name in ["inbox-done", "inbox-snooze", "inbox-more"] {
            let r = rect(&harness, name);
            assert!(within(r, row), "{name} at {r:?} is not on {row:?}");
            assert!(r.x0 >= last, "{name} at {r:?} is not after what is before");
            last = r.x1;
        }
        let item = state.item.get_untracked().unwrap();
        assert_eq!(
            notifications::more_menu_of(app, Rc::new(Backend::detached()), &item).outline(),
            ["Mark Unread", "Unsubscribe"]
        );
        sent();
        press(&mut harness, "inbox-done");
        assert_eq!(sent(), [("done", "10".to_string())]);
        assert!(!state.details_open.get(), "the details stayed");

        // Reopen the item after Done closed it. Its details now offer Restore.
        state.item.set(Some(item.clone()));
        state.pull_request.set(Some(Arc::new(pull_request(812))));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        app.notifications.set(Vec::new());
        app.done_notifications.set(vec![thread("10", 812)]);
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree", "Inbox"]);
        assert!(named(harness.root_id(), "inbox-done").is_none());
        assert!(named(harness.root_id(), "Label: \"Done\"").is_some());
        press(&mut harness, "inbox-restore");
        assert_eq!(sent(), [("restore", "10".to_string())]);
        assert!(state.details_open.get(), "the details went");

        // Snoozed says until when.
        let mut snoozed = thread("10", 812);
        snoozed.snoozed_until = Some("2026-09-21T15:00:00Z".parse().unwrap());
        app.done_notifications.set(Vec::new());
        app.snoozed_notifications.set(vec![snoozed]);
        harness.rebuild();
        harness.paint();
        let away = named(harness.root_id(), "inbox-away").unwrap();
        assert!(
            away.debug_name().contains("Snoozed until "),
            "{}",
            away.debug_name()
        );
        press(&mut harness, "inbox-restore");
        assert_eq!(sent(), [("restore", "10".to_string())]);

        // Nothing about it anywhere: no row.
        app.snoozed_notifications.set(Vec::new());
        harness.rebuild();
        harness.paint();
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);
    }

    fn grant(id: &str, key: &str, label: &str) -> WorkGrantRecord {
        WorkGrantRecord {
            id: id.into(),
            repo: "slatedb/slatedb".into(),
            key: key.into(),
            label: label.into(),
            created_at: "2026-09-22T10:00:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn the_work_may_line_counts_the_grants_by_kind() {
        let some = |grants: &[(&str, &str)]| {
            let grants: Vec<WorkGrantRecord> = grants
                .iter()
                .enumerate()
                .map(|(n, (key, label))| grant(&format!("g{n}"), key, label))
                .collect();
            grants_summary(&grants)
        };
        assert_eq!(some(&[]), "");
        // One alone is said as its card said it.
        assert_eq!(some(&[("commit", "commit")]), "commit");
        assert_eq!(
            some(&[("command:cargo test --workspace", "cargo test --workspace")]),
            "cargo test --workspace"
        );
        assert_eq!(
            some(&[("command:git status\necho hi", "git status\necho hi")]),
            "git status…"
        );
        assert_eq!(
            some(&[("network:example.com", "example.com")]),
            "example.com"
        );
        // More are counted, one or many of each, in the same order
        // whichever came first.
        assert_eq!(
            some(&[
                ("command:ls", "ls"),
                ("network:example.com", "example.com"),
                ("commit", "commit"),
            ]),
            "commit · 1 host · 1 command"
        );
        let many = [
            ("tool:Edit:src/lib.rs", "edit src/lib.rs"),
            ("network:a.com", "a.com"),
            ("network:b.com", "b.com"),
            ("command:ls", "ls"),
            ("command:pwd", "pwd"),
            ("command:cat x", "cat x"),
            ("tool:WebFetch:docs.rs", "WebFetch docs.rs"),
            ("tool:Edit:src/main.rs", "edit src/main.rs"),
            ("commit", "commit"),
        ];
        assert_eq!(
            some(&many),
            "commit · 2 hosts · 3 commands · 2 edits · 1 tool"
        );
        assert_eq!(some(&[("tool:A:a", "A a"), ("tool:B:b", "B b")]), "2 tools");
        assert_eq!(
            some(&[("commit", "commit"), ("what:ever", "?")]),
            "commit · 1 other"
        );
    }

    /// The Work may menu lists each grant by its words, with Manage in
    /// Settings under the list.
    #[test]
    fn the_work_may_menu_lists_each_grant_over_manage_in_settings() {
        let _root = floem::headless::TestRoot::new();
        let managed = Rc::new(Cell::new(false));
        let grants = [
            grant("g1", "network:example.com", "example.com"),
            grant("g2", "commit", "commit"),
        ];
        let menu = grants_menu(
            &grants,
            Rc::new(|_: String| {}),
            Rc::new({
                let managed = managed.clone();
                move || managed.set(true)
            }),
        );
        assert_eq!(
            menu.outline(),
            ["example.com", "commit", "—", "Manage in Settings"]
        );
        menu.choose("Manage in Settings");
        assert!(managed.get());
    }

    #[test]
    fn the_repository_s_grants_are_one_line_on_a_work_item_and_revoked_from_its_menu() {
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        let set_grants = |grants: Vec<WorkGrantRecord>| {
            state.grants.update(|all| {
                all.insert("slatedb/slatedb".parse().unwrap(), grants);
            });
        };
        set_grants(vec![
            grant("g1", "network:example.com", "example.com"),
            grant("g2", "commit", "commit"),
            grant("g3", "command:cargo test", "cargo test"),
        ]);
        let (backend, mut commands) = Backend::recording();
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let settle = |harness: &mut floem::headless::HeadlessHarness| {
            for _ in 0..3 {
                harness.rebuild();
                harness.paint();
            }
        };
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree", "Work may"]);
        let mut asked = false;
        while let Ok(command) = commands.try_recv() {
            asked |= matches!(command, crate::backend::Command::ListGrants { ref repo } if repo == &"github.com/slatedb/slatedb".parse().unwrap());
        }
        assert!(asked, "the grants are asked for as the item opens");

        // One line, in the row, however many there are.
        let row = rect(&harness, "summary row Work may");
        let chip_id = named(harness.root_id(), "work may menu").expect("no Work may menu");
        assert!(named(chip_id, "\"commit · 1 host · 1 command\"").is_some());
        let chip = chip_id.get_visual_rect_no_clip();
        assert!(within(chip, row), "the chip at {chip:?} is outside {row:?}");
        assert!(row.height() <= theme::SUMMARY_ROW + 1.0, "{row:?}");

        // Its menu lists them; a grant's × takes it back and leaves the
        // menu up for the next.
        harness.click(chip.center().x, chip.center().y);
        settle(&mut harness);
        assert!(crate::ui::menu::is_open(), "the chip opens its menu");
        let first = rect(&harness, "menu-row:example.com");
        harness.pointer_move(first.center().x, first.center().y);
        settle(&mut harness);
        let cross = rect(&harness, "menu-cross:example.com");
        harness.click(cross.center().x, cross.center().y);
        settle(&mut harness);
        let mut revoked = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let crate::backend::Command::RevokeGrant { id } = command {
                revoked.push(id);
            }
        }
        assert_eq!(revoked, ["g1"]);
        assert!(crate::ui::menu::is_open(), "the menu stays up");

        // The backend sends what is left; the line says so, and the menu
        // stays up over it.
        set_grants(vec![
            grant("g2", "commit", "commit"),
            grant("g3", "command:cargo test", "cargo test"),
        ]);
        settle(&mut harness);
        assert!(crate::ui::menu::is_open());
        let chip_id = named(harness.root_id(), "work may menu").unwrap();
        assert!(named(chip_id, "\"commit · 1 command\"").is_some());

        // Manage in Settings opens Settings on Repositories.
        let manage = rect(&harness, "menu-row:Manage in Settings");
        harness.click(manage.center().x, manage.center().y);
        settle(&mut harness);
        assert!(!crate::ui::menu::is_open());
        assert!(app.settings.open.get_untracked());
        assert_eq!(
            app.settings.section.get_untracked(),
            crate::ui::settings::Section::Repositories
        );
        crate::ui::settings::close(app, false);
        settle(&mut harness);

        // A long command alone gives way inside the row.
        let long = format!("cargo test {}", "--some-flag ".repeat(40));
        set_grants(vec![grant("g4", &format!("command:{long}"), &long)]);
        open_details(&mut harness, state);
        settle(&mut harness);
        let row = rect(&harness, "summary row Work may");
        let chip = rect(&harness, "work may menu");
        assert!(within(chip, row), "the chip at {chip:?} is outside {row:?}");

        // None left: no row.
        set_grants(Vec::new());
        settle(&mut harness);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);
    }

    /// The worktree menu offers Always Trust for each server held, and
    /// Stop Trusting for each one trusted on the whole repository, held
    /// or not; each sends the repository and the server.
    #[test]
    fn the_worktree_menu_trusts_a_server_on_the_repository_and_stops() {
        use crate::backend::Command;
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        let menu = |held: &[perch_lsp::ServerKind]| {
            crate::ui::widgets::worktree_menu(
                app,
                "/w".into(),
                trust_rows(app, &backend, &item, held),
            )
        };
        let mut sent = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|command| match command {
                    Command::TrustServerInRepo {
                        repo,
                        kind,
                        trusted,
                    } => Some((repo, kind, trusted)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        // A line first is dropped as the menu is drawn.
        let reveal = format!("Reveal in {}", crate::ui::widgets::FILE_MANAGER);
        assert_eq!(
            menu(&[]).outline()[..2],
            ["—", reveal.as_str()],
            "nothing held or trusted"
        );
        let held = menu(&[rust]);
        assert_eq!(
            held.outline()[..3],
            [
                "Trust and Start rust-analyzer",
                "Always Trust rust-analyzer in slatedb/slatedb",
                "—"
            ]
        );
        held.choose("Always Trust rust-analyzer in slatedb/slatedb");
        assert_eq!(
            sent(),
            [("github.com/slatedb/slatedb".parse().unwrap(), rust, true)]
        );

        app.apply(crate::backend::Event::TrustedServers(vec![(
            "SlateDB/SlateDB".parse().unwrap(),
            rust,
        )]));
        let trusted = menu(&[]);
        assert_eq!(
            trusted.outline()[0],
            "Stop Trusting rust-analyzer in slatedb/slatedb"
        );
        trusted.choose("Stop Trusting rust-analyzer in slatedb/slatedb");
        assert_eq!(
            sent(),
            [("github.com/slatedb/slatedb".parse().unwrap(), rust, false)]
        );
    }

    #[test]
    fn the_worktree_warning_says_once_what_waits() {
        use perch_lsp::ServerKind;
        assert_eq!(
            held_tip(&[ServerKind::RustAnalyzer]),
            "rust-analyzer waits for you to trust this code"
        );
        assert_eq!(
            held_tip(&[ServerKind::RustAnalyzer, ServerKind::Jdtls]),
            "rust-analyzer and jdtls wait for you to trust this code"
        );
    }

    /// While a server waits for the reader to trust the code, the worktree
    /// has a warning and its menu starts with Trust and Start, which does
    /// what the toast's button does, however long ago the toast went.
    #[test]
    fn a_held_server_is_trusted_from_the_worktree_menu() {
        use crate::backend::Command;
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        state.item.set(Some(Arc::new(item.clone())));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        app.open_item.set(Some("branch".into()));
        let (backend, mut commands) = Backend::recording();
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let settle = |harness: &mut floem::headless::HeadlessHarness| {
            harness.rebuild();
            harness.paint();
        };
        settle(&mut harness);
        open_details(&mut harness, state);
        let open_menu = |harness: &mut floem::headless::HeadlessHarness| {
            let chip = rect(harness, "worktree menu").center();
            harness.pointer_down(chip.x, chip.y);
            settle(harness);
            assert!(crate::ui::menu::is_open());
        };
        let trusted = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|command| match command {
                    Command::TrustLanguageServers { item_id, .. } => Some(item_id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        // Nothing held: no warning, and nothing to trust in the menu.
        assert_eq!(rect(&harness, "untrusted").width(), 0.0);
        open_menu(&mut harness);
        let reveal = format!("menu-row:Reveal in {}", crate::ui::widgets::FILE_MANAGER);
        assert!(named(harness.root_id(), &reveal).is_some());
        assert!(named(harness.root_id(), "menu-row:Trust").is_none());
        crate::ui::menu::close();
        settle(&mut harness);

        let rust = perch_lsp::ServerKind::RustAnalyzer;
        state.set_server_status(rust, perch_lsp::Status::Held);
        state.set_server_status(perch_lsp::ServerKind::Jdtls, perch_lsp::Status::Held);
        app.offer_server(
            crate::state::ServerOffer::held(&item, &[rust, perch_lsp::ServerKind::Jdtls]),
            false,
        );
        settle(&mut harness);
        assert!(
            rect(&harness, "untrusted").width() > 0.0,
            "a warning by the name"
        );
        assert!(trusted(&mut commands).is_empty());
        open_menu(&mut harness);
        let row = rect(&harness, "menu-row:Trust and Start rust-analyzer and jdtls");
        let first = rect(&harness, "menu-row:");
        assert_eq!(row, first, "Trust and Start comes first");
        harness.click(row.center().x, row.center().y);
        settle(&mut harness);
        assert!(!crate::ui::menu::is_open());
        assert_eq!(trusted(&mut commands), ["branch"]);
        assert!(
            app.current_toast().is_none(),
            "the toast's ask goes with it"
        );

        // In dark, the warning goes dark too.
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );
    }

    #[test]
    fn a_branch_of_the_readers_own_has_its_repository_where_a_pull_request_has_its_status() {
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(Backend::detached()));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();
        assert!(named(harness.root_id(), "state pill").is_none());
        // There is nothing to merge, and the line starts at the
        // repository.
        assert_eq!(rect(&harness, "merge-control").width(), 0.0);
        let line = rect(&harness, "summary line");
        let repo = rect(&harness, "repository line");
        assert_eq!(
            repo.x0, line.x0,
            "the repository at {repo:?} is not where the line starts"
        );
        // A branch has no page, and its repository leads nowhere.
        crate::ui::widgets::opened();
        harness.click(repo.center().x, repo.center().y);
        assert_eq!(crate::ui::widgets::opened(), Vec::<String>::new());
        // Its worktree is in the details, as a pull request's is.
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);
        assert!(within(
            rect(&harness, "worktree menu"),
            rect(&harness, "summary row Worktree")
        ));
    }

    #[test]
    fn the_number_opens_details_with_the_forge_link() {
        let (mut harness, _, state) = pull_request_harness();
        let number = rect(&harness, "item reference");
        harness.click(number.center().x, number.center().y);
        harness.rebuild();
        harness.paint();
        assert!(state.details_open.get());
        crate::ui::widgets::opened();
        press(&mut harness, "open on github");
        assert_eq!(
            crate::ui::widgets::opened(),
            ["https://github.com/slatedb/slatedb/pull/812"]
        );
    }

    #[test]
    fn a_short_ref_is_a_hash_cut_to_seven_or_a_branch_whole() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(short_ref(sha), "0123456");
        assert_eq!(short_ref("main"), "main");
    }

    #[test]
    fn every_state_the_pill_can_show_has_a_word() {
        for s in [
            SubjectState::PrOpen,
            SubjectState::PrDraft,
            SubjectState::PrMerged,
            SubjectState::PrClosed,
            SubjectState::IssueOpen,
            SubjectState::IssueClosed,
            SubjectState::IssueNotPlanned,
        ] {
            assert!(
                !state_word(s, perch_core::ForgeKind::Local).is_empty(),
                "{s:?}"
            );
        }
    }

    #[test]
    fn the_author_or_a_writer_may_change_an_open_pull_request_to_or_from_a_draft() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("U".into(), String::new())));
        let state = ReviewState::new();
        let with = |author: &str, change: &dyn Fn(&mut perch_core::PullRequest)| {
            let mut pr = pull_request(7);
            pr.author_login = author.into();
            change(&mut pr);
            state.pull_request.set(Some(Arc::new(pr)));
        };
        let permission = |permission: Option<perch_core::RepositoryPermission>| {
            state
                .pull_request_overview
                .set(permission.map(|permission| {
                    Arc::new(perch_core::PullRequestOverview {
                        head_sha: "h".into(),
                        mergeable: perch_core::MergeableState::Mergeable,
                        merge_state: perch_core::MergeState::Clean,
                        review_decision: None,
                        viewer_can_merge_as_admin: false,
                        viewer_can_merge: None,
                        viewer_can_update_change: None,
                        viewer_permission: Some(permission),
                        allowed_merge_methods: Default::default(),
                        auto_merge_allowed: None,
                        auto_merge_enabled: false,
                        checks: perch_core::Checks {
                            state: CheckState::Passing,
                            url: None,
                            runs: Vec::new(),
                        },
                        squash_message: Default::default(),
                        merge_message: Default::default(),
                        cross_repository: false,
                        maintainer_can_modify: false,
                    })
                }));
        };
        with("u", &|_| {});
        assert!(may_set_draft(app, state), "its author, in any case");
        with("u", &|pr| pr.draft = true);
        assert!(may_set_draft(app, state));
        with("someone", &|_| {});
        assert!(
            !may_set_draft(app, state),
            "someone else's, with no word on access"
        );
        permission(Some(perch_core::RepositoryPermission::Triage));
        assert!(!may_set_draft(app, state));
        permission(Some(perch_core::RepositoryPermission::Write));
        assert!(
            may_set_draft(app, state),
            "someone who may write to the repository"
        );
        with("u", &|pr| pr.merged = true);
        assert!(!may_set_draft(app, state));
        with("u", &|pr| pr.state = "closed".into());
        assert!(!may_set_draft(app, state));
        with("u", &|_| {});
        state.offline.set(true);
        assert!(!may_set_draft(app, state));
    }

    #[test]
    fn forge_permission_controls_draft_close_and_reopen_independently_of_the_public_viewer() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new().with_forges(app);
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::from_summaries(vec![perch_forge::ForgeSummary {
                id: perch_core::ForgeId::new("team").unwrap(),
                kind: perch_core::ForgeKind::GitLab,
                host: "gitlab.example".into(),
                web_base_path: None,
                plain_http: false,
                capabilities: perch_forge::ForgeCapabilities::DRAFT_TOGGLE
                    | perch_forge::ForgeCapabilities::CHANGE_CLOSE
                    | perch_forge::ForgeCapabilities::CHANGE_REOPEN,
                experimental: false,
                auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
                viewer_identity: None,
            }]),
        ));
        let mut pull = pull_request(7);
        pull.repo = perch_core::RepoKey::new("gitlab.example", "team/one").unwrap();
        app.viewer
            .set(Some((pull.author_login.clone(), String::new())));
        state.pull_request.set(Some(Arc::new(pull.clone())));
        assert!(!may_set_draft(app, state));
        let mut view = overview(perch_core::Checks {
            state: CheckState::Passing,
            url: None,
            runs: vec![],
        });
        for permission in [true, false] {
            view.viewer_can_update_change = Some(permission);
            state
                .pull_request_overview
                .set(Some(Arc::new(view.clone())));
            state.pull_request.set(Some(Arc::new(pull.clone())));
            assert_eq!(may_set_draft(app, state), permission);
            assert_eq!(may_change_state(app, state), permission);
            let mut closed = pull.clone();
            closed.state = "closed".into();
            state.pull_request.set(Some(Arc::new(closed)));
            assert_eq!(may_change_state(app, state), permission);
            assert!(!may_set_draft(app, state));
        }
    }

    #[test]
    fn the_state_pill_s_menu_changes_a_pull_request_to_or_from_a_draft() {
        use crate::backend::Command;

        let _root = floem::headless::TestRoot::new();
        let state = ReviewState::new();
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        state.item.set(Some(Arc::new(item)));
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let pill = floem::ViewId::new();
        let app = AppState::new();
        let menu = |subject| state_menu(app, state, backend.clone(), subject, (true, false), pill);

        assert_eq!(menu(SubjectState::PrDraft).outline(), ["Ready for review"]);
        menu(SubjectState::PrDraft).choose("Ready for review");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::SetDraft { item_id, draft: false }) if item_id == "pr"
        ));
        assert_eq!(state.draft_pending.get_untracked(), Some(false));
        // Under way: said, and not to be pressed again.
        assert_eq!(
            menu(SubjectState::PrDraft).outline(),
            ["(Marking ready for review…)"]
        );

        state.draft_pending.set(None);
        assert_eq!(menu(SubjectState::PrOpen).outline(), ["Convert to draft"]);
        menu(SubjectState::PrOpen).choose("Convert to draft");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::SetDraft { item_id, draft: true }) if item_id == "pr"
        ));

        state.draft_pending.set(None);
        assert!(menu(SubjectState::PrMerged).is_empty());
    }

    #[test]
    fn the_state_pill_s_menu_closes_and_reopens_a_pull_request_or_an_issue() {
        use crate::backend::Command;
        use perch_core::IssueCloseReason;

        let _root = floem::headless::TestRoot::new();
        let state = ReviewState::new();
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "it".into();
        state.item.set(Some(Arc::new(item)));
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let pill = floem::ViewId::new();
        let app = AppState::new();
        let menu = |subject, may| state_menu(app, state, backend.clone(), subject, may, pill);
        let mut sent = move || match commands.try_recv() {
            Ok(Command::ChangeState { item_id, change }) if item_id == "it" => change,
            other => panic!("{other:?}"),
        };

        assert_eq!(
            menu(SubjectState::PrOpen, (true, true)).outline(),
            ["Convert to draft", "—", "Close pull request"]
        );
        assert_eq!(
            menu(SubjectState::PrDraft, (false, true)).outline(),
            ["Close pull request"]
        );
        menu(SubjectState::PrOpen, (false, true)).choose("Close pull request");
        assert_eq!(sent(), StateChange::ClosePullRequest);
        assert_eq!(
            menu(SubjectState::PrOpen, (true, true)).outline(),
            ["(Closing…)"]
        );

        state.state_pending.set(None);
        assert_eq!(
            menu(SubjectState::PrClosed, (false, true)).outline(),
            ["Reopen pull request", "—", "Convert to issue…"]
        );
        menu(SubjectState::PrClosed, (false, true)).choose("Reopen pull request");
        assert_eq!(sent(), StateChange::Reopen);
        assert_eq!(
            menu(SubjectState::PrClosed, (false, true)).outline(),
            ["(Reopening…)"]
        );

        state.state_pending.set(None);
        assert_eq!(
            menu(SubjectState::IssueOpen, (false, true)).outline(),
            [
                "Close as completed",
                "Close as not planned",
                "Close as duplicate…"
            ]
        );
        menu(SubjectState::IssueOpen, (false, true)).choose("Close as not planned");
        assert_eq!(
            sent(),
            StateChange::CloseIssue(IssueCloseReason::NotPlanned)
        );

        // A duplicate is searched for first, under the pill, and closes at
        // a pick; Escape there leaves the search rather than going to the
        // composer's ways.
        state.state_pending.set(None);
        menu(SubjectState::IssueOpen, (false, true)).choose("Close as duplicate…");
        assert!(state
            .close_menu
            .get_untracked()
            .is_some_and(|m| m.duplicate && m.direct));
        crate::review::close_menu::back(state);
        assert_eq!(state.close_menu.get_untracked(), None);

        for closed in [SubjectState::IssueClosed, SubjectState::IssueNotPlanned] {
            assert_eq!(menu(closed, (false, true)).outline(), ["Reopen issue"]);
        }
        menu(SubjectState::IssueClosed, (false, true)).choose("Reopen issue");
        assert_eq!(sent(), StateChange::Reopen);

        state.state_pending.set(None);
        assert!(menu(SubjectState::IssueOpen, (false, false)).is_empty());
        assert!(menu(SubjectState::PrClosed, (true, false)).is_empty());
    }

    /// A closed pull request's menu unfolds the form that opens an issue
    /// from it, sending nothing and changing no state.
    #[test]
    fn the_state_pill_s_menu_converts_a_closed_pull_request_to_an_issue() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "pr".into();
        state.item.set(Some(Arc::new(item)));
        let mut closed = pull_request(7);
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        let (backend, mut commands) = Backend::recording();
        let menu = state_menu(
            app,
            state,
            Rc::new(backend),
            SubjectState::PrClosed,
            (false, true),
            floem::ViewId::new(),
        );

        menu.choose("Convert to issue…");
        assert!(commands.try_recv().is_err(), "nothing goes from the menu");
        assert_eq!(state.state_pending.get_untracked(), None);
        let draft = app
            .issue_drafts
            .with_untracked(|d| d.get("pr").cloned())
            .expect("no form");
        assert!(draft.unfolded && !draft.closes);
    }

    #[test]
    fn who_may_close_or_reopen_is_the_author_a_triager_or_whom_github_says() {
        let (_harness, app, state) = issue_harness();
        app.viewer.set(Some(("U".into(), String::new())));
        assert!(
            may_change_state(app, state),
            "the issue's author, until GitHub says"
        );
        state.issue_closable.set(Some(false));
        assert!(!may_change_state(app, state));
        state.issue_closable.set(Some(true));
        assert!(may_change_state(app, state));
        state.offline.set(true);
        assert!(!may_change_state(app, state));
        state.offline.set(false);

        let mut closed = (*state.issue.get_untracked().unwrap()).clone();
        closed.state = "closed".into();
        state.issue.set(Some(Arc::new(closed)));
        assert!(
            !may_change_state(app, state),
            "a closed issue waits for GitHub"
        );
        state.issue_reopenable.set(Some(true));
        assert!(may_change_state(app, state));

        state.issue.set(None);
        let mut pr = pull_request(7);
        pr.author_login = "someone".into();
        state.pull_request.set(Some(Arc::new(pr.clone())));
        assert!(!may_change_state(app, state));
        pr.author_login = "u".into();
        state.pull_request.set(Some(Arc::new(pr.clone())));
        assert!(may_change_state(app, state));
        pr.state = "closed".into();
        state.pull_request.set(Some(Arc::new(pr.clone())));
        assert!(may_change_state(app, state), "to reopen it");
        pr.merged = true;
        state.pull_request.set(Some(Arc::new(pr)));
        assert!(!may_change_state(app, state));
    }

    #[test]
    fn push_is_offered_for_ones_own_pull_request_ahead_and_not_behind() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("u".into(), String::new())));
        let state = ReviewState::new();
        let with = |ahead: u32, behind: u32, author: &str| {
            let mut item = Item::new(
                &"slatedb/slatedb".parse().unwrap(),
                "2026-09-20T09:00:00Z".parse().unwrap(),
            );
            let mut pr = pull_request(7);
            pr.author_login = author.into();
            item.subject = Some(ItemSubject::PullRequest(pr));
            item.checkout = Some(perch_core::ItemCheckout {
                branch: "feature".into(),
                base_ref: "main".into(),
                head_sha: "w".into(),
                path: "/tmp/perch-push-test".into(),
                owned: false,
                on_disk: true,
                churn: None,
                last_seen_head: None,
                divergence: Some(perch_core::Divergence {
                    head: "w".into(),
                    pr_head: "h".into(),
                    ahead,
                    behind,
                }),
                source: None,
            });
            state.item.set(Some(Arc::new(item)));
        };
        with(2, 0, "u");
        assert!(can_push(app, state));
        with(2, 1, "u");
        assert!(!can_push(app, state), "a push there would need force");
        with(0, 1, "u");
        assert!(!can_push(app, state));
        with(2, 0, "someone");
        assert!(!can_push(app, state), "not the reader's pull request");
    }

    fn check(name: &str, state: perch_core::CheckRunState) -> perch_core::Check {
        perch_core::Check {
            name: name.into(),
            workflow: None,
            event: None,
            state,
            description: None,
            url: None,
            started_at: None,
            completed_at: None,
            kind: perch_core::CheckKind::CheckRun,
        }
    }

    fn checks(runs: Vec<perch_core::Check>) -> Checks {
        let state = if runs.iter().any(|c| c.state.is_failing()) {
            CheckState::Failing {
                workflow: "CI".into(),
            }
        } else if runs.iter().any(|c| c.state.is_pending()) {
            CheckState::Running
        } else {
            CheckState::Passing
        };
        Checks {
            state,
            url: None,
            runs,
        }
    }

    /// `failing` checks failed and `passing` more passed.
    fn checks_of(failing: &[&str], passing: usize) -> Checks {
        use perch_core::CheckRunState;
        let mut runs: Vec<_> = failing
            .iter()
            .map(|name| check(name, CheckRunState::Failure))
            .collect();
        runs.extend((0..passing).map(|i| check(&format!("job-{i}"), CheckRunState::Success)));
        checks(runs)
    }

    /// GitHub's overview of pull request 812 at its head `h`: the reader
    /// may write, nothing conflicts, and it is approved.
    fn overview(checks: Checks) -> perch_core::PullRequestOverview {
        perch_core::PullRequestOverview {
            head_sha: "h".into(),
            mergeable: perch_core::MergeableState::Mergeable,
            merge_state: perch_core::MergeState::Clean,
            review_decision: Some(perch_core::ReviewDecision::Approved),
            viewer_can_merge_as_admin: false,
            viewer_can_merge: None,
            viewer_can_update_change: None,
            viewer_permission: Some(perch_core::RepositoryPermission::Write),
            allowed_merge_methods: perch_core::MergeMethods {
                merge: true,
                squash: true,
                rebase: true,
            },
            auto_merge_allowed: None,
            auto_merge_enabled: false,
            checks,
            squash_message: Default::default(),
            merge_message: Default::default(),
            cross_repository: false,
            maintainer_can_modify: false,
        }
    }

    /// What the checks' glyph says under the pointer.
    fn checks_say(state: ReviewState) -> Option<(Tone, String)> {
        checks_line_now(state).map(|line| {
            let (_, standing) = checks_standing(&line);
            (standing.tone, standing.says)
        })
    }

    fn standing(tone: Tone, says: &str) -> Option<Standing> {
        Some(Standing::new(tone, says))
    }

    #[test]
    fn the_checks_name_what_failed_and_count_what_passed() {
        let line = |checks: &Checks| {
            checks_line_of(checks, "Checks").map(|line| (line.verdict, line.words()))
        };
        assert_eq!(
            line(&checks_of(&["clippy"], 13)),
            Some((Verdict::Failing, "clippy failed · 13 passed".into()))
        );
        assert_eq!(
            line(&checks_of(&["clippy", "fmt"], 12)),
            Some((Verdict::Failing, "2 failed · 12 passed".into()))
        );
        assert_eq!(
            line(&checks_of(&["clippy", "fmt", "test"], 0)),
            Some((Verdict::Failing, "3 failed".into()))
        );
        // One check failing on push and on pull_request is one name.
        assert_eq!(
            line(&checks_of(&["clippy", "clippy"], 1)),
            Some((Verdict::Failing, "clippy failed · 1 passed".into()))
        );
        assert_eq!(
            line(&checks_of(&[], 14)),
            Some((Verdict::Passing, "14 passed".into()))
        );
        let mut running = checks_of(&[], 3);
        running
            .runs
            .push(check("test", perch_core::CheckRunState::Pending));
        running.state = CheckState::Running;
        assert_eq!(
            line(&running),
            Some((Verdict::Running, "Checks running".into()))
        );

        // The cached rollup has no list: its verdict, and the run that
        // failed by name.
        let rollup = |state| Checks {
            state,
            url: None,
            runs: Vec::new(),
        };
        assert_eq!(
            line(&rollup(CheckState::Passing)),
            Some((Verdict::Passing, "Checks passed".into()))
        );
        assert_eq!(
            line(&rollup(CheckState::Failing {
                workflow: "CI".into()
            })),
            Some((Verdict::Failing, "CI failed".into()))
        );
        assert_eq!(line(&rollup(CheckState::Unknown)), None);
    }

    /// The byline picks up live checks without duplicating Merge.
    #[test]
    fn the_checks_lead_the_status_group_and_the_summary_has_no_merge() {
        let (mut harness, _, state) = pull_request_harness();
        assert!(named(harness.root_id(), "summary row Checks").is_none());
        assert_eq!(
            checks_say(state),
            Some((Tone::Good, "Checks passed".into()))
        );
        let group = rect(&harness, "status group");
        assert!(within(group, rect(&harness, "description byline")));
        assert!(named(harness.root_id(), "Checks passed").is_some());

        // The overview brings the review and the merge after it.
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&[], 14)))));
        harness.rebuild();
        harness.paint();
        assert_eq!(checks_say(state), Some((Tone::Good, "14 passed".into())));
        let glyph = rect(&harness, "status group");

        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&["clippy"], 13)))));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            checks_say(state),
            Some((Tone::Bad, "clippy failed · 13 passed".into()))
        );
        // The bar says the short of it; the rest is under the pointer.
        assert_eq!(
            checks_line_now(state).map(|line| line.text),
            Some("clippy failed".into())
        );
        // In the same place, whatever it says.
        assert_eq!(rect(&harness, "status group").origin(), glyph.origin());

        let mut running = checks_of(&[], 2);
        running
            .runs
            .push(check("test", perch_core::CheckRunState::Pending));
        running.state = CheckState::Running;
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(running))));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            checks_say(state),
            Some((Tone::Waiting, "Checks running".into()))
        );
        assert!(named(harness.root_id(), "Checks running").is_some());
        // Merge is the item bar's, and the checks' detail their menu:
        // the head says whether it merges cleanly, and has none of
        // Merge's controls.
        let head = named(harness.root_id(), "description head").expect("no head");
        for gone in [
            "merge-split",
            "merge-button",
            "merge-popover",
            "merge-action",
        ] {
            assert!(named(head, gone).is_none(), "{gone} is in the head");
        }
    }

    /// The glyph's menu lists every check, what failed first, then what
    /// runs, then what passed, and last the checks on GitHub; a press on
    /// the glyph opens it, and a long list scrolls in it.
    #[test]
    fn the_checks_menu_lists_what_failed_first_and_opens_from_the_glyph() {
        use perch_core::CheckRunState;

        let (mut harness, _, state) = pull_request_harness();
        // Before GitHub lists them, the rollup has only its verdict.
        assert_eq!(
            checks_menu(state, Menu::new()).outline(),
            [
                "(The list of checks hasn't loaded)",
                "—",
                "Open checks on GitHub"
            ]
        );

        let mut listed = checks(vec![
            check("build", CheckRunState::Success),
            check("clippy", CheckRunState::Failure),
            check("test", CheckRunState::Pending),
            check("docs", CheckRunState::Success),
            check("fmt", CheckRunState::TimedOut),
        ]);
        listed.runs[1].url = Some("https://github.com/slatedb/slatedb/runs/1".into());
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(listed))));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            checks_menu(state, Menu::new()).outline(),
            [
                "clippy",
                "fmt",
                "test",
                "build",
                "docs",
                "—",
                "Open checks on GitHub"
            ]
        );

        let pill = rect(&harness, "status group").center();
        harness.click(pill.x, pill.y);
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
        assert!(
            crate::ui::menu::is_open(),
            "the glyph did not open its menu"
        );
        let panel = named(harness.root_id(), "menu-panel:0").expect("no menu panel");
        assert!(
            named(panel, "turning arrow").is_some(),
            "running check in menu does not turn"
        );
        crate::ui::menu::close();
        harness.rebuild();
        harness.paint();
        assert!(named(harness.root_id(), "menu-panel:0").is_none());

        // Forty checks scroll in a menu no taller than its cap.
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&["clippy"], 40)))));
        harness.rebuild();
        harness.paint();
        let pill = rect(&harness, "status group").center();
        harness.click(pill.x, pill.y);
        for _ in 0..4 {
            harness.rebuild();
            harness.paint();
        }
        let panel = rect(&harness, "menu-panel:0");
        assert!(
            panel.height() > 0.0 && panel.height() <= CHECKS_MENU_HEIGHT,
            "the menu at {panel:?} is not capped"
        );
        crate::ui::menu::close();
    }

    #[test]
    fn the_byline_tracks_the_review_and_merge_across_refreshes() {
        let (mut harness, _, state) = pull_request_harness();
        let status_says = |harness: &floem::headless::HeadlessHarness, text: &str| {
            let status = named(harness.root_id(), "status group").unwrap();
            assert!(named(status, text).is_some(), "expected {text} in status");
        };
        status_says(&harness, "Checks passed");

        // Approved and mergeable: both green, in order after the checks.
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&[], 1)))));
        harness.rebuild();
        harness.paint();
        assert_eq!(review_standing(state), standing(Tone::Good, "Approved"));
        assert_eq!(
            merge_standing(state),
            standing(Tone::Good, "No conflicts with main")
        );
        status_says(&harness, "Approved");
        let places = rect(&harness, "status group").origin();

        let mut waiting = overview(checks_of(&[], 1));
        waiting.review_decision = Some(perch_core::ReviewDecision::ReviewRequested);
        state.pull_request_overview.set(Some(Arc::new(waiting)));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            review_standing(state),
            standing(Tone::Waiting, "Needs approval")
        );

        let mut blocked = overview(checks_of(&[], 1));
        blocked.review_decision = Some(perch_core::ReviewDecision::ChangesRequested);
        blocked.mergeable = perch_core::MergeableState::Conflicting;
        state
            .pull_request_overview
            .set(Some(Arc::new(blocked.clone())));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            review_standing(state),
            standing(Tone::Bad, "Changes requested")
        );
        assert_eq!(
            merge_standing(state),
            standing(Tone::Bad, "Conflicts with main")
        );
        assert_eq!(rect(&harness, "status group").origin(), places);
        status_says(&harness, "Changes requested");
        assert_eq!(merge_word(Tone::Bad), "Conflicts");
        assert_eq!(merge_word(Tone::Good), "No conflicts");

        // No decision, where the repository asks for no review, and a
        // merge GitHub is still working out: neither has a glyph.
        let mut unknown = overview(checks_of(&[], 1));
        unknown.review_decision = None;
        unknown.mergeable = perch_core::MergeableState::Unknown;
        unknown.merge_state = perch_core::MergeState::Unknown;
        state.pull_request_overview.set(Some(Arc::new(unknown)));
        harness.rebuild();
        harness.paint();
        status_says(&harness, "1 passed");
        state
            .pull_request_overview
            .set(Some(Arc::new(blocked.clone())));
        harness.rebuild();
        harness.paint();

        // Two reviewers approved, a comment after an approval leaving it
        // standing: the Reviewers row draws both as approving.
        let review = |id: u64, user: &str, verdict: &str, at: &str| perch_core::Review {
            id,
            remote_id: None,
            handle: None,
            user: user.into(),
            user_avatar_url: String::new(),
            body: String::new(),
            state: verdict.into(),
            submitted_at: Some(at.parse().unwrap()),
            html_url: String::new(),
            reactions: Default::default(),
            viewer_can_update: false,
        };
        state.discussion.set(Some(Arc::new(perch_core::Discussion {
            reviews: vec![
                review(1, "ann", "CHANGES_REQUESTED", "2026-09-20T09:00:00Z"),
                review(2, "ann", "APPROVED", "2026-09-20T10:00:00Z"),
                review(3, "bob", "APPROVED", "2026-09-20T10:30:00Z"),
                review(4, "bob", "COMMENTED", "2026-09-20T11:00:00Z"),
            ],
            ..Default::default()
        })));
        let reviewers = github_data(state).reviewers;
        let verdict = |login: &str| {
            reviewers
                .iter()
                .find(|(user, ..)| user == login)
                .and_then(|(.., verdict)| verdict.clone())
        };
        assert_eq!(verdict("ann").as_deref(), Some("APPROVED"), "{reviewers:?}");
        assert_eq!(verdict("bob").as_deref(), Some("APPROVED"), "{reviewers:?}");
        // The overview says changes are asked for, and the discussion,
        // read apart from it, names nobody asking: the review's status
        // says nothing under the pointer rather than who approved.
        assert_eq!(review_said(state), "");
        // Approved, it names who approved.
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&[], 1)))));
        assert_eq!(review_said(state), "Approved by ann and bob");
        // Then whoever asks for changes after them, but not one who only
        // commented, nor a review GitHub gives no login for.
        state.discussion.update(|discussion| {
            let mut next = perch_core::Discussion::clone(discussion.as_ref().unwrap());
            for (id, user, verdict) in [
                (5, "cat", "CHANGES_REQUESTED"),
                (6, "dee", "COMMENTED"),
                (7, "", "APPROVED"),
            ] {
                next.reviews
                    .push(review(id, user, verdict, "2026-09-20T12:00:00Z"));
            }
            *discussion = Some(Arc::new(next));
        });
        state
            .pull_request_overview
            .set(Some(Arc::new(blocked.clone())));
        assert_eq!(
            review_said(state),
            "Approved by ann and bob\nChanges requested by cat"
        );

        // Read again: what was said stays meanwhile.
        state.pull_request_overview_loading.set(true);
        state.pull_request_overview.set(None);
        harness.rebuild();
        harness.paint();
        status_says(&harness, "Changes requested");

        // Closed or merged, there is nothing left to be ready for, though
        // GitHub's overview still says approved and no conflicts.
        state.pull_request_overview_loading.set(false);
        for merged in [false, true] {
            let mut pull = crate::review::header::tests::pull_request(812);
            pull.state = "closed".into();
            pull.merged = merged;
            state.pull_request.set(Some(Arc::new(pull)));
            state
                .pull_request_overview
                .set(Some(Arc::new(overview(checks_of(&[], 1)))));
            harness.rebuild();
            harness.paint();
            status_says(&harness, "1 passed");
            assert!(merge_standing(state).is_none());
            assert!(review_standing(state).is_none());
        }
    }

    #[test]
    fn the_byline_shows_blockers_before_pending_work_and_success() {
        let approval = standing(Tone::Waiting, "Needs approval");
        let passed = standing(Tone::Good, "Passed");
        let conflicts = standing(Tone::Bad, "Conflicts");
        assert_eq!(primary_status(None, None, None), None);
        assert_eq!(
            primary_status(approval.clone(), passed.clone(), None),
            approval
        );
        assert_eq!(
            primary_status(approval.clone(), passed, conflicts.clone()),
            conflicts
        );
        assert_eq!(
            primary_status(approval, standing(Tone::Bad, "clippy failed"), None),
            standing(Tone::Bad, "clippy failed")
        );
    }

    /// The description is the page's document, not a box: no frame round
    /// it, and a hairline at its foot that ends it.
    #[test]
    fn the_description_has_no_frame_and_a_hairline_at_its_foot() {
        let (harness, _, _) = pull_request_harness();
        let description = rect(&harness, "card:description");
        let heading = rect(&harness, "item heading");
        // The title starts at the page's edge, with no frame's padding
        // before it.
        assert_eq!(heading.x0, description.x0);
        let foot = rect(&harness, "description foot");
        assert_eq!(foot.height(), 1.0);
        assert_eq!((foot.x0, foot.x1), (description.x0, description.x1));
        assert_eq!(foot.y1, description.y1, "the hairline does not end it");
    }

    /// The width of a view, zero while it is hidden.
    fn width_of(id: floem::ViewId) -> f64 {
        id.get_visual_rect_no_clip().width()
    }

    #[test]
    fn line_counts_update_in_the_byline_without_resizing_the_code_tab() {
        let (mut harness, _, state) = pull_request_harness();
        let width = rect(&harness, "Code pill").width();
        let mut pull = pull_request(812);
        (pull.additions, pull.deletions) = (961, 121);
        state.pull_request.set(Some(Arc::new(pull)));
        harness.rebuild();
        harness.paint();

        assert_eq!(rect(&harness, "Code pill").width(), width);
        let byline = named(harness.root_id(), "description byline").unwrap();
        assert!(named(byline, "Label: \"+961\"").is_some());
        assert!(named(byline, "Label: \"-121\"").is_some());
    }

    #[test]
    fn a_long_check_name_gives_way_rather_than_run_past_the_column() {
        let (mut harness, _, state) = pull_request_harness();
        let long = "test (ubuntu-latest, x86_64-unknown-linux-gnu, nightly, all features, no default features, miri, sanitizers) ".repeat(3);
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&[long.trim()], 3)))));
        harness.rebuild();
        harness.paint();
        let status = rect(&harness, "status group");
        assert!(status.width() > 0.0 && within(status, rect(&harness, "description byline")));
    }

    /// Showing the description's actions leaves the title's wrapping alone.
    #[test]
    fn the_title_keeps_its_lines_when_the_pointer_comes_onto_the_description() {
        let mut pull = pull_request(812);
        pull.title = "Read a partly cached block range in one GET, and say why the read-ahead window crossed so many gaps".into();
        let (mut harness, ..) = pull_request_harness_with(pull);
        let at_rest = rect(&harness, "item heading");
        let description = rect(&harness, "card:description");
        harness.pointer_move(description.center().x, description.center().y);
        harness.rebuild();
        harness.paint();
        assert_eq!(rect(&harness, "item heading"), at_rest);
        let row = rect(&harness, "title row");
        assert!(
            at_rest.x1 <= row.x1 && at_rest.y1 <= rect(&harness, "description byline").y0,
            "the title at {at_rest:?} runs outside its row {row:?}"
        );
    }

    /// The description's text is set as a document: its headings have a
    /// section's break over them rather than Codex's paragraph gap.
    #[test]
    fn the_description_is_set_as_a_document() {
        let (mut harness, _, state) = pull_request_harness();
        state.discussion.set(Some(Arc::new(perch_core::Discussion {
            body: "## Summary\n\n## Changes".into(),
            ..Default::default()
        })));
        harness.rebuild();
        harness.paint();
        let description = named(harness.root_id(), "card:description").expect("no description");
        let heading = |level: &str| {
            named(description, &format!("heading:{level}")).unwrap_or_else(|| panic!("no h{level}"))
        };
        let first = heading("2").get_visual_rect_no_clip();
        let mut all = Vec::new();
        fn walk(id: floem::ViewId, out: &mut Vec<Rect>) {
            if id.debug_name().contains("heading:2") {
                out.push(id.get_visual_rect_no_clip());
            }
            for child in id.children() {
                walk(child, out);
            }
        }
        walk(description, &mut all);
        assert_eq!(all.len(), 2, "{all:?}");
        let gap = all[1].y0 - first.y1;
        assert!(
            (gap - 7.0 * theme::TEXT_BODY as f64 / 4.0).abs() < 0.5,
            "the gap over the second heading is {gap}"
        );
    }

    /// A long description's cut fades into the page in either appearance:
    /// every layer of the fade is the page's own colour after a switch to
    /// dark, not the white it was built in.
    #[test]
    fn a_cut_description_fades_into_the_page_in_dark() {
        use floem::style::Background;

        let (mut harness, _, state) = pull_request_harness();
        state.discussion.set(Some(Arc::new(perch_core::Discussion {
            body: "A paragraph long enough to wrap. ".repeat(200),
            ..Default::default()
        })));
        harness.rebuild();
        harness.paint();
        harness.rebuild();
        harness.paint();
        struct Light;
        impl Drop for Light {
            fn drop(&mut self) {
                theme::set_appearance(theme::Appearance::Light);
            }
        }
        let _light = Light;
        theme::set_appearance(theme::Appearance::Dark);
        harness.rebuild();
        harness.paint();
        let fade = named(harness.root_id(), "description-fade").expect("no fade");
        assert!(width_of(fade) > 0.0, "the description is not cut");
        let page = theme::canvas().to_rgba8();
        for layer in fade.children() {
            let Some(floem::peniko::Brush::Solid(color)) =
                harness.get_computed_style(layer).get(Background)
            else {
                panic!("a layer has no colour");
            };
            let rgba = color.to_rgba8();
            assert_eq!(
                (rgba.r, rgba.g, rgba.b),
                (page.r, page.g, page.b),
                "a layer of the fade is {rgba:?} on a page of {page:?}"
            );
        }
    }

    #[test]
    fn the_timestamp_in_details_refreshes_the_item() {
        let now: jiff::Timestamp = "2026-09-20T12:15:00Z".parse().unwrap();
        let fifteen_ago: jiff::Timestamp = "2026-09-20T12:00:00Z".parse().unwrap();
        let three_hours_ago: jiff::Timestamp = "2026-09-20T09:15:00Z".parse().unwrap();
        assert_eq!(as_of_text(now, now), "as of just now");
        assert_eq!(as_of_text(fifteen_ago, now), "as of 15m ago");
        assert_eq!(as_of_text(three_hours_ago, now), "as of 3h ago");

        let app = AppState::new();
        app.now.set(now);
        let (backend, mut commands) = Backend::recording();
        let (mut harness, state) = pull_request_window(app, pull_request(812), backend);

        open_details(&mut harness, state);
        // Hidden until a fetch timestamp arrives.
        assert_eq!(rect(&harness, "as of group").width(), 0.0);

        let item_id = state.item.get_untracked().unwrap().id.clone();
        app.apply_with_review(
            crate::backend::Event::DiscussionReady {
                item_id: item_id.clone(),
                discussion: Arc::new(perch_core::Discussion::default()),
                fetched_at: Some(fifteen_ago),
            },
            state,
        );
        harness.rebuild();
        harness.paint();

        let byline = rect(&harness, "details head");
        let repo = rect(&harness, "state pill");
        let as_of = rect(&harness, "as of label");
        let refresh = rect(&harness, "as of refresh");
        assert!(within(as_of, byline), "{as_of:?} is not on {byline:?}");
        assert!(within(refresh, byline), "{refresh:?} is not on {byline:?}");
        assert!(
            as_of.x0 > repo.x1,
            "as of at {as_of:?} is not after repo at {repo:?}"
        );
        assert!(
            refresh.x0 >= as_of.x1,
            "refresh at {refresh:?} is not to the right of as of at {as_of:?}"
        );

        // Clicking the refresh button refreshes the open item and turns the
        // arrow until OpenItemRefreshed arrives.
        press(&mut harness, "as of refresh");
        assert!(state.item_refreshing.get());
        let refreshed: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|c| {
                matches!(
                    c,
                    crate::backend::Command::RefreshOpenItem { item_id: id } if id == &item_id
                )
            })
            .collect();
        assert_eq!(refreshed.len(), 1, "{refreshed:?}");

        // A second click while refreshing does not send another refresh.
        press(&mut harness, "as of refresh");
        let extra: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|c| matches!(c, crate::backend::Command::RefreshOpenItem { .. }))
            .collect();
        assert!(extra.is_empty(), "{extra:?}");

        // Finishing the refresh stops the spinner and updates the timestamp.
        app.apply_with_review(
            crate::backend::Event::DiscussionReady {
                item_id: item_id.clone(),
                discussion: Arc::new(perch_core::Discussion::default()),
                fetched_at: Some(now),
            },
            state,
        );
        app.apply_with_review(crate::backend::Event::OpenItemRefreshed { item_id }, state);
        assert!(!state.item_refreshing.get());
        assert_eq!(state.fetched_at.get(), Some(now));
    }

    #[test]
    fn refresh_reopens_a_perch_review_checkout_with_unfetched_head_and_offers_update_branch() {
        let now: jiff::Timestamp = "2026-09-20T12:15:00Z".parse().unwrap();
        let app = AppState::new();
        app.now.set(now);
        let (backend, mut commands) = Backend::recording();
        let mut pull = pull_request(812);
        pull.head_sha = "new-head".into();
        let (mut harness, state) = pull_request_window(app, pull.clone(), backend);
        let item_id = state.item.get_untracked().unwrap().id.clone();

        app.apply_with_review(
            crate::backend::Event::DiscussionReady {
                item_id: item_id.clone(),
                discussion: Arc::new(perch_core::Discussion::default()),
                fetched_at: Some(now),
            },
            state,
        );
        open_details(&mut harness, state);

        // 1. A root worktree with unpushed commits still only refreshes metadata.
        state.item.update(|slot| {
            let mut item = (**slot.as_ref().unwrap()).clone();
            item.subject = Some(perch_core::ItemSubject::PullRequest(pull.clone()));
            let checkout = item.checkout.as_mut().unwrap();
            checkout.branch = pull.head_ref.clone();
            checkout.owned = false;
            checkout.source = None;
            checkout.on_disk = true;
            checkout.head_sha = "local-head".into();
            checkout.divergence = Some(perch_core::Divergence {
                head: "local-head".into(),
                pr_head: pull.head_sha.clone(),
                ahead: 1,
                behind: 0,
            });
            *slot = Some(Arc::new(item));
        });
        harness.rebuild();
        harness.paint();
        press(&mut harness, "as of refresh");
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|c| matches!(c, crate::backend::Command::RefreshOpenItem { item_id: id } if id == &item_id)),
            "{sent:?}"
        );
        assert!(
            !sent
                .iter()
                .any(|c| matches!(c, crate::backend::Command::OpenItem { .. })),
            "{sent:?}"
        );

        // 2. A Perch review checkout already left behind by uncommitted edits
        //    (`stale_head == pr.head_sha`) refreshes metadata without reloading
        //    the whole review on every Refresh.
        state.item_refreshing.set(false);
        state.item.update(|slot| {
            let mut item = (**slot.as_ref().unwrap()).clone();
            let checkout = item.checkout.as_mut().unwrap();
            checkout.branch = "perch/pr-812".into();
            checkout.head_sha = "old-head".into();
            checkout.owned = true;
            checkout.source = None;
            checkout.on_disk = true;
            checkout.divergence = None;
            *slot = Some(Arc::new(item));
        });
        state.stale_head.set(Some(pull.head_sha.clone()));
        harness.rebuild();
        harness.paint();
        press(&mut harness, "as of refresh");
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter().any(
                |c| matches!(c, crate::backend::Command::RefreshOpenItem { item_id: id } if id == &item_id)
            ),
            "{sent:?}"
        );
        assert!(
            !sent
                .iter()
                .any(|c| matches!(c, crate::backend::Command::OpenItem { .. })),
            "{sent:?}"
        );

        // 3. Perch's review checkout (`perch/pr-812`) behind the PR head with
        //    no `stale_head` or `head_moved` set (`PR head not fetched`) offers
        //    Update branch and reopens via OpenItem on Refresh so git fetches it.
        state.item_refreshing.set(false);
        state.stale_head.set(None);
        harness.rebuild();
        harness.paint();

        assert!(
            rect(&harness, "update-branch").width() > 0.0,
            "Update branch should be shown beside PR head not fetched for perch/pr-812"
        );

        press(&mut harness, "as of refresh");
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter().any(
                |c| matches!(c, crate::backend::Command::OpenItem { id, .. } if id == &item_id)
            ),
            "{sent:?}"
        );
        assert!(
            !sent
                .iter()
                .any(|c| matches!(c, crate::backend::Command::RefreshOpenItem { .. })),
            "{sent:?}"
        );
    }

    #[test]
    fn state_actions_issue_close_reasons_and_merge_follow_forge_capabilities() {
        let _root = floem::headless::TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new().with_forges(app);
        let set_summary = |kind, host: &str, caps| {
            app.apply(crate::backend::Event::Forges(
                perch_forge::ForgeSnapshot::from_summaries(vec![perch_forge::ForgeSummary {
                    id: perch_core::ForgeId::new("forge").unwrap(),
                    kind,
                    host: host.into(),
                    web_base_path: None,
                    plain_http: false,
                    capabilities: caps,
                    experimental: false,
                    auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
                    viewer_identity: None,
                }]),
            ));
        };

        // Bitbucket Cloud PR: can close, cannot reopen, cannot merge.
        set_summary(
            perch_core::ForgeKind::BitbucketCloud,
            "bitbucket.org",
            perch_forge::ForgeCapabilities::CHANGE_CLOSE
                | perch_forge::ForgeCapabilities::DRAFT_TOGGLE,
        );
        let mut pull = pull_request(9);
        pull.repo = perch_core::RepoKey::new("bitbucket.org", "ws/repo").unwrap();
        let mut view = overview(perch_core::Checks {
            state: CheckState::Passing,
            url: None,
            runs: Vec::new(),
        });
        view.viewer_permission = Some(perch_core::RepositoryPermission::Write);
        state.pull_request_overview.set(Some(Arc::new(view)));
        state.pull_request.set(Some(Arc::new(pull.clone())));
        assert!(may_change_state(app, state));
        assert!(!crate::review::merge::may_merge(state));
        let mut closed_pull = pull;
        closed_pull.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed_pull)));
        assert!(!may_change_state(app, state));

        // GitLab issue without ISSUE_CLOSE_REASONS shows only "Close issue".
        state.pull_request.set(None);
        state.pull_request_overview.set(None);
        set_summary(
            perch_core::ForgeKind::GitLab,
            "gitlab.example",
            perch_forge::ForgeCapabilities::ISSUES,
        );
        let issue = perch_core::Issue {
            viewer_can_update: true,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 4,
            title: "GitLab issue".into(),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: "u".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: None,
            updated_at: "2026-10-01T00:00:00Z".parse().unwrap(),
            repo: perch_core::RepoKey::new("gitlab.example", "team/repo").unwrap(),
            html_url: None,
        };
        state.issue.set(Some(Arc::new(issue)));
        let backend = Rc::new(Backend::detached());
        let menu = state_menu(
            app,
            state,
            backend,
            SubjectState::IssueOpen,
            (false, true),
            Empty::new().view_id(),
        );
        assert_eq!(menu.outline(), ["Close issue"]);
    }

    fn pull_readiness(
        ahead: u32,
        dirty_files: u32,
        base: &str,
    ) -> crate::backend::PullRequestReadiness {
        crate::backend::PullRequestReadiness {
            cross_repository: false,
            branch: "fence".into(),
            base: base.into(),
            default_base: Some(base.into()),
            ahead,
            dirty_files,
            head_branch: Some("fence".into()),
            title: "Add the gate".into(),
            body: "Because the fence had none.".into(),
        }
    }

    #[test]
    fn the_details_show_open_pull_request_on_a_ready_local_worktree() {
        use crate::backend::{Command, OpenStep};
        let app = AppState::new();
        let state = ReviewState::new().with_forges(app);
        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        state.item.set(Some(Arc::new(item.clone())));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        let (backend, mut commands) = Backend::recording();
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let settle = |harness: &mut floem::headless::HeadlessHarness| {
            for _ in 0..3 {
                harness.rebuild();
                harness.paint();
            }
        };
        settle(&mut harness);

        // Absent before readiness arrives or when nothing is ahead/dirty.
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);
        state
            .pull_readiness
            .set(Some(Ok(pull_readiness(0, 0, "main"))));
        settle(&mut harness);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);

        // Shown once commits are ahead of the base, matching the main body.
        state
            .pull_readiness
            .set(Some(Ok(pull_readiness(9, 0, "main"))));
        settle(&mut harness);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree", "Pull request"]);
        let details = rect(&harness, "item details");
        let worktree = rect(&harness, "summary row Worktree");
        let row = rect(&harness, "summary row Pull request");
        assert_eq!(row.y0, worktree.y1, "Pull request follows Worktree");
        assert!(within(row, details), "{row:?} is outside {details:?}");
        let name_col = named(harness.root_id(), "summary name Pull request").unwrap();
        let name_label = name_col.children()[1].get_visual_rect_no_clip();
        let button = rect(&harness, "details-open-pull-request");
        let ahead = rect(&harness, "details-open-pull-request-ahead");
        assert!(within(button, row), "{button:?} is not in {row:?}");
        assert!(within(ahead, row), "{ahead:?} is not in {row:?}");
        assert_eq!(
            button.x0,
            row.x0 + theme::SUMMARY_NAME_WIDTH,
            "button starts after the name column"
        );
        assert!(
            name_label.x1 < button.x0,
            "name {name_label:?} collides with button {button:?}"
        );
        assert!(
            (button.center().y - (row.y0 + theme::SUMMARY_ROW / 2.0)).abs() <= 0.5,
            "button {button:?} is not centred on the first line of {row:?}"
        );
        assert!(named(harness.root_id(), "Label: \"Open pull request…\"").is_some());
        assert!(named(harness.root_id(), "Label: \"9 commits ahead of main\"").is_some());

        // Longer standing text wraps onto a second line inside the value column
        // without squeezing beside the button or spilling past the popover.
        state
            .pull_readiness
            .set(Some(Ok(pull_readiness(9, 4, "main"))));
        settle(&mut harness);
        let row = rect(&harness, "summary row Pull request");
        let button = rect(&harness, "details-open-pull-request");
        let ahead = rect(&harness, "details-open-pull-request-ahead");
        assert!(within(button, row));
        assert!(within(ahead, row));
        assert!(
            ahead.x0 >= row.x0 + theme::SUMMARY_NAME_WIDTH - 0.5,
            "wrapped standing {ahead:?} fell under the name column"
        );
        assert!(
            ahead.x1 <= details.x1 + 0.5,
            "standing {ahead:?} spilled past {details:?}"
        );
        assert!(
            (button.center().y - (row.y0 + theme::SUMMARY_ROW / 2.0)).abs() <= 0.5,
            "button {button:?} shifted off line 1 when standing wrapped"
        );

        // Even an overly long base branch name stays within the popover.
        state.pull_readiness.set(Some(Ok(pull_readiness(
            9,
            4,
            "release/very-long-branch-name-that-would-overflow-the-details-popover",
        ))));
        settle(&mut harness);
        let details = rect(&harness, "item details");
        let ahead = rect(&harness, "details-open-pull-request-ahead");
        assert!(
            ahead.x1 <= details.x1 + 0.5,
            "long standing {ahead:?} spilled past {details:?}"
        );

        // Dark mode leaves no light colours behind.
        let left = crate::theme::dark_check::light_left(&mut harness);
        assert!(
            left.is_empty(),
            "light colours left in dark:\n{}",
            left.join("\n")
        );

        // Clicking closes details, unfolds the form, fills it, and asks for bases.
        state
            .pull_readiness
            .set(Some(Ok(pull_readiness(9, 0, "main"))));
        settle(&mut harness);
        std::iter::from_fn(|| commands.try_recv().ok()).for_each(drop);
        press(&mut harness, "details-open-pull-request");
        settle(&mut harness);
        assert!(!state.details_open.get(), "details stayed open");
        assert!(
            named(harness.root_id(), "open-pull-request-title").is_some(),
            "form did not unfold"
        );
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|c| matches!(c, Command::PullRequestBases { item_id } if item_id == "branch")),
            "{sent:?}"
        );
        let draft = app
            .pull_request_drafts
            .with_untracked(|drafts| drafts.get("branch").cloned().unwrap());
        assert_eq!(draft.title, "Add the gate");
        assert_eq!(draft.body, "Because the fence had none.");

        // While opening is in flight, the button shows the current step and is disabled.
        state.pull_step.set(Some(OpenStep::Pushing));
        open_details(&mut harness, state);
        let btn = named(harness.root_id(), "details-open-pull-request").unwrap();
        assert!(named(btn, "Label: \"Pushing…\"").is_some());
        press(&mut harness, "details-open-pull-request");
        assert!(state.details_open.get(), "disabled button closed details");

        // Once a pull request is attached, the row goes away.
        state.pull_step.set(None);
        let mut pulled = item.clone();
        pulled.subject = Some(ItemSubject::PullRequest(pull_request(812)));
        state.item.set(Some(Arc::new(pulled)));
        settle(&mut harness);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);

        // A local-only repository never offers opening a pull request.
        let mut local = branch_item("local/notes");
        local.id = "local-branch".into();
        state.item.set(Some(Arc::new(local)));
        settle(&mut harness);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree"]);
    }

    #[test]
    fn opening_pull_request_from_details_switches_from_code_and_scrolls_into_view() {
        use crate::backend::Command;
        let app = AppState::new();
        let state = ReviewState::new().with_forges(app);
        let mut item = branch_item("slatedb/slatedb");
        item.id = "branch".into();
        item.worktree_description = Some("A short summary.".into());
        state.item.set(Some(Arc::new(item)));
        // Add enough commits to make Conversation scrollable past the form.
        let commits: Vec<_> = (0..40)
            .map(|i| perch_git::Commit {
                sha: format!("{i:040x}"),
                subject: format!("Commit {i}"),
                body: format!("Details for commit {i}."),
                author: "Chris".into(),
                authored_at: "2026-09-20T10:00:00Z".parse().unwrap(),
            })
            .collect();
        state.commits.set(Arc::new(commits));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.tab.set(ItemTab::Code);
        state.conversation_scroll.set(800.0);
        state.composer_autofocus.set(false);
        let (backend, mut commands) = Backend::recording();
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(backend));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 600.0);
        let settle = |harness: &mut floem::headless::HeadlessHarness| {
            for _ in 0..4 {
                harness.rebuild();
                harness.paint();
            }
        };
        settle(&mut harness);
        assert_eq!(state.tab.get(), ItemTab::Code);

        // Opening details while on Code asks for pull request readiness.
        std::iter::from_fn(|| commands.try_recv().ok()).for_each(drop);
        open_details(&mut harness, state);
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter().any(|c| matches!(
                c,
                Command::PullRequestReadiness { item_id, base: None } if item_id == "branch"
            )),
            "details did not ask readiness on Code: {sent:?}"
        );

        state
            .pull_readiness
            .set(Some(Ok(pull_readiness(3, 0, "main"))));
        settle(&mut harness);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree", "Pull request"]);

        // Clicking from Code switches to Conversation, unfolds the form, and
        // brings it into the viewport instead of restoring the old scroll.
        press(&mut harness, "details-open-pull-request");
        settle(&mut harness);
        assert_eq!(state.tab.get(), ItemTab::Conversation);
        assert!(!state.details_open.get());
        let page = rect(&harness, "conversation");
        let form = rect(&harness, "open-pull-request");
        assert!(
            form.y0 >= page.y0 - 1.0 && form.y0 < page.y1,
            "form {form:?} not visible in {page:?} after switching from Code"
        );

        // Scroll far down on Conversation while the form is already unfolded,
        // then open from details: it scrolls the already-unfolded form back into view.
        state.paging.set(Some(crate::review::model::Paging::End));
        settle(&mut harness);
        assert!(
            state.conversation_scroll.get() > 200.0,
            "did not scroll down: {}",
            state.conversation_scroll.get()
        );
        let scrolled_form = rect(&harness, "open-pull-request");
        assert!(
            scrolled_form.y1 <= page.y0 + 1.0,
            "form {scrolled_form:?} was still in view {page:?}"
        );
        open_details(&mut harness, state);
        press(&mut harness, "details-open-pull-request");
        settle(&mut harness);
        let revealed = rect(&harness, "open-pull-request");
        assert!(
            revealed.y0 >= page.y0 - 1.0 && revealed.y0 < page.y1,
            "already-unfolded form {revealed:?} not scrolled into {page:?}"
        );

        // Fold the form, scroll far down again, then open from details:
        // unfolding from above the viewport must still scroll the form into view.
        press(&mut harness, "open-pull-request-cancel");
        settle(&mut harness);
        state.paging.set(Some(crate::review::model::Paging::End));
        settle(&mut harness);
        assert!(state.conversation_scroll.get() > 200.0);
        open_details(&mut harness, state);
        press(&mut harness, "details-open-pull-request");
        settle(&mut harness);
        assert!(named(harness.root_id(), "open-pull-request-title").is_some());
        let revealed = rect(&harness, "open-pull-request");
        assert!(
            revealed.y0 >= page.y0 - 1.0 && revealed.y0 < page.y1,
            "freshly unfolded form {revealed:?} not scrolled into {page:?}"
        );
    }

    #[test]
    fn the_details_pull_request_row_uses_merge_request_on_gitlab() {
        let app = AppState::new();
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::from_summaries(vec![perch_forge::ForgeSummary {
                id: perch_core::ForgeId::new("gitlab").unwrap(),
                kind: perch_core::ForgeKind::GitLab,
                host: "gitlab.example".into(),
                web_base_path: None,
                plain_http: false,
                capabilities: perch_forge::ForgeCapabilities::all(),
                experimental: false,
                auth_status: perch_forge::ForgeAuthStatus::Connected { viewer: None },
                viewer_identity: None,
            }]),
        ));
        let state = ReviewState::new().with_forges(app);
        let mut item = branch_item("gitlab.example/team/repo");
        item.id = "gl-branch".into();
        state.item.set(Some(Arc::new(item)));
        state.ready.set(true);
        state.phase.set(crate::review::model::Phase::Ready);
        state.composer_autofocus.set(false);
        state
            .pull_readiness
            .set(Some(Ok(pull_readiness(2, 0, "main"))));
        let root = floem::headless::TestRoot::new();
        let view = crate::ui::app_view(app, state, Rc::new(Backend::detached()));
        let mut harness =
            floem::headless::HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        harness.rebuild();
        harness.paint();

        open_details(&mut harness, state);
        let name_col = named(harness.root_id(), "summary name Pull request").unwrap();
        assert!(named(name_col, "Label: \"Merge request\"").is_some());
        let btn = named(harness.root_id(), "details-open-pull-request").unwrap();
        assert!(named(btn, "Label: \"Open merge request…\"").is_some());
        let name_label = name_col.children()[1].get_visual_rect_no_clip();
        let button_rect = btn.get_visual_rect_no_clip();
        assert!(
            name_label.x1 + 6.0 <= button_rect.x0,
            "Merge request label {name_label:?} is too close to button {button_rect:?}"
        );
    }

    #[test]
    fn the_byline_reopens_a_pull_request_and_keeps_its_state_editable() {
        use crate::backend::Command;
        use crate::ui::agents::test_support::settle;

        let mut pull = pull_request(812);
        pull.state = "closed".into();
        let (backend, mut commands) = Backend::recording();
        let (mut harness, state) = pull_request_window(AppState::new(), pull.clone(), backend);

        // Closed stays visible while waiting for permission to reopen.
        press(&mut harness, "byline state");
        assert!(!crate::ui::menu::is_open());
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&[], 0)))));
        settle(&mut harness);
        press(&mut harness, "byline state");
        assert!(named(harness.root_id(), "menu-row:Convert to issue…").is_some());
        press(&mut harness, "menu-row:Reopen pull request");
        assert!(!state.details_open.get());
        assert!(std::iter::from_fn(|| commands.try_recv().ok()).any(|cmd| matches!(
            cmd, Command::ChangeState { item_id, change: StateChange::Reopen } if item_id == "pr"
        )));

        pull.state = "open".into();
        state.pull_request.set(Some(Arc::new(pull)));
        state.state_pending.set(None);
        settle(&mut harness);
        press(&mut harness, "byline state");
        assert!(named(harness.root_id(), "menu-row:Close pull request").is_some());
        press(&mut harness, "menu-row:Convert to draft");
        assert_eq!(state.draft_pending.get(), Some(true));
    }

    #[test]
    fn the_issue_byline_only_offers_state_changes_with_permission() {
        use crate::ui::agents::test_support::settle;

        let (mut harness, _, state) = issue_harness();
        assert!(named(harness.root_id(), "byline state").is_none());
        state.issue_closable.set(Some(true));
        settle(&mut harness);
        let anchor = rect(&harness, "byline state");
        press(&mut harness, "byline state");
        press(&mut harness, "menu-row:Close as duplicate…");
        assert_eq!(state.close_menu.get().unwrap().anchor, anchor);
    }

    #[test]
    fn details_state_actions_close_details_and_reveal_the_target_surface() {
        use crate::ui::agents::test_support::settle;

        let mut pull = pull_request(812);
        pull.state = "closed".into();
        let (mut harness, app, state) = pull_request_harness_with(pull);
        let mut ov = overview(checks_of(&[], 0));
        ov.viewer_can_update_change = Some(true);
        state.pull_request_overview.set(Some(Arc::new(ov)));
        state.show_tab(crate::review::model::ItemTab::Code);
        settle(&mut harness);

        open_details(&mut harness, state);
        assert!(state.details_open.get());
        press(&mut harness, "state pill");
        press(&mut harness, "menu-row:Convert to issue…");
        settle(&mut harness);
        assert!(
            !state.details_open.get(),
            "Convert to issue left details open"
        );
        assert_eq!(state.tab.get(), crate::review::model::ItemTab::Conversation);
        assert!(
            app.issue_drafts
                .with(|d| d.get("pr").is_some_and(|draft| draft.unfolded)),
            "Convert to issue did not unfold"
        );

        // On an open issue, Close as duplicate closes details before opening the
        // search popup so Escape dismisses the popup rather than a hidden details sheet.
        let (mut harness, _app, state) = issue_harness();
        state.issue_closable.set(Some(true));
        settle(&mut harness);
        open_details(&mut harness, state);
        press(&mut harness, "state pill");
        press(&mut harness, "menu-row:Close as duplicate…");
        settle(&mut harness);
        assert!(
            !state.details_open.get(),
            "Close as duplicate left details open"
        );
        assert!(state.close_menu.with(Option::is_some));
        harness.dispatch_event(floem::event::Event::Key(floem::prelude::KeyboardEvent {
            state: floem::prelude::KeyState::Down,
            key: floem::prelude::Key::Named(floem::prelude::NamedKey::Escape),
            code: floem::prelude::Code::Escape,
            location: Default::default(),
            modifiers: floem::prelude::Modifiers::empty(),
            repeat: false,
            is_composing: false,
        }));
        settle(&mut harness);
        assert!(state.close_menu.with(Option::is_none));
    }

    #[test]
    fn details_dividers_skip_empty_leading_sections_and_short_worktree_sanitizes() {
        use crate::ui::agents::test_support::settle;

        assert_eq!(
            short_worktree_name("slatedb__slatedb__perch-pr-2340", "perch/pr-2340"),
            "perch-pr-2340"
        );
        assert_eq!(
            short_worktree_name("slatedb__slatedb__fix-a-b", "fix/a:b"),
            "fix-a-b"
        );
        assert_eq!(
            short_worktree_name("slatedb__slatedb", "main"),
            "slatedb__slatedb"
        );

        // An item whose sole visible row is Inbox draws no extra divider below details head.
        let (mut harness, app, state) = issue_harness();
        let mut notif = thread("n-1", 400);
        notif.subject.kind = perch_core::SubjectKind::Issue;
        notif.subject.url = Some("https://api.github.com/repos/slatedb/slatedb/issues/400".into());
        app.notifications.set(vec![notif]);
        state.item.update(|item| {
            if let Some(i) = item.as_mut() {
                let mut bare = (**i).clone();
                bare.checkout = None;
                bare.archived_at = Some("2026-09-20T12:00:00Z".parse().unwrap());
                *i = Arc::new(bare);
            }
        });
        settle(&mut harness);
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Inbox"]);
        let mut visible_dividers = 0;
        fn count_dividers(id: floem::ViewId, out: &mut usize) {
            if id.debug_name().contains("details divider")
                && id.get_visual_rect_no_clip().height() > 0.0
            {
                *out += 1;
            }
            for child in id.children() {
                count_dividers(child, out);
            }
        }
        count_dividers(harness.root_id(), &mut visible_dividers);
        assert_eq!(
            visible_dividers, 0,
            "bare Inbox row drew a redundant divider"
        );

        // Opening New Work closes the Details popover.
        crate::ui::new_work::open(app, &Backend::detached());
        settle(&mut harness);
        assert!(!state.details_open.get());

        // A merged PR with Labels and no Reviewers still draws one divider between git and metadata.
        let mut merged = pull_request(812);
        merged.merged = true;
        merged.labels = vec![perch_core::Label {
            name: "bug".into(),
            color: "d73a4a".into(),
        }];
        let (mut harness, _app, state) = pull_request_harness_with(merged);
        open_details(&mut harness, state);
        assert_eq!(rows_shown(&harness), ["Branch", "Worktree", "Labels"]);
        let mut merged_dividers = 0;
        count_dividers(harness.root_id(), &mut merged_dividers);
        assert_eq!(
            merged_dividers, 1,
            "missing divider between git rows and metadata without Reviewers"
        );
    }

    #[test]
    fn draft_state_and_line_counts_fit_the_byline_at_minimum_width() {
        use crate::ui::agents::test_support::settle;

        let mut draft = pull_request(812);
        draft.draft = true;
        let (mut harness, app, state) = pull_request_harness_with(draft);
        state
            .pull_request_overview
            .set(Some(Arc::new(overview(checks_of(&[], 1)))));
        let narrow = theme::SIDEBAR_WIDTH + theme::MAIN_MIN_WIDTH;
        harness.set_size(narrow, 800.0);
        app.window_width.set(narrow);
        settle(&mut harness);

        assert!(named(harness.root_id(), "Label: \"Draft\"").is_some());
        let byline = rect(&harness, "description byline");
        for name in ["byline state", "byline churn"] {
            let part = rect(&harness, name);
            assert!(part.width() > 0.0 && within(part, byline));
        }
    }
}

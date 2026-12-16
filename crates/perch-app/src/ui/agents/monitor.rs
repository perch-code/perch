//! Agent activity lives beneath the open document on both tabs. Keep the
//! document and the drawer mounted when the reader opens a run.

use std::rc::Rc;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::{header, model::ReviewState, review_launch, run_view};
use crate::state::AppState;
use crate::theme;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::widgets::{clickable, sidebar_glyph};

use super::model::{elapsed_label, AgentRunPurpose, AgentRunStatus, AgentRunSummary};
use super::{detail, expand, status_color, text_action};

/// Prefer a running agent to queued work. A run opened explicitly, even a
/// completed one from history, stays selected until the reader folds it.
pub fn strip(app: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let live = Memo::new(move |_| {
        let item = review
            .item
            .with(|item| item.as_ref().map(|item| item.id.clone()));
        app.agent_runs.with(|runs| {
            let mut active = runs
                .iter()
                .filter(|run| item.is_some() && run.item_id == item && run.status.is_active())
                .collect::<Vec<_>>();
            active.sort_by_key(|run| run.status.is_queued());
            active
                .into_iter()
                .map(|run| run.id.clone())
                .collect::<Vec<_>>()
        })
    });
    let selected = Memo::new(move |_| {
        review
            .agent_output
            .get()
            .filter(|id| app.agent_runs.with(|runs| runs.iter().any(|r| &r.id == id)))
            .or_else(|| live.with(|ids| ids.first().cloned()))
    });
    // A group may be preparing its snapshot or reconciling findings
    // with no reviewer process left to show.
    let progress = Memo::new(move |_| {
        if selected.with(Option::is_some) {
            return None;
        }
        if let Some(group) = review_launch::active_group(app, review) {
            return Some((
                group.group.id.clone(),
                review_launch::progress_label(&group),
            ));
        }
        review_launch::launching(app, review)
            .then(|| (String::new(), "Starting review…".to_string()))
    });
    dyn_container(
        move || (selected.get(), progress.get()),
        move |(id, progress)| {
            let Some(id) = id else {
                let Some((group, label)) = progress else {
                    return Empty::new().into_any();
                };
                return crate::ui::widgets::on_press(
                    Stack::horizontal((
                        run_view::spinner(theme::running).style(|s| {
                            s.size(13.0, 13.0)
                                .flex_shrink(0.0_f32)
                                .pointer_events_none()
                        }),
                        Label::derived(move || label.clone()).style(|s| {
                            s.font_size(theme::TEXT_META)
                                .font_weight(theme::weight_emphasis())
                                .color(theme::fg())
                                .min_width(0.0)
                                .text_ellipsis()
                                .selectable(false)
                                .pointer_events_none()
                        }),
                    ))
                    .debug_name("review progress"),
                    move || {
                        if group.is_empty() {
                            review
                                .review_tab
                                .set(crate::review::model::ReviewPopoverTab::Agents);
                            crate::review::review_menu::open(review, None);
                        } else {
                            super::open_review(review, group.clone());
                        }
                    },
                )
                .style(|s| {
                    s.items_center()
                        .width_full()
                        .height(37.0)
                        .padding_horiz(16.0)
                        .gap(10.0)
                        .border_top(1.0)
                        .border_color(theme::border_muted())
                        .background(theme::canvas())
                        .hover(|s| s.background(theme::canvas_hover()))
                })
                .into_any();
            };
            let run = Memo::new(move |_| app.agent_run(&id));
            let expanded = Memo::new(move |_| {
                review.agent_output.with(|id| {
                    run.with(|run| run.as_ref().is_some_and(|r| id.as_ref() == Some(&r.id)))
                })
            });
            Stack::vertical((
                bar(app, review, backend.clone(), run, live, expanded),
                dyn_container(move || expanded.get(), {
                    let backend = backend.clone();
                    move |open| {
                        if open {
                            panel(app, review, backend.clone(), run).into_any()
                        } else {
                            Empty::new().into_any()
                        }
                    }
                })
                .style(move |s| {
                    s.width_full()
                        .min_height(0.0)
                        .apply_if(!expanded.get(), |s| s.hide())
                }),
            ))
            .debug_name("agent monitor")
            .style(|s| {
                s.width_full()
                    .flex_col()
                    .border_top(1.0)
                    .border_color(theme::border_muted())
                    .background(theme::canvas())
            })
            .into_any()
        },
    )
    .style(move |s| {
        s.width_full().flex_shrink(0.0_f32).apply_if(
            selected.with(Option::is_none) && progress.with(Option::is_none),
            |s| s.hide(),
        )
    })
}

type Run = Memo<Option<AgentRunSummary>>;

fn title(review: ReviewState, run: &AgentRunSummary) -> String {
    let who = run.backend_label();
    if review
        .approvals
        .with(|pending| pending.iter().any(|p| p.run_id == run.id))
    {
        return format!("{who} is waiting on you");
    }
    if run.status != AgentRunStatus::Running {
        return format!("{who} · {}", run.status.label());
    }
    match run.purpose {
        AgentRunPurpose::Review => match header::subject_reference(review) {
            Some(reference) => format!("{who} is reviewing {reference}"),
            None => format!("{who} is reviewing"),
        },
        _ if run.mode == perch_core::RunMode::Work => format!("{who} is working"),
        _ => format!("{who} is answering"),
    }
}

fn bar(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    run: Run,
    live: Memo<Vec<String>>,
    expanded: Memo<bool>,
) -> impl IntoView {
    let status = Memo::new(move |_| run.with(|r| r.as_ref().map(|r| r.status)));
    let toggle_backend = backend.clone();
    let toggle = move || {
        if expanded.get_untracked() {
            detail::close(review);
        } else if let Some(run) = run.get_untracked() {
            expand(app, review, &toggle_backend, &run.id, false);
        }
    };
    let toggle = crate::ui::widgets::on_press(
        Stack::horizontal((
            dyn_container(
                move || status.get(),
                |status| {
                    let Some(status) = status else {
                        return Empty::new().into_any();
                    };
                    if status.may_stop() {
                        run_view::spinner(theme::running)
                            .style(|s| s.size(13.0, 13.0))
                            .into_any()
                    } else {
                        Container::new(Empty::new().style(move |s| {
                            s.size(7.0, 7.0)
                                .border_radius(4.0)
                                .background(status_color(status)())
                        }))
                        .style(|s| s.size(13.0, 13.0).items_center().justify_center())
                        .into_any()
                    }
                },
            )
            .style(|s| s.flex_shrink(0.0_f32).pointer_events_none()),
            Label::derived(move || {
                run.with(|r| r.as_ref().map(|r| title(review, r)).unwrap_or_default())
            })
            .debug_name("agent headline")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
                    .min_width(0.0)
                    .text_ellipsis()
                    .selectable(false)
                    .pointer_events_none()
            }),
            Label::derived(move || {
                run.with(|r| {
                    r.as_ref()
                        .map(|r| {
                            if expanded.get() {
                                return String::new();
                            }
                            if r.status.is_queued() {
                                return super::queue_position(app, &r.id)
                                    .map(|n| format!("Queue #{n}"))
                                    .unwrap_or_default();
                            }
                            let last = r
                                .latest_activity
                                .as_deref()
                                .filter(|s| !s.is_empty() && *s != "Tool call completed")
                                .or_else(|| r.steps.last().map(|step| step.summary.as_str()))
                                .unwrap_or_default();
                            detail::brief_action(last)
                        })
                        .unwrap_or_default()
                })
            })
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .min_width(0.0)
                    .flex_basis(0.0)
                    .flex_grow(1.0_f32)
                    .text_ellipsis()
                    .selectable(false)
                    .pointer_events_none()
            }),
            Label::derived(move || {
                run.with(|r| {
                    r.as_ref()
                        .map(|r| elapsed_label(r, || app.agent_now.get()))
                        .unwrap_or_default()
                })
            })
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(theme::fg_muted())
                    .flex_shrink(0.0_f32)
                    .selectable(false)
                    .pointer_events_none()
            }),
            dyn_container(
                move || expanded.get(),
                |open| {
                    sidebar_glyph(
                        if open {
                            SidebarIcon::ChevronDown
                        } else {
                            SidebarIcon::ChevronUp
                        },
                        theme::fg_muted,
                    )
                    .style(|s| s.size(12.0, 12.0))
                },
            )
            .style(|s| s.pointer_events_none().flex_shrink(0.0_f32)),
        ))
        .debug_name("agent-output close"),
        toggle,
    )
    .style(|s| {
        s.height(36.0)
            .padding_horiz(16.0)
            .gap(10.0)
            .items_center()
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_width(0.0)
            .hover(|s| s.background(theme::canvas_hover()))
    });
    let others = Memo::new(move |_| {
        live.with(|ids| {
            run.with(|r| {
                ids.iter()
                    .filter(|id| r.as_ref().is_none_or(|r| &r.id != *id))
                    .count()
            })
        })
    });
    let picker = Label::derived(move || format!("+{} more", others.get()))
        .dropdown(move || {
            let mut menu = Menu::new();
            for id in live.get_untracked() {
                let Some(other) = app.agent_run(&id) else {
                    continue;
                };
                let backend = backend.clone();
                let label =
                    crate::review::threads::agent_name(&other.backend, &other.model, &other.effort);
                menu = menu.item(label, |item| {
                    item.note(other.subject())
                        .checked(run.with_untracked(|r| r.as_ref().is_some_and(|r| r.id == id)))
                        .action(move || expand(app, review, &backend, &id, false))
                });
            }
            menu
        })
        .debug_name("agent picker")
        .style(move |s| {
            clickable(s)
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .font_size(theme::TEXT_META)
                .padding_horiz(10.0)
                .padding_vert(5.0)
                .border_radius(theme::RADIUS)
                .color(theme::fg_muted())
                .hover(|s| s.background(theme::canvas_hover()))
                .apply_if(others.get() == 0, |s| s.hide())
        });
    Stack::horizontal((toggle, picker))
        .debug_name("agent strip")
        .style(|s| s.items_center().width_full().flex_shrink(0.0_f32))
}

fn panel(app: AppState, review: ReviewState, backend: Rc<Backend>, run: Run) -> impl IntoView {
    let tab = move |label: &'static str, full| {
        text_action(
            move || label.into(),
            false,
            move || review.agent_full_log.set(full),
        )
        .debug_name(format!("agent tab {label}"))
        .style(move |s| {
            s.apply_if(review.agent_full_log.get() == full, |s| {
                s.background(theme::badge_bg())
            })
        })
    };
    let stoppable = Memo::new(move |_| run.with(|r| r.as_ref().map(|r| (r.id.clone(), r.status))));
    let stop = dyn_container(move || stoppable.get(), {
        let backend = backend.clone();
        move |info: Option<(String, AgentRunStatus)>| {
            let Some((id, status)) =
                info.filter(|(_, status)| status.may_stop() || status.is_queued())
            else {
                return Empty::new().into_any();
            };
            let backend = backend.clone();
            text_action(
                move || if status.is_queued() { "Cancel" } else { "Stop" }.to_string(),
                false,
                move || backend.cancel_run(&id),
            )
            .debug_name("agent monitor stop")
            .into_any()
        }
    });
    Stack::vertical((
        Stack::horizontal((
            tab("Activity", false),
            tab("Full log", true),
            Empty::new().style(|s| s.flex_grow(1.0_f32)),
            stop,
        ))
        .style(|s| {
            s.items_center()
                .width_full()
                .gap(4.0)
                .padding_horiz(10.0)
                .padding_vert(4.0)
                .flex_shrink(0.0_f32)
        }),
        dyn_container(
            move || review.agent_full_log.get(),
            move |full| {
                let Some(run) = run.get_untracked() else {
                    return Empty::new().into_any();
                };
                if full {
                    detail::inline(app, backend.clone(), run, move || detail::close(review))
                        .into_any()
                } else {
                    detail::activity(app, run).into_any()
                }
            },
        )
        .style(|s| {
            s.flex_grow(1.0_f32)
                .flex_basis(0.0)
                .min_height(0.0)
                .width_full()
        }),
    ))
    .debug_name("agent-output-panel")
    .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
        // The filter takes the first Escape to clear a nonempty query.
        if key.code == Code::Escape && key.modifiers.is_empty() {
            detail::close(review);
            EventPropagation::Stop
        } else {
            EventPropagation::Continue
        }
    })
    .style(move |s| {
        s.flex_col()
            .width_full()
            .height((app.window_height.get() * 0.30).clamp(128.0, 320.0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Command;
    use crate::review::header::tests::pull_request_harness;
    use crate::review::model::ItemTab;
    use crate::ui::agents::test_support::{
        add, click, named, record, rect, reviewer, sent, settle, shown, window,
    };
    use crate::ui::drawer::DrawerView;
    use perch_core::RunStatus;

    #[test]
    fn the_review_can_be_opened_before_its_first_run_and_during_reconciliation() {
        use super::super::test_support::{review as group, set_reviews};
        let (mut h, app, state, _) = window();
        let mut group = group(3, &[]);
        group.group.status = perch_core::ReviewGroupStatus::Preparing;
        set_reviews(app, vec![group.clone()]);
        settle(&mut h);
        assert!(shown(&h, "Preparing review"));
        click(&mut h, "Preparing review");
        assert!(state.review_open.get());
        assert_eq!(state.review_expanded.get().as_deref(), Some("group-3"));
        group.group.status = perch_core::ReviewGroupStatus::Reconciling;
        set_reviews(app, vec![group]);
        settle(&mut h);
        assert!(shown(&h, "Reconciling findings"));
    }

    #[test]
    fn live_activity_shares_the_document_column_with_code_and_leaves_the_drawer_alone() {
        let (mut h, app, review) = pull_request_harness();
        app.sidebar_open.set(false);
        app.drawer_open.set(true);
        review.show_tab(ItemTab::Code);
        settle(&mut h);
        let drawer = rect(&h, "right-drawer");
        let body = rect(&h, "pane-body");
        assert!(drawer.width() > 0.0);
        add(app, &[reviewer("live", "attempt", RunStatus::Running, 1)]);
        settle(&mut h);
        let strip = rect(&h, "agent strip");
        assert_eq!(strip.height(), 36.0);
        assert!(strip.x1 <= drawer.x0 && strip.y1 == body.y1);
        assert!(named(h.root_id(), "is reviewing #812").is_some());
        click(&mut h, "agent strip");
        let panel = rect(&h, "agent-output-panel");
        assert!(shown(&h, "agent activity"));
        assert_eq!(rect(&h, "right-drawer"), drawer);
        assert!(
            panel.x1 <= drawer.x0 && panel.y1 == body.y1 && panel.y0 >= rect(&h, "pane-body").y1
        );
        click(&mut h, "details-button");
        assert!(review.details_open.get());
        assert_eq!(rect(&h, "right-drawer"), drawer);
        assert_eq!(rect(&h, "agent-output-panel"), panel);
        click(&mut h, "agent tab Full log");
        assert!(!review.details_open.get());
        assert!(shown(&h, "agent log filter"));
        app.drawer_view.set(DrawerView::Search);
        settle(&mut h);
        assert_eq!(rect(&h, "right-drawer"), drawer);
        assert_eq!(rect(&h, "agent-output-panel"), panel);
        review.show_tab(ItemTab::Conversation);
        settle(&mut h);
        assert!(shown(&h, "agent log filter"));
        assert!(rect(&h, "agent-output-panel").width() > panel.width());
        assert_eq!(review.agent_output.get().as_deref(), Some("live"));

        // Focusing the full-log filter and pressing Escape with an empty query
        // folds the monitor panel directly instead of being swallowed by TextInput.
        click(&mut h, "agent log filter");
        h.dispatch_event(floem::event::Event::Key(floem::prelude::KeyboardEvent {
            state: floem::prelude::KeyState::Down,
            key: floem::prelude::Key::Named(floem::prelude::NamedKey::Escape),
            code: floem::prelude::Code::Escape,
            location: Default::default(),
            modifiers: floem::prelude::Modifiers::empty(),
            repeat: false,
            is_composing: false,
        }));
        settle(&mut h);
        assert_eq!(review.agent_output.get(), None);
        assert!(!shown(&h, "agent-output-panel"));
    }

    #[test]
    fn only_active_work_on_this_item_shows_and_the_log_loads_on_demand() {
        let (mut h, app, review, mut commands) = window();
        add(
            app,
            &[
                record("other", "another", RunStatus::Running, 1),
                record("old", "pr", RunStatus::Completed, 1),
            ],
        );
        settle(&mut h);
        assert!(!shown(&h, "agent strip"));
        add(app, &[record("live", "pr", RunStatus::Running, 2)]);
        settle(&mut h);
        assert!(shown(&h, "agent strip"));
        assert!(!sent(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::LoadAgentRunDetail { .. })));
        click(&mut h, "agent strip");
        assert!(sent(&mut commands)
            .iter()
            .any(|c| matches!(c,Command::LoadAgentRunDetail{run_id} if run_id=="live")));
        click(&mut h, "agent monitor stop");
        assert!(sent(&mut commands)
            .iter()
            .any(|c| matches!(c,Command::CancelRun{run_id} if run_id=="live")));
        add(app, &[record("live", "pr", RunStatus::Stopped, 2)]);
        settle(&mut h);
        assert!(shown(&h, "agent-output-panel"));
        assert!(!shown(&h, "agent monitor stop"));
        click(&mut h, "agent strip");
        assert!(review.agent_output.get().is_none());
        assert!(!shown(&h, "agent strip"));
    }

    #[test]
    fn a_queued_agent_can_be_selected_and_cancelled_while_another_is_running() {
        let (mut h, app, review, mut commands) = window();
        add(
            app,
            &[
                record("wait", "pr", RunStatus::Queued, 1),
                record("active", "pr", RunStatus::Running, 2),
            ],
        );
        settle(&mut h);
        click(&mut h, "agent strip");
        assert_eq!(review.agent_output.get().as_deref(), Some("active"));
        click(&mut h, "agent picker");
        click(&mut h, "Question wait");
        assert_eq!(review.agent_output.get().as_deref(), Some("wait"));
        click(&mut h, "agent monitor stop");
        assert!(sent(&mut commands)
            .iter()
            .any(|c| matches!(c,Command::CancelRun{run_id} if run_id=="wait")));
    }
}

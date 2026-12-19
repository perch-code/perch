//! Agent activity lives beneath the open document on both tabs. Keep the
//! document and the drawer mounted when the reader opens a run.

use std::rc::Rc;
use std::time::Duration;

use floem::event::{DragConfig, EventPropagation};
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::style::{CursorStyle, Position};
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

/// The tallest the expanded panel can be in a window of `window_height`,
/// leaving room for the item bar, Code's tabs, the monitor's own strip,
/// and a readable slice of the document above it.
pub(crate) fn max_height(window_height: f64) -> f64 {
    let overhead = theme::REVIEW_HEADER_HEIGHT
        + theme::TAB_HEIGHT
        + theme::BOTTOM_BAR_HEIGHT
        + theme::AGENT_MONITOR_MIN_DOCUMENT_HEIGHT;
    (window_height - overhead).max(theme::AGENT_MONITOR_MIN_HEIGHT)
}

/// The height the expanded panel draws at: the reader's dragged height
/// when set, or a window-scaled default, always clamped to what fits.
pub(crate) fn panel_height(window_height: f64, preferred: Option<f64>) -> f64 {
    let default = (window_height * 0.30).clamp(
        theme::AGENT_MONITOR_MIN_HEIGHT,
        theme::AGENT_MONITOR_DEFAULT_MAX_HEIGHT,
    );
    preferred
        .unwrap_or(default)
        .clamp(theme::AGENT_MONITOR_MIN_HEIGHT, max_height(window_height))
}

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
                        .height(theme::BOTTOM_BAR_HEIGHT)
                        .padding_horiz(16.0)
                        .gap(10.0)
                        .border_top(theme::BOTTOM_BAR_BORDER)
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
                resize_handle(app, backend.clone(), expanded),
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
                    .position(Position::Relative)
                    .border_top(theme::BOTTOM_BAR_BORDER)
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

fn title(review: ReviewState, run: &AgentRunSummary, incomplete: bool) -> String {
    let who = run.backend_label();
    if review
        .approvals
        .with(|pending| pending.iter().any(|p| p.run_id == run.id))
    {
        return format!("{who} is waiting on you");
    }
    if incomplete {
        return format!("{who} · Review incomplete");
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
    let incomplete = Memo::new(move |_| {
        run.with(|r| {
            r.as_ref().is_some_and(|r| {
                r.status == AgentRunStatus::Completed
                    && r.purpose == AgentRunPurpose::Review
                    && r.item_id.as_deref().is_some_and(|item| {
                        app.review_groups_for(item)
                            .iter()
                            .any(|group| super::reviews::run_incomplete(group, r))
                    })
            })
        })
    });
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
                move || (run.with(|r| r.as_ref().map(|r| r.status)), incomplete.get()),
                |(status, incomplete)| {
                    let Some(status) = status else {
                        return Empty::new().into_any();
                    };
                    if status.may_stop() {
                        run_view::spinner(theme::running)
                            .style(|s| s.size(13.0, 13.0))
                            .into_any()
                    } else {
                        let color = if incomplete {
                            theme::notice_fg
                        } else {
                            status_color(status)
                        };
                        Container::new(Empty::new().style(move |s| {
                            s.size(7.0, 7.0).border_radius(4.0).background(color())
                        }))
                        .style(|s| s.size(13.0, 13.0).items_center().justify_center())
                        .into_any()
                    }
                },
            )
            .style(|s| s.flex_shrink(0.0_f32).pointer_events_none()),
            Label::derived(move || {
                run.with(|r| {
                    r.as_ref()
                        .map(|r| title(review, r, incomplete.get()))
                        .unwrap_or_default()
                })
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
                            detail::latest_action(r).unwrap_or_default()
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
        s.height(theme::BOTTOM_BAR_HEIGHT - theme::BOTTOM_BAR_BORDER)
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
        s.flex_col().width_full().height(panel_height(
            app.window_height.get(),
            app.agent_monitor_height.get(),
        ))
    })
}

/// The strip along the expanded drawer's top edge that drags it taller or
/// shorter. Sits over the top border so the layout does not gain a gap.
fn resize_handle(app: AppState, backend: Rc<Backend>, expanded: Memo<bool>) -> impl IntoView {
    let start_height = RwSignal::new(theme::AGENT_MONITOR_MIN_HEIGHT);
    let dragged = RwSignal::new(false);
    Effect::new(move |_| {
        if !expanded.get() && app.agent_monitor_resizing.get_untracked() {
            app.agent_monitor_resizing.set(false);
        }
    });
    Empty::new()
        .on_event_stop(el::PointerDown, |cx, event: &PointerButtonEvent| {
            if let Some(pointer) = event
                .pointer
                .pointer_id
                .filter(|pointer| pointer.is_primary_pointer())
            {
                cx.request_pointer_capture(pointer);
            }
        })
        .on_event_stop(el::GainedPointerCapture, |cx, token| {
            cx.start_drag(
                *token,
                DragConfig {
                    threshold: 1.0,
                    animation_duration: Duration::ZERO,
                    easing: Rc::new(floem::easing::Linear),
                    custom_data: None,
                    track_targets: false,
                },
                false,
            );
        })
        .on_event_stop(el::DragStart, move |_, _: &floem::event::DragStartEvent| {
            if !expanded.get_untracked() {
                return;
            }
            start_height.set(panel_height(
                app.window_height.get_untracked(),
                app.agent_monitor_height.get_untracked(),
            ));
            dragged.set(false);
            app.agent_monitor_resizing.set(true);
        })
        .on_event_stop(
            el::DragMove,
            move |cx, event: &floem::event::DragMoveEvent| {
                if !expanded.get_untracked() {
                    return;
                }
                let inverse = cx.world_transform.inverse();
                let start = inverse * event.start_state.logical_point();
                let current = inverse * event.current_state.logical_point();
                let height = (start_height.get_untracked() + start.y - current.y).clamp(
                    theme::AGENT_MONITOR_MIN_HEIGHT,
                    max_height(app.window_height.get_untracked()),
                );
                dragged.set(true);
                app.agent_monitor_height.set(Some(height));
            },
        )
        .on_event_stop(el::DragEnd, move |_, _: &floem::event::DragEndEvent| {
            app.agent_monitor_resizing.set(false);
            if dragged.get_untracked() {
                if let Some(height) = app.agent_monitor_height.get_untracked() {
                    backend.set_meta(
                        crate::backend::AGENT_MONITOR_HEIGHT_META_KEY,
                        &height.round().to_string(),
                    );
                }
            }
        })
        .on_event_stop(
            el::DragCancel,
            move |_, _: &floem::event::DragCancelEvent| {
                app.agent_monitor_resizing.set(false);
            },
        )
        .on_cleanup(move || {
            if app.agent_monitor_resizing.get_untracked() {
                app.agent_monitor_resizing.set(false);
            }
        })
        .debug_name("agent monitor resize handle")
        .style(move |s| {
            s.position(Position::Absolute)
                .inset_left(0.0)
                .inset_right(0.0)
                .inset_top(-4.0)
                .height(8.0)
                .z_index(10)
                .hover(|s| s.cursor(CursorStyle::RowResize))
                .apply_if(!expanded.get(), |s| s.hide())
        })
}

/// Keep the row-resize cursor while capture carries the pointer over the window.
pub fn resize_cursor_sheet(state: AppState) -> impl IntoView {
    Empty::new()
        .debug_name("agent monitor resize cursor sheet")
        .style(move |s| {
            s.position(Position::Absolute)
                .inset(0.0)
                .z_index(102)
                .cursor(CursorStyle::RowResize)
                .apply_if(!state.agent_monitor_resizing.get(), |s| s.hide())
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
    fn monitor_shows_an_incomplete_review_only_for_its_own_run() {
        use super::super::test_support::{review as group, set_reviews};
        let (mut h, app, state, _) = window();
        add(
            app,
            &[
                reviewer("partial", "a", RunStatus::Completed, 1),
                reviewer("done", "b", RunStatus::Completed, 2),
            ],
        );
        state.agent_output.set(Some("partial".into()));
        settle(&mut h);
        assert!(shown(&h, "Claude · Completed"));
        let mut summary = group(1, &["a", "b"]);
        summary.attempts[0].ingestion_state = perch_core::ReviewIngestionState::Incomplete;
        set_reviews(app, vec![summary]);
        settle(&mut h);
        assert!(shown(&h, "Claude · Review incomplete"));
        state.agent_output.set(Some("done".into()));
        settle(&mut h);
        assert!(shown(&h, "Claude · Completed"));
    }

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
    fn the_collapsed_agent_monitor_aligns_with_the_sidebar_footer() {
        let (mut h, app, _, _) = window();
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        let footer = rect(&h, "drawer footer");
        let monitor = rect(&h, "agent monitor");
        assert_eq!((footer.y0, footer.y1), (monitor.y0, monitor.y1));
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

    #[test]
    fn dragging_the_top_edge_resizes_the_drawer_within_limits_and_persists_height() {
        let (mut h, app, review, mut commands) = window();
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);

        // Collapsed: no resize handle, and clicking near the top of the strip
        // expands the drawer normally.
        assert!(!shown(&h, "agent monitor resize handle"));
        let strip = rect(&h, "agent strip");
        h.click(strip.center().x, strip.y0 + 2.0);
        settle(&mut h);
        assert_eq!(review.agent_output.get().as_deref(), Some("live"));
        assert!(shown(&h, "agent monitor resize handle"));

        let default_height = panel_height(900.0, None);
        assert_eq!(rect(&h, "agent-output-panel").height(), default_height);
        let _ = sent(&mut commands);

        // Grab slightly above the top border and drag up 1px: no jump.
        let monitor = rect(&h, "agent monitor");
        let x = monitor.center().x;
        let grab_y = monitor.y0 - 1.0;
        h.pointer_down(x, grab_y);
        h.pointer_move(x, grab_y - 1.0);
        settle(&mut h);
        assert!(app.agent_monitor_resizing.get());
        assert!(shown(&h, "agent monitor resize cursor sheet"));
        assert_eq!(app.agent_monitor_height.get(), Some(default_height + 1.0));
        assert_eq!(
            rect(&h, "agent-output-panel").height(),
            default_height + 1.0
        );

        // Drag taller and shorter; the top edge follows the pointer.
        h.pointer_move(x, grab_y - 120.0);
        settle(&mut h);
        assert_eq!(
            rect(&h, "agent-output-panel").height(),
            default_height + 120.0
        );
        assert_eq!(rect(&h, "agent monitor").y0, monitor.y0 - 120.0);

        h.pointer_move(x, grab_y + 60.0);
        settle(&mut h);
        assert_eq!(
            rect(&h, "agent-output-panel").height(),
            default_height - 60.0
        );

        // Past the upper limit, the panel stops and leaves room for the document.
        h.pointer_move(x, grab_y - 2000.0);
        settle(&mut h);
        let max = max_height(900.0);
        assert_eq!(app.agent_monitor_height.get(), Some(max));
        assert_eq!(rect(&h, "agent-output-panel").height(), max);
        assert!(rect(&h, "pane-body").height() >= theme::AGENT_MONITOR_MIN_DOCUMENT_HEIGHT);

        // Past the lower limit, the panel stops at its minimum height.
        h.pointer_move(x, grab_y + 2000.0);
        settle(&mut h);
        assert_eq!(
            app.agent_monitor_height.get(),
            Some(theme::AGENT_MONITOR_MIN_HEIGHT)
        );
        assert_eq!(
            rect(&h, "agent-output-panel").height(),
            theme::AGENT_MONITOR_MIN_HEIGHT
        );

        // Release at a chosen height and persist it.
        let target = 400.0;
        let dy = target - default_height;
        h.pointer_move(x, grab_y - dy);
        settle(&mut h);
        h.pointer_up(x, grab_y - dy);
        settle(&mut h);
        assert!(!app.agent_monitor_resizing.get());
        assert!(!shown(&h, "agent monitor resize cursor sheet"));
        assert_eq!(rect(&h, "agent-output-panel").height(), target);
        assert!(sent(&mut commands).iter().any(|c| matches!(
            c,
            Command::SetMeta { key, value }
                if key == crate::backend::AGENT_MONITOR_HEIGHT_META_KEY && value == "400"
        )));

        // Collapsing and reopening keeps the dragged height.
        click(&mut h, "agent strip");
        assert!(!shown(&h, "agent-output-panel"));
        click(&mut h, "agent strip");
        assert_eq!(rect(&h, "agent-output-panel").height(), target);
    }

    #[test]
    fn shrinking_the_window_clamps_the_drawer_without_losing_its_preferred_height() {
        let (mut h, app, _review, _commands) = window();
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        click(&mut h, "agent strip");

        app.agent_monitor_height.set(Some(500.0));
        settle(&mut h);
        assert_eq!(rect(&h, "agent-output-panel").height(), 500.0);

        // A shorter window clamps the rendered panel while preserving the preference.
        h.set_size(1400.0, 600.0);
        settle(&mut h);
        let clamped = max_height(600.0);
        assert_eq!(rect(&h, "agent-output-panel").height(), clamped);
        assert_eq!(rect(&h, "agent monitor").y1, 600.0);
        assert_eq!(app.agent_monitor_height.get(), Some(500.0));

        // Dragging down from a clamped height responds immediately with no dead zone.
        let monitor = rect(&h, "agent monitor");
        let x = monitor.center().x;
        let y = monitor.y0;
        h.pointer_down(x, y);
        h.pointer_move(x, y + 20.0);
        settle(&mut h);
        assert_eq!(app.agent_monitor_height.get(), Some(clamped - 20.0));
        assert_eq!(rect(&h, "agent-output-panel").height(), clamped - 20.0);
        h.pointer_up(x, y + 20.0);
        settle(&mut h);

        // Restoring the window height honors a preference taller than the small window.
        app.agent_monitor_height.set(Some(500.0));
        h.set_size(1400.0, 900.0);
        settle(&mut h);
        assert_eq!(rect(&h, "agent-output-panel").height(), 500.0);
        assert_eq!(rect(&h, "agent monitor").y1, 900.0);
    }

    #[test]
    fn saved_height_round_trips_through_meta_and_seeds_new_windows() {
        use crate::backend::{Event, AGENT_MONITOR_HEIGHT_META_KEY};

        let app = AppState::new();
        assert_eq!(app.agent_monitor_height.get(), None);

        app.apply(Event::Meta {
            key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
            value: Some("420".into()),
        });
        assert_eq!(app.agent_monitor_height.get(), Some(420.0));

        // A new window inherits the layout preference.
        let other = AppState::new();
        other.seed_from(&app, &app);
        assert_eq!(other.agent_monitor_height.get(), Some(420.0));

        // Too-small values clamp to the minimum; invalid values are ignored.
        app.apply(Event::Meta {
            key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
            value: Some("40".into()),
        });
        assert_eq!(
            app.agent_monitor_height.get(),
            Some(theme::AGENT_MONITOR_MIN_HEIGHT)
        );

        for invalid in ["NaN", "inf", "not-a-number"] {
            app.apply(Event::Meta {
                key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
                value: Some(invalid.into()),
            });
            assert_eq!(
                app.agent_monitor_height.get(),
                Some(theme::AGENT_MONITOR_MIN_HEIGHT)
            );
        }

        // Clearing meta returns to the window-scaled default.
        app.apply(Event::Meta {
            key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
            value: None,
        });
        assert_eq!(app.agent_monitor_height.get(), None);
    }

    #[test]
    fn folding_the_drawer_mid_drag_clears_the_resize_cursor_sheet() {
        let (mut h, app, review, _commands) = window();
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        click(&mut h, "agent strip");

        let monitor = rect(&h, "agent monitor");
        let x = monitor.center().x;
        let y = monitor.y0;
        h.pointer_down(x, y);
        h.pointer_move(x, y - 30.0);
        settle(&mut h);
        assert!(app.agent_monitor_resizing.get());
        assert!(shown(&h, "agent monitor resize cursor sheet"));

        detail::close(review);
        settle(&mut h);
        assert!(!app.agent_monitor_resizing.get());
        assert!(!shown(&h, "agent monitor resize cursor sheet"));
    }

    #[test]
    fn review_monitor_streams_live_steps_status_changes_and_refreshes_stale_reopens() {
        let (mut h, app, review, mut commands) = window();
        let mut live = reviewer("rev-live", "attempt-1", RunStatus::Running, 1);
        live.last_event_sequence = 3;
        add(app, &[live.clone()]);
        settle(&mut h);

        // Open the monitor before AgentRunDetail returns; a live step arriving
        // while the detail fetch is in flight must survive when the detail lands.
        click(&mut h, "agent strip");
        assert!(sent(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::LoadAgentRunDetail { run_id } if run_id == "rev-live")));

        live.last_event_sequence = 4;
        live.latest_activity = Some("Read src/lib.rs".into());
        app.apply_with_review(
            crate::backend::Event::AgentRunUpdated {
                run: Box::new(live.clone()),
            },
            review,
        );
        app.apply_with_review(
            crate::backend::Event::AgentStep {
                run_id: "rev-live".into(),
                thread_id: String::new(),
                event: perch_agent::RunEvent::ToolCall {
                    id: "call-1".into(),
                    name: "Read".into(),
                    summary: "Read src/lib.rs".into(),
                    parent_id: None,
                },
            },
            review,
        );
        settle(&mut h);

        let state_event = |sequence: u64, status: RunStatus| perch_core::RunEventRecord {
            run_id: "rev-live".into(),
            sequence,
            event_id: format!("state-{sequence}"),
            occurred_at: jiff::Timestamp::UNIX_EPOCH,
            event: perch_core::RunEvent::State { status },
            truncated: false,
        };
        app.apply_with_review(
            crate::backend::Event::AgentRunDetail {
                run: Box::new(live.clone()),
                events: vec![
                    state_event(1, RunStatus::Queued),
                    state_event(2, RunStatus::Starting),
                    state_event(3, RunStatus::Running),
                ],
                has_more: false,
            },
            review,
        );
        settle(&mut h);
        assert!(named(h.root_id(), "Read src/lib.rs").is_some());

        // Subsequent live review steps appear in both Activity and Full log.
        click(&mut h, "agent tab Full log");
        assert!(named(h.root_id(), "Read src/lib.rs").is_some());

        live.last_event_sequence = 5;
        live.latest_activity = Some("Ran git diff main...HEAD".into());
        app.apply_with_review(
            crate::backend::Event::AgentRunUpdated {
                run: Box::new(live.clone()),
            },
            review,
        );
        app.apply_with_review(
            crate::backend::Event::AgentStep {
                run_id: "rev-live".into(),
                thread_id: String::new(),
                event: perch_agent::RunEvent::ToolCall {
                    id: "call-2".into(),
                    name: "Bash".into(),
                    summary: "Ran git diff main...HEAD".into(),
                    parent_id: None,
                },
            },
            review,
        );
        settle(&mut h);
        assert!(named(h.root_id(), "Ran git diff main...HEAD").is_some());

        // The review command may replay its words after sending the tools.
        live.last_event_sequence = 6;
        app.apply_with_review(
            crate::backend::Event::AgentRunUpdated {
                run: Box::new(live.clone()),
            },
            review,
        );
        app.apply_with_review(
            crate::backend::Event::AgentStep {
                run_id: "rev-live".into(),
                thread_id: String::new(),
                event: perch_agent::RunEvent::Progress {
                    text: "Comparing revisions.".into(),
                    before_tool_id: Some("call-2".into()),
                },
            },
            review,
        );
        settle(&mut h);
        let note = rect(&h, "Comparing revisions.");
        assert!(note.height() > 0.0);
        assert!(note.y0 >= rect(&h, "Read src/lib.rs").y1);
        assert!(note.y1 <= rect(&h, "Ran git diff main...HEAD").y0);

        // A terminal transition appends live into the open log.
        live.status = RunStatus::Completed;
        live.last_event_sequence = 7;
        app.apply_with_review(
            crate::backend::Event::AgentRunUpdated {
                run: Box::new(live.clone()),
            },
            review,
        );
        settle(&mut h);
        assert!(named(h.root_id(), "Completed").is_some());

        // Reopening a run whose cached events lag behind last_event_sequence
        // re-requests LoadAgentRunDetail so stale transcripts catch up.
        click(&mut h, "agent strip");
        let mut stale = reviewer("rev-stale", "attempt-2", RunStatus::Running, 2);
        stale.last_event_sequence = 5;
        add(app, &[stale.clone()]);
        app.set_agent_run_detail(&stale, vec![state_event(1, RunStatus::Queued)], false);
        settle(&mut h);
        let _ = sent(&mut commands);
        click(&mut h, "agent strip");
        assert!(sent(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::LoadAgentRunDetail { run_id } if run_id == "rev-stale")));
    }
}

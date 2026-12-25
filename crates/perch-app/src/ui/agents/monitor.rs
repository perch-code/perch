//! The Agents tab and the activity or full log of a selected run.

use std::rc::Rc;

use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::{
    header,
    model::{AgentPanel, ReviewState},
    run_view,
};
use crate::state::AppState;
use crate::theme;
use crate::ui::widgets::{on_press, sidebar_glyph};

use super::model::{elapsed_label, AgentRunPurpose, AgentRunStatus, AgentRunSummary};
use super::{detail, link_text_action, list, reviews, status_color, text_action};

/// Keep the selected page and its local state mounted across tab switches.
pub(crate) fn content(
    app: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    this_only: RwSignal<bool>,
) -> impl IntoView {
    let selection = list::Selection {
        this_only,
        row: RwSignal::new(None),
    };
    let load_backend = backend.clone();
    Effect::new(move |_| {
        if !review.agents_open() {
            selection.this_only.set(false);
            selection.row.set(None);
        } else if let Some(id) = review.item.with(|item| item.as_ref().map(|i| i.id.clone())) {
            super::load_item_runs(app, &load_backend, &id);
        }
    });
    dyn_container(
        move || review.agent_panel.get(),
        move |page| match page {
            AgentPanel::Closed => Empty::new().into_any(),
            AgentPanel::List => list::page(app, review, backend.clone(), selection).into_any(),
            AgentPanel::Review(key) => {
                detail_page(review, reviews::page(app, review, backend.clone(), key)).into_any()
            }
            AgentPanel::Run(id) => {
                detail_page(review, run_page(app, review, backend.clone(), id)).into_any()
            }
        },
    )
}

/// Give keyboard users a place to land after the selected row goes away.
/// Keep focus on the document if only the contents of this page change.
fn detail_page(review: ReviewState, view: impl IntoView + 'static) -> impl IntoView {
    let page = view.into_intermediate();
    let id = page.view_id();
    let first = std::cell::Cell::new(true);
    page.on_event_cont(el::UpdatePhaseLayout, move |_, _| {
        if review.agents_visible() && first.replace(false) {
            id.request_focus();
        }
    })
    .style(|s| s.focusable())
}

pub(super) fn heading(contents: impl IntoView + 'static) -> impl IntoView {
    contents.debug_name("agents heading").style(|s| {
        s.width_full()
            .height(theme::BOTTOM_BAR_HEIGHT - theme::BOTTOM_BAR_BORDER)
            .items_center()
            .padding_horiz(10.0)
            .gap(8.0)
            .flex_shrink(0.0_f32)
            .border_bottom(1.0)
            .border_color(theme::border_muted())
    })
}

/// A stable way back, even if the job finishes while its log is open.
pub(super) fn back(review: ReviewState, parent: Option<(String, String)>) -> impl IntoView {
    let (label, target) = match parent {
        Some((label, key)) => (label, AgentPanel::Review(key)),
        None => ("Back".to_string(), AgentPanel::List),
    };
    on_press(
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::Back, theme::fg_muted).style(|s| s.size(13.0, 13.0)),
            Label::new(label).style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg_muted())
            }),
        )),
        move || review.agent_panel.set(target.clone()),
    )
    .debug_name("agents back")
    .style(|s| {
        s.items_center()
            .height(26.0)
            .gap(5.0)
            .padding_horiz(6.0)
            .border_radius(theme::RADIUS)
            .flex_shrink(0.0_f32)
            .hover(|s| s.background(theme::canvas_hover()))
    })
}

fn headline(s: floem::style::Style) -> floem::style::Style {
    s.font_size(theme::TEXT_META)
        .font_weight(theme::weight_emphasis())
        .color(theme::fg())
        .min_width(0.0)
        .text_ellipsis()
        .selectable(false)
}

fn secondary(s: floem::style::Style) -> floem::style::Style {
    s.font_size(theme::TEXT_META)
        .color(theme::fg_muted())
        .min_width(0.0)
        .flex_basis(0.0)
        .flex_grow(1.0_f32)
        .text_ellipsis()
        .selectable(false)
}

fn time_style(s: floem::style::Style) -> floem::style::Style {
    s.font_size(theme::TEXT_BADGE)
        .color(theme::fg_muted())
        .flex_shrink(0.0_f32)
        .selectable(false)
}

fn info_style(s: floem::style::Style) -> floem::style::Style {
    s.items_center()
        .gap(10.0)
        .min_width(0.0)
        .flex_grow(1.0_f32)
        .flex_basis(0.0)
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

fn run_info(app: AppState, review: ReviewState, run: Run) -> impl IntoView {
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
                    Container::new(
                        Empty::new().style(move |s| {
                            s.size(7.0, 7.0).border_radius(4.0).background(color())
                        }),
                    )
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
        .style(headline),
        Label::derived(move || {
            run.with(|r| {
                r.as_ref()
                    .map(|r| {
                        if r.purpose == AgentRunPurpose::Review {
                            return String::new();
                        }
                        if let Some(item) = r
                            .item_id
                            .as_deref()
                            .filter(|id| {
                                review
                                    .item
                                    .with(|current| current.as_ref().is_none_or(|i| i.id != *id))
                            })
                            .and_then(|id| app.item(id))
                        {
                            return format!("{} · {}", list::item_label(app, &item), r.subject());
                        }
                        r.subject()
                    })
                    .unwrap_or_default()
            })
        })
        .style(secondary),
        Label::derived(move || {
            run.with(|r| {
                r.as_ref()
                    .map(|r| elapsed_label(r, || app.agent_now.get()))
                    .unwrap_or_default()
            })
        })
        .style(time_style),
    ))
    .style(info_style)
}

fn run_page(app: AppState, review: ReviewState, backend: Rc<Backend>, id: String) -> impl IntoView {
    let run = Memo::new({
        let id = id.clone();
        move |_| app.agent_run(&id)
    });
    let parent = Memo::new(move |_| {
        run.with(|r| {
            let item = review.item.with(|i| i.as_ref().map(|i| i.id.clone()))?;
            let groups = app.review_groups_for(&item);
            let group = if let Some(run) = r {
                let attempt = run.review_attempt_id.as_deref()?;
                let Some(group) = super::model::review_group_for_attempt(&groups, attempt) else {
                    return Some(("Review".into(), format!("attempt:{attempt}")));
                };
                group
            } else {
                // An older review can link to a saved log before its run
                // has been loaded. Back still goes to the review.
                groups
                    .iter()
                    .find(|g| g.attempts.iter().any(|a| a.run_id.as_ref() == Some(&id)))?
            };
            Some((
                format!("Review #{}", group.group.number),
                group.group.id.clone(),
            ))
        })
    });
    let heading = heading(
        Stack::horizontal((
            dyn_container(move || parent.get(), move |p| back(review, p)),
            run_info(app, review, run),
        ))
        .style(|s| s.items_center().gap(10.0)),
    );
    Stack::vertical((heading, panel(app, review, backend, run)))
        .debug_name("agent-output-panel")
        .style(|s| s.flex_col().size_full().min_height(0.0))
}

fn panel(app: AppState, review: ReviewState, backend: Rc<Backend>, run: Run) -> impl IntoView {
    let loaded = Memo::new(move |_| run.with(Option::is_some));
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
    let thread_backend = backend.clone();
    let thread = link_text_action(
        move || {
            if review.approvals.with(|pending| {
                run.with(|r| {
                    r.as_ref()
                        .is_some_and(|r| pending.iter().any(|p| p.run_id == r.id))
                })
            }) {
                "Respond".into()
            } else {
                "Open thread".into()
            }
        },
        false,
        move |open_in| {
            if let Some(r) = run.get_untracked() {
                list::go_to_run(app, review, &thread_backend, &r, open_in);
            }
        },
    )
    .debug_name("agent open thread")
    .style(move |s| {
        s.apply_if(
            run.with(|r| {
                r.as_ref()
                    .is_none_or(|r| r.thread_id.is_none() || !r.source_available)
            }),
            |s| s.hide(),
        )
    });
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
            thread,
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
            move || (review.agent_full_log.get(), loaded.get()),
            move |(full, _)| {
                let Some(run) = run.get_untracked() else {
                    return Label::new("Loading run…")
                        .style(|s| {
                            s.padding(14.0)
                                .font_size(theme::TEXT_META)
                                .color(theme::fg_muted())
                        })
                        .into_any();
                };
                if full {
                    detail::inline(app, backend.clone(), run, move || {
                        super::close(review, true)
                    })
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
    .style(|s| {
        s.flex_col()
            .width_full()
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_height(0.0)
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
    use crate::ui::bottom_drawer::{max_height, panel_height};
    use crate::ui::drawer::DrawerView;
    use perch_core::RunStatus;

    fn toggle_by_key(h: &mut floem::headless::HeadlessHarness) {
        h.dispatch_event(crate::ui::tests::key(
            Code::KeyA,
            Key::Character("a".into()),
            crate::ui::OS_MOD | Modifiers::SHIFT,
        ));
        settle(h);
    }

    fn open_run(h: &mut floem::headless::HeadlessHarness, id: &str) {
        click(h, "agents-button");
        click(h, &format!("agents-list-run:{id}"));
    }

    fn open_reviewer(h: &mut floem::headless::HeadlessHarness, attempt: &str, id: &str) {
        toggle_by_key(h);
        click(h, &format!("agents-list-review:attempt:{attempt}"));
        click(h, &format!("agent-review activity:{id}"));
    }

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
        state
            .agent_panel
            .set(crate::review::model::AgentPanel::Run("partial".into()));
        settle(&mut h);
        assert!(shown(&h, "Claude · Completed"));
        let mut summary = group(1, &["a", "b"]);
        summary.attempts[0].ingestion_state = perch_core::ReviewIngestionState::Incomplete;
        set_reviews(app, vec![summary]);
        settle(&mut h);
        assert!(shown(&h, "Claude · Review incomplete"));
        state
            .agent_panel
            .set(crate::review::model::AgentPanel::Run("done".into()));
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
        assert!(shown(&h, "agents count"));
        click(&mut h, "agents-button");
        assert!(shown(&h, "Preparing review"));
        click(&mut h, "agents-list-review:group-3");
        assert!(!state.review_open.get());
        assert_eq!(
            state.agent_panel.get(),
            AgentPanel::Review("group-3".into())
        );
        group.group.status = perch_core::ReviewGroupStatus::Reconciling;
        set_reviews(app, vec![group]);
        settle(&mut h);
        assert!(shown(&h, "Reconciling findings"));
    }

    #[test]
    fn background_work_only_changes_the_footer() {
        let (mut h, app, _, _) = window();
        let before = rect(&h, "pane-body");
        let button = rect(&h, "agents-button");
        assert!(named(h.root_id(), "working sparkles").is_none());
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        assert_eq!(rect(&h, "pane-body"), before);
        assert_eq!(rect(&h, "agents-button"), button);
        assert!(!shown(&h, "bottom drawer"));
        assert!(shown(&h, "working sparkles"));
        assert!(shown(&h, "agents count"));
        add(app, &[record("live", "pr", RunStatus::Completed, 1)]);
        settle(&mut h);
        assert_eq!(rect(&h, "pane-body"), before);
        assert!(!shown(&h, "agents count"));
        assert!(!shown(&h, "working sparkles"));
        assert!(shown(&h, "agents unread"));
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
        assert_eq!(rect(&h, "pane-body"), body);
        open_reviewer(&mut h, "attempt", "live");
        assert!(named(h.root_id(), "is reviewing #812").is_some());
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
        assert_eq!(review.agent_output().as_deref(), Some("live"));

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
        assert_eq!(review.agent_output(), None);
        assert!(!shown(&h, "agent-output-panel"));
    }

    #[test]
    fn switching_tabs_keeps_the_log_filter_and_only_marks_visible_results_read() {
        use crate::review::model::{BottomTab, Locations, References};
        use crate::state::AgentTarget;

        let (mut h, app, review) = pull_request_harness();
        app.items
            .set(vec![review.item.get().as_deref().unwrap().clone()]);
        app.open_item.set(Some("pr".into()));
        review.show_tab(ItemTab::Code);
        app.drawer_open.set(false);
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        crate::ui::agents::show_output(app, review, &Backend::detached(), "live");
        settle(&mut h);
        click(&mut h, "agent log filter");
        let filter = named(h.root_id(), "agent log filter").unwrap();
        h.dispatch_event(crate::ui::tests::key(
            Code::KeyX,
            Key::Character("x".into()),
            Modifiers::empty(),
        ));
        settle(&mut h);
        review.open_references(References {
            kind: Locations::References,
            symbol: "open".into(),
            locations: vec![],
            pending: false,
            token: 1,
            failed: None,
            asked: None,
        });
        settle(&mut h);
        add(app, &[record("live", "pr", RunStatus::Completed, 1)]);
        settle(&mut h);
        let unread = || {
            app.unread_agent_results
                .with(|u| u.contains(&AgentTarget::Run("live".into())))
        };
        assert!(unread());
        assert_eq!(review.bottom_tab(), Some(BottomTab::References));
        toggle_by_key(&mut h);
        assert!(!unread());
        assert!(review.agents_visible());
        assert_eq!(named(h.root_id(), "agent log filter"), Some(filter));
        click(&mut h, "agent log filter");
        let escape = || {
            crate::ui::tests::key(
                Code::Escape,
                Key::Named(NamedKey::Escape),
                Modifiers::empty(),
            )
        };
        h.dispatch_event(escape());
        settle(&mut h);
        assert!(
            review.agents_visible(),
            "first Escape should clear the saved query"
        );
        h.dispatch_event(escape());
        settle(&mut h);
        assert!(!review.agents_open());
        assert_eq!(review.bottom_tab(), Some(BottomTab::References));
        review.show_tab(ItemTab::Conversation);
        settle(&mut h);
        assert!(!shown(&h, "bottom drawer"));
        review.show_tab(ItemTab::Code);
        settle(&mut h);
        assert!(shown(&h, "drawer tab References"));
    }

    #[test]
    fn the_footer_counts_work_across_items_and_the_log_loads_on_demand() {
        let (mut h, app, review, mut commands) = window();
        add(
            app,
            &[
                record("other", "another", RunStatus::Running, 1),
                record("old", "pr", RunStatus::Completed, 1),
            ],
        );
        settle(&mut h);
        assert!(!shown(&h, "bottom drawer"));
        add(app, &[record("live", "pr", RunStatus::Running, 2)]);
        settle(&mut h);
        assert_eq!(app.active_agent_count.get(), 2);
        click(&mut h, "agents-button");
        assert!(!sent(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::LoadAgentRunDetail { .. })));
        click(&mut h, "agents-list-run:live");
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
        click(&mut h, "close Agents tab");
        assert!(review.agent_output().is_none());
        assert!(!shown(&h, "bottom drawer"));
    }

    #[test]
    fn the_shortcut_opens_active_work_when_the_sidebar_is_hidden() {
        let (mut h, app, review, _) = window();
        add(
            app,
            &[
                record("first", "pr", RunStatus::Running, 1),
                record("second", "pr", RunStatus::Running, 2),
            ],
        );
        settle(&mut h);
        assert!(shown(&h, "agents count"));
        assert!(!shown(&h, "bottom drawer"));
        app.sidebar_open.set(false);
        settle(&mut h);
        assert!(!shown(&h, "agents-button"));
        assert!(!shown(&h, "bottom drawer"));
        toggle_by_key(&mut h);
        assert_eq!(review.agent_panel.get(), AgentPanel::List);
        assert!(shown(&h, "agents-list-run:first"));
        assert!(shown(&h, "agents-list-run:second"));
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
        open_run(&mut h, "active");
        assert_eq!(review.agent_output().as_deref(), Some("active"));
        click(&mut h, "agents back");
        click(&mut h, "Question wait");
        assert_eq!(review.agent_output().as_deref(), Some("wait"));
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

        assert!(!shown(&h, "bottom drawer resize handle"));
        open_run(&mut h, "live");
        assert_eq!(review.agent_output().as_deref(), Some("live"));
        assert!(shown(&h, "bottom drawer resize handle"));

        let default_height = panel_height(900.0, None);
        assert_eq!(rect(&h, "agent-output-panel").height(), default_height);
        let _ = sent(&mut commands);

        // Grab slightly above the top border and drag up 1px: no jump.
        let monitor = rect(&h, "bottom drawer");
        let x = monitor.center().x;
        let grab_y = monitor.y0 - 1.0;
        h.pointer_down(x, grab_y);
        h.pointer_move(x, grab_y - 1.0);
        settle(&mut h);
        assert!(app.bottom_drawer_resizing.get());
        assert!(shown(&h, "bottom drawer resize cursor sheet"));
        assert_eq!(app.bottom_drawer_height.get(), Some(default_height + 1.0));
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
        assert_eq!(rect(&h, "bottom drawer").y0, monitor.y0 - 120.0);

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
        assert_eq!(app.bottom_drawer_height.get(), Some(max));
        assert_eq!(rect(&h, "agent-output-panel").height(), max);
        assert!(rect(&h, "pane-body").height() >= theme::BOTTOM_DRAWER_MIN_DOCUMENT_HEIGHT);

        // Past the lower limit, the panel stops at its minimum height.
        h.pointer_move(x, grab_y + 2000.0);
        settle(&mut h);
        assert_eq!(
            app.bottom_drawer_height.get(),
            Some(theme::BOTTOM_DRAWER_MIN_HEIGHT)
        );
        assert_eq!(
            rect(&h, "agent-output-panel").height(),
            theme::BOTTOM_DRAWER_MIN_HEIGHT
        );

        // Release at a chosen height and persist it.
        let target = 400.0;
        let dy = target - default_height;
        h.pointer_move(x, grab_y - dy);
        settle(&mut h);
        h.pointer_up(x, grab_y - dy);
        settle(&mut h);
        assert!(!app.bottom_drawer_resizing.get());
        assert!(!shown(&h, "bottom drawer resize cursor sheet"));
        assert_eq!(rect(&h, "agent-output-panel").height(), target);
        assert!(sent(&mut commands).iter().any(|c| matches!(
            c,
            Command::SetMeta { key, value }
                if key == crate::backend::AGENT_MONITOR_HEIGHT_META_KEY && value == "400"
        )));

        // Collapsing and reopening keeps the dragged height.
        click(&mut h, "close Agents tab");
        assert!(!shown(&h, "agent-output-panel"));
        open_run(&mut h, "live");
        assert_eq!(rect(&h, "agent-output-panel").height(), target);
    }

    #[test]
    fn shrinking_the_window_clamps_the_drawer_without_losing_its_preferred_height() {
        let (mut h, app, _review, _commands) = window();
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        open_run(&mut h, "live");

        app.bottom_drawer_height.set(Some(500.0));
        settle(&mut h);
        assert_eq!(rect(&h, "agent-output-panel").height(), 500.0);

        // A shorter window clamps the rendered panel while preserving the preference.
        h.set_size(1400.0, 600.0);
        settle(&mut h);
        let clamped = max_height(600.0);
        assert_eq!(rect(&h, "agent-output-panel").height(), clamped);
        assert_eq!(rect(&h, "bottom drawer").y1, 600.0);
        assert_eq!(app.bottom_drawer_height.get(), Some(500.0));

        // Dragging down from a clamped height responds immediately with no dead zone.
        let monitor = rect(&h, "bottom drawer");
        let x = monitor.center().x;
        let y = monitor.y0;
        h.pointer_down(x, y);
        h.pointer_move(x, y + 20.0);
        settle(&mut h);
        assert_eq!(app.bottom_drawer_height.get(), Some(clamped - 20.0));
        assert_eq!(rect(&h, "agent-output-panel").height(), clamped - 20.0);
        h.pointer_up(x, y + 20.0);
        settle(&mut h);

        // Restoring the window height honors a preference taller than the small window.
        app.bottom_drawer_height.set(Some(500.0));
        h.set_size(1400.0, 900.0);
        settle(&mut h);
        assert_eq!(rect(&h, "agent-output-panel").height(), 500.0);
        assert_eq!(rect(&h, "bottom drawer").y1, 900.0);
    }

    #[test]
    fn saved_height_round_trips_through_meta_and_seeds_new_windows() {
        use crate::backend::{Event, AGENT_MONITOR_HEIGHT_META_KEY};

        let app = AppState::new();
        assert_eq!(app.bottom_drawer_height.get(), None);

        app.apply(Event::Meta {
            key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
            value: Some("420".into()),
        });
        assert_eq!(app.bottom_drawer_height.get(), Some(420.0));

        // A new window inherits the layout preference.
        let other = AppState::new();
        other.seed_from(&app, &app);
        assert_eq!(other.bottom_drawer_height.get(), Some(420.0));

        // Too-small values clamp to the minimum; invalid values are ignored.
        app.apply(Event::Meta {
            key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
            value: Some("40".into()),
        });
        assert_eq!(
            app.bottom_drawer_height.get(),
            Some(theme::BOTTOM_DRAWER_MIN_HEIGHT)
        );

        for invalid in ["NaN", "inf", "not-a-number"] {
            app.apply(Event::Meta {
                key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
                value: Some(invalid.into()),
            });
            assert_eq!(
                app.bottom_drawer_height.get(),
                Some(theme::BOTTOM_DRAWER_MIN_HEIGHT)
            );
        }

        // Clearing meta returns to the window-scaled default.
        app.apply(Event::Meta {
            key: AGENT_MONITOR_HEIGHT_META_KEY.into(),
            value: None,
        });
        assert_eq!(app.bottom_drawer_height.get(), None);
    }

    #[test]
    fn folding_the_drawer_mid_drag_clears_the_resize_cursor_sheet() {
        let (mut h, app, review, _commands) = window();
        add(app, &[record("live", "pr", RunStatus::Running, 1)]);
        settle(&mut h);
        open_run(&mut h, "live");

        let monitor = rect(&h, "bottom drawer");
        let x = monitor.center().x;
        let y = monitor.y0;
        h.pointer_down(x, y);
        h.pointer_move(x, y - 30.0);
        settle(&mut h);
        assert!(app.bottom_drawer_resizing.get());
        assert!(shown(&h, "bottom drawer resize cursor sheet"));

        super::super::close(review, true);
        settle(&mut h);
        assert!(!app.bottom_drawer_resizing.get());
        assert!(!shown(&h, "bottom drawer resize cursor sheet"));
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
        open_reviewer(&mut h, "attempt-1", "rev-live");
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
        click(&mut h, "close Agents tab");
        let mut stale = reviewer("rev-stale", "attempt-2", RunStatus::Running, 2);
        stale.last_event_sequence = 5;
        add(app, &[stale.clone()]);
        app.set_agent_run_detail(&stale, vec![state_event(1, RunStatus::Queued)], false);
        settle(&mut h);
        let _ = sent(&mut commands);
        open_reviewer(&mut h, "attempt-2", "rev-stale");
        assert!(sent(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::LoadAgentRunDetail { run_id } if run_id == "rev-stale")));
    }
}

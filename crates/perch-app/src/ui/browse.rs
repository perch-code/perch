//! Browse: GitHub's searches.
//!
//! The filter menu picks the view, the repository, the state and the
//! order. A view is searched when it is picked, and again after each poll
//! while it is on screen; its results live in `AppState::browse`, never in
//! the database.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use floem::prelude::*;
use floem::reactive::{Effect, Memo, SignalGet, SignalWith};
use floem::views::{
    virtual_stack, Container, Decorators, Empty, Label, ScrollExt, Stack, VirtualVector,
};
use perch_core::{ItemKind, SearchHit, SubjectState};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::state::AppState;
use crate::theme;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::nav_row;
use crate::ui::widgets::{open_in_browser, sidebar_glyph};

/// The Browse tab: the row Open… would take, over the view's results.
pub fn browse(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    Stack::vertical((
        open_row(state, backend.clone()),
        search_list(state, backend).style(|s| s.width_full().flex_grow(1.0_f32).min_height(0.0)),
    ))
    .style(|s| s.flex_col().width_full().flex_grow(1.0_f32).min_height(0.0))
}

pub(super) fn open_repository_settings(state: AppState) {
    state
        .settings
        .section
        .set(super::settings::Section::Repositories);
    super::settings::show(state, None);
}

/// The first row while the search box holds something Open… reads: a
/// URL, `owner/repo#57` or `#57`. It opens as a result's row does, under
/// the progress card, which says what is wrong if it can't.
fn open_row(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    let label = Memo::new(move |_| {
        let text = state.item_query.get();
        if text.trim().is_empty() {
            return None;
        }
        let hosts = state.configured_forge_hosts();
        crate::reference::parse(&text, &hosts)?;
        Some(match crate::ui::open_box::target(state, &text) {
            Ok((repo, reference)) => format!(
                "Open {}{}",
                repo.display_name(),
                reference
                    .kind
                    .unwrap_or(ItemKind::Issue)
                    .reference(state.forge_kind_for_repo(&repo), reference.number)
            ),
            Err(_) => format!("Open {}", text.trim()),
        })
    });
    let row = Container::new(
        Stack::horizontal((
            nav_row::glyph_box(
                sidebar_glyph(SidebarIcon::Search, theme::nav_muted).style(|s| s.size(14.0, 14.0)),
            ),
            Label::derived(move || label.get().unwrap_or_default()).style(|s| {
                s.font_size(theme::TEXT_TITLE)
                    .color(theme::nav_fg())
                    .text_ellipsis()
                    .min_width(0.0)
            }),
        ))
        .style(|s| {
            s.items_center()
                .width_full()
                .min_width(0.0)
                .pointer_events_none()
        }),
    )
    .debug_name("browse open row")
    .on_event_stop(el::Click, move |cx, _| {
        crate::ui::open_box::open_from_search(
            state,
            &backend,
            &state.item_query.get_untracked(),
            super::OpenIn::for_click(cx),
        )
    })
    .style(|s| nav_row::row_style(s, false));
    Container::new(row).style(move |s| {
        nav_row::row_gutter(s)
            .margin_top(8.0)
            .apply_if(label.with(Option::is_none), |s| s.hide())
    })
}

/// A GitHub view's results, searched when the view is picked and again
/// after each poll while it is on screen.
fn search_list(state: AppState, backend: Rc<Backend>) -> impl IntoView {
    let agents = nav_row::AgentActivity::new(state);
    let query = Memo::new(move |_| state.browse_query());
    {
        let backend = backend.clone();
        Effect::new(move |_| {
            let revision = state.browse_revision.get();
            if let Some(query) = query.get() {
                state.touch_browse_query(&query);
                backend.browse(&query, 1, None, false, revision);
            }
        });
    }
    {
        let backend = backend.clone();
        Effect::new(move |seen: Option<u64>| {
            let polls = state.polls.get();
            if seen.is_some_and(|seen| seen != polls) {
                if let Some(query) = query.get_untracked() {
                    backend.browse(&query, 1, None, true, state.browse_revision.get_untracked());
                }
            }
            polls
        });
    }
    let page = Memo::new(move |_| {
        let query = query.get()?;
        state.browse.with(|all| all.get(&query).cloned())
    });
    let visible = Memo::new(move |_| {
        page.with(|page| {
            let Some(page) = page else {
                return HitRows(Arc::new(Vec::new()));
            };
            HitRows(Arc::new(state.item_query.with(|q| {
                crate::items::search_hits(&page.hits, q, |repo| state.forge_kind_for_repo(repo))
            })))
        })
    });
    let needs_repository = move || {
        query.get().is_none()
            && state.item_filters.with(|f| f.repository.is_none())
            && state
                .repos
                .with(|repos| repos.iter().all(|r| r.identity.is_local()))
    };
    let more_backend = backend.clone();
    Stack::vertical((
        Label::derived(move || {
            page.with(|page| {
                page.as_ref()
                    .and_then(|page| page.error.clone())
                    .unwrap_or_default()
            })
        })
        .debug_name("browse error")
        .style(move |s| {
            let shown = page.with(|page| page.as_ref().is_some_and(|page| page.error.is_some()));
            s.font_size(theme::TEXT_META)
                .color(theme::nav_muted())
                .padding_horiz(theme::NAV_GUTTER + 8.0)
                .padding_bottom(8.0)
                .text_wrap()
                .width_full()
                .apply_if(!shown, |s| s.hide())
        }),
        Label::derived(move || {
            if query.get().is_none() {
                let local = state.item_filters.with(|f| {
                    f.repository
                        .as_ref()
                        .is_some_and(perch_core::RepoKey::is_local)
                });
                return if local {
                    "No forge repository to search"
                } else {
                    "Pick a repository"
                }
                .to_string();
            }
            page.with(|page| match page.as_deref() {
                None => "Loading…".to_string(),
                Some(page) if page.pages == 0 && page.error.is_none() => "Loading…".to_string(),
                Some(page) if page.hits.is_empty() && page.pages > 0 => "Nothing here".to_string(),
                Some(_) if state.item_query.with(|q| !q.trim().is_empty()) => {
                    "No matching results".to_string()
                }
                Some(_) => String::new(),
            })
        })
        .debug_name("browse empty")
        .style(move |s| {
            let empty = visible.with(|v| v.0.is_empty())
                && !page.with(|p| p.as_ref().is_some_and(|p| p.error.is_some() && p.pages == 0));
            s.font_size(theme::TEXT_META)
                .color(theme::nav_subtle())
                .padding(24.0)
                .apply_if(!empty, |s| s.hide())
        }),
        super::widgets::action_button(
            || "Add a repository in Settings".into(),
            "browse-add-repository",
            false,
            || true,
            move || open_repository_settings(state),
        )
        .style(move |s| s.margin(12.0).apply_if(!needs_repository(), |s| s.hide())),
        virtual_stack(
            move || visible.get(),
            |hit: &SearchHit| {
                (
                    hit.repo.clone(),
                    hit.kind,
                    hit.number,
                    hit.updated_at,
                    hit.subject_state(),
                    hit.title.clone(),
                )
            },
            move |hit| {
                let row = search_row(state, backend.clone(), hit, agents);
                Container::new(row).style(|s| {
                    s.width_full()
                        .height(BROWSE_ROW_PITCH)
                        .padding_bottom(BROWSE_ROW_PITCH - theme::ROW_HEIGHT)
                        .flex_shrink(0.0_f32)
                })
            },
        )
        .item_size_fixed(|| BROWSE_ROW_PITCH)
        .style(|s| s.flex_col().width_full()),
        Label::new("Bitbucket repository discovery was limited. Select a repository to search it directly.")
            .debug_name("browse repository limit")
            .style(move |s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::nav_subtle())
                    .padding(8.0)
                    .apply_if(
                        !page.with(|p| p.as_ref().is_some_and(|p| p.discovery_limited)),
                        |s| s.hide(),
                    )
            }),
        Label::new("Show more")
            .debug_name("browse more")
            .on_event_stop(el::Click, move |_, _| {
                if let (Some(query), Some(page)) = (query.get_untracked(), page.get_untracked()) {
                    if let Some(cursor) = page.next_cursor.clone() {
                        more_backend.browse(
                            &query,
                            page.pages + 1,
                            Some(cursor),
                            false,
                            state.browse_revision.get_untracked(),
                        );
                    }
                }
            })
            .style(move |s| {
                let more = page.with(|page| {
                    page.as_ref().is_some_and(|page| page.next_cursor.is_some())
                });
                crate::ui::widgets::clickable(s)
                    .font_size(theme::TEXT_META)
                    .color(theme::nav_muted())
                    .margin_left(theme::NAV_GUTTER)
                    .margin_top(7.0)
                    .padding_horiz(10.0)
                    .padding_vert(6.0)
                    .border_radius(14.0)
                    .hover(|s| s.background(theme::nav_hover()).color(theme::nav_fg()))
                    .selectable(false)
                    .apply_if(!more, |s| s.hide())
            }),
    ))
    .style(|s| nav_row::list_style(s).padding_bottom(16.0 - (BROWSE_ROW_PITCH - theme::ROW_HEIGHT)))
    .scroll()
    .style(|s| s.width_full().flex_grow(1.0_f32).min_height(0.0))
}

const BROWSE_ROW_PITCH: f64 = theme::ROW_HEIGHT + 1.0;

#[derive(Clone, PartialEq)]
struct HitRows(Arc<Vec<SearchHit>>);

impl VirtualVector<SearchHit> for HitRows {
    fn total_len(&self) -> usize {
        self.0.len()
    }

    fn slice(&self, range: Range<usize>) -> impl Iterator<Item = SearchHit> {
        let hits = Arc::clone(&self.0);
        range.map(move |i| hits[i].clone())
    }
}

/// One result, in the shape every row of the drawer has.
fn search_row(
    state: AppState,
    backend: Rc<Backend>,
    hit: SearchHit,
    agents: nav_row::AgentActivity,
) -> impl IntoView {
    let subject_state = hit.subject_state();
    let (repo, kind, number) = (hit.repo.clone(), hit.kind, hit.number);
    let unread = {
        let repo = repo.clone();
        move || state.subject_unread(&repo, kind, number)
    };
    let url = hit.html_url.clone();
    let avatar = hit.author_avatar_url.clone();
    let note = match subject_state {
        SubjectState::PrDraft => Some("Draft"),
        SubjectState::PrMerged => Some("Merged"),
        SubjectState::PrClosed => Some(
            state
                .forge_kind_for_repo(&repo)
                .unwrap_or_else(perch_core::ForgeKind::local)
                .change_closed_label(),
        ),
        SubjectState::IssueClosed | SubjectState::IssueNotPlanned => Some("Closed"),
        _ => None,
    };
    let active = agents.subject(&repo, Some((kind, number)));
    let body = nav_row::row_body(
        active,
        nav_row::item_glyph(Some(subject_state), false, active),
        nav_row::lines(
            nav_row::title_label(hit.title.clone(), false, unread.clone()),
            Stack::horizontal((
                nav_row::unread_dot(unread),
                nav_row::age(state, hit.updated_at),
            ))
            .style(|s| s.items_center().flex_shrink(0.0_f32)),
            nav_row::byline(
                state,
                {
                    // Who acted last once a look has found them; whoever
                    // opened it until then.
                    let author = nav_row::Face::new(avatar, hit.author_login.clone());
                    let key = (repo.clone(), kind, number);
                    move || {
                        state
                            .participants
                            .with(|found| {
                                found
                                    .get(&key)
                                    .filter(|p| !p.is_empty())
                                    .map(|p| nav_row::participant_faces(p))
                            })
                            .unwrap_or_else(|| vec![author.clone()])
                    }
                },
                repo.display_name().to_owned(),
                None,
                kind.reference(state.forge_kind_for_repo(&repo), number),
                nav_row::note(note.map(str::to_string), theme::nav_muted),
                Empty::new(),
            ),
        ),
    );
    let open_repo = repo.clone();
    let menu_backend = backend.clone();
    let row = body
        .debug_name(format!(
            "browse row:{}{}",
            repo.display_name(),
            kind.reference(state.forge_kind_for_repo(&repo), number)
        ))
        .on_event_stop(el::Click, move |cx, _| {
            open_hit(
                state,
                &backend,
                &open_repo,
                kind,
                number,
                super::OpenIn::for_click(cx),
            );
        })
        .right_click_menu(move || {
            search_menu(state, menu_backend.clone(), &repo, kind, number, &url)
        })
        .style(|s| nav_row::row_style(s, false));
    Container::new(row).style(nav_row::row_gutter)
}

fn opens_inside(state: AppState, repo: &perch_core::RepoKey, kind: ItemKind) -> bool {
    kind != ItemKind::Issue || state.repo_supports(repo, perch_forge::ForgeCapabilities::ISSUES)
}

/// Open a result, as a click on its row does.
pub(crate) fn open_hit(
    state: AppState,
    backend: &Backend,
    repo: &perch_core::RepoKey,
    kind: ItemKind,
    number: u64,
    open_in: super::OpenIn,
) {
    if !opens_inside(state, repo, kind) {
        if let Some(url) = state.subject_web_url(repo, kind, number) {
            open_in_browser(&url);
        }
        return;
    }
    if open_in == super::OpenIn::NewWindow {
        return crate::windows::open_subject(state, repo, kind, number);
    }
    let navigation_id = backend.open_subject(repo, kind, number);
    state.begin_open(
        crate::ui::open_box::reading(kind, state.forge_kind_for_repo(repo)),
        navigation_id,
    );
    crate::review::notified::follow_subject(state, repo, kind, number);
}

/// The results the list shows: the view's so far, under the search box.
pub(crate) fn visible_hits(state: AppState) -> Vec<SearchHit> {
    let Some(query) = state.browse_query() else {
        return Vec::new();
    };
    let Some(page) = state.browse.with(|all| all.get(&query).cloned()) else {
        return Vec::new();
    };
    state
        .item_query
        .with(|q| crate::items::search_hits(&page.hits, q, |repo| state.forge_kind_for_repo(repo)))
}

/// A Browse result offers the inbox action for its current notification state.
fn search_menu(
    state: AppState,
    backend: Rc<Backend>,
    repo: &perch_core::RepoKey,
    kind: ItemKind,
    number: u64,
    url: &str,
) -> Menu {
    let mut menu = Menu::new();
    let active = state.notifications.with_untracked(|threads| {
        threads
            .iter()
            .find(|thread| thread.is_about(repo, kind, number))
            .cloned()
    });
    if let Some(thread) =
        active.filter(|_| state.repo_supports(repo, perch_forge::ForgeCapabilities::NOTIFICATIONS))
    {
        menu = menu
            .item("Done", move |item| {
                let backend = backend.clone();
                let thread = thread.clone();
                item.icon(SidebarIcon::Check)
                    .action(move || super::notifications::done(state, &backend, &thread))
            })
            .separator();
    } else if let Some(id) = state
        .put_away_thread(repo, kind, number)
        .filter(|_| state.repo_supports(repo, perch_forge::ForgeCapabilities::NOTIFICATIONS))
    {
        menu = menu
            .item("Move to Inbox", move |item| {
                let backend = backend.clone();
                let id = id.clone();
                item.icon(SidebarIcon::Inbox)
                    .action(move || backend.restore_notification(&id))
            })
            .separator();
    }
    if opens_inside(state, repo, kind) {
        let hit = perch_core::SubjectKey::new(repo.clone(), kind, number);
        menu = super::sidebar::Row::Hit(hit).new_window_menu(state, menu);
    }
    let url = url.to_string();
    menu.item(
        format!("Open on {}", state.forge_name_for_repo(repo)),
        move |m| {
            let url = url.clone();
            m.icon(SidebarIcon::External)
                .action(move || open_in_browser(&url))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Command, Event};
    use crate::items::{BrowseView, ItemSort, SidebarTab, StateFilter};
    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::reactive::SignalUpdate;
    use perch_core::DeclaredRepo;

    fn find(id: floem::ViewId, text: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(text) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| find(child, text))
    }

    fn shown(harness: &HeadlessHarness, name: &str) -> bool {
        find(harness.root_id(), name).is_some_and(|id| !id.get_visual_rect_no_clip().is_zero_area())
    }

    fn hit(number: u64, title: &str) -> SearchHit {
        SearchHit {
            kind: ItemKind::PullRequest,
            repo: "a/b".parse().unwrap(),
            number,
            title: title.into(),
            state: "open".into(),
            state_reason: None,
            draft: number == 2,
            merged: false,
            author_login: "rohan".into(),
            author_avatar_url: String::new(),
            created_at: None,
            updated_at: "2026-09-19T12:00:00Z".parse().unwrap(),
            html_url: String::new(),
        }
    }

    fn searches(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    ) -> Vec<(String, u32, bool)> {
        let mut out = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let Command::Browse {
                account_revision: _,
                query,
                page,
                cursor,
                poll,
            } = command
            {
                assert_eq!(cursor.as_deref(), (page > 1).then_some("opaque-page"));
                out.push((query, page, poll));
            }
        }
        out
    }

    fn repaint(harness: &mut HeadlessHarness) {
        harness.rebuild();
        harness.paint();
    }

    #[test]
    fn sparkles_follow_the_subject_even_when_the_checkout_is_in_a_fork() {
        let root = TestRoot::new();
        let state = AppState::new();
        let pr = perch_engine::test_support::pull_request(812);
        let pull = SearchHit {
            repo: pr.repo.clone(),
            ..hit(812, "Pull")
        };
        let issue = SearchHit {
            kind: ItemKind::Issue,
            ..pull.clone()
        };
        let mut item = perch_core::Item::new(&"me/fork".parse().unwrap(), pull.updated_at);
        item.subject = Some(perch_core::ItemSubject::PullRequest(pr));
        let id = item.id.clone();
        let agents = nav_row::AgentActivity::new(state);
        let row =
            |hit| Container::new(search_row(state, Rc::new(Backend::detached()), hit, agents));
        let (pull, issue) = (row(pull), row(issue));
        let (pull_id, issue_id) = (pull.view_id(), issue.view_id());
        let mut harness = HeadlessHarness::new(root, Stack::vertical((pull, issue)));

        state.begin_review_launch(&id);
        repaint(&mut harness);
        assert!(find(pull_id, "working sparkles").is_none());
        state.items.set(vec![item]);
        repaint(&mut harness);
        assert!(find(pull_id, "working sparkles").is_some());
        assert!(find(issue_id, "working sparkles").is_none());
        let order = harness.paint_and_get_order();
        assert!(order.contains(&find(pull_id, "working shine").unwrap()));
        assert!(!order.contains(&find(issue_id, "working shine").unwrap()));
        state.fail_review_launch(id, "Cancelled".into());
        repaint(&mut harness);
        assert!(find(pull_id, "working sparkles").is_none());
    }

    /// Picking a GitHub view searches it; the results are rows; Show more
    /// asks for the next page, and a poll for the view again. The menu's
    /// State, Repository and Sort By each search anew.
    #[test]
    fn a_github_view_is_searched_listed_and_searched_again() {
        let root = TestRoot::new();
        let state = AppState::new();
        state.sidebar_width.set(theme::SIDEBAR_MIN_WIDTH);
        state.now.set("2026-09-20T12:00:00Z".parse().unwrap());
        state.repos.set(vec![DeclaredRepo {
            identity: "a/b".parse().unwrap(),
            name: "b".into(),
        }]);
        state.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = BrowseView::Yours;
        });
        let (backend, mut commands) = Backend::recording();
        let view = crate::ui::sidebar::sidebar(state, Rc::new(backend), Rc::new(|_| {}));
        let mut harness =
            HeadlessHarness::new_with_size(root, view, theme::SIDEBAR_MIN_WIDTH, 700.0);
        repaint(&mut harness);

        let query = "author:@me is:open archived:false".to_string();
        assert_eq!(searches(&mut commands), [(query.clone(), 1, false)]);
        assert!(shown(&harness, "browse empty"), "loading");
        assert!(
            shown(&harness, "sidebar filter"),
            "Browse has the menu every tab has"
        );

        state.apply(Event::BrowseResults {
            account_revision: 0,
            cursor: None,
            query: query.clone(),
            page: 1,
            poll: false,
            result: Ok(Box::new(perch_forge::BrowsePage {
                discovery_limited: false,
                hits: vec![hit(1, "Fence"), hit(2, "Spans")],
                next_cursor: Some("opaque-page".into()),
            })),
        });
        repaint(&mut harness);
        let row = find(harness.root_id(), "browse row:a/b#1").expect("no row");
        assert!(find(row, "Fence").is_some());
        assert!(find(row, "#1").is_some());
        let draft = find(harness.root_id(), "browse row:a/b#2").unwrap();
        assert!(find(draft, "Draft").is_some(), "a draft says so");
        assert!(!shown(&harness, "browse empty"));

        let more = find(harness.root_id(), "browse more")
            .unwrap()
            .get_visual_rect_no_clip();
        harness.click(more.center().x, more.center().y);
        assert_eq!(searches(&mut commands), [(query.clone(), 2, false)]);

        state.polls.update(|n| *n += 1);
        repaint(&mut harness);
        assert_eq!(
            searches(&mut commands),
            [(query.clone(), 1, true)],
            "the poll asks again"
        );

        crate::ui::sidebar::set_filters(state, |f| f.browse.state = StateFilter::Closed);
        repaint(&mut harness);
        assert_eq!(
            searches(&mut commands),
            [("author:@me is:closed archived:false".to_string(), 1, false)]
        );

        crate::ui::sidebar::set_filters(state, |f| {
            f.browse.view = BrowseView::All;
            f.browse.order.sort = ItemSort::Created;
        });
        repaint(&mut harness);
        assert_eq!(
            searches(&mut commands),
            [(
                "repo:a/b is:closed archived:false sort:created-desc".to_string(),
                1,
                false
            )]
        );

        // A repository that is not on GitHub has nothing to search.
        crate::ui::sidebar::set_filters(state, |f| {
            f.repository = Some("local/notes".parse().unwrap())
        });
        repaint(&mut harness);
        assert!(searches(&mut commands).is_empty());
        assert!(find(harness.root_id(), "No forge repository to search").is_some());
        state.repos.set(Vec::new());
        crate::ui::sidebar::set_filters(state, |f| f.repository = None);
        repaint(&mut harness);
        assert!(find(harness.root_id(), "Pick a repository").is_some());
        assert!(shown(&harness, "browse-add-repository"));
    }

    /// Browse can mark active notifications Done and restore Done or snoozed ones.
    #[test]
    fn a_put_away_result_moves_back_to_the_inbox() {
        use perch_core::{Reason, Repository, Subject, SubjectKind, Thread};
        let thread = |id: &str, number: u64| Thread {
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
                url: Some(format!("https://api.github.com/repos/a/b/pulls/{number}")),
                latest_comment_url: None,
            },
            repository: Repository {
                key: "a/b".parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        };
        let state = AppState::new();
        state.notifications.set(vec![thread("10", 1)]);
        state.done_notifications.set(vec![thread("20", 2)]);
        state.snoozed_notifications.set(vec![thread("30", 3)]);
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let menu = |number| {
            search_menu(
                state,
                backend.clone(),
                &"a/b".parse().unwrap(),
                ItemKind::PullRequest,
                number,
                "",
            )
        };

        assert_eq!(
            menu(1).outline(),
            ["Done", "—", "Open in New Window", "Open on GitHub"]
        );
        menu(1).choose("Done");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::DoneNotification { thread_id, shown_at })
                if thread_id == "10" && shown_at == thread("10", 1).updated_at
        ));
        assert_eq!(
            menu(4).outline(),
            ["Open in New Window", "Open on GitHub"],
            "no notification"
        );
        assert_eq!(
            menu(2).outline(),
            ["Move to Inbox", "—", "Open in New Window", "Open on GitHub"]
        );
        menu(2).choose("Move to Inbox");
        menu(3).choose("Move to Inbox");
        let restored: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|c| match c {
                Command::RestoreNotification { thread_id } => Some(thread_id),
                _ => None,
            })
            .collect();
        assert_eq!(restored, ["20", "30"]);
    }

    /// A reference in the search box is the first row, and a click opens it
    /// under the progress card, with no box.
    #[test]
    fn a_reference_in_the_search_box_opens() {
        let root = TestRoot::new();
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        state.sidebar_width.set(theme::SIDEBAR_MIN_WIDTH);
        state.item_filters.update(|f| f.tab = SidebarTab::Browse);
        let (backend, mut commands) = Backend::recording();
        let view = crate::ui::sidebar::sidebar(state, Rc::new(backend), Rc::new(|_| {}));
        let mut harness =
            HeadlessHarness::new_with_size(root, view, theme::SIDEBAR_MIN_WIDTH, 700.0);
        repaint(&mut harness);
        assert!(!shown(&harness, "browse open row"));

        state.item_query.set("https://github.com/a/b/pull/7".into());
        repaint(&mut harness);
        let row = find(harness.root_id(), "browse open row").unwrap();
        assert!(find(row, "Open a/b#7").is_some());

        let rect = row.get_visual_rect_no_clip();
        harness.click(rect.center().x, rect.center().y);
        let opened = std::iter::from_fn(|| commands.try_recv().ok())
            .any(|c| matches!(c, Command::OpenReference { number: 7, .. }));
        assert!(opened);
        assert!(!state.open_box.open.get(), "no box goes up");
        assert_eq!(review.phase.get(), crate::review::model::Phase::Preparing);
    }

    /// Merging a pull request, toggling draft, or renaming it updates its
    /// visible Browse row immediately without waiting for GitHub search to
    /// reindex.
    #[test]
    fn a_browse_row_reflects_a_merged_or_updated_pull_request() {
        let root = TestRoot::new();
        let state = AppState::new();
        let review = crate::review::model::ReviewState::new();
        state.review.set(Some(review));
        state.sidebar_width.set(theme::SIDEBAR_MIN_WIDTH);
        state.now.set("2026-09-20T12:00:00Z".parse().unwrap());
        state.repos.set(vec![DeclaredRepo {
            identity: "a/b".parse().unwrap(),
            name: "b".into(),
        }]);
        state.item_filters.update(|f| {
            f.tab = SidebarTab::Browse;
            f.browse.view = BrowseView::All;
        });
        let (backend, _commands) = Backend::recording();
        let view = crate::ui::sidebar::sidebar(state, Rc::new(backend), Rc::new(|_| {}));
        let mut harness =
            HeadlessHarness::new_with_size(root, view, theme::SIDEBAR_MIN_WIDTH, 700.0);
        repaint(&mut harness);

        let query = state.browse_query().unwrap();
        state.apply(Event::BrowseResults {
            account_revision: 0,
            cursor: None,
            query: query.clone(),
            page: 1,
            poll: false,
            result: Ok(Box::new(perch_forge::BrowsePage {
                discovery_limited: false,
                hits: vec![hit(1, "Fence"), hit(2, "Spans")],
                next_cursor: None,
            })),
        });
        repaint(&mut harness);

        let row = find(harness.root_id(), "browse row:a/b#1").expect("no row");
        assert!(find(row, "Merged").is_none());
        let draft_row = find(harness.root_id(), "browse row:a/b#2").expect("no draft row");
        assert!(find(draft_row, "Draft").is_some());

        // Toggle draft #2 to ready-for-review and rename it at the same timestamp.
        let ready_pr = perch_core::PullRequest {
            number: 2,
            title: "Spans ready".into(),
            html_url: String::new(),
            author_login: "rohan".into(),
            author_account: None,
            author_avatar_url: String::new(),
            diff_refs: None,
            head_sha: "abc".into(),
            head_ref: "feat".into(),
            base_sha: "def".into(),
            base_ref: "main".into(),
            draft: false,
            merged: false,
            state: "open".into(),
            additions: 1,
            deletions: 0,
            changed_files: 1,
            repo: "a/b".parse().unwrap(),
            head_repo: None,
            updated_at: Some("2026-09-19T12:00:00Z".parse().unwrap()),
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
        };
        let mut ready_item = perch_core::Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-19T11:00:00Z".parse().unwrap(),
        );
        ready_item.id = "pr-2".into();
        ready_item.subject = Some(perch_core::ItemSubject::PullRequest(ready_pr.clone()));
        state.apply_with_review(
            Event::PullRequestUpdated {
                item_id: ready_item.id.clone(),
                item: std::sync::Arc::new(ready_item),
                pull_request: std::sync::Arc::new(ready_pr),
                merge_attempt_id: None,
            },
            review,
        );
        repaint(&mut harness);
        let ready_row = find(harness.root_id(), "browse row:a/b#2").expect("no row");
        assert!(find(ready_row, "Draft").is_none());
        assert!(find(ready_row, "Spans ready").is_some());

        // Merge PR #1 and verify the Browse row immediately shows Merged.
        let merged_pr = perch_core::PullRequest {
            number: 1,
            title: "Fence".into(),
            html_url: String::new(),
            author_login: "rohan".into(),
            author_account: None,
            author_avatar_url: String::new(),
            diff_refs: None,
            head_sha: "abc".into(),
            head_ref: "feat".into(),
            base_sha: "def".into(),
            base_ref: "main".into(),
            draft: false,
            merged: true,
            state: "closed".into(),
            additions: 1,
            deletions: 0,
            changed_files: 1,
            repo: "a/b".parse().unwrap(),
            head_repo: None,
            updated_at: Some("2026-09-20T12:00:00Z".parse().unwrap()),
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: Some("2026-09-20T12:00:00Z".parse().unwrap()),
            merged_by: Some("rohan".into()),
            closed_at: Some("2026-09-20T12:00:00Z".parse().unwrap()),
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        };
        let mut merged_item = perch_core::Item::new(
            &"a/b".parse().unwrap(),
            "2026-09-19T11:00:00Z".parse().unwrap(),
        );
        merged_item.id = "pr-1".into();
        merged_item.subject = Some(perch_core::ItemSubject::PullRequest(merged_pr.clone()));
        state.apply_with_review(Event::Items(vec![merged_item.clone()]), review);
        state.apply_with_review(
            Event::PullRequestUpdated {
                item_id: merged_item.id.clone(),
                item: std::sync::Arc::new(merged_item),
                pull_request: std::sync::Arc::new(merged_pr),
                merge_attempt_id: Some(1),
            },
            review,
        );
        repaint(&mut harness);
        let merged_row = find(harness.root_id(), "browse row:a/b#1").expect("no merged row");
        assert!(
            find(merged_row, "Merged").is_some(),
            "a merged PR says Merged in the Browse sidebar"
        );
    }
}

//! Find in Files in the Code drawer. The engine searches the active checkout.
//! The window owns the debounce and accepts only the current request's answer.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use floem::event::EventPropagation;
use floem::kurbo::Rect;
use floem::peniko::Brush;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::editor::SelectionColor;
use floem::views::{
    virtual_stack, Container, Decorators, Empty, Label, PlaceholderTextClass, ScrollExt, Stack,
    TextInput, VirtualVector,
};
use perch_git::search::{SearchHit, SearchOptions, SearchResults};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::find;
use crate::review::model::{ItemTab, Phase, Preparing, ReviewState};
use crate::state::AppState;
use crate::theme;
use crate::ui::drawer::{self, DrawerView};
use crate::ui::widgets::{clickable, sidebar_glyph};

#[derive(Clone, Copy)]
pub struct Search {
    pub focused: RwSignal<bool>,
    pub query: RwSignal<String>,
    /// Match Case and the rest, as its own box has them.
    pub(crate) options: RwSignal<SearchOptions>,
    text_box: RwSignal<Option<floem::ViewId>>,
    wants_focus: RwSignal<bool>,
    token: RwSignal<u64>,
    status: RwSignal<Status>,
    rows: RwSignal<Rc<Vec<Row>>>,
    collapsed: RwSignal<HashSet<Rc<str>>>,
    selected: RwSignal<usize>,
}

#[derive(Clone, PartialEq, Eq)]
enum Status {
    Idle,
    Debouncing,
    Searching,
    Done(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Row {
    File(Rc<str>, usize),
    Hit(Rc<str>, Rc<SearchHit>),
}

impl Search {
    pub(super) fn new() -> Self {
        Self {
            focused: RwSignal::new(false),
            query: RwSignal::new(String::new()),
            options: RwSignal::new(SearchOptions::default()),
            text_box: RwSignal::new(None),
            wants_focus: RwSignal::new(false),
            token: RwSignal::new(0),
            status: RwSignal::new(Status::Idle),
            rows: RwSignal::new(Rc::default()),
            collapsed: RwSignal::new(HashSet::new()),
            selected: RwSignal::new(0),
        }
    }

    fn invalidate(self) -> u64 {
        let token = self.token.get_untracked().wrapping_add(1);
        self.token.set(token);
        self.status.set(Status::Idle);
        self.rows.set(Rc::default());
        self.collapsed.set(HashSet::new());
        self.selected.set(0);
        token
    }

    /// Floem keeps routing typing to a removed view until the window gets
    /// focus back. Queue the release on the root, which outlives this input.
    pub(crate) fn release_keyboard(self) {
        self.wants_focus.set(false);
        if self.focused.get_untracked() {
            if let Some(id) = self.text_box.get_untracked() {
                id.root().clear_focus();
            }
            self.focused.set(false);
        }
    }

    pub(super) fn reset(self) {
        self.invalidate();
        self.query.set(String::new());
        self.wants_focus.set(false);
    }

    /// The caller also checks that the event belongs to this navigation.
    pub fn apply(self, token: u64, results: Result<SearchResults, String>) {
        if self.token.get_untracked() != token || self.status.get_untracked() != Status::Searching {
            return;
        }
        let results = match results {
            Ok(results) => results,
            Err(error) => {
                self.status.set(Status::Failed(error));
                return;
            }
        };
        let files = results.files.len();
        let matches: usize = results.files.iter().map(|f| f.hits.len()).sum();
        let mut rows = Vec::with_capacity(files + matches);
        for file in results.files {
            let path: Rc<str> = file.path.into();
            rows.push(Row::File(path.clone(), file.hits.len()));
            rows.extend(
                file.hits
                    .into_iter()
                    .map(|h| Row::Hit(path.clone(), Rc::new(h))),
            );
        }
        self.rows.set(Rc::new(rows));
        self.selected.set(usize::from(matches > 0));
        let summary = if matches == 0 {
            "No results".into()
        } else {
            format!(
                "{}{} in {files} file{}{}",
                matches,
                if matches == 1 { " match" } else { " matches" },
                if files == 1 { "" } else { "s" },
                if results.truncated {
                    " · Limit reached"
                } else {
                    ""
                },
            )
        };
        self.status.set(Status::Done(summary));
    }

    fn visible(self) -> Rc<Vec<Row>> {
        self.collapsed.with(|collapsed| {
            let all = self.rows.get();
            if collapsed.is_empty() {
                return all;
            }
            Rc::new(
                all.iter()
                    .filter(|row| !matches!(row, Row::Hit(path, _) if collapsed.contains(path)))
                    .cloned()
                    .collect(),
            )
        })
    }
}

/// Give the query the keyboard, including when the drawer is first being built.
pub fn focus(review: ReviewState) {
    let search = review.search;
    if !search.focused.get_untracked() {
        if let Some(seed) = find::seed(review) {
            let query = if search.options.get_untracked().regex {
                regex::escape(&seed)
            } else {
                seed
            };
            if search.query.with_untracked(|current| *current != query) {
                search.query.set(query);
            }
        }
    }
    if let Some(id) = search.text_box.get_untracked() {
        find::take_keyboard(id);
    } else {
        search.wants_focus.set(true);
    }
}

fn invalidate(search: Search, backend: &Backend) -> u64 {
    let scanning = search.status.get_untracked() == Status::Searching;
    let token = search.invalidate();
    if scanning {
        backend.search_files(token, String::new(), search.options.get_untracked());
    }
    token
}

fn submit(search: Search, backend: &Backend, token: u64) {
    if search.token.try_get_untracked() == Some(token)
        && search.status.get_untracked() == Status::Debouncing
    {
        search.status.set(Status::Searching);
        backend.search_files(
            token,
            search.query.get_untracked(),
            search.options.get_untracked(),
        );
    }
}

pub(super) fn checkout(app: AppState, review: ReviewState) -> Option<u64> {
    let navigation = app.expected_navigation_id.get()?;
    let connected = app
        .link
        .with(|link| matches!(link, None | Some(crate::backend::EngineLink::Up { .. })));
    let opening_snapshot = app.pending_agent_navigation.with(|pending| {
        pending
            .as_ref()
            .is_some_and(|p| p.navigation_id == navigation && p.review_attempt_id.is_some())
    });
    (connected && !opening_snapshot && review.confirmed_checkout() == Some(navigation))
        .then_some(navigation)
}

fn wire(app: AppState, review: ReviewState, backend: Rc<Backend>) {
    let search = review.search;
    // Ignore unrelated writes to the item (such as a new comment). Changing
    // the scope or checkout invalidates even a query with identical text.
    let request = Memo::new(move |_| {
        if !app.drawer_open.get()
            || app.drawer_view.get() != DrawerView::Search
            || review.tab.get() != ItemTab::Code
            || !matches!(review.phase.get(), Phase::Ready | Phase::Issue)
            || review.files_pending.with(Option::is_some)
            || search.query.with(String::is_empty)
        {
            return None;
        }
        Some((
            checkout(app, review)?,
            review.scope_gen.get(),
            review.files_root()?,
            review
                .home
                .with(|home| home.as_ref().map(|h| h.head_sha.clone())),
            search.query.get(),
            search.options.get(),
        ))
    });
    Effect::new(move |_| {
        let wanted = request.with(Option::is_some);
        // Keep the last painted results in the drawer as it slides offscreen.
        // Unmount clears them. A pending request still cancels immediately.
        if !app.drawer_open.get()
            && matches!(
                search.status.get_untracked(),
                Status::Done(_) | Status::Failed(_)
            )
        {
            return;
        }
        let token = invalidate(search, &backend);
        if wanted {
            search.status.set(Status::Debouncing);
            let backend = backend.clone();
            floem::action::exec_after(Duration::from_millis(140), move |_| {
                submit(search, &backend, token);
            });
        }
    });
}

/// A query can be entered before the checkout is ready. Keep the checkout's
/// progress or failure visible until the engine can answer.
fn status(app: AppState, review: ReviewState) -> (String, bool) {
    match review.search.status.get() {
        Status::Idle if !review.search.query.with(String::is_empty) => {
            match review.files_pending.get() {
                Some(Preparing::Failed { message }) => (message, true),
                Some(Preparing::Working { message, .. }) if !message.is_empty() => (message, false),
                _ if checkout(app, review).is_none() || review.files_root().is_none() => {
                    ("Waiting for checkout…".into(), false)
                }
                _ => (String::new(), false),
            }
        }
        Status::Idle | Status::Debouncing => (String::new(), false),
        Status::Searching => ("Searching…".into(), false),
        Status::Done(message) => (message, false),
        Status::Failed(message) => (message, true),
    }
}

pub fn drawer_view(app: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    let search = review.search;
    let visible = Memo::new(move |_| search.visible());
    let status = Memo::new(move |_| status(app, review));
    wire(app, review, backend.clone());
    let input = TextInput::new(search.query)
        .placeholder("Search text")
        .debug_name("search-files-box")
        .on_event_cont(el::FocusGained, move |_, _| search.focused.set(true))
        .on_event_cont(el::FocusLost, move |_, _| search.focused.set(false))
        .style(|s| {
            s.flex_grow(1.0_f32)
                .min_width(0.0)
                .height(theme::GO_TO_BOX_HEIGHT)
                .font_size(theme::TEXT_BODY)
                .padding_horiz(6.0)
                .background(theme::canvas())
                .hover(|s| s.background(theme::canvas()))
                .border(1.0)
                .border_color(theme::border())
                .border_radius(3.0)
                .focus(|s| s.border_color(theme::accent()))
                .cursor_color(theme::fg())
                .set(SelectionColor, Brush::Solid(theme::selection_bg()))
                .class(PlaceholderTextClass, |s| s.color(theme::fg_subtle()))
        });
    let id = input.view_id();
    search.text_box.set(Some(id));
    let cleanup_backend = backend.clone();
    let input = input
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if search.wants_focus.get_untracked() {
                search.wants_focus.set(false);
                find::take_keyboard(id);
            }
        })
        .on_cleanup(move || {
            if search.text_box.get_untracked() == Some(id) {
                search.release_keyboard();
                search.text_box.set(None);
                invalidate(search, &cleanup_backend);
            }
        });
    Stack::vertical((
        drawer::header_bar(
            Empty::new(),
            || "Find in Files".into(),
            Empty::new(),
            drawer::close_button(app, backend.clone(), "search-files-close Close search"),
        ),
        Stack::horizontal((input, find::option_tiles(search.options, search.text_box)))
            .style(|s| s.items_center().width_full().padding(8.0).gap(4.0)),
        Label::derived(move || status.with(|s| s.0.clone()))
            .debug_name("search-files-status")
            .style(move |s| {
                let (empty, error) = status.with(|(text, error)| (text.is_empty(), *error));
                s.padding_horiz(10.0)
                    .padding_bottom(4.0)
                    .font_size(theme::TEXT_META)
                    .color(if error {
                        theme::closed()
                    } else {
                        theme::fg_muted()
                    })
                    .selectable(false)
                    .apply_if(empty, |s| s.hide())
            }),
        list(review, visible),
    ))
    .on_event_with_config(
        el::KeyDown,
        floem::context::EventCallbackConfig {
            phases: floem::context::Phases::CAPTURE,
        },
        move |_, key: &KeyboardEvent| {
            if key.is_composing {
                return EventPropagation::Continue;
            }
            if find::toggle_option(search.options, key, true) {
                return EventPropagation::Stop;
            }
            if !key.modifiers.is_empty() {
                return EventPropagation::Continue;
            }
            match key.code {
                Code::Escape => drawer::close(app, &backend, true),
                Code::ArrowUp | Code::ArrowDown => visible.with_untracked(|rows| {
                    if !rows.is_empty() {
                        let at = search.selected.get_untracked().min(rows.len() - 1);
                        let next = if key.code == Code::ArrowDown {
                            (at + 1) % rows.len()
                        } else {
                            (at + rows.len() - 1) % rows.len()
                        };
                        search.selected.set(next);
                    }
                }),
                Code::Enter if search.status.get_untracked() == Status::Debouncing => {
                    submit(search, &backend, search.token.get_untracked());
                }
                Code::Enter => {
                    let at = search.selected.get_untracked();
                    if let Some(row) = visible.with_untracked(|rows| rows.get(at).cloned()) {
                        activate(review, at, &row);
                    }
                }
                _ => return EventPropagation::Continue,
            }
            EventPropagation::Stop
        },
    )
    .debug_name("search-files-panel")
    .style(|s| {
        s.size_full()
            .flex_col()
            .min_height(0.0)
            .background(theme::rail_bg())
    })
}

fn activate(review: ReviewState, index: usize, row: &Row) {
    review.search.selected.set(index);
    match row {
        Row::File(path, _) => review.search.collapsed.update(|closed| {
            if !closed.remove(path) {
                closed.insert(path.clone());
            }
        }),
        Row::Hit(path, hit) => {
            if review
                .as_preview
                .with_untracked(|preview| preview.contains(path.as_ref()))
            {
                review.as_preview.update(|preview| {
                    preview.remove(path.as_ref());
                });
            }
            if perch_engine::review::picture::is_svg(path) && !review.shows_source(path) {
                review.as_source.update(|source| {
                    source.insert(path.to_string());
                });
            }
            review.navigate_to(path, hit.line, hit.column);
        }
    }
}

struct Rows(Rc<Vec<Row>>);

impl VirtualVector<Row> for Rows {
    fn total_len(&self) -> usize {
        self.0.len()
    }
    fn slice(&self, range: Range<usize>) -> impl Iterator<Item = Row> {
        self.0[range].iter().cloned()
    }
}

fn list(review: ReviewState, visible: Memo<Rc<Vec<Row>>>) -> impl IntoView {
    let search = review.search;
    virtual_stack(
        move || Rows(visible.get()).enumerate(),
        |item| item.clone(),
        move |(index, row)| {
            let contents = match &row {
                Row::File(path, count) => file_row(search, path, *count).into_any(),
                Row::Hit(_, hit) => match_row(hit).into_any(),
            };
            Container::new(contents)
                .on_event_stop(el::Click, move |_, _| {
                    // The previous rows may still be awaiting a redraw after typing.
                    if visible.with_untracked(|rows| rows.get(index) == Some(&row)) {
                        activate(review, index, &row);
                        if let Some(id) = search.text_box.get_untracked() {
                            id.request_focus();
                        }
                    }
                })
                .debug_name(format!("search-files-row:{index}"))
                .style(move |s| {
                    clickable(s)
                        .height(theme::REFERENCES_ROW_HEIGHT)
                        .width_full()
                        .padding_horiz(10.0)
                        .items_center()
                        .apply_if(search.selected.get() == index, |s| {
                            s.background(theme::menu_hover())
                        })
                        .hover(|s| s.background(theme::canvas_hover()))
                })
        },
    )
    .item_size_fixed(|| theme::REFERENCES_ROW_HEIGHT)
    .style(|s| s.flex_col().width_full())
    .scroll()
    .class(crate::scrollers::ToEdge)
    .ensure_visible(move || {
        let y = search.selected.get() as f64 * theme::REFERENCES_ROW_HEIGHT;
        Rect::new(0.0, y, 1.0, y + theme::REFERENCES_ROW_HEIGHT)
    })
    .style(|s| s.flex_grow(1.0_f32).flex_basis(0.0).min_height(0.0))
}

fn file_row(search: Search, path: &Rc<str>, count: usize) -> impl IntoView {
    let folded = path.clone();
    let (directory, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (dir.to_string(), name.to_string()),
        None => (String::new(), path.to_string()),
    };
    let has_dir = !directory.is_empty();
    Stack::horizontal((
        floem::views::dyn_container(
            move || search.collapsed.with(|c| c.contains(&folded)),
            |closed| {
                let icon = if closed {
                    SidebarIcon::ChevronRight
                } else {
                    SidebarIcon::ChevronDown
                };
                sidebar_glyph(icon, theme::fg_subtle).style(|s| s.size(10.0, 10.0))
            },
        )
        .style(|s| s.flex_shrink(0.0_f32)),
        Label::new(name).style(move |s| {
            let s = s
                .min_width(0.0)
                .font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .text_ellipsis()
                .selectable(false);
            if has_dir {
                s.flex_shrink(0.0_f32).max_width_pct(75.0)
            } else {
                s.flex_grow(1.0_f32)
            }
        }),
        if has_dir {
            Label::new(directory)
                .style(|s| {
                    s.flex_grow(1.0_f32)
                        .min_width(0.0)
                        .font_size(theme::TEXT_BADGE)
                        .color(theme::fg_subtle())
                        .text_ellipsis()
                        .selectable(false)
                })
                .into_any()
        } else {
            Empty::new().style(|s| s.hide()).into_any()
        },
        Label::new(count.to_string()).style(|s| {
            s.flex_shrink(0.0_f32)
                .font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .selectable(false)
        }),
    ))
    .style(|s| s.items_center().gap(6.0).width_full().min_width(0.0))
}

fn single_line_excerpt(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\t' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => ' ',
            other => other,
        })
        .collect()
}

fn match_row(hit: &SearchHit) -> impl IntoView {
    let before = single_line_excerpt(hit.before.trim_start());
    let matched = single_line_excerpt(&hit.matched);
    let after = single_line_excerpt(&hit.after);
    let start = before.chars().count();
    let end = start + matched.chars().count();
    let text = format!("{before}{matched}{after}");
    Stack::horizontal((
        Label::new((hit.line + 1).to_string()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .min_width(24.0)
                .flex_shrink(0.0_f32)
                .text_align(floem::text::Alignment::Right)
                .selectable(false)
        }),
        super::go_to::highlighted(
            &text,
            std::slice::from_ref(&(start..end)),
            theme::TEXT_META,
            theme::fg,
        )
        .clip()
        .style(|s| s.flex_grow(1.0_f32).min_width(0.0)),
    ))
    .style(|s| {
        s.items_center()
            .width_full()
            .min_width(0.0)
            .gap(8.0)
            .font_family(theme::CODE_FONT_STACK.to_string())
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use floem::headless::{HeadlessHarness, TestRoot};
    use perch_git::search::SearchFile;

    use super::*;
    use crate::backend::{Command, Event, HomeCode};

    fn press(harness: &mut HeadlessHarness, code: Code, key: NamedKey) {
        harness.dispatch_event(floem::event::Event::Key(KeyboardEvent {
            state: KeyState::Down,
            code,
            key: Key::Named(key),
            location: Default::default(),
            modifiers: Modifiers::empty(),
            repeat: false,
            is_composing: false,
        }));
        harness.rebuild();
    }

    fn named(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
        if id.debug_name().split_whitespace().any(|part| part == name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    #[test]
    fn reconnect_waits_for_the_new_issue_home_even_when_its_scope_and_head_are_identical() {
        let _root = TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        let (backend, mut commands) = Backend::recording();
        let backend = Rc::new(backend);
        let issue: Arc<perch_core::Issue> = Arc::new(
            serde_json::from_value(serde_json::json!({
                "repo": "github.com/a/b", "number": 1, "state": "open", "title": "Issue",
                "updated_at": "2026-09-18T09:59:00Z"
            }))
            .unwrap(),
        );
        let item = Arc::new(perch_core::Item::new(&issue.repo, issue.updated_at));
        let ready = |navigation_id| Event::IssueReady {
            item: item.clone(),
            issue: issue.clone(),
            navigation_id,
            scope_gen: 1,
            comments: Arc::default(),
            events: Arc::default(),
            offline: false,
            fetched_at: None,
        };
        let home = |navigation_id| Event::IssueHome {
            item_id: item.id.clone(),
            navigation_id,
            tree: Arc::default(),
            home: Arc::new(HomeCode {
                path: "/work".into(),
                branch: "main".into(),
                head_sha: "abc".into(),
                fetched_at: None,
            }),
        };
        let first = backend.open_item(&item.id);
        app.expect_item_navigation(&item.id, first);
        app.apply_with_review(ready(first), review);
        app.apply_with_review(home(first), review);
        assert!(matches!(commands.try_recv(), Ok(Command::OpenItem { .. })));
        app.drawer_view.set(DrawerView::Search);
        app.drawer_open.set(true);
        review.tab.set(ItemTab::Code);
        review.search.query.set("needle".into());
        wire(app, review, backend.clone());
        let submit = || super::submit(review.search, &backend, review.search.token.get_untracked());
        submit();
        assert!(
            matches!(commands.try_recv(), Ok(Command::SearchFiles { query, .. }) if query == "needle")
        );

        crate::windows::reopen_item(app, review, &backend, "host");
        let Ok(Command::OpenItem {
            navigation_id: second,
            ..
        }) = commands.try_recv()
        else {
            panic!("a reconnect reopens the item");
        };
        assert_ne!(first, second);
        assert!(
            matches!(commands.try_recv(), Ok(Command::SearchFiles { query, .. }) if query.is_empty())
        );
        submit();
        assert!(commands.try_recv().is_err());
        app.apply_with_review(ready(second), review);
        app.apply_with_review(home(first), review);
        assert_eq!(status(app, review).0, "Waiting for checkout…");
        submit();
        assert!(commands.try_recv().is_err());

        app.apply_with_review(home(second), review);
        submit();
        assert!(
            matches!(commands.try_recv(), Ok(Command::SearchFiles { navigation_id, query, .. }) if navigation_id == second && query == "needle")
        );
    }

    #[test]
    fn search_discards_superseded_answers_and_opens_matches_as_source() {
        let root = TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        let (backend, mut commands) = Backend::recording();
        let search = review.search;
        let navigation_id = backend.open_item("issue");
        assert!(matches!(commands.try_recv(), Ok(Command::OpenItem { .. })));
        app.expect_item_navigation("issue", navigation_id);
        app.drawer_view.set(DrawerView::Search);
        app.drawer_open.set(true);
        review.set_phase(Phase::Issue);
        review.tab.set(ItemTab::Code);
        review.home.set(Some(Arc::new(HomeCode {
            path: "/work".into(),
            branch: "main".into(),
            head_sha: "abc".into(),
            fetched_at: None,
        })));
        review.files_pending.set(Some(Preparing::Working {
            message: "Checking out".into(),
            percent: None,
        }));
        search.query.set("match".into());
        focus(review);
        let view = drawer_view(app, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 400.0, 700.0);
        harness.rebuild();
        assert_eq!(status(app, review), ("Checking out".into(), false));
        assert!(commands.try_recv().is_err());

        review.files_pending.set(None);
        review.checkout_navigation.set(Some(navigation_id));
        press(&mut harness, Code::Enter, NamedKey::Enter);
        let Command::SearchFiles {
            token: old, query, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("Enter should search immediately");
        };
        assert_eq!(query, "match");
        review.scope_gen.set(Some(3));
        assert!(
            matches!(commands.try_recv(), Ok(Command::SearchFiles {query, ..}) if query.is_empty())
        );
        press(&mut harness, Code::Enter, NamedKey::Enter);
        let Command::SearchFiles { token, .. } = commands.try_recv().unwrap() else {
            panic!("changing scope should issue a fresh search");
        };
        assert_ne!(old, token);

        for (token, navigation_id) in [(old, navigation_id), (token, navigation_id + 1)] {
            app.apply_with_review(
                Event::SearchResults {
                    token,
                    navigation_id,
                    results: Err("stale".into()),
                },
                review,
            );
        }
        assert_eq!(status(app, review).0, "Searching…");
        let hit = SearchHit {
            line: 2,
            column: 5,
            before: "🦀 ".into(),
            matched: "match".into(),
            after: ".".into(),
        };
        let files = ["doc.md", "image.SVG"]
            .into_iter()
            .map(|path| SearchFile {
                path: path.into(),
                hits: vec![hit.clone()],
            })
            .collect();
        app.apply_with_review(
            Event::SearchResults {
                token,
                navigation_id,
                results: Ok(SearchResults {
                    files,
                    truncated: true,
                }),
            },
            review,
        );
        harness.rebuild();
        assert_eq!(
            status(app, review).0,
            "2 matches in 2 files · Limit reached"
        );
        review.as_preview.update(|p| {
            p.insert("doc.md".into());
        });
        press(&mut harness, Code::Enter, NamedKey::Enter);
        assert_eq!(review.pending_jump.get(), Some(("doc.md".into(), 2, 5)));
        assert!(!review.as_preview.with(|p| p.contains("doc.md")));

        let click = |h: &mut HeadlessHarness, index: usize| {
            let row = named(h.root_id(), &format!("search-files-row:{index}")).unwrap();
            let point = row.get_visual_rect().center();
            h.click(point.x, point.y);
            h.rebuild();
        };
        click(&mut harness, 0);
        assert_eq!(search.visible().len(), 3);
        click(&mut harness, 2);
        assert_eq!(review.pending_jump.get(), Some(("image.SVG".into(), 2, 5)));
        assert!(review.shows_source("image.SVG"));
        assert!(app.drawer_open.get());
        assert!(crate::theme::dark_check::light_left(&mut harness).is_empty());

        // Tests normally skip the animation; the live drawer remains mounted
        // between the close request and the final frame.
        app.drawer_slide.set(Some(0.5));
        app.drawer_open.set(false);
        harness.rebuild();
        assert_eq!(
            search.visible().len(),
            3,
            "the results slide out with their drawer"
        );
        assert!(named(harness.root_id(), "search-files-row:2").is_some());
        // A reconnect while sliding can leave neither pane with a runnable
        // request. Opening the drawer again must still remove the old hits.
        app.expect_item_navigation("issue", navigation_id + 1);
        app.drawer_open.set(true);
        assert!(search.visible().is_empty());
        assert_eq!(status(app, review).0, "Waiting for checkout…");
        search.query.set(String::new());
        assert!(search.visible().is_empty());
        assert!(status(app, review).0.is_empty());
    }

    #[test]
    fn empty_working_message_and_long_nested_rows_stay_bounded() {
        let root = TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        let (backend, _commands) = Backend::recording();
        let navigation_id = backend.open_item("issue");
        app.expect_item_navigation("issue", navigation_id);
        app.drawer_view.set(DrawerView::Search);
        app.drawer_open.set(true);
        review.set_phase(Phase::Ready);
        review.tab.set(ItemTab::Code);
        review.home.set(Some(Arc::new(HomeCode {
            path: "/work".into(),
            branch: "main".into(),
            head_sha: "abc".into(),
            fetched_at: None,
        })));
        review.files_pending.set(Some(Preparing::Working {
            message: String::new(),
            percent: None,
        }));
        review.search.query.set("needle".into());
        assert_eq!(status(app, review), ("Waiting for checkout…".into(), false));

        review.files_pending.set(None);
        review.checkout_navigation.set(Some(navigation_id));
        let view = drawer_view(app, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 336.0, 400.0);
        harness.rebuild();
        let token = review.search.token.get_untracked();
        review.search.status.set(Status::Searching);
        app.apply_with_review(
            Event::SearchResults {
                token,
                navigation_id,
                results: Ok(SearchResults {
                    files: vec![SearchFile {
                        path: "crates/perch-engine/src/backend/description_rewrite.rs".into(),
                        hits: vec![SearchHit {
                            line: 41,
                            column: 24,
                            before: "a\tb\r".into(),
                            matched: "x".repeat(60),
                            after: "c\u{2028}d".into(),
                        }],
                    }],
                    truncated: false,
                }),
            },
            review,
        );
        harness.rebuild();
        harness.paint();
        for index in [0, 1] {
            let row = named(harness.root_id(), &format!("search-files-row:{index}")).unwrap();
            let rect = row.get_visual_rect();
            assert_eq!(rect.height(), theme::REFERENCES_ROW_HEIGHT);
            assert!(rect.width() <= 336.0);
        }
        assert_eq!(single_line_excerpt("a\tb\rc\u{2028}d"), "a b c d");
        assert!(crate::theme::dark_check::light_left(&mut harness).is_empty());
    }
}

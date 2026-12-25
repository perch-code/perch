//! Find in Files in the Code drawer. The engine searches the active checkout.
//! The window owns the debounce and accepts only the current request's answer.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use floem::event::EventPropagation;
use floem::kurbo::Rect;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::text::{Attrs, AttrsList, TextLayout, TextOverflowChanged};
use floem::views::scroll::ScrollChanged;
use floem::views::{
    dyn_container, virtual_stack, Container, Decorators, Empty, Label, ScrollExt, Stack, TextInput,
    VirtualVector,
};
use perch_git::search::{SearchHit, SearchOptions, SearchResults};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::cards::tip_on_overflow;
use crate::review::code_refs::CodeLink;
use crate::review::find;
use crate::review::model::{ItemTab, Phase, Preparing, ReviewState};
use crate::state::AppState;
use crate::theme;
use crate::ui::drawer::{self, DrawerView};
use crate::ui::widgets::{clickable, dynamic_sidebar_glyph};
use crate::ui::OpenIn;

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
    selected: RwSignal<Selection>,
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
    Line(Rc<str>, Rc<[SearchHit]>),
}

/// Each occurrence remains a keyboard destination, even when several
/// share one row or are too far apart to fit in the same excerpt.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Selection {
    row: usize,
    hit: usize,
}

impl Selection {
    fn step(mut self, rows: &[Row], forward: bool) -> Self {
        if rows.is_empty() {
            return Self::default();
        }
        let last_hit = |row| match &rows[row] {
            Row::File(..) => 0,
            Row::Line(_, hits) => hits.len() - 1,
        };
        self.row = self.row.min(rows.len() - 1);
        if forward {
            if self.hit < last_hit(self.row) {
                self.hit += 1;
            } else {
                self.row = (self.row + 1) % rows.len();
                self.hit = 0;
            }
        } else if self.hit > 0 {
            self.hit -= 1;
        } else {
            self.row = (self.row + rows.len() - 1) % rows.len();
            self.hit = last_hit(self.row);
        }
        self
    }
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
            selected: RwSignal::new(Selection::default()),
        }
    }

    fn invalidate(self) -> u64 {
        let token = self.token.get_untracked().wrapping_add(1);
        self.token.set(token);
        self.status.set(Status::Idle);
        self.rows.set(Rc::default());
        self.collapsed.set(HashSet::new());
        self.selected.set(Selection::default());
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
            // The engine reports occurrences in source order.
            for line in file.hits.chunk_by(|a, b| a.line == b.line) {
                rows.push(Row::Line(path.clone(), line.into()));
            }
        }
        self.rows.set(Rc::new(rows));
        self.selected.set(Selection {
            row: usize::from(matches > 0),
            hit: 0,
        });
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
                    .filter(|row| !matches!(row, Row::Line(path, _) if collapsed.contains(path)))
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
        .placeholder("Search in files")
        .debug_name("search-files-box");
    let id = input.view_id();
    search.text_box.set(Some(id));
    let cleanup_backend = backend.clone();
    let input = input.on_cleanup(move || {
        if search.text_box.get_untracked() == Some(id) {
            search.release_keyboard();
            search.text_box.set(None);
            invalidate(search, &cleanup_backend);
        }
    });
    let field = find::field(
        input,
        search.focused,
        search.wants_focus,
        search.options,
        Empty::new(),
    )
    .style(|s| {
        find::field_frame(s)
            .height(theme::FIND_FIELD_HEIGHT)
            .padding_right(5.0)
    });
    let message = move || status.with(|s| s.0.clone());
    let summary = Label::derived(message)
        .debug_name("search-files-status")
        .style(move |s| {
            let error = status.with(|s| s.1);
            s.font_size(theme::TEXT_BADGE)
                .color(if error {
                    theme::closed()
                } else {
                    theme::fg_muted()
                })
                .selectable(false)
                .min_width(0.0)
                .text_ellipsis()
        });
    Stack::vertical((
        drawer::header_bar(
            Empty::new().style(|s| s.hide()),
            || "Find in Files".into(),
            Empty::new(),
            drawer::close_button(app, backend.clone(), "search-files-close Close search"),
        )
        .style(|s| s.border_bottom(0.0).padding_left(16.0).height(44.0)),
        Stack::vertical((
            field,
            tip_on_overflow(summary, message).style(move |s| {
                s.margin_top(10.0)
                    .margin_horiz(4.0)
                    .apply_if(status.with(|s| s.0.is_empty()), |s| s.hide())
            }),
        ))
        .style(|s| {
            s.width_full()
                .padding_horiz(12.0)
                .padding_bottom(10.0)
                .flex_shrink(0.0_f32)
                .border_bottom(theme::DIVIDER_WIDTH)
                .border_color(theme::border_muted())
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
                    search
                        .selected
                        .update(|at| *at = at.step(rows, key.code == Code::ArrowDown));
                }),
                Code::Enter if search.status.get_untracked() == Status::Debouncing => {
                    submit(search, &backend, search.token.get_untracked());
                }
                Code::Enter => {
                    let at = search.selected.get_untracked();
                    if let Some(row) = visible.with_untracked(|rows| rows.get(at.row).cloned()) {
                        activate(review, at, &row, OpenIn::Here);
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
            .background(theme::canvas())
    })
}

fn activate(review: ReviewState, at: Selection, row: &Row, open_in: OpenIn) {
    if open_in == OpenIn::NewWindow {
        if let Row::Line(path, hits) = row {
            let hit = &hits[at.hit];
            CodeLink::File {
                path: path.to_string(),
                at: Some((hit.line, hit.column)),
                base: false,
            }
            .open(review, OpenIn::NewWindow);
            return;
        }
    }
    review.search.selected.set(at);
    match row {
        Row::File(path, _) => review.search.collapsed.update(|closed| {
            if !closed.remove(path) {
                closed.insert(path.clone());
            }
        }),
        Row::Line(path, hits) => {
            let hit = &hits[at.hit];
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

const FILE_HEIGHT: f64 = 32.0;
const LINE_HEIGHT: f64 = 26.0;
const GROUP_GAP: f64 = 6.0;
const NUMBER_SIZE: f32 = 11.0;

impl Row {
    fn height(&self) -> f64 {
        match self {
            Row::File(..) => FILE_HEIGHT,
            Row::Line(..) => LINE_HEIGHT,
        }
    }

    fn gap(&self, index: usize) -> f64 {
        if index > 0 && matches!(self, Row::File(..)) {
            GROUP_GAP
        } else {
            0.0
        }
    }
}

fn code_layout(text: &str, size: f32) -> TextLayout {
    let attrs = Attrs::new()
        .family(theme::code_font_families())
        .font_size(size)
        .weight(theme::weight_read());
    TextLayout::new_with_text(text, AttrsList::new(attrs), None)
}

fn list(review: ReviewState, visible: Memo<Rc<Vec<Row>>>) -> impl IntoView {
    let search = review.search;
    let gutter = Memo::new(move |_| {
        // Keep the code aligned across files, even as groups are folded.
        let last = search.rows.with(|rows| {
            rows.iter()
                .filter_map(|row| match row {
                    Row::Line(_, hits) => Some(hits[0].line + 1),
                    Row::File(..) => None,
                })
                .max()
                .unwrap_or(1)
        });
        let digits = (last.ilog10() + 1).max(4) as usize;
        code_layout(&"0".repeat(digits), NUMBER_SIZE)
            .size()
            .width
            .ceil()
    });
    let headers = Memo::new(move |_| {
        let mut headers = Vec::new();
        let mut y = 0.0;
        for (index, row) in visible.get().iter().enumerate() {
            y += row.gap(index);
            if matches!(row, Row::File(..)) {
                headers.push((index, y));
            }
            y += row.height();
        }
        headers
    });
    let rows = virtual_stack(
        move || Rows(visible.get()).enumerate(),
        |item| item.clone(),
        move |(index, row)| {
            let gap = row.gap(index);
            result_row(review, visible, gutter, index, row)
                .debug_name(format!("search-files-row:{index}"))
                .style(move |s| s.margin_top(gap))
        },
    )
    .item_size_fn(|(index, row)| row.gap(*index) + row.height())
    .style(|s| s.flex_col().width_full());

    // Keep the pinned row inside the scroll so the wheel still works over it.
    // The next file pushes it away. Rebuild only when the file changes.
    let top = RwSignal::new(0.0);
    let pin = Memo::new(move |_| {
        let y = top.get();
        headers.with(|headers| {
            let next = headers.partition_point(|&(_, start)| start < y);
            let (index, _) = *headers.get(next.checked_sub(1)?)?;
            let limit = headers
                .get(next)
                .map_or(y, |&(_, start)| start - FILE_HEIGHT);
            Some((index, y.min(limit)))
        })
    });
    let pinned = Memo::new(move |_| {
        let (index, _) = pin.get()?;
        visible.with(|rows| rows.get(index).cloned().map(|row| (index, row)))
    });
    let header = dyn_container(
        move || pinned.get(),
        move |pinned| match pinned {
            Some((index, row)) => result_row(review, visible, gutter, index, row)
                .debug_name(format!("search-files-pinned:{index}"))
                .style(|s| {
                    s.border_bottom(theme::DIVIDER_WIDTH)
                        .border_color(theme::border_muted())
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
    )
    .style(move |s| {
        s.absolute()
            .inset_left(0.0)
            .inset_top(0.0)
            .width_full()
            .translate_y(pin.get().map_or(0.0, |(_, y)| y))
            .z_index(1)
    });

    Stack::new((rows, header))
        .style(|s| s.width_full().flex_col())
        .scroll()
        .class(crate::scrollers::ToEdge)
        .on_event_cont(
            ScrollChanged::listener(),
            move |_, event: &ScrollChanged| {
                top.set(event.offset.y);
            },
        )
        .ensure_visible(move || {
            let index = search.selected.get().row;
            headers.with(|headers| {
                let next = headers.partition_point(|&(i, _)| i <= index);
                let Some(&(file, y)) = headers[..next].last() else {
                    return Rect::ZERO;
                };
                // Leave room above a selected line for the pinned file.
                let lines = index - file;
                let bottom = y + FILE_HEIGHT + lines as f64 * LINE_HEIGHT;
                let top = y + lines.saturating_sub(1) as f64 * LINE_HEIGHT;
                Rect::new(0.0, top, 1.0, bottom)
            })
        })
        .debug_name("search-files-list")
        .style(|s| s.flex_grow(1.0_f32).flex_basis(0.0).min_height(0.0))
}

fn result_row(
    review: ReviewState,
    visible: Memo<Rc<Vec<Row>>>,
    gutter: Memo<f64>,
    index: usize,
    row: Row,
) -> impl IntoView {
    let search = review.search;
    let expected = row.clone();
    let pick = move |hit, open_in| {
        // The previous rows may still be awaiting a redraw after typing.
        if visible.with_untracked(|rows| rows.get(index) == Some(&expected)) {
            activate(review, Selection { row: index, hit }, &expected, open_in);
            if open_in == OpenIn::Here {
                if let Some(id) = search.text_box.get_untracked() {
                    id.request_focus();
                }
            }
        }
    };
    let height = row.height();
    let file = matches!(row, Row::File(..));
    let contents = match row {
        Row::File(path, count) => file_row(search, &path, count).into_any(),
        Row::Line(_, hits) => {
            let active = Memo::new(move |_| {
                let at = search.selected.get();
                (at.row == index).then_some(at.hit)
            });
            match_row(hits, gutter, active, pick.clone()).into_any()
        }
    };
    let contents = contents.style(move |s| {
        let s = s.size_full().padding_horiz(6.0).border_radius(8.0);
        if search.selected.get().row == index {
            s.background(theme::match_fg().with_alpha(0.1))
        } else {
            s.hover(|s| s.background(theme::canvas_subtle()))
        }
    });
    Container::new(contents)
        .on_event_stop(el::Click, move |cx, _| {
            let at = search.selected.get_untracked();
            pick(
                if at.row == index { at.hit } else { 0 },
                OpenIn::for_click(cx),
            );
        })
        .style(move |s| {
            clickable(s)
                .height(height)
                .width_full()
                .padding_horiz(6.0)
                // The pinned header must obscure the rows scrolling behind it,
                // including the corners of the rounded selection.
                .apply_if(file, |s| s.background(theme::canvas()))
        })
}

fn file_row(search: Search, path: &Rc<str>, count: usize) -> impl IntoView {
    let folded = path.clone();
    let chevron = dynamic_sidebar_glyph(
        move || {
            if search.collapsed.with(|c| c.contains(&folded)) {
                SidebarIcon::ChevronRight
            } else {
                SidebarIcon::ChevronDown
            }
        },
        theme::fg_muted,
    )
    .style(|s| s.size(12.0, 12.0).flex_shrink(0.0_f32));
    let color = theme::language_color(perch_syntax::Language::from_path(path));
    let dot = Empty::new().style(move |s| {
        s.size(7.0, 7.0)
            .border_radius(4.0)
            .background(color)
            .flex_shrink(0.0_f32)
    });

    // Give the path what remains after the count. Preserve the filename
    // first and reveal the full path on hover when either part is cut.
    let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
    let has_dir = !directory.is_empty();
    let full_path = path.clone();
    let title = move || full_path.to_string();
    let name = Label::new(name.to_string()).style(|s| {
        s.min_width(0.0)
            .font_size(theme::TEXT_META)
            .font_weight(theme::weight_strong())
            .color(theme::fg())
            .text_ellipsis()
            .selectable(false)
    });
    let directory = Label::new(directory.to_string()).style(|s| {
        s.min_width(0.0)
            .font_size(theme::TEXT_BADGE)
            .color(theme::fg_muted())
            .text_ellipsis()
            .selectable(false)
    });
    let path = Stack::horizontal((
        tip_on_overflow(name, title.clone()).style(move |s| {
            s.flex_shrink(0.0_f32)
                .apply_if(has_dir, |s| s.max_width_pct(82.0))
        }),
        tip_on_overflow(directory, title).style(move |s| s.apply_if(!has_dir, |s| s.hide())),
    ))
    .style(|s| {
        s.items_center()
            .gap(6.0)
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });
    let count = Container::new(Label::new(count.to_string()).style(|s| {
        s.font_size(NUMBER_SIZE)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg_muted())
            .selectable(false)
    }))
    .style(|s| {
        s.height(18.0)
            .min_width(20.0)
            .padding_horiz(6.0)
            .items_center()
            .justify_center()
            .flex_shrink(0.0_f32)
            .border_radius(9.0)
            .background(theme::badge_bg())
    });
    Stack::horizontal((chevron, dot, path, count))
        .style(|s| s.items_center().gap(8.0).min_width(0.0))
}

fn single_line_excerpt(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\t' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => ' ',
            other => other,
        })
        .collect()
}

/// The engine clips each occurrence separately. Use the selected one's
/// context and mark the other hits that fall inside it. Columns are byte
/// offsets in the source, so split before replacing tabs and separators.
fn excerpt(hits: &[SearchHit], anchor: usize) -> (String, Vec<(usize, Range<usize>)>) {
    let hit = &hits[anchor];
    let before = hit.before.trim_start();
    let source = format!("{before}{}{}", hit.matched, hit.after);
    let mut text = String::with_capacity(source.len());
    let mut ranges = Vec::new();
    let mut end = 0;
    for (i, other) in hits.iter().enumerate() {
        let Some(start) = (before.len() + other.column).checked_sub(hit.column) else {
            continue;
        };
        if start >= source.len() {
            break;
        }
        // The beginning or end of a neighbouring hit can be clipped.
        if start < end
            || !source
                .get(start..)
                .is_some_and(|s| s.starts_with(&other.matched))
        {
            continue;
        }
        text.push_str(&single_line_excerpt(&source[end..start]));
        let from = text.len();
        text.push_str(&single_line_excerpt(&other.matched));
        ranges.push((i, from..text.len()));
        end = start + other.matched.len();
    }
    text.push_str(&single_line_excerpt(&source[end..]));
    (text, ranges)
}

/// The whole line gets a single ellipsis, even if the right edge falls in
/// another occurrence. Place the clickable highlights behind the label,
/// clear of the ellipsis itself.
fn snippet(
    hits: &[SearchHit],
    anchor: usize,
    active: Memo<Option<usize>>,
    pick: impl Fn(usize, OpenIn) + Clone + 'static,
) -> impl IntoView {
    let (text, ranges) = excerpt(hits, anchor);
    let layout = code_layout(&text, theme::TEXT_BADGE);
    let dots = code_layout("...", theme::TEXT_BADGE).size().width;
    let cut = RwSignal::new(false);
    let mut marks = Vec::new();
    for (i, range) in ranges {
        let selection = layout.selection_from_byte_range(range.start, range.end);
        layout.selection_geometry_with(&selection, |x0, _, x1, _| {
            let pick = pick.clone();
            marks.push(
                Empty::new()
                    .on_event_stop(el::Click, move |cx, _| pick(i, OpenIn::for_click(cx)))
                    .debug_name(format!("search-files-match:{i}"))
                    .style(move |s| {
                        let color = if active.get() == Some(i) {
                            theme::find_current_bg()
                        } else {
                            theme::find_match_bg()
                        };
                        s.absolute()
                            .inset_left(x0)
                            .width(x1 - x0)
                            .height(17.0)
                            .background(color)
                            .border_radius(3.0)
                    }),
            );
        });
    }
    Stack::new((
        Stack::from_iter(marks).style(move |s| {
            s.absolute()
                .inset(0.0)
                .items_center()
                .apply_if(cut.get(), |s| s.inset_right(dots))
                .overflow_x(floem::taffy::Overflow::Clip)
                .overflow_y(floem::taffy::Overflow::Clip)
        }),
        Label::new(text)
            .on_event_cont(
                TextOverflowChanged::listener(),
                move |_, event: &TextOverflowChanged| {
                    cut.set(event.is_overflowing);
                },
            )
            .style(|s| {
                s.font_size(theme::TEXT_BADGE)
                    .font_weight(theme::weight_read())
                    .color(theme::fg())
                    .selectable(false)
                    .pointer_events_none()
                    .width_full()
                    .min_width(0.0)
                    .text_ellipsis()
            }),
    ))
    .style(|s| s.width_full().height_full().items_center().min_width(0.0))
}

fn match_row(
    hits: Rc<[SearchHit]>,
    gutter: Memo<f64>,
    active: Memo<Option<usize>>,
    pick: impl Fn(usize, OpenIn) + Clone + 'static,
) -> impl IntoView {
    let anchor = Memo::new(move |_| active.get().unwrap_or(0));
    let count = hits.len();
    // A narrow drawer may show only one of the matches. The count also
    // lets the mouse reach the ones beyond either edge of the excerpt.
    let next = if count > 1 {
        let jump = pick.clone();
        let label = Label::derived(move || match active.get() {
            Some(i) => format!("{}/{count}", i + 1),
            None => format!("×{count}"),
        })
        .style(|s| s.selectable(false).font_size(NUMBER_SIZE));
        super::cards::tip(label, "Next match on this line".into())
            .on_event_stop(el::Click, move |_, _| {
                jump((anchor.get_untracked() + 1) % count, OpenIn::Here)
            })
            .debug_name("search-files-next")
            .style(move |s| {
                s.flex_shrink(0.0_f32)
                    .height(18.0)
                    .items_center()
                    .padding_horiz(4.0)
                    .border_radius(5.0)
                    .color(if active.get().is_some() {
                        theme::match_fg()
                    } else {
                        theme::fg_muted()
                    })
                    .hover(|s| s.background(theme::match_fg().with_alpha(0.12)))
            })
            .into_any()
    } else {
        Empty::new().style(|s| s.hide()).into_any()
    };
    Stack::horizontal((
        Label::new((hits[0].line + 1).to_string()).style(move |s| {
            s.font_size(NUMBER_SIZE)
                .font_weight(theme::weight_read())
                .color(if active.get().is_some() {
                    theme::match_fg()
                } else {
                    theme::gutter_fg()
                })
                .width(gutter.get())
                .flex_shrink(0.0_f32)
                .text_align(floem::text::Alignment::Right)
                .selectable(false)
        }),
        dyn_container(
            move || anchor.get(),
            move |anchor| snippet(&hits, anchor, active, pick.clone()),
        )
        .style(|s| s.size_full().min_width(0.0))
        .clip()
        .style(|s| s.flex_grow(1.0_f32).min_width(0.0).height_full()),
        next,
    ))
    .style(|s| {
        s.items_center()
            .width_full()
            .height_full()
            .min_width(0.0)
            .gap(9.0)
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

    fn show(
        query: &str,
        results: SearchResults,
        width: f64,
        height: f64,
    ) -> (HeadlessHarness, ReviewState) {
        let root = TestRoot::new();
        let app = AppState::new();
        let review = ReviewState::new();
        let search = review.search;
        search.query.set(query.into());
        focus(review);
        let view = drawer_view(app, review, Rc::new(Backend::detached())).style(|s| {
            s.font_family(theme::FONT_STACK.to_string())
                .font_weight(theme::weight_body())
                .color(theme::fg())
                .class(crate::scrollers::ToEdge, crate::scrollers::to_edge)
        });
        let mut harness = HeadlessHarness::new_with_size(root, view, width, height);
        harness.rebuild();
        search.status.set(Status::Searching);
        search.apply(search.token.get_untracked(), Ok(results));
        harness.rebuild();
        (harness, review)
    }

    #[test]
    fn long_queries_leave_the_options_clickable_in_the_narrowest_drawer() {
        let query = "needle".repeat(40);
        let (mut h, review) = show(
            &query,
            SearchResults::default(),
            theme::DRAWER_MIN_WIDTH,
            400.0,
        );
        let root = h.root_id();
        let input = named(root, "search-files-box").unwrap();
        let mut edge = input.get_visual_rect_no_clip().x1;
        for option in ["find-match-case", "find-whole-word", "find-regex"] {
            let rect = named(root, option).unwrap().get_visual_rect_no_clip();
            assert!(rect.x0 >= edge && rect.x1 <= theme::DRAWER_MIN_WIDTH);
            edge = rect.x1;
            let at = rect.center();
            h.click(at.x, at.y);
            h.rebuild();
            assert!(h.is_focused(input));
        }
        let options = review.search.options.get();
        assert!(options.match_case && options.whole_word && options.regex);
        assert_eq!(review.search.query.get(), query);
    }

    #[test]
    fn repeated_hits_share_a_row_but_keep_their_columns_and_count() {
        let dir = tempfile::tempdir().unwrap();
        let line = format!("  🦀\u{2028}x\tX {}x", ".".repeat(100));
        std::fs::write(dir.path().join("a"), format!("{line}\nx\n")).unwrap();
        let results =
            perch_git::search::search(dir.path(), "x", SearchOptions::default(), || false).unwrap();
        let (mut h, review) = show("x", results, 356.0, 400.0);
        let rows = review.search.visible();
        assert!(
            matches!(review.search.status.get(), Status::Done(s) if s == "4 matches in 1 file")
        );
        assert!(matches!(
            rows.as_slice(),
            [Row::File(_, 4), Row::Line(..), Row::Line(..)]
        ));
        let Row::Line(_, hits) = &rows[1] else {
            unreachable!()
        };
        let (text, ranges) = excerpt(hits, 0);
        assert!(text.starts_with("🦀 x X "));
        assert_eq!(ranges, [(0, 5..6), (1, 7..8)]);
        let row = named(h.root_id(), "search-files-row:1").unwrap();
        let second = named(row, "search-files-match:1")
            .unwrap()
            .get_visual_rect()
            .center();
        h.click(second.x, second.y);
        h.rebuild();
        assert_eq!(
            review.pending_jump.get(),
            Some(("a".into(), 0, line.find('X').unwrap()))
        );
        press(&mut h, Code::ArrowDown, NamedKey::ArrowDown);
        assert!(named(row, "search-files-match:2").is_some());
        press(&mut h, Code::Enter, NamedKey::Enter);
        assert_eq!(
            review.pending_jump.get(),
            Some(("a".into(), 0, line.rfind('x').unwrap()))
        );
        press(&mut h, Code::ArrowDown, NamedKey::ArrowDown);
        assert_eq!(review.search.selected.get().row, 2);
        press(&mut h, Code::ArrowUp, NamedKey::ArrowUp);
        assert_eq!(review.search.selected.get(), Selection { row: 1, hit: 2 });
        let next = named(row, "search-files-next")
            .unwrap()
            .get_visual_rect()
            .center();
        h.click(next.x, next.y);
        h.rebuild();
        assert_eq!(
            review.pending_jump.get(),
            Some(("a".into(), 0, line.find('x').unwrap()))
        );
    }

    #[test]
    fn file_header_stays_above_keyboard_selection_and_folds_on_click() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["a", "b"] {
            std::fs::write(dir.path().join(file), "hit\n".repeat(20)).unwrap();
        }
        let results =
            perch_git::search::search(dir.path(), "hit", SearchOptions::default(), || false)
                .unwrap();
        let (mut h, review) = show("hit", results, 336.0, 325.0);
        let list = named(h.root_id(), "search-files-list")
            .unwrap()
            .get_visual_rect();
        let at = list.center();
        h.scroll_down(at.x, at.y, 10.0 * LINE_HEIGHT);
        h.rebuild();
        let header = named(h.root_id(), "search-files-pinned:0")
            .unwrap()
            .get_visual_rect();
        assert_eq!(header.y0, list.y0);
        assert_eq!(header.height(), FILE_HEIGHT);
        review.search.selected.set(Selection { row: 5, hit: 0 });
        h.rebuild();
        let selected = named(h.root_id(), "search-files-row:5")
            .unwrap()
            .get_visual_rect();
        assert_eq!(selected.y0, header.y1);
        let at = header.center();
        h.scroll_down(at.x, at.y, 20.0 * LINE_HEIGHT);
        h.rebuild();
        let second = named(h.root_id(), "search-files-pinned:21")
            .unwrap()
            .get_visual_rect();
        assert_eq!(second.y0, list.y0);
        h.click(at.x, at.y);
        h.rebuild();
        assert!(review.search.collapsed.with(|closed| closed.contains("b")));
        assert_eq!(review.search.visible().len(), 22);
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
            assert_eq!(
                rect.height(),
                if index == 0 { FILE_HEIGHT } else { LINE_HEIGHT }
            );
            assert!(rect.width() <= 336.0);
        }
        assert_eq!(single_line_excerpt("a\tb\rc\u{2028}d"), "a b c d");
        assert!(crate::theme::dark_check::light_left(&mut harness).is_empty());
    }
}

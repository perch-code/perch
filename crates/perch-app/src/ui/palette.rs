//! The shared search palette for Open and Go to File.

use std::cell::Cell;
use std::hash::Hash;
use std::ops::Range;
use std::rc::Rc;

use floem::event::{Event, RouteKind};
use floem::kurbo::Rect;
use floem::peniko::Brush;
use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::views::editor::SelectionColor;
use floem::views::{
    dyn_container, virtual_stack, Container, Decorators, Empty, Label, PlaceholderTextClass,
    ScrollExt, Stack, TextInput, VirtualVector,
};

use crate::icons::SidebarIcon;
use crate::state::AppState;
use crate::theme;
use crate::ui::menu;
use crate::ui::widgets::{clickable, sidebar_glyph};

const GUTTER: f64 = 12.0;
const PADDING: f64 = 6.0;
const INSET: f64 = 12.0;
const HEADER_HEIGHT: f64 = 48.0;
pub(crate) const ROW_HEIGHT: f64 = 32.0;
const MAX_ROWS: usize = 14;

/// Centre over the main pane, or over the window before layout.
pub(crate) fn placement(pane: (f64, f64), window: f64) -> (f64, f64) {
    let (left, right) = if pane.1 > pane.0 { pane } else { (0.0, window) };
    let width = theme::GO_TO_WIDTH.min((right - left - 2.0 * GUTTER).max(0.0));
    (left + (right - left - width) / 2.0, width)
}

/// Build the input and start the search only while the palette is up.
/// A press inside keeps the keyboard in the input. One outside dismisses
/// the palette without reaching the window below.
pub(crate) fn overlay<V: IntoView + 'static>(
    app: AppState,
    open: RwSignal<bool>,
    panel_name: &'static str,
    dismiss: impl Fn() + Copy + 'static,
    build: impl Fn() -> (TextInput, V) + 'static,
) -> impl IntoView {
    let shown = Memo::new(move |_| open.get());
    dyn_container(
        move || shown.get(),
        move |open| {
            if !open {
                return Empty::new().into_any();
            }
            let (input, results) = build();
            let id = input.view_id();
            let header = Stack::horizontal((
                sidebar_glyph(SidebarIcon::Search, theme::fg_muted)
                    .style(|s| s.size(18.0, 18.0).flex_shrink(0.0_f32)),
                input,
                Label::new("Esc")
                    .debug_name("palette-dismiss")
                    .on_event_stop(el::Click, move |_, _| dismiss())
                    .style(|s| {
                        clickable(s)
                            .font_size(theme::TEXT_BADGE)
                            .color(theme::fg_muted())
                            .padding_horiz(6.0)
                            .padding_vert(2.0)
                            .border(1.0)
                            .border_color(theme::border())
                            .border_radius(5.0)
                            .flex_shrink(0.0_f32)
                            .hover(|s| s.background(theme::menu_hover()).color(theme::fg()))
                    }),
            ))
            .style(|s| {
                s.width_full()
                    .height(HEADER_HEIGHT)
                    .items_center()
                    .padding_horiz(PADDING + INSET)
                    .gap(10.0)
            });
            let panel = Stack::vertical((header, results))
                .on_event_stop(el::PointerDown, move |_, _| id.request_focus())
                .debug_name(panel_name)
                .style(move |s| {
                    let (left, width) = placement(app.main_pane.get(), app.window_width.get());
                    menu::panel_surface(s)
                        .absolute()
                        .inset_top(theme::GO_TO_TOP)
                        .inset_left(left)
                        .width(width)
                });
            Container::new(panel)
                .on_event_stop(el::PointerDown, move |_, _| dismiss())
                .style(|s| s.size_full().background(theme::palette_scrim()))
                .into_any()
        },
    )
    .style(move |s| {
        s.absolute()
            .inset(0.0)
            .z_index(100)
            .apply_if(!shown.get(), |s| s.hide())
    })
}

pub(crate) fn input(
    query: RwSignal<String>,
    text_box: RwSignal<Option<floem::ViewId>>,
    placeholder: &'static str,
) -> TextInput {
    let input = TextInput::new(query).placeholder(placeholder).style(|s| {
        s.flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_width(0.0)
            .height(36.0)
            .font_size(theme::TEXT_SECTION_TITLE)
            .color(theme::fg())
            .padding(0.0)
            .border(0.0)
            .focus_visible(|s| s.outline(0.0))
            .background(theme::menu_bg())
            .hover(|s| s.background(theme::menu_bg()))
            .focus(|s| s.hover(|s| s.background(theme::menu_bg())))
            .cursor_color(theme::match_fg())
            .set(SelectionColor, Brush::Solid(theme::selection_bg()))
            .class(PlaceholderTextClass, |s| s.color(theme::fg_muted()))
    });
    let id = input.view_id();
    text_box.set(Some(id));
    let taken = Cell::new(false);
    input
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if !taken.replace(true) {
                id.request_focus();
                if !query.with_untracked(String::is_empty) {
                    end_of_query(id);
                }
            }
        })
        .on_cleanup(move || {
            if text_box.get_untracked() == Some(id) {
                text_box.set(None);
            }
        })
}

/// TextInput starts with its caret at zero, even with a symbol prefix.
pub(crate) fn end_of_query(id: floem::ViewId) {
    id.route_event(
        Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Named(NamedKey::End),
            code: Code::End,
            location: Default::default(),
            modifiers: Modifiers::empty(),
            repeat: false,
            is_composing: false,
        }),
        RouteKind::target(id.get_element_id()),
    );
}

/// Headings occupy a slot in the virtual list but never a pick index.
/// The index also makes repeated sections distinct as the results change.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Row<P> {
    Heading(usize, &'static str),
    Pick(usize, P),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Rows<P> {
    rows: Rc<Vec<Row<P>>>,
    slots: Rc<Vec<usize>>,
}

impl<P: Clone> Rows<P> {
    pub(crate) fn new(picks: &[P], section: impl Fn(&P) -> Option<&'static str>) -> Self {
        let mut rows = Vec::with_capacity(picks.len());
        let mut slots = Vec::with_capacity(picks.len());
        let mut last = None;
        for (index, pick) in picks.iter().enumerate() {
            let label = section(pick);
            if let Some(title) = label.filter(|_| label != last) {
                rows.push(Row::Heading(index, title));
            }
            last = label;
            slots.push(rows.len());
            rows.push(Row::Pick(index, pick.clone()));
        }
        Self {
            rows: Rc::new(rows),
            slots: Rc::new(slots),
        }
    }
}

impl<P: Clone> VirtualVector<Row<P>> for Rows<P> {
    fn total_len(&self) -> usize {
        self.rows.len()
    }

    fn slice(&self, range: Range<usize>) -> impl Iterator<Item = Row<P>> {
        self.rows[range].iter().cloned()
    }
}

/// Page keys move by the visible height, skipping any section headings.
#[derive(Clone, Default)]
pub(crate) struct Page {
    slots: Rc<Vec<usize>>,
    visible: usize,
}

impl Page {
    pub(crate) fn step(&self, selected: RwSignal<usize>, down: bool) {
        let Some(&at) = self.slots.get(selected.get_untracked()) else {
            return;
        };
        let next = if down {
            self.slots
                .partition_point(|&slot| slot < at + self.visible)
                .min(self.slots.len() - 1)
        } else {
            self.slots
                .partition_point(|&slot| slot <= at.saturating_sub(self.visible))
                .saturating_sub(1)
        };
        selected.set(next);
    }
}

/// A single status line, in place of results or alongside them while
/// remote search is running.
#[derive(PartialEq, Eq)]
pub(crate) enum Note {
    Info(String),
    Error(String),
}

pub(crate) fn list<P: Clone + Eq + Hash + 'static>(
    app: AppState,
    selected: RwSignal<usize>,
    page: RwSignal<Page>,
    results: impl Fn() -> Rows<P> + 'static,
    note: impl Fn() -> Option<Note> + 'static,
    row_view: impl Fn(usize, P) -> floem::AnyView + 'static,
) -> impl IntoView {
    let rows = Memo::new(move |_| results());
    let note = Memo::new(move |_| note());
    let has_note = move || note.with(Option::is_some);
    let visible = Memo::new(move |_| {
        let height = app.window_height.get();
        if height <= 0.0 {
            return MAX_ROWS;
        }
        // Two panel borders and the divider below the input take one pixel each.
        let fixed = theme::GO_TO_TOP + HEADER_HEIGHT + 2.0 * PADDING + 3.0 + GUTTER;
        let count = ((height - fixed) / ROW_HEIGHT) as usize;
        count
            .saturating_sub(usize::from(has_note()))
            .clamp(1, MAX_ROWS)
    });
    Effect::new(move |_| {
        page.set(Page {
            slots: rows.with(|r| r.slots.clone()),
            visible: visible.get(),
        });
    });
    let empty = move || rows.with(|r| r.rows.is_empty());
    let picks = virtual_stack(
        move || rows.get(),
        |row| row.clone(),
        move |row| match row {
            Row::Heading(_, title) => heading(title).into_any(),
            Row::Pick(index, pick) => row_view(index, pick),
        },
    )
    .item_size_fixed(|| ROW_HEIGHT)
    .style(|s| s.flex_col().width_full())
    .scroll()
    .debug_name("palette-results")
    .ensure_visible(move || {
        let index = selected.get();
        let visible = visible.get();
        rows.with(|r| {
            let Some(&slot) = r.slots.get(index) else {
                return Rect::ZERO;
            };
            let heading = visible > 1 && slot > 0 && matches!(r.rows[slot - 1], Row::Heading(..));
            let top = (slot - usize::from(heading)) as f64 * ROW_HEIGHT;
            Rect::new(0.0, top, 1.0, (slot + 1) as f64 * ROW_HEIGHT)
        })
    })
    .style(move |s| {
        // Floem reserves the scrollbar lane even when the list is short.
        s.max_height(visible.get() as f64 * ROW_HEIGHT)
            .overflow_x(floem::taffy::Overflow::Hidden)
            .scrollbar_width(PADDING)
            .margin_right(-PADDING)
            .apply_if(empty(), |s| s.hide())
    });
    let message = Label::derived(move || {
        note.with(|n| match n {
            Some(Note::Info(text) | Note::Error(text)) => text.clone(),
            None => String::new(),
        })
    })
    .debug_name("palette-note")
    .style(move |s| {
        let error = note.with(|n| matches!(n, Some(Note::Error(_))));
        s.height(ROW_HEIGHT)
            .items_center()
            .padding_horiz(INSET)
            .font_size(theme::TEXT_META)
            .color(if error {
                theme::closed()
            } else {
                theme::fg_muted()
            })
            .selectable(false)
            .text_ellipsis()
            .apply_if(!has_note(), |s| s.hide())
    });
    Stack::vertical((picks, message)).style(move |s| {
        s.width_full()
            .border_top(1.0)
            .border_color(theme::menu_separator())
            .padding(PADDING)
            .apply_if(empty() && !has_note(), |s| s.hide())
    })
}

fn heading(title: &'static str) -> impl IntoView {
    Stack::horizontal((
        Label::new(title).style(|s| {
            s.font_size(theme::TEXT_SECTION)
                .font_weight(theme::weight_strong())
                .color(theme::fg_muted())
        }),
        Empty::new().style(|s| {
            s.flex_grow(1.0_f32)
                .height(1.0)
                .background(theme::menu_separator())
        }),
    ))
    .debug_name("palette-heading")
    .style(|s| {
        s.width_full()
            .height(ROW_HEIGHT)
            .items_center()
            .padding_horiz(INSET)
            .gap(10.0)
            .selectable(false)
            .flex_shrink(0.0_f32)
    })
}

pub(crate) fn row(
    content: impl IntoView,
    selected: RwSignal<usize>,
    index: usize,
    accept: impl Fn(super::OpenIn) + 'static,
) -> impl IntoView {
    Container::new(content)
        .on_event_stop(el::Click, move |cx, _| accept(super::OpenIn::for_click(cx)))
        .style(move |s| {
            let s = clickable(s)
                .width_full()
                .height(ROW_HEIGHT)
                .padding_horiz(INSET)
                .items_center()
                .border_radius(8.0)
                .flex_shrink(0.0_f32);
            if selected.get() == index {
                s.background(theme::palette_selection())
            } else {
                s.hover(|s| s.background(theme::menu_pointed()))
            }
        })
}

/// Every result puts its icon, name, and secondary text in the same places.
/// The caller chooses which text gives up space first in a narrow window.
pub(crate) fn columns(icon: impl IntoView, name: impl IntoView, detail: impl IntoView) -> Stack {
    Stack::horizontal((
        icon.style(|s| s.size(16.0, 16.0).flex_shrink(0.0_f32).margin_right(10.0)),
        name.style(|s| s.min_width(0.0)),
        Empty::new().style(|s| s.flex_grow(1.0_f32)),
        detail.style(|s| s.min_width(0.0).margin_left(12.0)),
    ))
    .style(|s| s.items_center().width_full().min_width(0.0))
}

/// `text` cut at the edges of `matches`, each run with whether it
/// matched.
fn cut(text: &str, matches: &[Range<usize>]) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for (i, c) in text.chars().enumerate() {
        let hit = matches.iter().any(|r| r.contains(&i));
        match out.last_mut() {
            Some((run, was)) if *was == hit => run.push(c),
            _ => out.push((c.to_string(), hit)),
        }
    }
    out
}

/// Text with the characters a query matched in the match colour and
/// heavier, as a row of labels, one to a run: floem's rich text wraps and
/// has no ellipsis, and a long directory wants one. The last run takes
/// it.
pub(crate) fn highlighted(
    text: &str,
    matches: &[Range<usize>],
    size: f32,
    color: impl theme::Ink,
) -> Stack {
    let runs = cut(text, matches);
    let last = runs.len().saturating_sub(1);
    Stack::horizontal_from_iter(runs.into_iter().enumerate().map(move |(i, (run, hit))| {
        Label::new(run).style(move |s| {
            let s = s
                .font_size(size)
                .color(if hit { theme::match_fg() } else { color() })
                .apply_if(hit, |s| s.font_weight(theme::weight_strong()));
            if i == last {
                s.min_width(0.0).text_ellipsis()
            } else {
                s.flex_shrink(0.0_f32)
            }
        })
    }))
    .style(|s| s.items_center().min_width(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_take_space_but_are_never_picks() {
        // A direct open can precede or follow the search results.
        let picks = [
            None,
            Some("Recent"),
            Some("Recent"),
            Some("Inbox"),
            Some("Recent"),
            None,
        ];
        let rows = Rows::new(&picks, |&section| section);
        assert_eq!(rows.slots.as_slice(), [0, 2, 3, 5, 7, 8]);
        for (index, &slot) in rows.slots.iter().enumerate() {
            assert!(matches!(rows.rows[slot], Row::Pick(i, _) if i == index));
        }
        let page = Page {
            slots: rows.slots,
            visible: 4,
        };
        let selected = RwSignal::new(0);
        page.step(selected, true);
        assert_eq!(selected.get(), 3, "skip the Inbox heading going down");
        page.step(selected, true);
        assert_eq!(selected.get(), 5, "stop at the last result");
        page.step(selected, false);
        assert_eq!(selected.get(), 2, "skip the Inbox heading going up");
        page.step(selected, false);
        assert_eq!(selected.get(), 0);
    }

    #[test]
    fn a_run_is_cut_where_the_matches_start_and_end() {
        assert_eq!(
            cut("favicon.ico", &[0..1, 8..9]),
            [
                ("f".to_string(), true),
                ("avicon.".to_string(), false),
                ("i".to_string(), true),
                ("co".to_string(), false),
            ]
        );
        assert_eq!(cut("abc", &[]), [("abc".to_string(), false)]);
        assert!(cut("", &[]).is_empty());
    }

    #[test]
    fn the_palette_is_centred_over_the_pane_and_fits_a_narrow_one() {
        assert_eq!(placement((442.0, 1400.0), 1400.0), (581.0, 680.0));
        assert_eq!(
            placement((0.0, 500.0), 500.0),
            (GUTTER, 500.0 - 2.0 * GUTTER)
        );
        // Before the pane is laid out, over the window.
        assert_eq!(placement((0.0, 0.0), 1000.0), (160.0, 680.0));
    }
}

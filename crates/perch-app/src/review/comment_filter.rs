//! One selection for the open item's review comments. Conversation and
//! Code count the same threads, even with a single file open. An expanded
//! agent review counts just the findings in that review.

use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalUpdate, SignalWith};
use floem::views::{Decorators, Label, Stack};

use super::cards::tip_with;
use super::model::{CommentFilter, ReviewState};
use crate::icons::SidebarIcon;
use crate::theme;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::widgets::{clickable, on_press, sidebar_glyph};

impl CommentFilter {
    const CHOICES: [Self; 3] = [Self::All, Self::NonTest, Self::Tests];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::NonTest => "Non-test",
            Self::Tests => "Tests",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Counts {
    total: usize,
    tests: usize,
}

impl Counts {
    pub(crate) fn new(tests: impl Iterator<Item = bool>) -> Self {
        let mut counts = Self::default();
        for test in tests {
            counts.total += 1;
            counts.tests += usize::from(test);
        }
        counts
    }

    fn count(self, filter: CommentFilter) -> usize {
        match filter {
            CommentFilter::All => self.total,
            CommentFilter::NonTest => self.total - self.tests,
            CommentFilter::Tests => self.tests,
        }
    }

    fn show(self, state: ReviewState) -> bool {
        // Keep a way back to All if this review has no matching findings.
        self.tests > 0 || state.comment_filter.get() != CommentFilter::All
    }
}

fn item_counts(state: ReviewState) -> Memo<Counts> {
    Memo::new(move |_| {
        state.test_threads.with(|tests| {
            if tests.is_empty() {
                return Counts::default();
            }
            state.comment_threads.with(|threads| {
                Counts::new(
                    threads
                        .iter()
                        .filter(|t| t.anchor.is_some() && state.in_conversation(t))
                        .map(|t| tests.contains(&t.id)),
                )
            })
        })
    })
}

fn segment(state: ReviewState, counts: Memo<Counts>, filter: CommentFilter) -> impl IntoView {
    let selected = move || state.comment_filter.get() == filter;
    let label =
        Label::derived(move || format!("{}  {}", filter.label(), counts.get().count(filter)))
            .style(move |s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(if selected() {
                        theme::weight_emphasis()
                    } else {
                        theme::weight_body()
                    })
                    .color(if selected() {
                        theme::fg()
                    } else {
                        theme::fg_muted()
                    })
                    .selectable(false)
                    .pointer_events_none()
            });
    on_press(floem::views::Container::new(label), move || {
        state.comment_filter.set(filter)
    })
    .debug_name(format!("comment-filter:{}", filter.label()))
    .style(move |s| {
        let s = s
            .height(28.0)
            .padding_horiz(10.0)
            .items_center()
            .border_radius(theme::RADIUS)
            .border(1.0);
        if selected() {
            s.background(theme::canvas()).border_color(theme::border())
        } else {
            s.border_color(floem::peniko::Color::TRANSPARENT)
                .hover(|s| s.background(theme::canvas_hover()))
        }
    })
}

pub(crate) fn bar(
    state: ReviewState,
    caption: &'static str,
    counts: Memo<Counts>,
) -> impl IntoView {
    Stack::horizontal((
        sidebar_glyph(SidebarIcon::Comment, theme::fg_muted),
        Label::new(caption).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .selectable(false)
                .min_width(0.0)
                .flex_grow(1.0_f32)
                .text_ellipsis()
        }),
        Stack::horizontal_from_iter(CommentFilter::CHOICES.map(|f| segment(state, counts, f)))
            .style(|s| {
                s.items_center()
                    .gap(2.0)
                    .padding(3.0)
                    .border_radius(9.0)
                    .background(theme::canvas_subtle())
                    .flex_shrink(0.0_f32)
            }),
    ))
    .debug_name("comment-filter-bar")
    .style(move |s| {
        s.items_center()
            .gap(6.0)
            .width_full()
            .flex_shrink(0.0_f32)
            .apply_if(!counts.get().show(state), |s| s.hide())
    })
}

pub(super) fn conversation(state: ReviewState) -> impl IntoView {
    bar(state, "Review comments", item_counts(state)).style(|s| s.margin_bottom(theme::CARD_GAP))
}

fn menu(state: ReviewState, counts: Counts) -> Menu {
    let selected = state.comment_filter.get_untracked();
    let mut menu = Menu::new();
    for filter in CommentFilter::CHOICES {
        menu = menu.item(filter.label(), |item| {
            item.checked(selected == filter)
                .detail(counts.count(filter).to_string())
                .action(move || state.comment_filter.set(filter))
        });
    }
    menu
}

/// The compact version beside the change navigator in Code's tab strip.
pub(super) fn code(state: ReviewState) -> impl IntoView {
    let counts = item_counts(state);
    let active = move || state.comment_filter.get() != CommentFilter::All;
    let ink = move || {
        if active() {
            theme::accent()
        } else {
            theme::fg_muted()
        }
    };
    let button = Stack::horizontal((
        sidebar_glyph(SidebarIcon::Comment, ink).style(|s| s.pointer_events_none()),
        Label::derived(move || {
            let filter = state.comment_filter.get();
            let counts = counts.get();
            if filter == CommentFilter::All {
                format!("All comments · {}", counts.total)
            } else {
                format!(
                    "{} · {} of {}",
                    filter.label(),
                    counts.count(filter),
                    counts.total
                )
            }
        })
        .style(move |s| {
            s.font_size(theme::TEXT_BADGE)
                .color(ink())
                .pointer_events_none()
        }),
        sidebar_glyph(SidebarIcon::ChevronDown, ink)
            .style(|s| s.size(10.0, 10.0).pointer_events_none()),
    ))
    .dropdown(move || menu(state, counts.get_untracked()))
    .debug_name("comment-filter-menu")
    .style(move |s| {
        clickable(s)
            .keyboard_navigable()
            .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
            .items_center()
            .gap(5.0)
            .height(26.0)
            .padding_horiz(7.0)
            .border_radius(theme::RADIUS)
            .apply_if(active(), |s| s.background(theme::accent_subtle()))
            .hover(|s| s.background(theme::canvas_hover()))
    });
    tip_with(button, || "Filter review comments across all files".into()).style(move |s| {
        s.items_center()
            .height_full()
            .flex_shrink(0.0_f32)
            .border_bottom(theme::DIVIDER_WIDTH)
            .border_color(theme::border())
            .apply_if(!counts.get().show(state), |s| s.hide())
    })
}

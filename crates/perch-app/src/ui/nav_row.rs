//! The shape every row in the drawer has, as Codex draws its rows.
//!
//! A glyph at the left, then two lines. The first is the title, with a
//! compact age at its right end ("1d", "2w"), which the row's controls
//! stand in for while the pointer is over it. The second is the byline:
//! a small stack of faces, the repository, then the number when the row
//! has one, each cut short with an ellipsis as the drawer narrows, then a
//! pull request's status glyphs, and at its right end the churn: "+658 -0" on a pull
//! request or a branch.
//!
//! Item rows and notification rows share these pieces so the three
//! scopes read as one list.

use std::collections::HashSet;

use floem::event::EventPropagation;
use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalUpdate};
use floem::style::{CursorStyle, Style};
use floem::text::TextOverflowChanged;
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};
use jiff::Timestamp;
use perch_core::{CheckStatus, ItemKind, RepoKey, ReviewDecision, SubjectKey, SubjectState};

use crate::icons::{self, SidebarIcon};
use crate::review::cards::tip;
use crate::state::AppState;
use crate::theme;
use crate::timefmt;
use crate::ui::menu::{Menu, MenuExt};
use crate::ui::widgets::{clickable, sidebar_glyph};

/// The first line is as tall as a control, so the controls that stand in
/// for the age on hover do not move the byline under them.
pub const TITLE_LINE_HEIGHT: f64 = 26.0;
/// A face in the byline's stack.
pub const AVATAR: f64 = 16.0;
/// How far each face behind starts from the one in front of it.
pub const FACE_STEP: f64 = 10.0;
/// The ring in the row's own colour that cuts a face out of the one
/// behind it, as GitHub's stacks do.
const FACE_RING: f64 = 1.5;

floem::style_class!(
    /// The ring around a face in a byline's stack. The row paints it in
    /// its own wash, so the ring follows the row's hover and selection.
    pub FaceRing
);

/// The row itself: the button the whole row is, at the drawer's inset.
///
/// A selected row is washed and stays washed under the pointer, a little
/// darker; any other row lights only under the pointer.
pub fn row_style(s: Style, selected: bool) -> Style {
    let base = clickable(s)
        .class(FaceRing, |s| s.background(theme::nav_canvas()))
        .width_full()
        .height(theme::ROW_HEIGHT)
        .items_center()
        .padding_left(12.0)
        .padding_right(13.0)
        .border_radius(theme::NAV_ROW_RADIUS);
    if selected {
        base.background(theme::nav_selected())
            .class(FaceRing, |s| s.background(theme::nav_selected()))
            .hover(|s| {
                s.background(theme::nav_selected_pressed())
                    .class(FaceRing, |s| s.background(theme::nav_selected_pressed()))
            })
    } else {
        base.hover(|s| {
            s.background(theme::nav_hover())
                .class(FaceRing, |s| s.background(theme::nav_hover()))
        })
    }
}

/// The gutter either side of a row, between it and the drawer's edges.
pub fn row_gutter(s: Style) -> Style {
    s.width_full().padding_horiz(theme::NAV_GUTTER)
}

/// The list the rows sit in: the padding above the first and below the
/// last, and the hairline between them.
pub fn list_style(s: Style) -> Style {
    s.flex_col()
        .width_full()
        .gap(1.0)
        .padding_top(18.0)
        .padding_bottom(16.0)
}

/// Shared by a list's rows. Streaming a response updates the run often,
/// but only a change in which items are active needs to reach the rows.
#[derive(Clone, Copy)]
pub struct AgentActivity {
    items: Memo<HashSet<String>>,
    subjects: Memo<HashSet<SubjectKey>>,
}

impl AgentActivity {
    pub fn new(state: AppState) -> Self {
        let items = Memo::new(move |_| state.active_agent_items());
        // Inbox notifications and Browse results know the subject, not
        // which of its checkouts an agent is working on.
        let subjects = Memo::new(move |_| {
            items.with(|active| {
                if active.is_empty() {
                    return HashSet::new();
                }
                state.items.with(|all| {
                    all.iter()
                        .filter(|item| active.contains(&item.id))
                        .filter_map(|item| item.subject.as_ref())
                        .map(crate::state::subject_key)
                        .collect()
                })
            })
        });
        Self { items, subjects }
    }

    pub fn item(self, id: &str) -> Memo<bool> {
        let id = id.to_owned();
        Memo::new(move |_| self.items.with(|active| active.contains(&id)))
    }

    pub fn subject(self, repo: &RepoKey, subject: Option<(ItemKind, u64)>) -> Memo<bool> {
        let key = subject.map(|(kind, number)| SubjectKey::new(repo.clone(), kind, number));
        Memo::new(move |_| {
            key.as_ref()
                .is_some_and(|key| self.subjects.with(|active| active.contains(key)))
        })
    }
}

/// Draw the shine over the row's hover or selection colour, behind its
/// contents. Only the controls and tooltips opt back into pointer events.
pub fn row_body(
    active: Memo<bool>,
    glyph: impl IntoView + 'static,
    lines: impl IntoView + 'static,
) -> Stack {
    let shine = crate::review::run_view::working_shine().style(move |s| {
        s.absolute()
            .inset(0.0)
            .pointer_events_none()
            .apply_if(!active.get(), |s| s.hide())
    });
    let content = Stack::horizontal((glyph, lines)).style(|s| {
        s.items_center()
            .width_full()
            .min_width(0.0)
            .pointer_events_none()
    });
    Stack::horizontal((shine, content))
}

/// The box the glyph is centred in, with its gap to the lines.
pub fn glyph_box(glyph: impl IntoView + 'static) -> impl IntoView {
    Container::new(glyph).style(|s| {
        s.size(20.0, 20.0)
            .items_center()
            .justify_center()
            .margin_right(10.0)
            .flex_shrink(0.0_f32)
    })
}

/// The PR, issue or branch stays centred in its usual place, with the
/// two stars of the Agents mark twinkling at its corners while it works.
pub fn item_glyph(state: Option<SubjectState>, muted: bool, active: Memo<bool>) -> impl IntoView {
    let color = move || {
        if muted {
            theme::nav_subtle()
        } else {
            state.map_or_else(theme::nav_muted, icons::state_color)
        }
    };
    let svg = move || match state {
        Some(state) => icons::state_icon(state),
        None => icons::sidebar_icon(SidebarIcon::Branch, color()),
    };
    let glyph = dyn_container(
        move || active.get(),
        move |active| {
            if !active {
                return super::widgets::icon_in(svg, color).into_any();
            }
            tip(
                crate::review::run_view::working_glyph(svg(), color),
                "AI work in progress".to_string(),
            )
            .style(|s| s.padding(4.0).pointer_events_auto())
            .into_any()
        },
    );
    glyph_box(glyph.style(|s| s.flex_shrink(0.0_f32))).debug_name("item glyph")
}

/// The two lines beside the glyph. The title takes the width the trailing
/// views leave it; the byline takes the whole width.
pub fn lines(
    title: impl IntoView + 'static,
    trailing: impl IntoView + 'static,
    byline: impl IntoView + 'static,
) -> impl IntoView {
    Stack::vertical((
        Stack::horizontal((
            Container::new(title).style(|s| s.flex_grow(1.0_f32).min_width(0.0).items_center()),
            trailing,
        ))
        .style(|s| {
            s.items_center()
                .width_full()
                .min_width(0.0)
                .height(TITLE_LINE_HEIGHT)
        }),
        byline,
    ))
    .style(|s| {
        s.flex_col()
            .flex_grow(1.0_f32)
            .min_width(0.0)
            .justify_center()
    })
}

/// The title, in one style, so a renamed branch and an unread
/// notification differ only where they mean to.
///
/// An unread row's title is Medium in the full foreground. A read one
/// steps back on both counts, to Regular in `NAV_READ`, because the
/// weight alone is a tenth of a pixel of stem at this size and the two
/// read as the same title. `unread` is read with the style, so a row
/// whose notification is read while it is on screen steps back without
/// being rebuilt.
pub fn title_label(
    text: String,
    muted: bool,
    unread: impl Fn() -> bool + 'static,
) -> impl IntoView {
    let cut_short = RwSignal::new(false);
    let label = Label::new(text.clone())
        .on_event(
            TextOverflowChanged::listener(),
            move |_, change: &TextOverflowChanged| {
                cut_short.set(change.is_overflowing);
                EventPropagation::Continue
            },
        )
        .style(move |s| {
            let unread = unread();
            s.font_size(theme::TEXT_TITLE)
                .font_weight(if unread {
                    theme::weight_emphasis()
                } else {
                    theme::weight_read()
                })
                .color(if muted {
                    theme::nav_subtle()
                } else if unread {
                    theme::nav_fg()
                } else {
                    theme::nav_read()
                })
                .text_ellipsis()
                .min_width(0.0)
                .max_width_full()
        });
    tip(label, text).style(move |s| {
        s.min_width(0.0)
            .max_width_full()
            .pointer_events_none()
            .apply_if(cut_short.get(), |s| s.pointer_events_auto())
    })
}

/// Someone in a byline's stack: where their picture comes from and the name
/// whose initial stands in until it arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Face {
    pub url: String,
    pub seed: String,
}

impl Face {
    pub fn new(url: impl Into<String>, seed: impl Into<String>) -> Self {
        Face {
            url: url.into(),
            seed: seed.into(),
        }
    }
}

/// The faces of who acted last, most recent first, as a look found them:
/// the stack GitHub's inbox draws.
pub fn participant_faces(participants: &[perch_core::Participant]) -> Vec<Face> {
    participants
        .iter()
        .map(|p| Face::new(p.avatar_url.clone(), p.login.clone()))
        .collect()
}

/// The faces, most recent first, overlapped as GitHub's inbox overlaps
/// them: the most recent at the right and in front, the rest leftward and
/// behind. Each wears a ring in the row's colour that stands out of the
/// layout, so the stack's box is the faces alone. Rebuilt only when the
/// faces change, as a look lands or the viewer arrives.
fn face_stack(
    state: AppState,
    repo: String,
    faces: impl Fn() -> Vec<Face> + 'static,
) -> impl IntoView {
    let faces = Memo::new(move |_| faces());
    dyn_container(
        move || faces.get(),
        move |faces| {
            let repo = repo.clone();
            Stack::horizontal_from_iter(faces.into_iter().rev().enumerate().map(
                move |(i, face)| {
                    let url = face.url;
                    let face_memo = super::widgets::avatar_memo(
                        state,
                        move || url.clone(),
                        AVATAR,
                        Some(repo.clone()),
                    );
                    Container::new(super::widgets::avatar_from_memo(
                        face_memo, AVATAR, face.seed,
                    ))
                    .debug_name(format!("row face:{i}"))
                    .class(FaceRing)
                    .style(move |s| {
                        let radius = face_memo.with(|(radius, _)| *radius) + FACE_RING;
                        s.padding(FACE_RING)
                            .margin(-FACE_RING)
                            .border_radius(radius)
                            .apply_if(i > 0, |s| s.margin_left(FACE_STEP - AVATAR - FACE_RING))
                    })
                },
            ))
            .into_any()
        },
    )
}

/// The second line: the faces, the repository, the reference, and the
/// figures at the right end.
///
/// The repository and the reference each give way with an ellipsis as
/// the drawer narrows; the figures never do. `after` sits between the
/// reference and the figures: the `chips` on a pull request. The figures
/// are the `churn`, on a pull request or a branch, and nothing on an
/// issue or a row that is neither.
pub fn byline(
    state: AppState,
    faces: impl Fn() -> Vec<Face> + 'static,
    place: String,
    subject_repo: Option<&str>,
    reference: String,
    after: impl IntoView + 'static,
    figures: impl IntoView + 'static,
) -> impl IntoView {
    let muted_text = |s: Style| {
        s.font_size(theme::TEXT_BADGE)
            .color(theme::nav_muted())
            .text_ellipsis()
            .min_width(0.0)
            .flex_shrink(1.0_f32)
    };
    Stack::horizontal((
        Container::new(face_stack(
            state,
            subject_repo.unwrap_or(&place).to_owned(),
            faces,
        ))
        .debug_name("row avatar")
        .style(|s| s.margin_right(6.0).flex_shrink(0.0_f32)),
        Label::derived(move || place.clone()).style(muted_text),
        if reference.is_empty() {
            Empty::new().into_any()
        } else {
            Label::derived(move || reference.clone())
                .style(move |s| muted_text(s).margin_left(10.0))
                .into_any()
        },
        after,
        Empty::new().style(|s| s.flex_grow(1.0_f32).min_width(8.0)),
        Container::new(figures)
            .debug_name("row figures")
            .style(|s| s.items_center().flex_shrink(0.0_f32)),
    ))
    .debug_name("row byline")
    .style(|s| s.items_center().width_full().min_width(0.0).margin_top(3.0))
}

/// A few words after the chips, in the byline's size: how a worktree
/// stands against its pull request, or what an agent last did there.
/// Nothing when there's nothing to say.
pub fn note(text: Option<String>, color: impl theme::Ink) -> impl IntoView {
    match text {
        Some(text) => Label::derived(move || text.clone())
            .debug_name("row note")
            .style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .color(color())
                    .margin_left(8.0)
                    .text_ellipsis()
                    .min_width(0.0)
                    .flex_shrink(1.0_f32)
            })
            .into_any(),
        None => Empty::new().into_any(),
    }
}

/// "1d", at the title's right end, following the app's clock.
pub fn age(state: AppState, at: Timestamp) -> impl IntoView {
    // A memo, so the label is set again only when its text changes, not
    // on every tick of the clock.
    let text = Memo::new(move |_| timefmt::short(at, state.now.get()));
    Label::derived(move || text.get())
        .debug_name("row age")
        .style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::nav_muted())
                .flex_shrink(0.0_f32)
                .margin_left(8.0)
        })
}

/// A small glyph beside the age: the pin, the bookmark.
pub fn mark(glyph: SidebarIcon, color: impl theme::Ink) -> impl IntoView {
    sidebar_glyph(glyph, color).style(|s| s.size(11.0, 11.0).flex_shrink(0.0_f32).margin_left(6.0))
}

/// The filled pin beside a pinned row's age: larger and darker than the
/// other marks, since it is what sets the row apart from the rest.
pub fn pin_mark(pinned: bool) -> impl IntoView {
    if !pinned {
        return Empty::new().into_any();
    }
    sidebar_glyph(SidebarIcon::Pinned, theme::nav_muted)
        .debug_name("pin mark")
        .style(|s| s.size(15.0, 15.0).flex_shrink(0.0_f32).margin_left(5.0))
        .into_any()
}

pub fn pin_menu_item(menu: Menu, pinned: bool, set: impl Fn(bool) + 'static) -> Menu {
    menu.item(if pinned { "Unpin" } else { "Pin" }, move |entry| {
        entry
            .icon(SidebarIcon::Pin)
            .accelerator_for(crate::keymap::Action::Pin)
            .action(move || set(!pinned))
    })
}

/// The rule under the pinned rows, inset to the rows' text, shown only
/// when there are rows on both sides of it.
pub fn pin_divider(shown: impl Fn() -> bool + 'static) -> impl IntoView {
    Container::new(Empty::new().style(|s| {
        s.height(1.0)
            .width_full()
            .background(theme::nav_control_border())
    }))
    .style(move |s| {
        s.width_full()
            .padding_horiz(theme::NAV_GUTTER + 12.0)
            .padding_vert(10.0)
            .apply_if(!shown(), |s| s.hide())
    })
    .debug_name("pin divider")
}

/// The unread reminder, before the age, in GitHub's blue. Out of the
/// layout, not just invisible, while `unread` says there is none, and
/// read with the style as the title's weight is.
pub fn unread_dot(unread: impl Fn() -> bool + 'static) -> impl IntoView {
    Empty::new().debug_name("unread dot").style(move |s| {
        s.size(7.0, 7.0)
            .border_radius(4.0)
            .background(theme::unread())
            .flex_shrink(0.0_f32)
            .margin_left(6.0)
            .apply_if(!unread(), |s| s.hide())
    })
}

/// "#2085", or nothing: the reference a byline carries is the number
/// when the row has one.
pub fn reference(
    subject: Option<(perch_core::ItemKind, u64)>,
    forge: Option<perch_core::ForgeKind>,
) -> String {
    subject
        .map(|(kind, number)| kind.reference(forge, number))
        .unwrap_or_default()
}

/// A status glyph's side in the byline.
const CHIP_GLYPH: f64 = 12.0;

/// How a pull request stands, after its reference, as the glyphs its own
/// status line draws: the checks, then an eye for the review. Green is
/// well, yellow is waiting, red blocks; the words are under the pointer.
/// Nothing on a row with neither.
pub fn chips(
    checks: Option<CheckStatus>,
    review: Option<ReviewDecision>,
    forge: Option<perch_core::ForgeKind>,
) -> impl IntoView {
    if checks.is_none() && review.is_none() {
        return Empty::new().into_any();
    }
    let checks_name = forge
        .unwrap_or_else(perch_core::ForgeKind::local)
        .checks_label()
        .to_lowercase();
    let glyph = |icon: SidebarIcon, ink: fn() -> Color, says: &str| {
        tip(
            sidebar_glyph(icon, ink)
                .debug_name(says.to_string())
                .style(|s| s.size(CHIP_GLYPH, CHIP_GLYPH).flex_shrink(0.0_f32)),
            says.to_string(),
        )
        // A row's content lets the pointer through to the row, and floem
        // passes pointer events by a view that inherits that: the tip
        // takes the pointer back, or it never hears it rest. A click on
        // a chip still reaches the row.
        .debug_name(format!("{says} tip"))
        .style(|s| s.pointer_events_auto())
        .into_any()
    };
    Stack::horizontal((
        match checks {
            Some(CheckStatus::Success) => glyph(
                SidebarIcon::Check,
                theme::open,
                &format!("{checks_name} passed"),
            ),
            Some(CheckStatus::Failure) => glyph(
                SidebarIcon::Close,
                theme::closed,
                &format!("{checks_name} failed"),
            ),
            Some(CheckStatus::Pending) => glyph(
                SidebarIcon::Refresh,
                theme::draft_yellow,
                &format!("{checks_name} running"),
            ),
            None => Empty::new().into_any(),
        },
        match review {
            Some(r) => glyph(
                SidebarIcon::Unread,
                match r {
                    ReviewDecision::Approved => theme::open,
                    ReviewDecision::ChangesRequested => theme::closed,
                    ReviewDecision::ReviewRequested => theme::draft_yellow,
                },
                r.label(),
            ),
            None => Empty::new().into_any(),
        },
    ))
    .style(|s| {
        s.items_center()
            .gap(5.0)
            .margin_left(8.0)
            .flex_shrink(0.0_f32)
    })
    .into_any()
}

/// "+1,192 -0", the way Codex writes a branch's churn: the additions in
/// green, the deletions in red. `None` draws nothing, for a row that has
/// no churn to say.
pub fn churn(churn: Option<(u32, u32)>) -> impl IntoView {
    match churn {
        Some((added, deleted)) => churn_figures(added, deleted).into_any(),
        None => Empty::new().into_any(),
    }
}

fn churn_figures(added: u32, deleted: u32) -> impl IntoView {
    let (added, deleted) = (
        format!("+{}", thousands(added)),
        format!("-{}", thousands(deleted)),
    );
    Stack::horizontal((
        Label::derived(move || added.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::nav_added())
                .flex_shrink(0.0_f32)
        }),
        Label::derived(move || deleted.clone()).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::nav_deleted())
                .flex_shrink(0.0_f32)
                .margin_left(5.0)
        }),
    ))
    .style(|s| s.items_center().flex_shrink(0.0_f32))
}

/// 1192 as "1,192".
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The `...` button: the row's menu.
pub fn more_button(menu: impl Fn() -> Menu + 'static) -> impl IntoView {
    menu_button(SidebarIcon::Ellipsis, "row more", menu)
}

/// A round button at a row's end that drops `menu` down.
pub fn menu_button(
    glyph: SidebarIcon,
    name: &'static str,
    menu: impl Fn() -> Menu + 'static,
) -> impl IntoView {
    Container::new(sidebar_glyph(glyph, theme::fg_subtle).style(|s| s.pointer_events_none()))
        .dropdown(menu)
        // The row underneath is a button too.
        .on_event_stop(el::Click, |_, _| {})
        .debug_name(name)
        .style(|s| {
            clickable(s)
                .size(26.0, 26.0)
                .items_center()
                .justify_center()
                .border_radius(13.0)
                .hover(|s| s.background(theme::badge_bg()).cursor(CursorStyle::Pointer))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_is_the_number_or_nothing() {
        assert_eq!(
            reference(Some((perch_core::ItemKind::PullRequest, 2085)), None),
            "#2085"
        );
        assert_eq!(reference(None, None), "");
    }

    #[test]
    fn a_comma_goes_every_three_digits_as_codex_writes_a_count() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(658), "658");
        assert_eq!(thousands(1192), "1,192");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }

    fn named(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(name) {
            return Some(id);
        }
        id.children()
            .into_iter()
            .find_map(|child| named(child, name))
    }

    /// A row's content lets the pointer through to the row. floem hands a
    /// pointer event to no view that inherits that, the tip's capture
    /// included, so a chip's tip has to take the pointer back or it never
    /// hears the pointer rest. Headless runs fire no timers, so the tip's
    /// opening cannot be watched; what it hears can.
    #[test]
    fn a_chip_in_a_row_hears_the_pointer() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let root = TestRoot::new();
        let row = Container::new(
            Stack::horizontal((chips(
                Some(CheckStatus::Success),
                Some(ReviewDecision::Approved),
                None,
            ),))
            .style(|s| s.pointer_events_none()),
        )
        .debug_name("row")
        .style(|s| s.size_full().padding(20.0));
        let mut harness = HeadlessHarness::new_with_size(root, row, 300.0, 100.0);
        harness.rebuild();
        harness.paint();
        for says in ["checks passed", "approved"] {
            let tip = named(harness.root_id(), &format!("{says} tip"))
                .unwrap_or_else(|| panic!("no chip says {says}"));
            assert!(!tip.pointer_events_none(), "the {says} tip is deaf");
            let chip = tip.children()[0];
            let at = chip.get_visual_rect_no_clip().center();
            let hit = harness.element_id_at(at.x, at.y).unwrap().owning_id();
            assert_eq!(hit, chip, "the pointer went past the {says} chip");
        }
    }
}

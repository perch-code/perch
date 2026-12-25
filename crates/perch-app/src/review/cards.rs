//! The entries on Conversation: the description, each comment and review
//! from GitHub, a line for each event, and each thread, the reader's own
//! and GitHub's review threads alike.
//!
//! File cards group threads around their code snippets. A private thread
//! or the file above it says Perch only. Private replies in a shared thread
//! carry the same label. Events such as pushes and merges sit between cards.
//!
//! What a GitHub entry does carry of the reader's is its reactions: the
//! pills under its text, and the face in its header that opens the
//! picker. A click toggles the pill where it is and asks GitHub after.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use floem::context::VisualChanged;
use floem::event::EventPropagation;
use floem::kurbo::{Rect, Size};
use floem::peniko::Color;
use floem::prelude::*;
use floem::reactive::{Memo, RwSignal, SignalGet, SignalTrack, SignalUpdate, SignalWith};
use floem::style::{CursorStyle, FlexWrap, LengthAuto, TextOverflow};
use floem::text::{OverflowWrap, WordBreakStrength};
use floem::ui_events::pointer::PointerButtonEvent;
use floem::views::{
    dyn_container, dyn_stack, Container, Decorators, Empty, Label, Overlay, Stack, Tooltip,
    TooltipClass, TooltipExt,
};
use perch_core::stored_severity_label as finding_severity_label;
use perch_core::{
    Anchor, CommentThread, IssueComment, PullEvent, PullEventKind, ReactionGroup, ReactionKind,
    Review, Side,
};
use perch_git::{LineStatus, Row};

use crate::backend::{Backend, DescriptionRewrite};
use crate::icons::SidebarIcon;
use crate::review::code_refs::CodeLink;
use crate::review::conversation::FileThreads;
use crate::review::model::{
    AlternateReview, AlternateReviewKind, Destination, ItemTab, LoadedFile, ReviewFindingSummary,
    ReviewGroupSummary, ReviewState, SnippetLine,
};
use crate::review::threads::{self, ThreadFace};
use crate::review::timeline::{
    count_of, event_name, event_pieces, short_sha, verdict, Card, Piece,
};
use crate::review::OpenFile;
use crate::review::{linked_text, markdown};
use crate::state::AppState;
use crate::theme;
use crate::timefmt;
use crate::ui::profile_card::{with_card, with_profile_card_for};
use crate::ui::widgets::{
    action_button_with_icon, avatar, clickable, confirmation, copy_to_clipboard, on_press,
    open_in_browser, sidebar_glyph, underlined_link, Name,
};
use crate::ui::OpenIn;

/// What a card's row in the column is keyed by. A row with the same key is
/// kept as it is, so the key changes with anything the card shows that
/// GitHub can edit; a thread's messages are read live inside its card,
/// and the key carries their count, which is last, and the first's body,
/// which a collapsed row shows. It carries the anchor too: GitHub moves a
/// comment's line as commits land above it, and the card names the line.
pub fn key(card: &Card) -> String {
    match card {
        // The time lands with the discussion, after a first paint from
        // the snapshot, and an edit can keep a body's length.
        Card::Description {
            body, at, editable, ..
        } => {
            format!("description:{:?}:{:x}:{}", at, body_hash(body), editable)
        }
        // An edit made here shows before GitHub dates it, and what the
        // reader may do with it lands after a first paint.
        Card::Comment(c) => format!(
            "comment:{}:{:?}:{:x}:{}:{}",
            c.id,
            c.updated_at,
            body_hash(&c.body),
            c.viewer_can_update,
            c.viewer_can_delete
        ),
        Card::Review { review } => {
            format!(
                "review:{}:{:?}:{:x}:{}",
                review.id,
                review.submitted_at,
                body_hash(&review.body),
                review.viewer_can_update
            )
        }
        Card::Event(e) => format!("event:{}:{}", event_name(e), e.at),
        Card::Thread(t) => format!(
            "thread:{}:{}:{}:{}",
            t.id,
            t.outdated,
            t.resolved,
            thread_key_tail(t)
        ),
    }
}

/// What a card is asked to come into view by. Unlike its key it stays
/// the same through an edit, so an ask made before GitHub's answer
/// lands still finds the card after.
pub fn card_id(card: &Card) -> crate::review::doc::CardId {
    use crate::review::doc::CardId;
    match card {
        Card::Thread(t) => CardId::Thread(t.id.clone()),
        Card::Description { .. } => CardId::Entry("description".into()),
        Card::Comment(c) => CardId::Entry(format!("comment:{}", c.id)),
        Card::Review { review } => CardId::Entry(format!("review:{}", review.id)),
        Card::Event(e) => CardId::Entry(format!("event:{}:{}", event_name(e), e.at)),
    }
}

/// The part of a thread's key that both faces share: the anchor, the
/// message count, the last message's id and the first's body.
pub(crate) fn thread_key_tail(t: &CommentThread) -> String {
    let anchor = t
        .anchor
        .as_ref()
        .map(|a| {
            format!(
                "{}:{}:{}:{}:{}",
                a.path,
                a.start_line,
                a.line,
                a.side.name(),
                a.commit_sha
            )
        })
        .unwrap_or_default();
    format!(
        "{}:{}:{}:{:x}",
        anchor,
        t.messages.len(),
        t.messages.last().map(|m| m.id.as_str()).unwrap_or_default(),
        t.messages
            .first()
            .map(|m| body_hash(&m.body))
            .unwrap_or_default()
    )
}

/// What a grouped file card in Conversation is keyed by: the file path and
/// each thread's structural identity (id, origin, outdated flag, anchor, and
/// fallback diff hunk). Message edits, replies, and streaming runs are read
/// live inside each nested thread so activity in one thread does not rebuild
/// sibling threads or interrupt an open composer in the same file card.
pub(super) fn file_threads_key(group: &FileThreads) -> String {
    use std::fmt::Write;

    let mut key = format!("file-threads:{}:{}", group.fold_key, group.total);
    for t in &group.threads {
        let anchor = t
            .anchor
            .as_ref()
            .map(|a| {
                format!(
                    "{}:{}:{}:{}",
                    a.start_line,
                    a.line,
                    a.side.name(),
                    a.commit_sha
                )
            })
            .unwrap_or_default();
        let hunk = t
            .messages
            .first()
            .filter(|m| m.from_github())
            .and_then(|m| m.diff_hunk.as_deref())
            .map(body_hash)
            .unwrap_or_default();
        let _ = write!(
            key,
            "|{}:{}:{}:{}:{:x}",
            t.id,
            t.origin.name(),
            t.outdated,
            anchor,
            hunk
        );
    }
    key
}

/// Stable fold key for a grouped file card: the file path paired with the
/// oldest thread in the run, so a newer comment arriving in the same run
/// keeps the file card's fold state while separate runs on the same file
/// fold independently.
pub(crate) fn file_group_fold_key(path: &str, threads: &[CommentThread]) -> String {
    let oldest = threads
        .iter()
        .min_by(|a, b| {
            let at = |t: &CommentThread| {
                t.messages
                    .first()
                    .map(|m| m.created_at)
                    .unwrap_or(t.created_at)
            };
            at(a).cmp(&at(b)).then_with(|| a.id.cmp(&b.id))
        })
        .map(|t| t.id.as_str())
        .unwrap_or_default();
    format!("{path}:{oldest}")
}

/// A body's hash, for a key that must follow an edit which keeps the
/// body's length.
pub(crate) fn body_hash(body: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------
// Chrome
// ---------------------------------------------------------------------

/// A box of what is on GitHub: white, framed.
pub fn github_surface(s: floem::style::Style) -> floem::style::Style {
    s.background(theme::canvas())
        .border(1.0)
        .border_color(theme::border())
        .border_radius(theme::CARD_RADIUS)
}

/// A quiet surface for a Perch panel.
pub fn perch_surface(s: floem::style::Style) -> floem::style::Style {
    s.background(theme::perch_bg())
        .border(1.0)
        .border_color(theme::border_muted())
        .border_radius(theme::CARD_RADIUS)
}

/// One GitHub entry on Conversation: its byline, then its text, if it
/// has any, in a white box.
pub fn card(header: impl IntoView + 'static, body: Option<floem::AnyView>) -> impl IntoView {
    let body = match body {
        Some(body) => Container::new(body)
            .style(|s| s.width_full().padding_top(4.0).padding_bottom(8.0))
            .into_any(),
        None => Empty::new().into_any(),
    };
    Stack::vertical((header, body)).style(|s| {
        github_surface(s.width_full().flex_col())
            .padding_horiz(theme::CARD_PADDING)
            .padding_vert(6.0)
    })
}

/// The byline row at the top of an entry.
fn byline_strip(content: impl IntoView + 'static) -> impl IntoView {
    Container::new(content).style(|s| s.items_center().width_full().height(theme::BYLINE_HEIGHT))
}

/// Who, with what glyph, did what, when. The avatar is read when it is
/// drawn, so a byline built before the discussion has landed can still
/// find its picture in it.
pub(crate) struct Byline {
    pub(crate) login: String,
    pub(crate) avatar_url: Box<dyn Fn() -> String>,
    pub(crate) avatar_size: f64,
    /// A verdict's glyph between the avatar and the login.
    pub(crate) glyph: Option<(SidebarIcon, fn() -> Color)>,
    pub(crate) verb: String,
    pub(crate) when: Option<jiff::Timestamp>,
}

/// Avatar, login, what they did and when, and whatever the caller puts at
/// the right: its actions.
pub(crate) fn byline(
    app: AppState,
    state: ReviewState,
    who: Byline,
    trailing: floem::AnyView,
) -> impl IntoView {
    let Byline {
        login,
        avatar_url,
        avatar_size,
        glyph,
        verb,
        when,
    } = who;
    let seed = login.clone();
    let faced = login.clone();
    let verb_empty = verb.is_empty();
    // A verdict's words take its glyph's colour, so Changes requested
    // reads as red as its mark does; a comment's are muted.
    let verb_color = glyph.map(|(_, color)| color);
    // `now` ticks forward on refresh; a memo only tells the label when the
    // words change.
    let ago = Memo::new(move |_| {
        when.map(|at| timefmt::relative(at, app.now.get()))
            .unwrap_or_default()
    });
    Stack::horizontal((
        with_profile_card_for(
            avatar(app, avatar_url, avatar_size, seed)
                .style(|s| s.margin_right(9.0).flex_shrink(0.0_f32)),
            app.review_repo(state),
            move || Some(faced.clone()),
        ),
        match glyph {
            Some((icon, color)) => sidebar_glyph(icon, color)
                .style(|s| s.size(14.0, 14.0).margin_right(5.0))
                .into_any(),
            None => Empty::new().into_any(),
        },
        crate::ui::widgets::name_label_for(
            Some(app),
            app.review_repo(state),
            move || Name::Login(login.clone()),
            |s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::fg())
            },
        ),
        Label::derived(move || verb.clone()).style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(verb_color.map_or_else(theme::fg_muted, |color| color()))
                .margin_left(6.0)
                .flex_shrink(0.0_f32)
                .apply_if(verb_empty, |s| s.hide())
        }),
        Label::derived(move || ago.get()).style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .margin_left(if verb_empty { 6.0 } else { 4.0 })
                .text_ellipsis()
                .min_width(0.0)
                .apply_if(when.is_none(), |s| s.hide())
        }),
        Empty::new().style(|s| s.flex_grow(1.0_f32)),
        trailing,
    ))
    .style(|s| s.items_center().width_full().min_width(0.0))
}

/// What an entry's `⋯` menu holds besides what [`actions`] draws beside
/// it: Quote reply, its link, and Edit and Delete where the entry offers
/// them; on an agent's answer, Post to GitHub and Copy too.
#[derive(Default)]
pub(crate) struct More {
    pub(crate) quote: Option<Quote>,
    /// Post to GitHub, on an agent's answer.
    pub(crate) post: Option<Offered>,
    /// Copy, of what an agent said, which has no link to copy.
    pub(crate) copy: Option<Offered>,
    /// The entry on GitHub; empty for one with no page of its own.
    pub(crate) url: String,
    pub(crate) edit: Option<Offered>,
    pub(crate) delete: Option<Offered>,
}

/// Quote reply at the head of the `⋯` menu. There while `may` says so;
/// `quote` gets what is selected in `scope`'s text, or `None` where
/// nothing is.
pub(crate) struct Quote {
    scope: floem::ViewId,
    may: Rc<dyn Fn() -> bool>,
    quote: Rc<dyn Fn(Option<String>)>,
}

impl Quote {
    pub(crate) fn new(
        scope: floem::ViewId,
        may: impl Fn() -> bool + 'static,
        quote: Rc<dyn Fn(Option<String>)>,
    ) -> Self {
        Self {
            scope,
            may: Rc::new(may),
            quote,
        }
    }
}

/// A row of the `⋯` menu that is there only while `may` says so.
pub(crate) struct Offered {
    may: Rc<dyn Fn() -> bool>,
    action: Rc<dyn Fn()>,
    /// Whether it asks before it does anything, as a comment's Delete
    /// does and a draft's does not; its row ends in `…` if so.
    asks: bool,
}

/// The reaction picker and `⋯` menu appear on hover at the right end of
/// the description tabs or a comment's byline. The picker needs the
/// subject's `RemoteId` to tell the forge which entry to react to.
pub(crate) fn actions(
    state: ReviewState,
    backend: Rc<Backend>,
    hovered: RwSignal<bool>,
    react: Option<String>,
    more: More,
) -> floem::AnyView {
    Stack::horizontal((
        match react {
            Some(target) => dyn_container(
                move || state.supports(perch_forge::ForgeCapabilities::REACTIONS),
                move |supported| {
                    if supported {
                        react_button(state, backend.clone(), target.clone(), Some(hovered))
                            .into_any()
                    } else {
                        Empty::new().into_any()
                    }
                },
            )
            .into_any(),
            None => Empty::new().into_any(),
        },
        more_button(state, hovered, more).style(|s| s.margin_right(-4.0)),
    ))
    .style(|s| s.items_center().gap(4.0).flex_shrink(0.0_f32))
    .into_any()
}

/// The `⋯` at the end of an entry's actions, and the menu under it:
/// Quote reply, Copy link and Open on GitHub, then Edit, then Delete in
/// red, each past a line. Drawn while the card is under the pointer, and
/// while its menu is up, which the pointer leaves the card to reach.
/// Absent while the menu would have no rows.
///
/// Quote reply quotes what is selected in the entry's text, and a press
/// on the `⋯` takes the focus the selection lives by. So the selection is
/// held from the pointer coming onto the `⋯` until it leaves or the menu
/// goes, and the text has the focus back as the menu goes.
pub(crate) fn more_button(
    state: ReviewState,
    hovered: RwSignal<bool>,
    more: More,
) -> impl IntoView {
    use crate::ui::menu::{Menu, MenuExt};

    let More {
        quote,
        post,
        copy,
        url,
        edit,
        delete,
    } = more;
    let offered = |row: &Option<Offered>| {
        let may = row.as_ref().map(|row| row.may.clone());
        Memo::new(move |_| may.as_ref().is_some_and(|may| may()))
    };
    let (may_edit, may_delete, may_post) = (offered(&edit), offered(&delete), offered(&post));
    let may_copy = offered(&copy);
    let may_quote = {
        let may = quote.as_ref().map(|quote| quote.may.clone());
        Memo::new(move |_| may.as_ref().is_some_and(|may| may()))
    };
    let always = !url.is_empty();
    let any = Memo::new(move |_| {
        always
            || may_quote.get()
            || may_post.get()
            || may_copy.get()
            || may_edit.get()
            || may_delete.get()
    });
    let up = RwSignal::new(false);
    let scope = quote.as_ref().map(|quote| quote.scope);
    let registered_quote = quote.as_ref().map(|quote| {
        linked_text::register_quote(quote.scope, quote.may.clone(), quote.quote.clone());
        quote.scope
    });
    // The view whose selection is held for the menu.
    let held: Rc<Cell<Option<floem::ViewId>>> = Rc::default();
    let hold = {
        let held = held.clone();
        move || {
            if let Some(scope) = scope.filter(|_| held.get().is_none()) {
                held.set(linked_text::hold_under(scope));
            }
        }
    };
    // With the menu gone the text has the focus back, whatever had it
    // as the menu opened: the press gave it to the `⋯`.
    let release = |refocus: bool| {
        let held = held.clone();
        move || {
            if let Some(owner) = held.take() {
                if refocus {
                    owner.request_focus();
                }
                linked_text::release(owner);
            }
        }
    };
    let (closed, left) = (Rc::new(release(true)), release(false));
    let menu = move || {
        let closed = closed.clone();
        let mut menu = Menu::new().on_close(move || {
            up.set(false);
            closed();
        });
        if let Some(quote) = quote.as_ref().filter(|_| may_quote.get_untracked()) {
            let selected = linked_text::selected_under(quote.scope);
            let owner = held.get();
            let quote = quote.quote.clone();
            // Quoted, the words are selected no longer, as a press on
            // a button would have left them.
            menu = menu.item("Quote Reply", |item| {
                item.icon(SidebarIcon::Reply).action(move || {
                    quote(selected.clone());
                    if let Some(owner) = owner {
                        linked_text::clear(owner);
                    }
                })
            });
        }
        if let Some(post) = post.as_ref().filter(|_| may_post.get_untracked()) {
            let post = post.action.clone();
            let post_label = format!("Post to {}", state.forge_name());
            menu = menu.item(post_label, |item| {
                item.icon(SidebarIcon::PullRequest).action(move || post())
            });
        }
        if let Some(copy) = copy.as_ref().filter(|_| may_copy.get_untracked()) {
            let copy = copy.action.clone();
            menu = menu.item("Copy", |item| {
                item.icon(SidebarIcon::Copy).action(move || copy())
            });
        }
        if !url.is_empty() {
            let (copy, open) = (url.clone(), url.clone());
            let open_label = format!("Open on {}", state.forge_name());
            menu = menu
                .item("Copy Link", |item| {
                    item.icon(SidebarIcon::Link)
                        .action(move || copy_to_clipboard(copy.clone()))
                })
                .item(open_label, |item| {
                    item.icon(SidebarIcon::External)
                        .action(move || open_in_browser(&open))
                });
        }
        menu = menu.separator();
        if let Some(edit) = edit.as_ref().filter(|_| may_edit.get_untracked()) {
            let edit = edit.action.clone();
            menu = menu.item("Edit", |item| {
                item.icon(SidebarIcon::Pencil).action(move || edit())
            });
        }
        menu = menu.separator();
        if let Some(delete) = delete.as_ref().filter(|_| may_delete.get_untracked()) {
            let label = if delete.asks {
                "Delete\u{2026}"
            } else {
                "Delete"
            };
            let delete = delete.action.clone();
            menu = menu.item(label, |item| {
                item.icon(SidebarIcon::Trash)
                    .tint(theme::closed)
                    .icon_tint(theme::closed)
                    .action(move || delete())
            });
        }
        up.set(!menu.is_empty());
        menu
    };
    tip(
        Container::new(
            sidebar_glyph(SidebarIcon::Ellipsis, theme::fg_muted)
                .style(|s| s.size(14.0, 14.0).pointer_events_none()),
        )
        .dropdown(menu)
        .on_event_cont(el::PointerEnter, {
            let hold = hold.clone();
            move |_, _| hold()
        })
        .on_event_cont(el::PointerMove, move |_, _| hold())
        .on_event_cont(el::PointerLeave, move |_, _| {
            if !up.get_untracked() {
                left();
            }
        })
        .on_cleanup(move || {
            if let Some(scope) = registered_quote {
                linked_text::unregister_quote(scope);
            }
        })
        .debug_name("comment-more")
        .style(move |s| {
            let up = up.get();
            clickable(s)
                .size(24.0, 24.0)
                .items_center()
                .justify_center()
                .border_radius(12.0)
                .hover(|s| s.background(theme::badge_bg()))
                .apply_if(up, |s| s.background(theme::badge_bg()))
                .apply_if(!any.get() || (!hovered.get() && !up), |s| s.hide())
        }),
        "More".to_string(),
    )
}

/// A glyph that does `action`, named by its tip, "Reply" or "Copy",
/// drawn only while the card is under the pointer. Hidden rather
/// than absent, so the byline keeps its shape.
pub(crate) fn hover_action(
    hovered: RwSignal<bool>,
    icon: SidebarIcon,
    tip_text: &'static str,
    name: &'static str,
    action: Rc<dyn Fn()>,
) -> impl IntoView {
    tip(
        Container::new(sidebar_glyph(icon, theme::fg_muted).style(|s| s.size(14.0, 14.0)))
            .on_event_stop(el::Click, move |_, _| action())
            .debug_name(name)
            .style(move |s| {
                clickable(s)
                    .size(24.0, 24.0)
                    .items_center()
                    .justify_center()
                    .border_radius(12.0)
                    .hover(|s| s.background(theme::badge_bg()))
                    .apply_if(!hovered.get(), |s| s.hide())
            }),
        tip_text.to_string(),
    )
}

/// Delete in the `⋯` menu, for a comment on GitHub, while `may` says
/// GitHub lets the reader delete it. It asks first, under the comment.
pub(crate) fn delete_action(
    state: ReviewState,
    target: String,
    may: impl Fn() -> bool + 'static,
) -> Offered {
    Offered {
        may: Rc::new(may),
        action: Rc::new(move || state.confirm_comment.set(Some(target.clone()))),
        asks: true,
    }
}

/// Delete in the `⋯` menu that deletes at once, for a draft, which is
/// Perch's alone until the review goes.
pub(crate) fn delete_now(delete: Rc<dyn Fn()>) -> Offered {
    Offered {
        may: Rc::new(|| true),
        action: delete,
        asks: false,
    }
}

/// Edit or Post to GitHub in the `⋯` menu, while `may` says so. Edit, for
/// a comment on GitHub the reader may edit, opens the composer in the
/// comment's place with its text.
pub(crate) fn edit_action(may: impl Fn() -> bool + 'static, edit: Rc<dyn Fn()>) -> Offered {
    Offered {
        may: Rc::new(may),
        action: edit,
        asks: false,
    }
}

/// Copy in the `⋯` menu, which puts the markdown `text` gives on the
/// clipboard; there while it gives any.
pub(crate) fn copy_action(text: impl Fn() -> Option<String> + 'static) -> Offered {
    let text = Rc::new(text);
    let has = text.clone();
    Offered {
        may: Rc::new(move || has().is_some()),
        action: Rc::new(move || {
            if let Some(text) = text() {
                copy_to_clipboard(text);
            }
        }),
        asks: false,
    }
}

/// An entry's `⋯` menu, as tests reach it.
#[cfg(test)]
pub(crate) mod more {
    use floem::headless::HeadlessHarness;
    use floem::ViewId;

    fn find(id: ViewId, name: &str) -> Option<ViewId> {
        if id.debug_name().contains(name) {
            return Some(id);
        }
        id.children().into_iter().find_map(|c| find(c, name))
    }

    fn settle(harness: &mut HeadlessHarness) {
        for _ in 0..3 {
            harness.rebuild();
            harness.paint();
        }
    }

    /// Bring `card` into view and press its `⋯`. Return whether the menu opened.
    pub(crate) fn open(harness: &mut HeadlessHarness, card: ViewId) -> bool {
        crate::ui::menu::close();
        card.scroll_to(None);
        settle(harness);
        let Some(button) = find(card, "comment-more") else {
            return false;
        };
        // The button has no size until its card is hovered; what holds
        // it does.
        let mut held = button;
        while held.get_visual_rect_no_clip().area() == 0.0 {
            let Some(parent) = held.parent() else {
                return false;
            };
            held = parent;
        }
        let c = held.get_visual_rect_no_clip().center();
        harness.pointer_move(c.x, c.y);
        settle(harness);
        if harness.get_layout_rect(button).height() == 0.0 {
            return false;
        }
        let c = button.get_visual_rect_no_clip().center();
        harness.pointer_move(c.x, c.y);
        harness.click(c.x, c.y);
        settle(harness);
        crate::ui::menu::is_open()
    }

    /// The names of the rows of `card`'s `⋯` menu, in order; none where
    /// it has no menu.
    pub(crate) fn rows(harness: &mut HeadlessHarness, card: ViewId) -> Vec<String> {
        fn collect(id: ViewId, out: &mut Vec<String>) {
            if let Some((_, label)) = id.debug_name().split_once("menu-row:") {
                // A view's name ends with what kind of view it is.
                let label = label.split(" - ").next().unwrap_or_default();
                if !label.is_empty() {
                    out.push(label.to_string());
                }
            }
            for child in id.children() {
                collect(child, out);
            }
        }
        let mut rows = Vec::new();
        if open(harness, card) {
            collect(harness.root_id(), &mut rows);
            crate::ui::menu::close();
            settle(harness);
        }
        rows
    }

    /// Pick the row named `label` from `card`'s `⋯` menu.
    pub(crate) fn pick(harness: &mut HeadlessHarness, card: ViewId, label: &str) {
        assert!(open(harness, card), "the entry has a \u{22ef} menu");
        let row = find(harness.root_id(), &format!("menu-row:{label}"))
            .unwrap_or_else(|| panic!("the menu offers {label}"));
        let c = row.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        settle(harness);
    }
}

/// "Delete this comment?" with Delete and Cancel, under the comment that
/// asked. Delete takes the comment out of the view at once, a line in the
/// timeline in its place for one in the conversation, and asks GitHub to
/// delete it for good; GitHub's refusal puts it back.
pub(crate) fn delete_comment_confirmation(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
) -> impl IntoView {
    let asked = target.clone();
    let asking = Memo::new(move |_| {
        state
            .confirm_comment
            .with(|c| c.as_deref() == Some(asked.as_str()))
    });
    dyn_container(
        move || asking.get(),
        move |asking| {
            if !asking {
                return Empty::new().into_any();
            }
            let backend = backend.clone();
            let target = target.clone();
            confirmation(
                "delete-comment",
                "Delete this comment?".to_string(),
                format!(
                    "It goes from {} for good, for everyone.",
                    state.forge_name()
                ),
                "Delete",
                move || {
                    state.confirm_comment.set(None);
                    let Some(item_id) = state
                        .item
                        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
                    else {
                        return;
                    };
                    let actor = app
                        .review_viewer(state)
                        .map(|(login, _)| login)
                        .unwrap_or_default();
                    match state.take_out_github_comment(&target, &actor) {
                        Some(place) => {
                            let id = perch_core::RemoteId::new(&target);
                            backend.delete_remote_comment(&item_id, &id, place);
                        }
                        // A reply just posted in a thread on no line, before
                        // the discussion has anything of its thread.
                        None => app.complain(
                            "Perch does not know where this comment is on the item yet. \
                             Try again once the item is read again",
                        ),
                    }
                },
                move || state.confirm_comment.set(None),
            )
            .style(|s| s.margin_top(8.0))
            .into_any()
        },
    )
    .style(move |s| s.width_full().apply_if(!asking.get(), |s| s.hide()))
}

/// Follow the pointer in and out of a card, for the actions it shows
/// only under the pointer.
///
/// Whether the pointer is over the view is read from floem's hover path
/// when either event arrives, rather than taken from which one it was.
/// A floem hover path holds only the views whose own boxes hold the
/// pointer, so when the pointer crosses the edge of an ancestor's box,
/// as the Submit review form hangs out of its button's, the path changes
/// above views still under the pointer. floem used to leave and re-enter
/// each of them then, the Leave last, which hid a draft's Delete as the
/// pointer reached it. The fork's `perch` branch sends them neither event
/// now; reading the path keeps this right whatever order events come in.
pub(crate) fn track_hover<V: IntoView + 'static>(
    view: V,
    hovered: RwSignal<bool>,
) -> impl IntoView {
    let view = view.into_intermediate();
    let id = view.view_id();
    let follow = move |cx: &mut floem::event::EventCx| {
        let over = cx.window_state.is_hovered(id);
        if hovered.get_untracked() != over {
            hovered.set(over);
        }
    };
    view.on_event_cont(el::PointerEnter, move |cx, _| follow(cx))
        .on_event_cont(el::PointerLeave, move |cx, _| follow(cx))
}

// ---------------------------------------------------------------------
// Reactions
// ---------------------------------------------------------------------

/// The `RemoteId` a reaction is left by, when the entry has one.
pub(crate) fn reactable(target: &str) -> Option<String> {
    (!target.is_empty()).then(|| target.to_string())
}

/// The row of pills under an entry's text, for an entry with a `RemoteId`;
/// nothing for one without, since nothing could be left on it.
pub(crate) fn reactions_under(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    react: &Option<String>,
) -> floem::AnyView {
    let Some(target) = react.clone() else {
        return Empty::new().into_any();
    };
    let supported = Memo::new(move |_| state.supports(perch_forge::ForgeCapabilities::REACTIONS));
    dyn_container(
        move || supported.get(),
        move |supported| {
            if supported {
                reactions_row(app, state, backend.clone(), target.clone()).into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .into_any()
}

/// Toggle the reader's reaction where it is shown, then ask GitHub. A
/// pill already asked about takes no second click until GitHub answers.
fn react(state: ReviewState, backend: &Backend, target: &str, kind: ReactionKind) {
    if !state.supports(perch_forge::ForgeCapabilities::REACTIONS) {
        return;
    }
    let Some(item_id) = state
        .item
        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
    else {
        return;
    };
    if let Some(add) = state.toggle_reaction(target, kind) {
        backend.set_reaction(&item_id, &perch_core::RemoteId::new(target), kind, add);
    }
}

/// A button in the picker, and the room between the buttons and around
/// them: GitHub's measures.
const PICK_SIZE: f64 = 32.0;
const PICK_GAP: f64 = 4.0;
/// A picked emoji is drawn larger than a pill's.
const PICK_EMOJI: f32 = 16.0;
/// The room between the face and the picker it opens.
const PICKER_OFFSET: f64 = 8.0;
/// The picker's size: the eight in a row, padded, inside a 1px rule.
const PICKER_WIDTH: f64 = ReactionKind::ALL.len() as f64 * (PICK_SIZE + PICK_GAP) + PICK_GAP + 2.0;
const PICKER_HEIGHT: f64 = PICK_SIZE + 2.0 * PICK_GAP + 2.0;

/// Where the picker opens from its face.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placement {
    /// Over the face rather than under it.
    above: bool,
    /// From the face's left edge rightward rather than from its right
    /// edge leftward.
    rightward: bool,
}

impl Placement {
    /// Open down and left from the header, or up and right from the
    /// reaction pills under the entry.
    fn preferred(in_header: bool) -> Self {
        Placement {
            above: !in_header,
            rightward: !in_header,
        }
    }

    /// This placement for a face drawn at `face` in a window of `window`,
    /// turned on either axis where the picker would leave the window and
    /// the other way would not.
    fn fitted(self, face: Rect, window: Size) -> Self {
        let room_above = face.y0 - PICKER_OFFSET - PICKER_HEIGHT >= 0.0;
        let room_below = face.y1 + PICKER_OFFSET + PICKER_HEIGHT <= window.height;
        let room_right = face.x0 + PICKER_WIDTH <= window.width;
        let room_left = face.x1 - PICKER_WIDTH >= 0.0;
        Placement {
            above: if self.above {
                room_above || !room_below
            } else {
                !room_below && room_above
            },
            rightward: if self.rightward {
                room_right || !room_left
            } else {
                !room_left && room_right
            },
        }
    }
}

/// The header's face appears on hover. The face at the end of a row of
/// reaction pills is always visible and styled like the pills. Either
/// stays drawn, pressed, while its picker is open.
///
/// The face takes the focus back however the picker closes: a click on
/// the backdrop focuses nothing, and a key must still find its way up
/// through the column to the window's handler.
fn react_button(
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
    hovered: Option<RwSignal<bool>>,
) -> impl IntoView {
    let in_header = hovered.is_some();
    let (size, rule) = if in_header {
        (24.0, 0.0)
    } else {
        (theme::REACTION_PILL_HEIGHT, 1.0)
    };
    let face_id = floem::ViewId::new();
    let open = RwSignal::new(None::<Placement>);
    let shown = Memo::new(move |_| open.get());
    let close: Rc<dyn Fn()> = Rc::new(move || {
        open.set(None);
        face_id.request_focus();
    });
    let toggle = move || {
        if open.get_untracked().is_some() {
            open.set(None);
            return;
        }
        // The header button can keep focus after the pointer leaves.
        // Ignore Return while the button is hidden.
        if hovered.is_some_and(|h| !h.get_untracked()) {
            return;
        }
        let window = face_id.root().get_size().unwrap_or_default();
        let face = face_id.get_visual_rect_no_clip();
        open.set(Some(Placement::preferred(in_header).fitted(face, window)));
    };
    // The picker hangs from the face's outer edge, its rule included.
    let slot = dyn_container(
        move || shown.get(),
        move |placement| match placement {
            Some(placement) => picker(
                state,
                backend.clone(),
                target.clone(),
                placement,
                size,
                close.clone(),
            )
            .into_any(),
            None => Empty::new().into_any(),
        },
    )
    .style(move |s| s.absolute().inset(-rule));
    tip(
        Stack::with_id(
            face_id,
            (
                sidebar_glyph(SidebarIcon::Smiley, theme::fg_muted)
                    .style(|s| s.size(14.0, 14.0).pointer_events_none()),
                slot,
            ),
        )
        .on_event_stop(el::Click, move |_, _| toggle())
        .style(move |s| {
            let open = shown.get().is_some();
            let s = clickable(s)
                .size(size, size)
                .items_center()
                .justify_center()
                .border_radius(size / 2.0)
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()));
            let s = if in_header {
                s.hover(|s| s.background(theme::badge_bg()))
                    .apply_if(hovered.is_some_and(|h| !h.get()) && !open, |s| s.hide())
            } else {
                s.border(rule)
                    .border_color(theme::border())
                    .background(theme::canvas())
                    .hover(|s| {
                        s.background(theme::badge_bg())
                            .border_color(theme::fg_subtle())
                    })
            };
            s.apply_if(open, |s| s.background(theme::badge_bg()))
        })
        .debug_name("react-button"),
        "React".into(),
    )
}

/// GitHub's picker: its eight in a row on a white card, each washed blue
/// while the reader's is among them, so picking it again takes it back.
/// A pick closes it, and so do Escape and a click anywhere else, which
/// nothing under the picker sees. It hangs from its face in the window's
/// overlay, where the column's scroll cannot clip it and nothing drawn
/// after the entry covers it, and follows the face if the column moves.
///
/// The first emoji takes the focus as it opens. The arrows and Tab move
/// it along the row, around from either end, and Home and End to the
/// ends; Return or Space picks. The focus never leaves the row while it
/// is open, so Escape always reaches it.
fn picker(
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
    placement: Placement,
    face: f64,
    close: Rc<dyn Fn()>,
) -> impl IntoView {
    // Which emoji has the focus, and whether a key has moved it: floem
    // rings the focus only once its own keys have moved it, and these
    // keys are the picker's.
    let current = RwSignal::new(0_usize);
    let keyed = RwSignal::new(false);
    let (ids, picks): (Vec<_>, Vec<_>) = ReactionKind::ALL
        .into_iter()
        .enumerate()
        .map(|(i, kind)| {
            let (id, view) = pick(
                state,
                backend.clone(),
                target.clone(),
                kind,
                keyed,
                close.clone(),
            );
            let view = view
                .into_intermediate()
                .on_event_cont(el::FocusGained, move |_, _| current.set(i));
            (id, view)
        })
        .unzip();
    let first = ids[0];
    let focused = Cell::new(false);
    let card = Stack::horizontal_from_iter(picks)
        // Once the card is styled and placed, and only then, or the emoji
        // cannot take the focus: a view new this frame is not focusable
        // yet. Only the first time, not each time the card moves.
        .on_event_cont(VisualChanged::listener(), move |_, _| {
            if !focused.replace(true) {
                first.request_focus();
            }
        })
        .debug_name("react-picker")
        .style(move |s| {
            let s = s
                .absolute()
                .size(PICKER_WIDTH, PICKER_HEIGHT)
                .items_center()
                .gap(PICK_GAP)
                .padding(PICK_GAP)
                .apply(crate::ui::menu::surface(floem::style::Style::new()));
            let s = if placement.above {
                s.inset_bottom(face + PICKER_OFFSET)
            } else {
                s.inset_top(face + PICKER_OFFSET)
            };
            if placement.rightward {
                s.inset_left(0.0)
            } else {
                s.inset_right(0.0)
            }
        });
    let dismiss = close.clone();
    let backdrop = Empty::new()
        .on_event_stop(el::PointerDown, move |_, _| dismiss())
        .debug_name("react-backdrop")
        .style(|s| s.fixed().inset(0.0));
    // Level with the window's other overlays, not over them as an
    // overlay is by default, so an emoji's tip, added after, is drawn
    // over the card.
    Overlay::new(Stack::new((backdrop, card)).style(|s| s.size_full()))
        .on_event(el::KeyDown, move |cx, key: &KeyboardEvent| {
            let (at, last) = (current.get_untracked(), ids.len() - 1);
            let next = if at == last { 0 } else { at + 1 };
            let previous = if at == 0 { last } else { at - 1 };
            let plain = key.modifiers.is_empty();
            let to = match key.code {
                Code::Escape if plain => {
                    close();
                    return EventPropagation::Stop;
                }
                Code::ArrowRight if plain => next,
                Code::ArrowLeft if plain => previous,
                Code::Tab if plain => next,
                Code::Tab if key.modifiers == Modifiers::SHIFT => previous,
                Code::Home if plain => 0,
                Code::End if plain => last,
                _ => return EventPropagation::Continue,
            };
            // Tab would otherwise go on out of the row as well.
            cx.prevent_default();
            keyed.set(true);
            ids[to].request_focus();
            EventPropagation::Stop
        })
        .style(|s| s.absolute().inset(0.0).z_index(0))
}

/// One of the picker's eight: the emoji alone, with its name in a tip,
/// washed blue while the reader's is among them, and ringed while it has
/// the focus once a key has moved it. One with GitHub takes no click, as
/// its pill takes none, and is drawn faint. The id is the button's, for
/// the focus.
fn pick(
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
    kind: ReactionKind,
    keyed: RwSignal<bool>,
    close: Rc<dyn Fn()>,
) -> (floem::ViewId, impl IntoView) {
    let mine_target = target.clone();
    let mine = Memo::new(move |_| {
        state
            .reactions
            .with(|m| m.get(&mine_target).is_some_and(|r| r.viewer_reacted(kind)))
    });
    let busy_target = target.clone();
    let busy = Memo::new(move |_| state.is_reacting(&busy_target, kind));
    let button = Container::new(Label::derived(move || kind.emoji().to_string()).style(|s| {
        s.font_size(PICK_EMOJI)
            .selectable(false)
            .pointer_events_none()
    }))
    .on_event_stop(el::Click, move |_, _| {
        if !busy.get_untracked() {
            react(state, &backend, &target, kind);
            close();
        }
    })
    .debug_name(format!("react-pick:{kind:?}"))
    .style(move |s| {
        let mine = mine.get();
        clickable(s)
            .size(PICK_SIZE, PICK_SIZE)
            .flex_shrink(0.0_f32)
            .items_center()
            .justify_center()
            // The menu rows' corner, which sits true inside the card's
            // at the same 4px gutter.
            .border_radius(crate::ui::menu::ROW_RADIUS)
            .keyboard_navigable()
            .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
            .apply_if(keyed.get(), |s| {
                s.focus(|s| s.outline(2.0).outline_color(theme::accent_ring()))
            })
            .apply_if(mine, |s| s.background(theme::reacted_bg()))
            .hover(move |s| {
                s.background(if mine {
                    theme::reacted_bg()
                } else {
                    theme::badge_bg()
                })
            })
            .apply_if(busy.get(), |s| s.opacity(0.4_f32))
    });
    let id = button.view_id();
    (id, tip(button, kind.label().to_string()))
}

/// The reactions under an entry's text: a pill per kind anyone left,
/// each with its count, the reader's own washed blue, and the picker at
/// the end. The first reaction comes from the picker in the header.
/// Click a pill to toggle the reader's reaction. Hover to see who reacted.
fn reactions_row(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
) -> impl IntoView {
    let each_target = target.clone();
    let pill_target = target.clone();
    let pill_backend = backend.clone();
    let empty_target = target.clone();
    let groups = Memo::new(move |_| state.reactions_of(&each_target).groups);
    let empty = Memo::new(move |_| {
        state
            .reactions
            .with(|m| m.get(&empty_target).is_none_or(|r| r.is_empty()))
    });
    Stack::horizontal((
        dyn_stack(
            move || groups.get(),
            // The pill is rebuilt on any change to it: it is a glyph and
            // a number, and the row is at most eight of them.
            |g| g.clone(),
            move |g| reaction_pill(app, state, pill_backend.clone(), pill_target.clone(), g),
        )
        .style(|s| {
            s.items_center()
                .gap(6.0)
                .flex_wrap(floem::taffy::FlexWrap::Wrap)
        }),
        react_button(state, backend, target, None),
    ))
    .debug_name("reactions")
    .style(move |s| {
        s.items_center()
            .gap(6.0)
            .flex_wrap(floem::taffy::FlexWrap::Wrap)
            .padding_top(theme::REACTIONS_GAP)
            .apply_if(empty.get(), |s| s.hide())
    })
}

/// One reaction: its emoji and how many left it. Blue when the reader is
/// among them. While GitHub is being asked about it, a click is nothing.
fn reaction_pill(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
    group: ReactionGroup,
) -> impl IntoView {
    let who = group.clone();
    let ReactionGroup {
        kind,
        count,
        viewer_reacted: mine,
        ..
    } = group;
    let click_target = target.clone();
    let busy = Memo::new(move |_| state.is_reacting(&target, kind));
    tip_with(
        Stack::horizontal((
            Label::new(kind.emoji()).style(|s| {
                s.font_size(theme::TEXT_META)
                    .selectable(false)
                    .pointer_events_none()
            }),
            Label::new(count.to_string()).style(move |s| {
                s.font_size(theme::TEXT_BADGE)
                    .font_weight(theme::weight_emphasis())
                    .color(if mine {
                        theme::unread()
                    } else {
                        theme::fg_muted()
                    })
                    .margin_left(5.0)
                    .selectable(false)
                    .pointer_events_none()
            }),
        ))
        .on_event_stop(el::Click, move |_, _| {
            if !busy.get_untracked() {
                react(state, &backend, &click_target, kind);
            }
        })
        .debug_name(format!("reaction:{kind:?}"))
        .style(move |s| {
            clickable(s)
                .items_center()
                .height(theme::REACTION_PILL_HEIGHT)
                .padding_horiz(9.0)
                .border(1.0)
                .border_radius(theme::REACTION_PILL_HEIGHT / 2.0)
                .border_color(if mine {
                    theme::reacted_border()
                } else {
                    theme::border()
                })
                .background(if mine {
                    theme::reacted_bg()
                } else {
                    theme::canvas()
                })
                .hover(move |s| {
                    s.background(if mine {
                        theme::reacted_bg()
                    } else {
                        theme::badge_bg()
                    })
                    .border_color(if mine {
                        theme::unread()
                    } else {
                        theme::fg_subtle()
                    })
                })
        }),
        move || {
            let viewer = app.review_viewer(state).map(|(login, _)| login);
            reacted_tip(&who, viewer.as_deref().filter(|l| !l.is_empty()))
        },
    )
}

/// Who left a reaction, as GitHub's tip says it: "You, octocat, and 3
/// more reacted with heart emoji". The reader is "You", first, by
/// `viewer_reacted`, which a toggle changes before GitHub names them or
/// stops naming them. With nobody named, as in a group an older build
/// kept, it is how many.
fn reacted_tip(group: &ReactionGroup, viewer: Option<&str>) -> String {
    let mut names: Vec<&str> = Vec::new();
    if group.viewer_reacted && viewer.is_some() {
        names.push("You");
    }
    names.extend(
        group
            .reactors
            .iter()
            .map(String::as_str)
            .filter(|login| Some(*login) != viewer),
    );
    names.truncate(group.count as usize);
    let mut parts: Vec<String> = names.into_iter().map(str::to_string).collect();
    let more = group.count as usize - parts.len();
    match (parts.is_empty(), more) {
        (true, 1) => parts.push("1 person".into()),
        (true, n) => parts.push(format!("{n} people")),
        (false, 0) => {}
        (false, n) => parts.push(format!("{n} more")),
    }
    let who = match parts.as_slice() {
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] if !rest.is_empty() => format!("{}, and {last}", rest.join(", ")),
        _ => parts.concat(),
    };
    format!(
        "{who} reacted with {} emoji",
        group.kind.label().to_lowercase()
    )
}

/// A view with a line of explanation on hover, in the window's overlay so
/// nothing drawn after it can cover it.
pub fn tip<V: IntoView + 'static>(view: V, text: String) -> Tooltip {
    tip_with(view, move || text.clone())
}

/// The same, with an explanation that follows what it explains: read
/// each time the tip is shown.
pub fn tip_with<V: IntoView + 'static>(
    view: V,
    text: impl Fn() -> String + Clone + 'static,
) -> Tooltip {
    view.tooltip(move || within_window(tip_body(text.clone()).class(TooltipClass)))
}

/// Let a list row handle the pointer unless the label needs a tooltip
/// to show the part that was cut off.
pub(crate) fn tip_on_overflow(
    label: Label,
    text: impl Fn() -> String + Clone + 'static,
) -> Tooltip {
    use floem::text::TextOverflowChanged;
    let cut_short = RwSignal::new(false);
    let label = label.on_event_cont(
        TextOverflowChanged::listener(),
        move |_, change: &TextOverflowChanged| {
            cut_short.set(change.is_overflowing);
        },
    );
    tip_with(label, text).style(move |s| {
        s.min_width(0.0)
            .max_width_full()
            .pointer_events_none()
            .apply_if(cut_short.get(), |s| s.pointer_events_auto())
    })
}

/// How far a tip can move left or up to stay in the window: more than
/// any tip is wide or tall.
const TIP_REACH: f64 = 1000.0;

/// A tip placed at a window point, moved left and up as far as it takes
/// to stay inside the window. floem's tooltip and a link's tip set the
/// point as the overlay's `inset_left` and `inset_top` and clamp nothing,
/// so a tip opened near the right edge ran off it.
///
/// The frame starts `TIP_REACH` left of and above the point and runs to
/// the window's right and bottom edges. A spacer as long as the reach
/// puts the tip at the point, and gives way when the tip would overrun
/// the far edge. The frame is invisible to the pointer and takes none of
/// the chrome floem's theme gives a tooltip; that stays on the tip.
pub fn within_window<V: IntoView + 'static>(tip: V) -> Stack {
    let spacer = |horizontal: bool| {
        Empty::new().style(move |s| {
            let s = s.flex_shrink(1.0_f32).pointer_events_none();
            if horizontal {
                s.width(TIP_REACH).min_width(0.0)
            } else {
                s.height(TIP_REACH).min_height(0.0)
            }
        })
    };
    Stack::vertical((
        spacer(false),
        Stack::horizontal((
            spacer(true),
            tip.into_view().style(|s| s.flex_shrink(0.0_f32)),
        ))
        .style(|s| s.flex_shrink(0.0_f32).pointer_events_none()),
    ))
    .debug_name("within window")
    .style(|s| {
        s.margin_left(-TIP_REACH)
            .margin_top(-TIP_REACH)
            .inset_right(0.0)
            .inset_bottom(0.0)
            .padding(0.0)
            .border(0.0)
            .background(Color::TRANSPARENT)
            .apply_box_shadows(Vec::new())
            .pointer_events_none()
    })
}

/// The tooltip itself, for a view that shows one on its own terms.
pub fn tip_body(text: impl Fn() -> String + 'static) -> Label {
    Label::derived(text).style(|s| {
        s.font_size(theme::TEXT_BADGE)
            .color(theme::fg())
            .padding_vert(5.0)
            .padding_horiz(8.0)
            .max_width(320.0)
            // Long URLs and paths can have segments with no normal UAX #14
            // break point (such as `/12345` before digits); break at the
            // tip's edge rather than painting past its border.
            .text_overflow(TextOverflow::Wrap {
                overflow_wrap: OverflowWrap::Anywhere,
                word_break: WordBreakStrength::Normal,
            })
            .background(theme::canvas())
            .border(1.0)
            .border_color(theme::border())
            .border_radius(theme::RADIUS)
            .box_shadow_blur(6.0)
            .box_shadow_v_offset(2.0)
            .box_shadow_color(theme::shadow())
            .pointer_events_none()
    })
}

/// An avatar the caller already has.
pub(crate) fn fixed(url: String) -> Box<dyn Fn() -> String> {
    Box::new(move || url.clone())
}

/// The avatar for a login as it stands when it is drawn: what
/// `avatar_url_for` finds, followed as the payloads it searches land. A
/// GitHub thread's rows are built from the threads event, which can reach
/// the state before the discussion that carries the reviewer's picture.
pub(crate) fn avatar_url_of(state: ReviewState, login: String) -> Box<dyn Fn() -> String> {
    let url = Memo::new(move |_| {
        if let Some(map_memo) = state.avatar_url_map.get_untracked() {
            return map_memo.with(|map| map.get(&login).cloned().unwrap_or_default());
        }
        state.pull_request.track();
        state.issue.track();
        state.discussion.track();
        state.issue_comments.track();
        avatar_url_for(state, &login)
    });
    Box::new(move || url.get())
}

/// The avatar GitHub sent for a login, from whichever payload carries one:
/// the author, a requested reviewer, a conversation comment, a review, a
/// review comment. A reviewer who only approved is in none of the others:
/// GitHub drops them from the requested reviewers once they review.
pub fn avatar_url_for(state: ReviewState, login: &str) -> String {
    state
        .pull_request
        .with_untracked(|p| {
            let p = p.as_ref()?;
            if p.author_login == login {
                return Some(p.author_avatar_url.clone());
            }
            p.requested_reviewers
                .iter()
                .find(|r| r.login == login)
                .map(|r| r.avatar_url.clone())
        })
        .or_else(|| {
            state.issue.with_untracked(|i| {
                i.as_ref()
                    .filter(|i| i.author_login == login)
                    .map(|i| i.author_avatar_url.clone())
            })
        })
        .or_else(|| {
            state.discussion.with_untracked(|d| {
                d.as_ref().and_then(|d| {
                    d.comments
                        .iter()
                        .find(|c| c.user == login)
                        .map(|c| c.user_avatar_url.clone())
                        .or_else(|| {
                            d.reviews
                                .iter()
                                .find(|r| r.user == login && !r.user_avatar_url.is_empty())
                                .map(|r| r.user_avatar_url.clone())
                        })
                        .or_else(|| {
                            d.review_comments
                                .iter()
                                .find(|c| c.user == login && !c.user_avatar_url.is_empty())
                                .map(|c| c.user_avatar_url.clone())
                        })
                })
            })
        })
        .or_else(|| {
            state.issue_comments.with_untracked(|c| {
                c.iter()
                    .find(|c| c.user == login)
                    .map(|c| c.user_avatar_url.clone())
            })
        })
        .filter(|u| !u.is_empty())
        .unwrap_or_default()
}

/// Quote reply in a card's `⋯` menu: Conversation's composer, over the
/// timeline, bound for GitHub, with the text quoted as GitHub's own Quote
/// reply quotes it: what is selected in `scope`, the card's text, or else
/// all of it. GitHub keeps no thread under a comment, a review or the
/// description, so a reply is a new comment, the newest, and the quote
/// says what it answers. A draft already bound for GitHub there keeps its
/// text, the quote under it. Absent where there is no pull request or
/// issue to post to.
fn quote_reply_action(state: ReviewState, body: Arc<str>, scope: floem::ViewId) -> Quote {
    Quote::new(
        scope,
        move || state.pull_request.with(Option::is_some) || state.issue.with(Option::is_some),
        Rc::new(move |selected| quote_reply(state, selected.as_deref().unwrap_or(&body))),
    )
}

/// Open Conversation's composer bound for GitHub with `body` quoted, under
/// whatever the reader had typed there for GitHub.
fn quote_reply(state: ReviewState, body: &str) {
    let quote = crate::ask::quote_reply(body);
    let typed = state
        .composer
        .with_untracked(|c| {
            c.as_ref().is_some_and(|c| {
                c.thread_id.is_none()
                    && c.anchor.is_none()
                    && c.editing.is_none()
                    && c.destination.is_github()
            })
        })
        .then(|| state.composer_draft.get_untracked())
        .filter(|d| !d.trim().is_empty());
    let draft = match typed {
        Some(typed) => format!("{}\n\n{quote}", typed.trim_end()),
        None => quote,
    };
    state.open_composer_with(None, None, draft, Destination::GitHub, None);
}

// ---------------------------------------------------------------------
// GitHub's cards
// ---------------------------------------------------------------------

/// The pull request or issue's title and byline, then the tabs over its
/// description and automatic summary. Both share the item's reactions.
pub fn description_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    body: String,
    target: String,
    editable: bool,
    whole: RwSignal<bool>,
) -> impl IntoView {
    let hovered = RwSignal::new(false);
    let item_id = Memo::new(move |_| state.item.with(|i| i.as_ref().map(|i| i.id.clone())));
    let rewrite = Memo::new(move |_| {
        let id = item_id.get()?;
        app.description_rewrites.with(|m| m.get(&id).cloned())
    });

    // Restore the reader's tab on opening an item, including when its
    // cached summary arrives after the page. Finishing a run while the
    // reader is here only enables the Summary tab.
    let show_summary = RwSignal::new(false);
    floem::reactive::Effect::new(move |previous| {
        let id = item_id.get();
        let current = show_summary.get_untracked();
        let selected = rewrite.with(|rewrite| match rewrite {
            Some(DescriptionRewrite::Ready { fresh: true, .. })
                if previous.as_ref() == Some(&id) =>
            {
                current
            }
            Some(DescriptionRewrite::Ready { .. }) => id
                .as_ref()
                .is_some_and(|id| app.summary_items.with(|ids| ids.contains(id))),
            _ => false,
        });
        if current != selected {
            show_summary.set(selected);
        }
        id
    });
    let select = move |summary| {
        if let Some(id) = item_id.get_untracked() {
            app.remember_summary_tab(&id, summary);
        }
        if show_summary.get_untracked() != summary {
            show_summary.set(summary);
        }
    };

    let body: Arc<str> = Arc::from(body);
    let original_body = body.clone();
    let active_body: Memo<Arc<str>> = Memo::new(move |_| {
        if show_summary.get() {
            if let Some(DescriptionRewrite::Ready { body, .. }) = rewrite.get() {
                return Arc::from(body);
            }
        }
        original_body.clone()
    });

    let body_view = dyn_container(
        move || active_body.get(),
        move |text| {
            if text.trim().is_empty() {
                Label::new("No description.")
                    .style(|s| s.font_size(theme::TEXT_BODY).color(theme::fg_subtle()))
                    .into_any()
            } else {
                markdown::render_document(&text, state).into_any()
            }
        },
    )
    .style(|s| s.width_full());

    let scope = body_view.id();
    let more = More {
        quote: (!body.trim().is_empty()).then(|| quote_reply_action(state, body.clone(), scope)),
        edit: edit_in_card_action(state, target.clone(), body, editable),
        ..More::default()
    };

    let edit_target = target.clone();
    let can_switch = Memo::new(move |_| {
        rewrite.with(|r| matches!(r, Some(DescriptionRewrite::Ready { .. })))
            && !state.composer.with(|composer| {
                composer
                    .as_ref()
                    .is_some_and(|c| c.editing.as_ref() == Some(&edit_target))
            })
    });
    let summary_model = move || {
        rewrite.with(|r| match r {
            Some(DescriptionRewrite::Ready { model, .. }) if show_summary.get() => {
                Some(model.clone())
            }
            _ => None,
        })
    };

    let react = reactable(&target);
    let reactions = reactions_under(app, state, backend.clone(), &react);
    let shown = Stack::vertical((
        clamped(state, body_view.into_any(), whole, summary_model),
        reactions,
    ))
    .style(|s| s.flex_col().width_full())
    .into_any();
    let shown = edited_in_card(app, state, backend.clone(), target, shown);
    let head = crate::review::summary::card_head(app, state, backend.clone());
    let actions = actions(state, backend.clone(), hovered, react, more);
    let activate = move |action| {
        if let Some(id) = item_id.get_untracked() {
            match action {
                SummaryAction::Stop => backend.stop_summary(&id),
                SummaryAction::Restart => backend.restart_summary(&id),
            }
        }
    };
    track_hover(
        Stack::vertical((
            head,
            description_tabs(rewrite, show_summary, can_switch, actions, select, activate)
                .style(|s| s.margin_top(14.0).margin_bottom(10.0)),
            shown,
            // Where the description ends: a hairline, not another box.
            Empty::new().debug_name("description foot").style(|s| {
                s.width_full()
                    .height(1.0)
                    .margin_top(theme::DESCRIPTION_FOOT)
                    .background(theme::border_muted())
            }),
        ))
        .style(|s| s.flex_col().width_full()),
        hovered,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SummaryAction {
    Stop,
    Restart,
}

/// Keep the hit target in place when the sparkle changes under the pointer.
fn summary_icon(
    action: Memo<Option<SummaryAction>>,
    hovered: RwSignal<bool>,
    ink: impl theme::Ink,
    activate: impl Fn(SummaryAction) + 'static,
) -> impl IntoView {
    let keyboard = RwSignal::new(false);
    let icon = dyn_container(
        move || (action.get(), hovered.get() || keyboard.get()),
        move |state| match state {
            (Some(SummaryAction::Stop), false) => crate::review::run_view::working_sparkles()
                .debug_name("description-rewriting")
                .into_any(),
            (Some(SummaryAction::Stop), true) => sidebar_glyph(SidebarIcon::Stop, theme::running)
                .debug_name("description-summary-stop")
                .into_any(),
            (Some(SummaryAction::Restart), true) => {
                sidebar_glyph(SidebarIcon::Play, theme::running)
                    .debug_name("description-summary-play")
                    .into_any()
            }
            _ => sidebar_glyph(SidebarIcon::Agents, ink).into_any(),
        },
    )
    .style(|s| s.pointer_events_none());
    let button = on_press(Container::new(icon), move || {
        if let Some(action) = action.get_untracked() {
            activate(action);
        }
    })
    .debug_name("description-summary-control")
    .on_event_cont(el::FocusGained, move |_, by_key| keyboard.set(*by_key))
    .on_event_cont(el::FocusLost, move |_, _| keyboard.set(false))
    .style(move |s| {
        // Fit a 24px button in the same space as the 16px glyph.
        let s = s
            .size(24.0, 24.0)
            .margin_horiz(-4.0)
            .items_center()
            .justify_center()
            .border_radius(12.0);
        if action.get().is_some() {
            s.pointer_events_auto()
                .hover(|s| s.background(theme::badge_bg()))
        } else {
            s.pointer_events_none().focus_none()
        }
    });
    track_hover(button, hovered)
}

/// The selected tab opens onto the description below the rule.
fn description_tabs(
    rewrite: Memo<Option<DescriptionRewrite>>,
    show_summary: RwSignal<bool>,
    can_switch: Memo<bool>,
    actions: floem::AnyView,
    select: impl Fn(bool) + Copy + 'static,
    activate: impl Fn(SummaryAction) + Clone + 'static,
) -> impl IntoView {
    let original_id = floem::ViewId::new();
    let summary_id = floem::ViewId::new();
    let icon_hovered = RwSignal::new(false);
    let action = Memo::new(move |_| {
        rewrite.with(|r| match r {
            Some(DescriptionRewrite::Running { .. }) => Some(SummaryAction::Stop),
            Some(DescriptionRewrite::Stopped) => Some(SummaryAction::Restart),
            _ => None,
        })
    });
    let tab = move |summary: bool, id, other: floem::ViewId| {
        let on = move || (can_switch.get() && show_summary.get()) == summary;
        let name = if summary { "Summary" } else { "Description" };
        let label = Label::new(name).style(move |s| {
            let on = on();
            s.font_size(theme::TEXT_META)
                .font_weight(if on {
                    theme::weight_emphasis()
                } else {
                    theme::weight_body()
                })
                .color(if on {
                    theme::fg()
                } else if can_switch.get() {
                    theme::fg_muted()
                } else {
                    theme::fg_subtle()
                })
                .selectable(false)
        });
        let inner = if summary {
            let ink = move || {
                if on() {
                    theme::fg_muted()
                } else {
                    theme::fg_subtle()
                }
            };
            let icon = summary_icon(action, icon_hovered, ink, activate.clone());
            Stack::horizontal((icon, label))
        } else {
            Stack::horizontal((label,))
        }
        .style(move |s| {
            // Inset the page by one pixel on three sides. Vger only
            // rounds a border when all four sides are alike.
            s.items_center()
                .gap(5.0)
                .padding_horiz(12.0)
                .height(32.0)
                .pointer_events_none()
                .apply_if(on(), |s| {
                    s.background(theme::canvas())
                        .border_top_left_radius(theme::RADIUS - 1.0)
                        .border_top_right_radius(theme::RADIUS - 1.0)
                })
        });
        Container::with_id(id, inner)
            .on_event_stop(el::Click, move |_, _| {
                if can_switch.get_untracked() {
                    select(summary);
                }
            })
            .on_event(el::KeyDown, move |_, ev: &KeyboardEvent| match ev.code {
                _ if !can_switch.get_untracked() => EventPropagation::Continue,
                Code::Enter | Code::Space => {
                    select(summary);
                    EventPropagation::Stop
                }
                // Either arrow moves to the other tab, as there are two.
                Code::ArrowLeft | Code::ArrowRight if ev.modifiers.is_empty() => {
                    select(!summary);
                    other.request_focus();
                    EventPropagation::Stop
                }
                _ => EventPropagation::Continue,
            })
            .debug_name(if summary {
                "description-summary-tab"
            } else {
                "description-original-tab"
            })
            .style(move |s| {
                let enabled = can_switch.get();
                let has_control = summary && action.get().is_some();
                let s = s
                    // Disabling a tab also disables its children.
                    .set_disabled(!enabled && !has_control)
                    .apply_if(enabled, clickable)
                    .padding_horiz(1.0)
                    .padding_top(1.0)
                    .flex_shrink(0.0_f32)
                    .border_top_left_radius(theme::RADIUS)
                    .border_top_right_radius(theme::RADIUS)
                    .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()));
                if on() {
                    s.keyboard_navigable().background(theme::border())
                } else {
                    s.apply_if(enabled, |s| {
                        s.focusable().hover(|s| s.background(theme::canvas_hover()))
                    })
                }
            })
    };
    let summary = tip_with(tab(true, summary_id, original_id), move || {
        rewrite.with(|r| match r {
            Some(DescriptionRewrite::Running { .. }) if icon_hovered.get() => "Stop summary".into(),
            Some(DescriptionRewrite::Running { model, .. }) => {
                format!("Summarizing with {}…", threads::model_label(model))
            }
            Some(DescriptionRewrite::Stopped) if icon_hovered.get() => "Restart summary".into(),
            Some(DescriptionRewrite::Stopped) => "Summary stopped".into(),
            Some(DescriptionRewrite::Ready { .. }) if !can_switch.get() => {
                "Finish editing to view the summary".into()
            }
            Some(DescriptionRewrite::Ready { model, .. }) => {
                format!("Summarized by {}", threads::model_label(model))
            }
            Some(DescriptionRewrite::Failed { .. }) => "Couldn’t generate a summary".into(),
            None => "No summary available".into(),
        })
    });
    Stack::horizontal((
        // Paint the rule first so the selected tab opens onto the body.
        Empty::new().style(|s| {
            s.absolute()
                .inset_bottom(0.0)
                .width_full()
                .height(1.0)
                .background(theme::border())
                .pointer_events_none()
        }),
        tab(false, original_id, summary_id),
        summary,
        actions.style(|s| s.margin_left(LengthAuto::Auto)),
    ))
    .debug_name("description-tabs")
    .style(|s| s.items_center().gap(2.0).width_full())
}

/// How tall a description is drawn until the reader asks for the rest:
/// a long one would otherwise put the composer and the newest of the
/// timeline under it a screen or more down.
pub const DESCRIPTION_CLAMP: f64 = 320.0;

/// A description's text, cut at `DESCRIPTION_CLAMP` when it is taller,
/// with Show more under it to draw the whole of it while `whole` says so,
/// and Show less to cut it again. Drawn whole while Cmd-F's bar is up, as
/// a match in the cut-off part could not be scrolled to. A summary's
/// attribution sits opposite Show more, even when the text fits.
///
/// Show less can be several screens below the start of the text. Bring
/// the top back into view as the text slides shut so the reader stays
/// with the description throughout.
pub(crate) fn clamped(
    state: ReviewState,
    text: floem::AnyView,
    whole: RwSignal<bool>,
    summary_model: impl Fn() -> Option<String> + 'static,
) -> impl IntoView {
    clamped_with_slide(state, text, whole, RwSignal::new(None), summary_model)
}

fn clamped_with_slide(
    state: ReviewState,
    text: floem::AnyView,
    whole: RwSignal<bool>,
    slide: RwSignal<Option<f64>>,
    summary_model: impl Fn() -> Option<String> + 'static,
) -> impl IntoView {
    // The text's own height: it does not shrink to the cut, which only
    // clips it.
    let height = RwSignal::new(0.0_f64);
    let can_toggle =
        Memo::new(move |_| height.get() > DESCRIPTION_CLAMP && !state.conversation_find_open.get());
    let runs = RwSignal::new(0);
    let shown = Memo::new(move |_| {
        if can_toggle.get() {
            slide.get().unwrap_or_else(|| f64::from(whole.get()))
        } else {
            1.0
        }
    });
    let scroll_back = Rc::new(Cell::new(None));
    let returning = scroll_back.clone();
    let text_id = text.id();
    let text = text
        .on_event_cont(
            floem::context::LayoutChanged::listener(),
            move |_, changed: &floem::context::LayoutChanged| {
                let tall = changed.new_box.height();
                if height.get_untracked() != tall {
                    height.set(tall);
                }
            },
        )
        .style(|s| s.width_full().flex_shrink(0.0_f32));
    let more = action_button_with_icon(
        move || {
            if whole.get() {
                SidebarIcon::ChevronUp
            } else {
                SidebarIcon::ChevronDown
            }
        },
        move || {
            if whole.get() {
                "Show less".to_string()
            } else {
                "Show more".to_string()
            }
        },
        "description-more",
        false,
        || true,
        move || {
            let open = !whole.get_untracked();
            returning.set((!open).then(|| {
                // How much is above the viewport, allowing for a click
                // that reverses an unfinished slide.
                let above = text_id.get_visual_rect().y0 - text_id.get_visual_rect_no_clip().y0;
                above.max(0.0) / shown.get_untracked().max(f64::EPSILON)
            }));
            crate::state::slide_to(whole, slide, runs, open);
        },
    )
    .style(move |s| {
        s.height(theme::PROPERTY_HEIGHT)
            .padding_left(7.0)
            .padding_right(theme::PROPERTY_PADDING)
            .border_radius(theme::PROPERTY_RADIUS)
            .background(theme::property_fill())
            .border_color(theme::property_ring())
            .hover(|s| s.background(theme::property_hover()))
            .apply_if(!can_toggle.get(), |s| s.hide())
    });
    let model = Memo::new(move |_| summary_model());
    let credit = dyn_container(
        move || model.get(),
        |model| match model {
            Some(id) => summary_credit(id).into_any(),
            None => Empty::new().into_any(),
        },
    )
    .style(|s| {
        s.margin_left(LengthAuto::Auto)
            .min_width(0.0)
            .max_width_pct(60.0)
    });
    let footer = Stack::horizontal((more, credit))
        .debug_name("description-footer")
        .style(move |s| {
            // The fade already leaves space above the button.
            s.width_full()
                .items_center()
                .gap(12.0)
                .margin_top(2.0 + 10.0 * shown.get())
                .apply_if(!can_toggle.get() && model.with(Option::is_none), |s| {
                    s.hide()
                })
        });
    let clamped = Stack::vertical((
        Stack::vertical((
            text.clip().debug_name("description-text").style(move |s| {
                let fraction = shown.get();
                s.flex_col().width_full().apply_if(fraction < 1.0, |s| {
                    s.max_height(DESCRIPTION_CLAMP + (height.get() - DESCRIPTION_CLAMP) * fraction)
                })
            }),
            cut_fade(shown),
        ))
        .style(|s| s.flex_col().width_full()),
        footer,
    ))
    .debug_name("description-clamped");
    let id = clamped.id();
    clamped
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            let Some(above) = scroll_back.get() else {
                return;
            };
            if !can_toggle.get_untracked() {
                scroll_back.set(None);
            } else if let Some(fraction) = slide.get_untracked() {
                let y = above * fraction;
                id.scroll_to(Some(Rect::new(0.0, y, 0.0, y)));
            } else {
                scroll_back.set(None);
                id.scroll_to(None);
            }
        })
        .style(|s| s.flex_col().width_full().items_start())
}

/// How much of a cut description's foot fades into the card.
const CUT_FADE: usize = 56;

/// How far the fade's layers run below the cut, into the card's own
/// colour.
const CUT_FADE_OVERRUN: f32 = 2.0;

/// The card's own colour over the last lines of a cut description,
/// thickening downward, so the text fades out rather than stopping
/// mid-line. vger places a gradient brush from the window's corner, not
/// the view's, so it is a layer per pixel row, each running from its row
/// to past the foot and adding its share. Rows side by side would not
/// do: vger feathers every edge, so on a half pixel two neighbours cover
/// a row by half each and the last row by half alone, and the text
/// showed through to the cut. Clicks and selection go through it to the
/// text.
struct CutFadeView {
    id: floem::ViewId,
    alphas: [f32; CUT_FADE],
    color: Rc<Cell<Color>>,
}

impl CutFadeView {
    fn new(color: Rc<Cell<Color>>) -> Self {
        let mut clear = 1.0_f32;
        let mut alphas = [0.0_f32; CUT_FADE];
        for (i, slot) in alphas.iter_mut().enumerate() {
            let t = (i + 1) as f32 / CUT_FADE as f32;
            let left = 1.0 - t * t * (3.0 - 2.0 * t);
            *slot = (1.0 - left / clear).clamp(0.0, 1.0);
            clear = left;
        }
        Self {
            id: floem::ViewId::new(),
            alphas,
            color,
        }
    }
}

impl floem::View for CutFadeView {
    fn id(&self) -> floem::ViewId {
        self.id
    }

    fn debug_name(&self) -> std::borrow::Cow<'static, str> {
        "description-fade".into()
    }

    fn paint(&mut self, cx: &mut floem::context::PaintCx) {
        let size = cx.layout_rect_local.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let base = self.color.get();
        let bottom = size.height + CUT_FADE_OVERRUN as f64;
        for (i, &alpha) in self.alphas.iter().enumerate() {
            let rect = Rect::new(0.0, i as f64, size.width, bottom);
            cx.fill(&rect, base.with_alpha(alpha), 0.0);
        }
    }
}

fn cut_fade(shown: Memo<f64>) -> impl IntoView {
    let color = Rc::new(Cell::new(floem::reactive::Effect::untrack(theme::canvas)));
    let view = CutFadeView::new(color.clone());
    let fade_id = view.id;
    view.style(move |s| {
        let next = theme::canvas();
        if color.replace(next) != next {
            fade_id.request_paint();
        }
        let fraction = shown.get();
        s.absolute()
            .inset_left(0.0)
            .inset_right(0.0)
            .inset_bottom(0.0)
            .height(CUT_FADE as f32)
            .pointer_events_none()
            .opacity((1.0 - fraction) as f32)
            .apply_if(fraction >= 1.0, |s| s.hide())
    })
}

/// Show the full model id and speed only on hover.
fn summary_credit(model: String) -> impl IntoView {
    let (base, _) = perch_agent::ModelSpeed::split(&model);
    let backend = threads::agent_backend("", base);
    let credit = Stack::horizontal((
        Label::new("Summarized by").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_subtle())
                .flex_shrink(0.0_f32)
                .selectable(false)
        }),
        crate::ui::widgets::agent_avatar_glyph(backend, theme::fg_muted)
            .style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
        Label::new(threads::model_label(base)).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg_muted())
                .selectable(false)
                .min_width(0.0)
                .text_ellipsis()
        }),
    ))
    .style(|s| s.min_width(0.0).items_center().gap(5.0));
    tip(credit, model)
        .debug_name("description-summary-model")
        .style(|s| s.min_width(0.0))
}

/// One conversation comment, with the reactions on it under.
pub fn comment_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    comment: IssueComment,
) -> impl IntoView {
    let hovered = RwSignal::new(false);
    let who = Byline {
        login: comment.user.clone(),
        avatar_url: fixed(comment.user_avatar_url.clone()),
        avatar_size: theme::CARD_AVATAR,
        glyph: None,
        verb: "commented".into(),
        when: Some(comment.created_at),
    };
    let comment_body: Arc<str> = Arc::from(comment.body.as_str());
    let text = markdown::render_linked(&comment_body, state).into_any();
    let comment_key = comment.target_key().unwrap_or_default().to_owned();
    let deletable = comment.viewer_can_delete && !comment_key.is_empty();
    let more = More {
        quote: Some(quote_reply_action(state, comment_body.clone(), text.id())),
        url: comment.html_url.clone(),
        edit: edit_in_card_action(
            state,
            comment_key.clone(),
            comment_body,
            comment.viewer_can_update,
        ),
        delete: Some(delete_action(state, comment_key.clone(), move || deletable)),
        ..More::default()
    };
    let confirm = delete_comment_confirmation(app, state, backend.clone(), comment_key.clone());
    let react = reactable(&comment_key);
    let reactions = reactions_under(app, state, backend.clone(), &react);
    let shown = Stack::vertical((text, reactions, confirm))
        .style(|s| s.flex_col().width_full())
        .into_any();
    let body = edited_in_card(app, state, backend.clone(), comment_key, shown);
    track_hover(
        card(
            byline_strip(byline(
                app,
                state,
                who,
                actions(state, backend, hovered, react, more),
            )),
            Some(body),
        ),
        hovered,
    )
}

/// Edit in the `⋯` menu for what `target`, a `RemoteId`, names, while
/// `may` says GitHub lets the reader edit it: it opens the composer in the
/// card with `body`, its words as written.
fn edit_in_card_action(
    state: ReviewState,
    target: String,
    body: Arc<str>,
    may: bool,
) -> Option<Offered> {
    if !may || target.is_empty() {
        return None;
    }
    Some(edit_action(
        || true,
        Rc::new(move || {
            state.open_composer_with(
                None,
                None,
                body.to_string(),
                Destination::GitHub,
                Some(target.clone()),
            )
        }),
    ))
}

/// What a card shows of what `target` names, which gives way to the
/// composer while the reader edits it, until the edit is sent or put away.
fn edited_in_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    target: String,
    shown: floem::AnyView,
) -> floem::AnyView {
    // What has no id on GitHub cannot be edited, so it never gives way.
    if target.is_empty() {
        return shown;
    }
    let editing = Memo::new(move |_| {
        state.composer.with(|c| {
            c.as_ref()
                .filter(|c| c.thread_id.is_none() && c.editing.as_deref() == Some(target.as_str()))
                .map(|c| c.opening)
        })
    });
    let editor = dyn_container(
        move || editing.get(),
        move |opening| match (opening, state.composer.get_untracked()) {
            (Some(_), Some(c)) => {
                threads::composer_view(app, state, backend.clone(), c, ThreadFace::Card)
                    .style(|s| s.width_full())
                    .into_any()
            }
            _ => Empty::new().into_any(),
        },
    )
    .debug_name("comment-editor")
    .style(move |s| {
        s.width_full()
            .apply_if(editing.get().is_none(), |s| s.hide())
    });
    let shown = Container::new(shown).style(move |s| {
        s.width_full()
            .apply_if(editing.get().is_some(), |s| s.hide())
    });
    Stack::vertical((shown, editor))
        .style(|s| s.flex_col().width_full())
        .into_any()
}

/// The glyph a verdict takes: a green check, a red page of changes, or a
/// muted comment bubble for anything else.
pub fn verdict_glyph(review: &Review) -> (SidebarIcon, fn() -> Color) {
    match review.state.as_str() {
        "APPROVED" => (SidebarIcon::Check, theme::open),
        "CHANGES_REQUESTED" => (SidebarIcon::ChangesRequested, theme::closed),
        _ => (SidebarIcon::Comment, theme::fg_muted),
    }
}

/// A review: its verdict and summary. Its line comments are threads of
/// their own, each a card where its first comment was left.
pub fn review_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    review: Review,
) -> impl IntoView {
    let hovered = RwSignal::new(false);
    let login = review.user.clone();
    let summary = Some(review.body.clone()).filter(|b| !b.trim().is_empty());
    let url = review.html_url.clone();
    let who = Byline {
        login: login.clone(),
        avatar_url: fixed(avatar_url_for(state, &login)),
        avatar_size: theme::CARD_AVATAR,
        glyph: Some(verdict_glyph(&review)),
        verb: verdict(&review).to_string(),
        when: review.submitted_at,
    };
    let summary: Option<Arc<str>> = summary.map(Arc::from);
    let text = summary
        .as_ref()
        .map(|body| markdown::render_linked(body, state).into_any());
    // A summary is quoted and edited where it is; a review with none has
    // nothing to quote or edit here.
    let quote = summary
        .clone()
        .zip(text.as_ref().map(|text| text.id()))
        .map(|(body, scope)| quote_reply_action(state, body, scope));
    let review_key = review.target_key().unwrap_or_default().to_owned();
    let edit = summary.as_ref().and_then(|body| {
        edit_in_card_action(
            state,
            review_key.clone(),
            body.clone(),
            review.viewer_can_update,
        )
    });
    // A review with no summary has nothing to react to; GitHub allows it,
    // but there would be nothing to draw the pills under.
    let react = summary.as_ref().and_then(|_| reactable(&review_key));

    let body = text.map(|text| {
        let shown = Stack::vertical((text, reactions_under(app, state, backend.clone(), &react)))
            .style(|s| s.flex_col().width_full())
            .into_any();
        edited_in_card(app, state, backend.clone(), review_key, shown)
    });

    let more = More {
        quote,
        url,
        edit,
        ..More::default()
    };
    let trailing = actions(state, backend, hovered, react, more);
    track_hover(
        card(byline_strip(byline(app, state, who, trailing)), body),
        hovered,
    )
}

/// The file a thread is on, as the header across it names it: the path
/// in the code face, which opens Files on the file, scrolled to the
/// thread's first line.
fn path_link(state: ReviewState, open_file: OpenFile, anchor: Anchor) -> impl IntoView {
    let path = anchor.path.clone();
    let jump = jump_to_anchor(state, open_file, anchor);
    Label::new(path)
        .on_event_stop(el::Click, move |cx, _| jump(OpenIn::for_click(cx)))
        .debug_name("thread-path")
        .style(|s| {
            clickable(s)
                .font_size(theme::TEXT_BADGE)
                .font_family(theme::CODE_FONT_STACK.to_string())
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .margin_left(8.0)
                .text_ellipsis()
                .min_width(0.0)
                .hover(|s| s.color(theme::github()))
        })
}

// ---------------------------------------------------------------------
// Lines of code under a comment or an anchor
// ---------------------------------------------------------------------

/// How a line is tinted: as the diff tints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Plain,
    Added,
    Removed,
    Modified,
}

impl Tint {
    fn colors(self) -> (Option<Color>, Color) {
        match self {
            Tint::Plain => (None, theme::fg()),
            Tint::Added => (Some(theme::diff_added_bg()), theme::fg()),
            Tint::Modified => (Some(theme::diff_modified_bg()), theme::fg()),
            Tint::Removed => (Some(theme::diff_deleted_bg()), theme::diff_deleted_fg()),
        }
    }
}

/// One line of code as a card shows it: numbered on the side it counts
/// in, tinted, without the diff's `+` or `-`, and coloured as the editor
/// colours it where the file's spans are known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeLine {
    pub number: Option<usize>,
    pub tint: Tint,
    pub text: String,
    pub spans: Vec<perch_syntax::Span>,
}

/// The last `count` lines of a unified hunk, as GitHub sends one under a
/// review comment. The `@@` header gives the numbers and is dropped; a
/// removed line counts on the base side, the rest on the head.
pub fn hunk_tail(hunk: &str, count: usize) -> Vec<CodeLine> {
    let mut lines = Vec::new();
    let (mut old, mut new): (Option<usize>, Option<usize>) = (None, None);
    for line in hunk.lines() {
        if let Some(header) = line.strip_prefix("@@") {
            let start = |prefix: char| {
                header
                    .split_whitespace()
                    .find_map(|p| p.strip_prefix(prefix))
                    .and_then(|p| p.split(',').next())
                    .and_then(|n| n.parse::<usize>().ok())
            };
            old = start('-');
            new = start('+');
            continue;
        }
        let mut chars = line.chars();
        let (tint, text) = match chars.next() {
            Some('+') => (Tint::Added, chars.as_str()),
            Some('-') => (Tint::Removed, chars.as_str()),
            // "\ No newline at end of file" is not a line.
            Some('\\') => continue,
            Some(_) => (Tint::Plain, chars.as_str()),
            None => (Tint::Plain, ""),
        };
        // A removed line counts on the base side, an added one on the
        // head, and a context line on both.
        let number = match tint {
            Tint::Removed => old,
            _ => new,
        };
        if tint != Tint::Added {
            old = old.map(|n| n + 1);
        }
        if tint != Tint::Removed {
            new = new.map(|n| n + 1);
        }
        lines.push(CodeLine {
            number,
            tint,
            text: text.to_string(),
            spans: Vec::new(),
        });
    }
    let skip = lines.len().saturating_sub(count);
    lines.drain(..skip);
    lines
}

/// The lines under an anchor, from the side it names. A head anchor includes
/// removed lines spliced between its range, as the editor shows them. A base
/// anchor reads the retained base text and tints changed/removed lines as
/// removed. At most `max` lines are returned, plus how many more there were.
pub fn anchored_lines(file: &LoadedFile, anchor: &Anchor, max: usize) -> (Vec<CodeLine>, usize) {
    if anchor.side == perch_core::Side::Left {
        return anchored_base_lines(file, anchor, max);
    }
    let Some((from, to)) = head_rows(file, anchor) else {
        return (Vec::new(), 0);
    };
    let text: Vec<&str> = file.buffer.text.lines().collect();
    let mut lines: Vec<CodeLine> = (from..=to).map(|d| head_row(file, &text, d)).collect();
    let more = lines.len().saturating_sub(max);
    lines.truncate(max);
    (lines, more)
}

/// The first and last of the buffer's rows a head anchor's lines span,
/// the removed lines between them among them.
fn head_rows(file: &LoadedFile, anchor: &Anchor) -> Option<(usize, usize)> {
    let first = anchor.start_line.saturating_sub(1) as usize;
    let last = anchor.line.saturating_sub(1) as usize;
    let from = file
        .buffer
        .iter_rows()
        .position(|r| r.head_line().is_some_and(|h| h >= first))?;
    let to = file
        .buffer
        .iter_rows()
        .rposition(|r| r.head_line().is_some_and(|h| h <= last))?;
    (from <= to).then_some((from, to))
}

/// One of the buffer's rows: a head line, or a removed line between two.
fn head_row(file: &LoadedFile, text: &[&str], d: usize) -> CodeLine {
    let (number, tint, spans) = match file.buffer.row(d) {
        Some(Row::Head { head_line, status }) => (
            Some(head_line + 1),
            match status {
                LineStatus::Unchanged => Tint::Plain,
                LineStatus::Added => Tint::Added,
                LineStatus::Modified => Tint::Modified,
            },
            file.head_spans.line(head_line),
        ),
        Some(Row::Deleted { base_line }) => (
            Some(base_line + 1),
            Tint::Removed,
            file.base_spans.line(base_line),
        ),
        None => (None, Tint::Plain, &[][..]),
    };
    CodeLine {
        number,
        tint,
        text: text.get(d).copied().unwrap_or_default().to_string(),
        spans: spans.to_vec(),
    }
}

fn anchored_base_lines(file: &LoadedFile, anchor: &Anchor, max: usize) -> (Vec<CodeLine>, usize) {
    let Some(base) = file.base_buffer.as_ref() else {
        return (Vec::new(), 0);
    };
    let text: Vec<&str> = base.text.lines().collect();
    let removed = removed_base_lines(file);
    let mut lines: Vec<CodeLine> = base_range(anchor, text.len())
        .map(|b| base_line(file, &text, &removed, b))
        .collect();
    let more = lines.len().saturating_sub(max);
    lines.truncate(max);
    (lines, more)
}

/// The base lines a base anchor names, cut to the `len` there are.
fn base_range(anchor: &Anchor, len: usize) -> Range<usize> {
    let first = anchor.start_line.min(anchor.line).saturating_sub(1) as usize;
    let last = anchor.start_line.max(anchor.line).saturating_sub(1) as usize;
    if first >= len {
        return 0..0;
    }
    first..last.min(len - 1) + 1
}

/// The base lines the change removes or changes.
fn removed_base_lines(file: &LoadedFile) -> std::collections::HashSet<usize> {
    file.buffer
        .iter_rows()
        .filter_map(|row| match row {
            Row::Deleted { base_line } => Some(base_line),
            Row::Head { .. } => None,
        })
        .collect()
}

fn base_line(
    file: &LoadedFile,
    text: &[&str],
    removed: &std::collections::HashSet<usize>,
    base_line: usize,
) -> CodeLine {
    CodeLine {
        number: Some(base_line + 1),
        tint: if removed.contains(&base_line) {
            Tint::Removed
        } else {
            Tint::Plain
        },
        text: text[base_line].to_string(),
        spans: file.base_spans.line(base_line).to_vec(),
    }
}

/// The column a line's `+` or `-` sits in, between its number and its
/// text, as GitHub sets a diff's lines.
const CODE_ROW_MARKER_WIDTH: f64 = 22.0;

floem::style_class!(CommentPlus);

/// A suggestion uses the same code rows as a snippet, but its proposed
/// line numbers are not places to start threads.
pub(crate) fn code_row(line: CodeLine) -> impl IntoView {
    let gutter = code_gutter(&line);
    code_row_with_gutter(line, gutter)
}

fn code_gutter(line: &CodeLine) -> Stack {
    let tint = line.tint;
    let number = line.number.map(|n| n.to_string()).unwrap_or_default();
    let marker = match tint {
        Tint::Plain => "",
        Tint::Added | Tint::Modified => "+",
        Tint::Removed => "-",
    };
    Stack::horizontal((
        Label::new(number).style(|s| {
            s.width(theme::CODE_ROW_NUMBER_WIDTH)
                .padding_right(10.0)
                .text_align(floem::text::Alignment::End)
                .font_family(theme::CODE_FONT_STACK.to_string())
                .font_size(theme::TEXT_BADGE)
                .color(theme::gutter_fg())
                .selectable(false)
                .pointer_events_none()
                .flex_shrink(0.0_f32)
        }),
        Label::new(marker).style(move |s| {
            s.width(CODE_ROW_MARKER_WIDTH)
                .padding_left(8.0)
                .font_family(theme::CODE_FONT_STACK.to_string())
                .font_size(theme::TEXT_BADGE)
                .color(tint.colors().1)
                .selectable(false)
                .pointer_events_none()
                .flex_shrink(0.0_f32)
        }),
    ))
    .style(|s| s.items_center().height_full().flex_shrink(0.0_f32))
}

fn code_row_with_gutter(line: CodeLine, gutter: impl IntoView + 'static) -> Stack {
    let tint = line.tint;
    let text = code_text(line.text, line.spans, tint);
    Stack::horizontal((gutter, text)).style(move |s| {
        let base = s
            .items_center()
            .width_full()
            .height(theme::CODE_ROW_HEIGHT)
            .padding_right(12.0);
        match tint.colors().0 {
            Some(bg) => base.background(bg),
            None => base,
        }
    })
}

/// A snippet on Conversation. A checkout's base-only snippet counts even
/// its unchanged lines on the left. A unified hunk counts only removals
/// there, regardless of which side its original thread was on.
struct Snippet {
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    path: String,
    side: Side,
    hunk_commit: Option<String>,
}

impl Snippet {
    fn open(&self, row: usize, number: u32, tint: Tint) {
        let state = self.state;
        // A second click must not discard a question already being written.
        if state.composer.with_untracked(Option::is_some)
            && !state.composer_draft.with_untracked(|d| d.trim().is_empty())
        {
            if let Some(id) = state.composer_box.get_untracked() {
                id.scroll_to(None);
                id.request_focus();
            } else if state.composer_in_code() {
                state.focus_code_composer();
            }
            return;
        }
        let side = if tint == Tint::Removed {
            Side::Left
        } else if self.hunk_commit.is_some() {
            Side::Right
        } else {
            self.side
        };
        let anchor = if let Some(commit) = &self.hunk_commit {
            Anchor {
                path: self.path.clone(),
                start_line: number,
                line: number,
                side,
                commit_sha: commit.clone(),
            }
        } else {
            let Some(file) = state.file(&self.path) else {
                return;
            };
            let line = (number - 1) as usize;
            let Some(anchor) = state.anchor_on(&file, side, line, line) else {
                return;
            };
            anchor
        };
        state.open_snippet_composer(
            anchor,
            SnippetLine {
                host_thread: self.thread_id.clone(),
                row,
                from_hunk: self.hunk_commit.is_some(),
            },
            threads::defaults(self.app),
        );
    }

    fn row(self: &Rc<Self>, index: usize, line: CodeLine) -> floem::AnyView {
        let Some(number) = line
            .number
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
        else {
            return code_row(line).into_any();
        };
        let tint = line.tint;
        let plus = Container::new(
            sidebar_glyph(SidebarIcon::Plus, theme::canvas).style(|s| s.size(12.0, 12.0)),
        )
        .class(CommentPlus)
        .debug_name("snippet-plus")
        .style(|s| {
            s.absolute()
                .inset_right(2.0)
                .size(16.0, 16.0)
                .items_center()
                .justify_center()
                .border_radius(3.0)
                .background(theme::accent())
                .pointer_events_none()
        });
        let gutter = Stack::horizontal((code_gutter(&line), plus))
            .debug_name("snippet-gutter")
            .style(|s| s.items_center().height_full().flex_shrink(0.0_f32));
        let snippet = self.clone();
        let button = on_press(gutter, move || snippet.open(index, number, tint))
            .style(|s| s.focus_visible(|s| s.class(CommentPlus, |s| s.flex())));
        code_row_with_gutter(line, button)
            .style(|s| {
                s.class(CommentPlus, |s| s.hide())
                    .hover(|s| s.class(CommentPlus, |s| s.flex()))
            })
            .into_any()
    }

    fn editor(&self, opening: u64) -> floem::AnyView {
        let state = self.state;
        let Some(c) = state
            .composer
            .get_untracked()
            .filter(|c| c.opening == opening)
        else {
            return Empty::new().into_any();
        };
        Container::new(threads::composer_view(
            self.app,
            state,
            self.backend.clone(),
            c,
            ThreadFace::Card,
        ))
        .style(|s| {
            s.width_full()
                .padding_horiz(theme::THREAD_INSET)
                .padding_vert(8.0)
        })
        .on_cleanup(move || {
            // Folding or filtering the snippet leaves the draft in
            // the page composer, still anchored to the same line.
            if state
                .composer
                .with_untracked(|c| c.as_ref().is_some_and(|c| c.opening == opening))
            {
                state.composer.update(|c| {
                    if let Some(c) = c {
                        c.snippet = None;
                    }
                });
            }
        })
        .into_any()
    }

    fn view(
        self,
        lines: Vec<CodeLine>,
        preview: usize,
        cut_again: Rc<Cell<bool>>,
    ) -> floem::AnyView {
        if lines.is_empty() {
            return Empty::new().into_any();
        }
        // Only the snippet watches the composer. Inserting the box keeps
        // the code rows in place, even in a long expanded range.
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum Entry {
            Line(usize),
            Editor(u64),
        }
        let state = self.state;
        let key = self.thread_id.clone();
        let expanded = Memo::new(move |_| state.anchor_expanded(&key));
        let host = self.thread_id.clone();
        let opening = Memo::new(move |_| {
            state.composer.with(|c| {
                let c = c.as_ref()?;
                let line = c.snippet.as_ref()?;
                (line.host_thread == host).then_some((line.row, c.opening))
            })
        });
        let shown = lines.len().min(preview);
        let more = lines.len() - shown;
        let snippet = Rc::new(self);
        let rows = snippet.clone();
        let code = dyn_stack(
            move || {
                let count = if expanded.get() { shown + more } else { shown };
                let mut entries: Vec<_> = (0..count).map(Entry::Line).collect();
                if let Some((row, opening)) = opening.get().filter(|(row, _)| *row < count) {
                    entries.insert(row + 1, Entry::Editor(opening));
                }
                entries
            },
            |entry| *entry,
            move |entry| match entry {
                Entry::Line(i) => rows.row(i, lines[i].clone()),
                Entry::Editor(opening) => rows.editor(opening),
            },
        )
        .style(|s| {
            s.flex_col()
                .width_full()
                .border_bottom(1.0)
                .border_color(theme::border())
        });
        if more == 0 {
            return code.into_any();
        }
        let toggle = more_row(more, expanded, move || {
            if expanded.get_untracked() {
                cut_again.set(true);
            }
            state.toggle_anchor_lines(&snippet.thread_id);
        });
        Stack::vertical((code, toggle))
            .style(|s| s.flex_col().width_full())
            .into_any()
    }
}

/// A line's text in the code font. Coloured by its spans, as the editor
/// colours it, unless it was removed: the editor dims removed code, and
/// so does a card. Rich text wraps, and a line must not; the clip is one
/// row tall, so only the first line shows.
fn code_text(text: String, spans: Vec<perch_syntax::Span>, tint: Tint) -> floem::AnyView {
    use floem::views::ClipExt;

    if spans.is_empty() || tint == Tint::Removed {
        return Label::new(text)
            .style(move |s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_BADGE)
                    .color(tint.colors().1)
                    .text_ellipsis()
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
            })
            .into_any();
    }
    // Laid out again when the appearance changes: the colours are in it.
    // `rich_text` runs the closure immediately inside an Effect and queues an
    // update before first layout, so an empty placeholder avoids shaping twice.
    floem::views::rich_text(
        String::new(),
        floem::text::AttrsList::new(floem::text::Attrs::new()),
        move || code_layout(&text, &spans),
    )
    .style(|s| s.width_full())
    .clip()
    .style(|s| {
        s.height(theme::CODE_ROW_HEIGHT)
            .flex_grow(1.0_f32)
            .min_width(0.0)
    })
    .into_any()
}

fn code_layout(text: &str, spans: &[perch_syntax::Span]) -> (String, floem::text::AttrsList) {
    use floem::text::{Attrs, AttrsList, LineHeightValue};

    let palette = theme::current_palette();
    let families = theme::code_font_families();
    let default = Attrs::new()
        .family(families)
        .font_size(theme::TEXT_BADGE)
        .weight(theme::weight_body())
        .color(theme::fg())
        .line_height(LineHeightValue::Pt(theme::CODE_ROW_HEIGHT as f32));
    let mut attrs = AttrsList::new(default.clone());
    for span in spans {
        let start = span.start_usize();
        let end = span.end_usize().min(text.len());
        if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
            attrs.add_span(
                start..end,
                default
                    .clone()
                    .color(theme::syntax_color_for(palette, span.capture_usize())),
            );
        }
    }
    (text.to_string(), attrs)
}

/// A clickable row under a truncated code snippet: shows how many lines
/// were left out and expands to reveal them all, or collapses back to the
/// preview cap.
pub(crate) fn more_row(
    more: usize,
    expanded: Memo<bool>,
    toggle: impl Fn() + 'static,
) -> impl IntoView {
    if more == 0 {
        return Empty::new().into_any();
    }
    let toggle: Rc<dyn Fn()> = Rc::new(toggle);
    let click = toggle.clone();
    let icon = Container::new(
        crate::ui::widgets::dynamic_sidebar_glyph(
            move || {
                if expanded.get() {
                    SidebarIcon::ChevronUp
                } else {
                    SidebarIcon::ChevronDown
                }
            },
            theme::fg_subtle,
        )
        .style(|s| {
            s.size(12.0, 12.0)
                .flex_shrink(0.0_f32)
                .pointer_events_none()
        }),
    )
    .style(|s| {
        s.width(CODE_ROW_MARKER_WIDTH)
            .items_center()
            .justify_center()
            .flex_shrink(0.0_f32)
            .pointer_events_none()
    });
    let label = Label::derived(move || {
        if expanded.get() {
            "Show less".to_string()
        } else {
            format!("Show {}", count_of(more, "more line", "more lines"))
        }
    })
    .style(|s| {
        s.font_size(theme::TEXT_SECTION)
            .color(theme::fg_muted())
            .selectable(false)
            .pointer_events_none()
    });
    Stack::horizontal((icon, label))
        .on_event_stop(el::Click, move |_, _| click())
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if matches!(key.code, Code::Enter | Code::Space) {
                toggle();
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .debug_name("thread-lines-more")
        .style(|s| {
            clickable(s)
                .items_center()
                .width_full()
                .height(24.0)
                .padding_left(theme::CODE_ROW_NUMBER_WIDTH)
                .border_bottom(1.0)
                .border_color(theme::border())
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .hover(|s| s.background(theme::canvas_hover()))
        })
        .into_any()
}

// ---------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------

/// One line, no card chrome: what was done to the pull request or the
/// issue. The dot sits where the cards' avatars do, and the text where
/// their logins do. `author` is who opened the pull request, for the
/// Opened line, which GitHub's timeline sends without an actor. `link` is
/// the pull request's or the issue's number and page, which the Opened
/// line names after "opened" and opens.
///
/// After the name come the event's own pieces: words, a label in its
/// colours, a commit in the code face, or a reference to open. A commit
/// on the head opens by itself, and a file its subject names opens on
/// Files. The words are linked text on one line, cut short with an
/// ellipsis when the row runs out, so a drag selects across the name, a
/// sha and a subject as it does across a comment's words; a label's chip
/// breaks the text, and the row is one passage so a drag runs on past
/// it. The line ends with when it happened, which is never cut.
pub fn event_row(
    app: AppState,
    state: ReviewState,
    event: PullEvent,
    author: Option<String>,
    link: Option<(u64, String)>,
) -> impl IntoView {
    let who = match &event.kind {
        // A commit is signed by a name out of git, which leads to a
        // profile only when GitHub tied it to an account.
        PullEventKind::Committed { login, .. } if !login.is_empty() => {
            Some(Name::Login(login.clone()))
        }
        PullEventKind::Committed { author, .. } if event.actor.is_empty() => {
            (!author.is_empty()).then(|| Name::Plain(author.clone()))
        }
        PullEventKind::Opened if event.actor.is_empty() => author.map(Name::Login),
        _ => (!event.actor.is_empty()).then(|| Name::Login(event.actor.clone())),
    };
    let color: fn() -> Color = match &event.kind {
        PullEventKind::Opened | PullEventKind::Reopened => theme::open,
        PullEventKind::Merged => theme::merged,
        PullEventKind::Closed => theme::closed,
        _ => theme::fg_subtle,
    };
    let at = event.at;
    // A memo, as a byline's time is, so a tick of `now` that leaves the
    // words alone does not lay the line out again.
    let ago = Memo::new(move |_| timefmt::relative(at, app.now.get()));
    let pieces = event_pieces(&event);
    let number = link.filter(|_| event.kind == PullEventKind::Opened);
    let refs = crate::review::code_refs::Refs::of(state);
    // What the line says and where its links go, which changes as the
    // checkout's commits and its file listing land.
    let parts_refs = refs.clone();
    let parts =
        Memo::new(move |_| event_parts(state, parts_refs.as_ref(), who.as_ref(), &pieces, &number));
    // A card's padding and half an avatar puts the dot under the byline
    // avatars; the text then starts where their logins do.
    let dot_left = theme::CARD_PADDING + theme::CARD_AVATAR / 2.0 - theme::EVENT_DOT / 2.0;
    let text_gap = theme::CARD_AVATAR / 2.0 - theme::EVENT_DOT / 2.0 + 9.0;
    Stack::horizontal((
        Empty::new().style(move |s| {
            s.size(theme::EVENT_DOT, theme::EVENT_DOT)
                .border_radius(theme::EVENT_DOT / 2.0)
                .background(color())
                .flex_shrink(0.0_f32)
                .margin_right(text_gap)
        }),
        crate::review::linked_text::passage(
            dyn_container(
                move || parts.get(),
                move |parts| event_line(state, refs.as_ref(), parts),
            )
            .style(|s| s.min_width(0.0)),
        ),
        Label::derived(move || ago.get()).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .margin_left(4.0)
                .flex_shrink(0.0_f32)
        }),
    ))
    .style(move |s| {
        s.items_center()
            .width_full()
            .height(theme::EVENT_HEIGHT)
            .padding_left(dot_left)
            .padding_right(theme::CARD_PADDING)
    })
}

/// How a run of an event's line is set.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Face {
    /// The line's words.
    Muted,
    /// A file a subject names.
    Plain,
    /// A name, a reference's slug, the number Opened names.
    Strong,
    /// A sha.
    Code,
}

/// Where a run of an event's line goes when it is clicked.
#[derive(Debug, Clone, PartialEq)]
enum Goes {
    /// A page in the browser: a person's, or the pull request's.
    Browser(String),
    /// An address, which a pull request or an issue opens in Perch.
    Url(String),
    /// A commit on the head: on Files when the checkout has it, else on
    /// GitHub.
    Commit(String),
    File(crate::review::code_refs::FileLink),
}

#[derive(Debug, Clone, PartialEq)]
struct Run {
    text: String,
    face: Face,
    goes: Option<Goes>,
}

impl Run {
    fn new(text: impl Into<String>, face: Face, goes: Option<Goes>) -> Self {
        Run {
            text: text.into(),
            face,
            goes,
        }
    }
}

/// An event's line between its labels' chips: runs of text, or a chip.
#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(Vec<Run>),
    Chip(perch_core::Label),
}

/// The line's parts: the name, the pieces a space apart, and the number
/// Opened names. A commit is a link only where it opens, and a file only
/// where the listing has it, so both are read here, tracked.
fn event_parts(
    state: ReviewState,
    refs: Option<&crate::review::code_refs::Refs>,
    who: Option<&Name>,
    pieces: &[Piece],
    number: &Option<(u64, String)>,
) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut text: Vec<Run> = Vec::new();
    let add = |text: &mut Vec<Run>, runs: Vec<Run>| {
        if !text.is_empty() {
            text.push(Run::new(" ", Face::Muted, None));
        }
        text.extend(runs);
    };
    match who {
        Some(Name::Login(login)) => add(
            &mut text,
            vec![Run::new(login.clone(), Face::Strong, {
                let app: Option<AppState> = floem::reactive::Context::get();
                let repo = app.and_then(|a| a.review_repo(state));
                crate::ui::widgets::profile_url_for(app, repo.as_ref(), login).map(Goes::Browser)
            })],
        ),
        Some(Name::Plain(name)) => add(&mut text, vec![Run::new(name.clone(), Face::Strong, None)]),
        None => {}
    }
    for piece in pieces.iter().filter(|piece| !piece.text().is_empty()) {
        let runs = match piece {
            Piece::Text(words) => vec![Run::new(words.clone(), Face::Muted, None)],
            Piece::Label(label) => {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.push(Part::Chip(label.clone()));
                continue;
            }
            Piece::Sha(sha) => vec![Run::new(short_sha(sha), Face::Code, None)],
            Piece::Commit(sha) => {
                let on_head = state
                    .commits
                    .with(|commits| commits.iter().any(|c| c.sha == *sha));
                let opens = on_head || pull_url(state).is_some();
                vec![Run::new(
                    short_sha(sha),
                    Face::Code,
                    opens.then(|| Goes::Commit(sha.clone())),
                )]
            }
            Piece::Subject(subject) => match refs {
                Some(refs) => {
                    refs.track_files();
                    crate::review::timeline::subject_runs(subject, |word| {
                        refs.file(&crate::review::code_refs::written_place(word)?)
                    })
                    .into_iter()
                    .map(|(words, file)| match file {
                        Some(file) => Run::new(words, Face::Plain, Some(Goes::File(file))),
                        None => Run::new(words, Face::Muted, None),
                    })
                    .collect()
                }
                None => vec![Run::new(subject.clone(), Face::Muted, None)],
            },
            Piece::Reference(reference) => {
                // A reference GitHub sent without a link is still a line;
                // it just does not promise to open.
                let goes = Some(reference.html_url.clone())
                    .filter(|url| !url.is_empty())
                    .map(Goes::Url);
                let mut runs = vec![Run::new(
                    reference.slug(state.forge_kind()),
                    Face::Strong,
                    goes.clone(),
                )];
                if !reference.title.is_empty() {
                    runs.push(Run::new(" ", Face::Muted, goes.clone()));
                    runs.push(Run::new(reference.title.clone(), Face::Muted, goes));
                }
                runs
            }
        };
        add(&mut text, runs);
    }
    if let Some((number, url)) = number {
        add(
            &mut text,
            vec![Run::new(
                (if state.issue.with(Option::is_some) {
                    perch_core::ItemKind::Issue
                } else {
                    perch_core::ItemKind::PullRequest
                })
                .reference(state.forge_kind(), *number),
                Face::Strong,
                Some(Goes::Browser(url.clone())),
            )],
        );
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    parts
}

/// An event's parts, side by side, the text cut short before the chips.
fn event_line(
    state: ReviewState,
    refs: Option<&crate::review::code_refs::Refs>,
    parts: Vec<Part>,
) -> floem::AnyView {
    Stack::horizontal_from_iter(parts.into_iter().map(|part| {
        match part {
            Part::Text(runs) => event_text(state, refs, runs),
            Part::Chip(label) => crate::review::summary::label_chip(label.name, label.color)
                .style(|s| s.flex_shrink(0.0_f32))
                .into_any(),
        }
    }))
    .style(|s| s.items_center().gap(4.0).min_width(0.0))
    .into_any()
}

/// Runs of an event's line as one line of linked text. Runs side by side
/// that go to the same place, a reference's slug and title, are one link.
fn event_text(
    state: ReviewState,
    refs: Option<&crate::review::code_refs::Refs>,
    runs: Vec<Run>,
) -> floem::AnyView {
    let mut text = String::new();
    let mut faces: Vec<(std::ops::Range<usize>, Face)> = Vec::new();
    let mut links: Vec<(std::ops::Range<usize>, Goes)> = Vec::new();
    for run in runs {
        let range = text.len()..text.len() + run.text.len();
        text.push_str(&run.text);
        faces.push((range.clone(), run.face));
        let Some(goes) = run.goes else { continue };
        match links.last_mut() {
            Some((last, to)) if last.end == range.start && *to == goes => last.end = range.end,
            _ => links.push((range, goes)),
        }
    }
    let links = links
        .into_iter()
        .map(|(range, goes)| (range, event_target(state, refs, goes)))
        .collect();
    crate::review::linked_text::linked_line(text, links, move || (event_attrs(&faces), Vec::new()))
        .style(|s| s.min_width(0.0))
        .into_any()
}

/// What a click on a run that `goes` somewhere does, and its tip.
fn event_target(
    state: ReviewState,
    refs: Option<&crate::review::code_refs::Refs>,
    goes: Goes,
) -> crate::review::linked_text::Target {
    use crate::review::linked_text::Target;
    use crate::ui::link_preview::Preview;
    match goes {
        Goes::Browser(url) => Target::Local {
            tip: url.clone(),
            link: Some(url.clone()),
            open: Rc::new(move |_| open_in_browser(&url)),
            preview: None,
        },
        Goes::Url(url) => Target::Url(url),
        Goes::Commit(sha) => {
            // The commit on GitHub, which Copy Link copies even when a
            // click shows it here.
            let link = floem::reactive::Effect::untrack(|| commit_url(state, &sha));
            let tip = match &link {
                Some(link) if !has_commit(state, &sha) => link.clone(),
                _ => sha.clone(),
            };
            let repo = state
                .item
                .with_untracked(|i| i.as_ref().map(|i| i.subject_repo().clone()));
            let preview = repo.map(|repo| Preview::Commit {
                state: Rc::new(state),
                repo,
                sha: sha.clone(),
                url: link.clone(),
            });
            Target::Local {
                tip,
                open: Rc::new(move |open_in| open_commit(state, &sha, open_in)),
                link,
                preview,
            }
        }
        Goes::File(link) => match refs {
            Some(refs) => refs.file_target(link),
            // A file is only ever found through `refs`.
            None => Target::Url(String::new()),
        },
    }
}

/// The attributes of an event's text: the line's words, muted, and each
/// run's own face over them.
fn event_attrs(faces: &[(std::ops::Range<usize>, Face)]) -> floem::text::AttrsList {
    use floem::text::{Attrs, AttrsList};
    let fg = theme::fg();
    let fg_muted = theme::fg_muted();
    let prose = theme::font_families();
    let code = theme::code_font_families();
    let weight_body = theme::weight_body();
    let weight_emphasis = theme::weight_emphasis();
    let words = || {
        Attrs::new()
            .family(prose)
            .font_size(theme::TEXT_META)
            .weight(weight_body)
            .color(fg_muted)
    };
    let mut list = AttrsList::new(words());
    for (range, face) in faces {
        let attrs = match face {
            Face::Muted => continue,
            Face::Plain => words().color(fg),
            Face::Strong => words().color(fg).weight(weight_emphasis),
            Face::Code => Attrs::new()
                .family(code)
                .font_size(theme::PROSE_CODE_FONT_SIZE)
                .weight(weight_body)
                .color(fg_muted),
        };
        list.add_span(range.clone(), attrs);
    }
    list
}

/// How far a press on a sha moves before it is a drag that selects and
/// not a click that opens, in logical pixels: a label's own.
const SHA_DRAG_SLOP: f64 = 2.0;

/// A sha that opens its commit on a click and can still be dragged over
/// to copy: a press that moves past the slop selects, and its release
/// opens nothing. Its style has to say `selectable(true)` after
/// `underlined_link`, which turns selection off.
fn sha_link(label: Label, open: impl Fn(OpenIn) + 'static) -> Label {
    let pressed_at = Rc::new(Cell::new(None));
    let dragged = Rc::new(Cell::new(false));
    let (down_at, moved_from, up_at) = (pressed_at.clone(), pressed_at.clone(), pressed_at);
    let (down_dragged, moved) = (dragged.clone(), dragged.clone());
    label
        .on_event_cont(el::PointerDown, move |_, e: &PointerButtonEvent| {
            down_at.set(Some(e.state.logical_point()));
            down_dragged.set(false);
        })
        .on_event_cont(el::PointerMove, move |_, update| {
            if moved_from
                .get()
                .is_some_and(|from| from.distance(update.current.logical_point()) > SHA_DRAG_SLOP)
            {
                moved.set(true);
            }
        })
        .on_event_cont(el::PointerUp, move |_, _| up_at.set(None))
        .on_event_stop(el::Click, move |cx, _| {
            if !dragged.replace(false) {
                open(OpenIn::for_click(cx));
            }
        })
}

/// Whether the checkout has a commit, so Files can show it by itself.
fn has_commit(state: ReviewState, sha: &str) -> bool {
    state
        .commits
        .with_untracked(|commits| commits.iter().any(|c| c.sha == sha))
}

/// The pull request's page, which shows a head commit as one of its own.
/// A bare branch has none, and its commits are all in the checkout.
fn pull_url(state: ReviewState) -> Option<String> {
    state
        .pull_request
        .with(|p| p.as_ref().map(|p| p.html_url.clone()))
        .filter(|url| !url.is_empty())
}

fn commit_url(state: ReviewState, sha: &str) -> Option<String> {
    if sha.is_empty() || !sha.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let (repo, number, fallback) = state.pull_request.with(|p| {
        p.as_ref()
            .map(|p| (p.repo.clone(), p.number, p.html_url.clone()))
    })?;
    let subject =
        perch_core::SubjectKey::new(repo.clone(), perch_core::ItemKind::PullRequest, number);
    state
        .target_web_url(
            &repo,
            &perch_forge::WebUrlTarget::PullCommit {
                subject,
                sha: sha.to_owned(),
            },
        )
        .or_else(|| {
            let pull = fallback.trim_end_matches('/');
            (!pull.is_empty()).then(|| pull.to_owned())
        })
}

/// Open a head commit: on Files, as the one commit's changes, when the
/// checkout has it, and else under the pull request on GitHub.
fn open_commit(state: ReviewState, sha: &str, open_in: OpenIn) {
    if state.show_commit(sha, open_in) {
        return;
    }
    if let Some(url) = floem::reactive::Effect::untrack(|| commit_url(state, sha)) {
        open_in_browser(&url);
    }
}

// ---------------------------------------------------------------------
// The thread card
// ---------------------------------------------------------------------

/// A thread on Conversation, as github.com's Conversation draws one: a
/// box headed by the chevron that folds it, the file it is on, Outdated,
/// and Show resolved or Hide resolved on one that is resolved; under the
/// header the lines it is on, its comments, the Follow up bar and the
/// foot with Resolve conversation. A resolved thread is folded to its
/// header, as it arrives on github.com, and Resolve folds one; so is a
/// fixed or dismissed finding's, with Show resolved to open it.
pub fn thread_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    thread: CommentThread,
) -> impl IntoView {
    let origin = thread.origin;
    let folded = {
        let id = thread.id.clone();
        Memo::new(move |_| state.is_folded(&id))
    };
    let hunk = thread
        .messages
        .first()
        .filter(|m| m.from_github())
        .and_then(|m| m.diff_hunk.clone());
    let header = thread_header(app, state, backend.clone(), open_file, &thread, folded);
    let body = dyn_container(
        move || folded.get(),
        move |folded| {
            if folded {
                return Empty::new().into_any();
            }
            let thread = thread.clone();
            Stack::vertical((
                match thread.anchor.clone() {
                    Some(anchor) => anchor_block(
                        app,
                        state,
                        backend.clone(),
                        thread.id.clone(),
                        anchor,
                        thread.outdated,
                        hunk.clone(),
                    )
                    .into_any(),
                    None => Empty::new().into_any(),
                },
                threads::notices(app, state, backend.clone(), &thread, ThreadFace::Card),
                threads::messages_view(
                    app,
                    state,
                    backend.clone(),
                    thread.id.clone(),
                    ThreadFace::Card,
                ),
                other_reviews(
                    app,
                    state,
                    backend.clone(),
                    thread.id.clone(),
                    ThreadFace::Card,
                ),
                threads::follow_up(
                    app,
                    state,
                    backend.clone(),
                    thread.id.clone(),
                    ThreadFace::Card,
                ),
            ))
            .style(|s| s.flex_col().width_full())
            .into_any()
        },
    )
    .style(|s| s.width_full());
    Stack::vertical((header, body)).style(move |s| {
        threads::thread_frame(s, origin, ThreadFace::Card, false)
            .flex_col()
            .width_full()
            .border_radius(theme::CARD_RADIUS)
    })
}

/// The Conversation thread header shows a file link only for anchored
/// threads. The chevron, badges and thread controls also appear on
/// threads about the whole item.
fn thread_header(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    thread: &CommentThread,
    folded: Memo<bool>,
) -> impl IntoView {
    let origin = thread.origin;
    let location = match thread.anchor.clone() {
        Some(anchor) => path_link(state, open_file, anchor).into_any(),
        None => absent(),
    };
    let (chevron_id, toggle_id, open_id) =
        (thread.id.clone(), thread.id.clone(), thread.id.clone());
    Stack::horizontal((
        threads::chevron_button(
            move || !folded.get(),
            theme::THREAD_HEADER_BUTTON,
            16.0,
            move || state.toggle_fold(&chevron_id),
        ),
        header_severity(app, state, thread),
        location,
        threads::test_code_pill(state, thread.id.clone()),
        threads::outdated_pill(thread.outdated),
        threads::local_chip(!thread.is_github_bound()),
        crate::review::run_view::running_mark(state, thread.id.clone()),
        Stack::horizontal((
            header_review(app, state, backend, thread)
                .style(move |s| s.apply_if(folded.get(), |s| s.hide())),
            threads::resolved_toggle(
                state,
                thread.id.clone(),
                move || folded.get(),
                ThreadFace::Card,
                move || state.toggle_fold(&toggle_id),
            ),
            threads::thread_menu(state, thread, theme::THREAD_MENU, move || {
                if state.is_folded(&open_id) {
                    state.toggle_fold(&open_id);
                }
            })
            .style(|s| s.margin_left(4.0)),
        ))
        .style(header_controls),
    ))
    .debug_name("thread-header")
    .style(move |s| {
        s.items_center()
            .width_full()
            .flex_wrap(FlexWrap::Wrap)
            .padding(theme::THREAD_HEADER_PADDING)
            .apply_if(!folded.get(), |s| {
                threads::open_header(s, origin, theme::CARD_RADIUS)
            })
    })
}

// ---------------------------------------------------------------------
// Grouped file card (consecutive anchored threads on the same file)
// ---------------------------------------------------------------------

/// Threads sharing an anchor end line (and side/outdated state) so they
/// sit together beneath one code snippet inside a grouped file card.
#[derive(Debug, Clone)]
pub(crate) struct AnchorCluster {
    pub(crate) side: perch_core::Side,
    pub(crate) outdated: bool,
    /// 1-based inclusive end line shared by the cluster's anchors.
    pub(crate) end_line: u32,
    /// 1-based inclusive minimum start line across the cluster's anchors.
    pub(crate) min_start_line: u32,
    pub(crate) threads: Vec<CommentThread>,
}

impl AnchorCluster {
    fn shares_line_numbers_with(&self, other: &Self) -> bool {
        !self.outdated && !other.outdated && self.side == other.side
    }
}

/// A divider between anchor clusters in a grouped file card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FileDivider {
    /// `count` lines hidden before the next snippet or folded anchor.
    HiddenLines { count: usize, next_line: usize },
    /// A boundary with no gap to count, or between different versions.
    Break {
        label: Option<&'static str>,
        next_line: usize,
    },
}

impl FileDivider {
    /// Separate a folded anchor or an independent diff hunk from the
    /// previous section, even when their ranges touch or overlap.
    fn between(prev: &AnchorCluster, end: u32, next: &AnchorCluster, start: u32) -> Self {
        let next_line = start as usize;
        let label = if next.outdated {
            (!prev.outdated).then_some("Outdated")
        } else if prev.shares_line_numbers_with(next) {
            if start > end.saturating_add(1) {
                return Self::HiddenLines {
                    count: (start - end - 1) as usize,
                    next_line,
                };
            }
            None
        } else {
            (next.side == perch_core::Side::Left).then_some("Base")
        };
        Self::Break { label, next_line }
    }
}

/// One cluster's code block, or just its divider when folded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnippetBlock {
    /// The revision the displayed hunk counts in, or `None` for lines
    /// from the loaded file.
    hunk_commit: Option<String>,
    pub(crate) lines: Vec<CodeLine>,
    /// Lines shown before expanding with [`more_row`], including any
    /// context bridging the gap from the previous cluster.
    preview: usize,
    pub(crate) divider: Option<FileDivider>,
}

/// Groups already-ordered threads on one file into anchor clusters sharing
/// `(outdated, side, end_line)`.
pub(crate) fn cluster_threads(threads: Vec<CommentThread>) -> Vec<AnchorCluster> {
    let mut clusters: Vec<AnchorCluster> = Vec::new();
    for thread in threads {
        let Some(anchor) = thread.anchor.as_ref() else {
            continue;
        };
        let start = anchor.start_line.min(anchor.line);
        let end = anchor.start_line.max(anchor.line);
        let side = anchor.side;
        let outdated = thread.outdated;
        if let Some(last) = clusters
            .last_mut()
            .filter(|c| c.outdated == outdated && c.side == side && c.end_line == end)
        {
            last.min_start_line = last.min_start_line.min(start);
            last.threads.push(thread);
        } else {
            clusters.push(AnchorCluster {
                side,
                outdated,
                end_line: end,
                min_start_line: start,
                threads: vec![thread],
            });
        }
    }
    clusters
}

/// A thread's fallback GitHub diff hunk tail, if it has one.
fn thread_hunk_lines(thread: &CommentThread) -> Option<Vec<CodeLine>> {
    thread
        .messages
        .first()
        .filter(|m| m.from_github())
        .and_then(|m| m.diff_hunk.as_deref())
        .map(|h| hunk_tail(h, theme::HUNK_LINES))
        .filter(|h| !h.is_empty())
}

/// Natural 1-based start line for a thread's snippet window from a loaded
/// file (matching `anchor_block`: a single-line GitHub comment gets
/// `HUNK_LINES` context above it).
fn natural_window_start(anchor: &Anchor, has_hunk: bool) -> u32 {
    if has_hunk && anchor.start_line == anchor.line {
        anchor
            .line
            .saturating_sub(theme::HUNK_LINES as u32 - 1)
            .max(1)
    } else {
        anchor.start_line.min(anchor.line)
    }
}

/// Plans the code snippets and collapsed-lines dividers for each cluster in
/// a grouped file card. A run of folded rows keeps a divider after an open
/// thread but shows no code. Nearby open snippets continue without a divider,
/// mirroring Code's folded mode.
pub(crate) fn plan_snippets(
    clusters: &[AnchorCluster],
    open_flags: &[Vec<bool>],
    file: Option<&LoadedFile>,
    at_head: bool,
) -> Vec<Option<SnippetBlock>> {
    struct ShownCode<'a> {
        cluster: &'a AnchorCluster,
        from_file: bool,
        end_line: u32,
        truncated: bool,
        intervening_end: Option<u32>,
    }

    let mut out = Vec::with_capacity(clusters.len());
    let mut prev: Option<ShownCode> = None;
    // An open thread can precede a folded row even before its file loads.
    let mut last_open: Option<&AnchorCluster> = None;

    for (ci, cluster) in clusters.iter().enumerate() {
        let flags = open_flags.get(ci);
        let open_threads: Vec<&CommentThread> = cluster
            .threads
            .iter()
            .enumerate()
            .filter(|(ti, _)| flags.and_then(|f| f.get(*ti).copied()).unwrap_or(true))
            .map(|(_, t)| t)
            .collect();

        if open_threads.is_empty() {
            if let Some(prev) = prev.as_mut() {
                if prev.cluster.shares_line_numbers_with(cluster) {
                    prev.intervening_end = Some(
                        prev.intervening_end
                            .map_or(cluster.end_line, |e| e.max(cluster.end_line)),
                    );
                }
            }
            out.push(last_open.take().map(|open| SnippetBlock {
                hunk_commit: None,
                lines: Vec::new(),
                preview: 0,
                divider: Some(FileDivider::between(
                    open,
                    open.end_line,
                    cluster,
                    cluster.min_start_line,
                )),
            }));
            continue;
        }
        last_open = Some(cluster);

        let hunks: Vec<Option<Vec<CodeLine>>> =
            open_threads.iter().map(|t| thread_hunk_lines(t)).collect();
        let all_have_hunk = hunks.iter().all(Option::is_some);
        let from_file = !all_have_hunk || (!cluster.outdated && at_head);
        let file_for_cluster =
            file.filter(|f| from_file && (!all_have_hunk || f.scope == perch_git::Scope::Branch));

        if let Some(file) = file_for_cluster {
            let nat_start = open_threads
                .iter()
                .zip(hunks.iter())
                .filter_map(|(t, h)| {
                    t.anchor
                        .as_ref()
                        .map(|a| natural_window_start(a, h.is_some()))
                })
                .min()
                .unwrap_or(cluster.min_start_line);
            let nat_end = cluster.end_line;

            let (fetch_start, fetch_end, max_lines, divider) = match &prev {
                None => (nat_start, nat_end, theme::ANCHOR_LINES, None),
                Some(p) if p.from_file && p.cluster.shares_line_numbers_with(cluster) => {
                    if !p.truncated && nat_start <= p.end_line.saturating_add(1) {
                        let start = p.end_line.saturating_add(1).min(nat_end);
                        (start, nat_end, theme::ANCHOR_LINES, None)
                    } else if !p.truncated
                        && p.intervening_end.is_none()
                        && nat_start.saturating_sub(p.end_line).saturating_sub(1) as usize
                            <= 2 * crate::review::doc::CONTEXT_LINES
                    {
                        let gap = nat_start.saturating_sub(p.end_line).saturating_sub(1) as usize;
                        (
                            p.end_line.saturating_add(1),
                            nat_end,
                            gap + theme::ANCHOR_LINES,
                            None,
                        )
                    } else {
                        let base_end = p.intervening_end.unwrap_or(p.end_line);
                        let divider = if nat_start > base_end.saturating_add(1) {
                            Some(FileDivider::HiddenLines {
                                count: (nat_start - base_end - 1) as usize,
                                next_line: nat_start as usize,
                            })
                        } else {
                            None
                        };
                        let start = if p.truncated && nat_start <= p.end_line {
                            p.end_line.saturating_add(1).min(nat_end)
                        } else {
                            nat_start
                        };
                        (start, nat_end, theme::ANCHOR_LINES, divider)
                    }
                }
                Some(p) => {
                    let label = if cluster.outdated {
                        (!p.cluster.outdated).then_some("Outdated")
                    } else if cluster.side == perch_core::Side::Left {
                        Some("Base")
                    } else {
                        None
                    };
                    (
                        nat_start,
                        nat_end,
                        theme::ANCHOR_LINES,
                        Some(FileDivider::Break {
                            label,
                            next_line: nat_start as usize,
                        }),
                    )
                }
            };

            let fetch_anchor = Anchor {
                path: file.path.clone(),
                start_line: fetch_start,
                line: fetch_end,
                side: cluster.side,
                commit_sha: String::new(),
            };
            let (lines, _) = anchored_lines(file, &fetch_anchor, usize::MAX);
            if lines.is_empty() {
                out.push(None);
            } else {
                prev = Some(ShownCode {
                    cluster,
                    from_file: true,
                    end_line: fetch_end,
                    truncated: lines.len() > max_lines,
                    intervening_end: None,
                });
                out.push(Some(SnippetBlock {
                    hunk_commit: None,
                    lines,
                    preview: max_lines,
                    divider,
                }));
            }
        } else if let Some((thread, lines)) = open_threads
            .into_iter()
            .zip(hunks)
            .find_map(|(thread, hunk)| Some((thread, hunk?)))
        {
            let first_num = lines.iter().find_map(|l| l.number);
            let last_num = lines.iter().rev().find_map(|l| l.number);
            let next_start = first_num
                .map(|n| n as u32)
                .unwrap_or(cluster.min_start_line);
            let divider = prev.as_ref().map(|p| {
                FileDivider::between(
                    p.cluster,
                    p.intervening_end.unwrap_or(p.end_line),
                    cluster,
                    next_start,
                )
            });
            prev = Some(ShownCode {
                cluster,
                from_file: false,
                end_line: last_num.map(|n| n as u32).unwrap_or(cluster.end_line),
                truncated: false,
                intervening_end: None,
            });
            out.push(Some(SnippetBlock {
                hunk_commit: thread.anchor.as_ref().map(|a| a.commit_sha.clone()),
                preview: lines.len(),
                lines,
                divider,
            }));
        } else {
            out.push(None);
        }
    }

    out
}

/// Consecutive anchored threads on one file, shown in a single file card
/// mirroring Code's folded mode: one file header, top-to-bottom code
/// snippets separated by collapsed-lines dividers, and each thread in its
/// own inset box beneath its lines.
pub(super) fn file_threads_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    group: FileThreads,
) -> impl IntoView {
    let FileThreads {
        path,
        threads,
        total,
        fold_key: group_key,
    } = group;
    let all_local = threads
        .iter()
        .all(|t| t.origin == perch_core::ThreadOrigin::Local);
    let thread_count = if threads.len() == total {
        count_of(total, "comment", "comments")
    } else {
        format!("{} of {total} comments", threads.len())
    };
    let thread_ids: Vec<String> = threads.iter().map(|t| t.id.clone()).collect();
    let first_anchor = threads
        .iter()
        .find_map(|t| t.anchor.clone())
        .unwrap_or(Anchor {
            path: path.clone(),
            start_line: 1,
            line: 1,
            side: perch_core::Side::Right,
            commit_sha: String::new(),
        });

    let all_settled = {
        let ids = thread_ids.clone();
        Memo::new(move |_| !ids.is_empty() && ids.iter().all(|id| state.is_settled(id)))
    };
    let has_composer = {
        let ids = thread_ids.clone();
        Memo::new(move |_| {
            !state.composer_in_code()
                && state.composer.with(|c| {
                    c.as_ref()
                        .and_then(|c| c.thread_id.as_deref())
                        .is_some_and(|id| ids.iter().any(|t| t == id))
                })
        })
    };
    let file_folded = {
        let key = group_key.clone();
        let ids = thread_ids.clone();
        Memo::new(move |_| state.is_file_group_folded(&key, &ids))
    };

    // Unfold the file card whenever a composer opens on one of its threads.
    {
        let key = group_key.clone();
        floem::reactive::Effect::new(move |_| {
            if has_composer.get() {
                state.unfold_file_group(&key);
            }
        });
    }

    // Unfold the file card (and target thread if settled and folded) when a
    // notification, review popover, or direct focus targets a thread inside it.
    {
        let ids = thread_ids.clone();
        let key = group_key.clone();
        floem::reactive::Effect::new(move |_| {
            let Some(crate::review::doc::CardId::Thread(target)) = state.pending_focus_card.get()
            else {
                return;
            };
            if ids.iter().any(|id| id == &target) {
                if floem::reactive::Effect::untrack(|| {
                    state.is_settled(&target) && state.is_folded(&target)
                }) {
                    state.toggle_fold(&target);
                }
                state.unfold_file_group(&key);
            }
        });
    }
    {
        let ids = thread_ids.clone();
        let key = group_key.clone();
        floem::reactive::Effect::new(move |first: Option<()>| {
            let asked = state.focus_card.get();
            if first.is_none() {
                return;
            }
            let Some(crate::review::doc::CardId::Thread(target)) = asked else {
                return;
            };
            if ids.iter().any(|id| id == &target) {
                let was_folded = file_folded.get_untracked();
                if was_folded
                    && floem::reactive::Effect::untrack(|| {
                        state.is_settled(&target) && state.is_folded(&target)
                    })
                {
                    state.toggle_fold(&target);
                }
                state.unfold_file_group(&key);
                if was_folded {
                    state
                        .pending_focus_card
                        .set(Some(crate::review::doc::CardId::Thread(target)));
                }
            }
        });
    }

    let clusters = Rc::new(cluster_threads(threads));
    let at_head = Memo::new(move |_| {
        let checkout = state.item.with(|i| {
            i.as_ref()
                .and_then(|i| i.checkout.as_ref())
                .map(|c| c.head_sha.clone())
        });
        let pr = state
            .pull_request
            .with(|p| p.as_ref().map(|p| p.head_sha.clone()));
        checkout.is_some() && checkout == pr && state.stale_head.with(Option::is_none)
    });
    let file_version = {
        let path = path.clone();
        Memo::new(move |_| {
            state
                .files
                .with(|m| m.get(&path).map(|f| (f.blob.clone(), f.scope.clone())))
        })
    };

    // Load the file once for the whole group if any cluster needs lines
    // from the checkout.
    {
        let path = path.clone();
        let clusters = clusters.clone();
        let backend = backend.clone();
        let needs_file = move || {
            let head = at_head.get();
            clusters.iter().any(|c| {
                let all_have_hunk = c.threads.iter().all(|t| thread_hunk_lines(t).is_some());
                !all_have_hunk || (!c.outdated && head)
            })
        };
        floem::reactive::Effect::new(move |asked: Option<bool>| {
            if asked == Some(true) || state.files_pending.with(Option::is_some) {
                return asked.unwrap_or(false);
            }
            if !needs_file() {
                return false;
            }
            if state.begin_load(&path) {
                backend.open_file(&path);
            }
            true
        });
    }

    let header = file_threads_header(
        state,
        open_file.clone(),
        first_anchor,
        thread_count,
        all_local,
        thread_ids.clone(),
        group_key.clone(),
        file_folded,
        all_settled,
    );

    let body_path = path.clone();
    let body_clusters = clusters.clone();
    let body = dyn_container(
        move || file_folded.get(),
        move |folded| {
            if folded {
                return Empty::new().into_any();
            }
            let snippets = {
                let clusters = body_clusters.clone();
                let path = body_path.clone();
                Memo::new(move |_| {
                    let _version = file_version.get();
                    let head = at_head.get();
                    let open_flags: Vec<Vec<bool>> = clusters
                        .iter()
                        .map(|c| c.threads.iter().map(|t| !state.is_folded(&t.id)).collect())
                        .collect();
                    let file = state.files.with_untracked(|m| m.get(&path).cloned());
                    plan_snippets(&clusters, &open_flags, file.as_deref(), head)
                })
            };

            let sections: Vec<floem::AnyView> = body_clusters
                .iter()
                .enumerate()
                .map(|(ci, cluster)| {
                    let snippet =
                        Memo::new(move |_| snippets.with(|all| all.get(ci).cloned().flatten()));
                    let has_block = Memo::new(move |_| snippet.with(Option::is_some));
                    let expand_key = cluster
                        .threads
                        .first()
                        .map(|t| t.id.clone())
                        .unwrap_or_default();
                    // A divider or a truncated preview may leave the
                    // anchor out. Keep its jump until the line is visible.
                    let end = cluster.end_line as usize;
                    let key = expand_key.clone();
                    let beside_line = Memo::new(move |_| {
                        snippet.with(|block| {
                            block.as_ref().is_some_and(|block| {
                                (block.lines.len() <= block.preview || state.anchor_expanded(&key))
                                    && block.lines.last().and_then(|line| line.number) == Some(end)
                            })
                        })
                    });
                    let snippet_path = body_path.clone();
                    let snippet_open = open_file.clone();
                    let side = cluster.side;
                    let snippet_backend = backend.clone();
                    let cut_again = Rc::new(Cell::new(false));
                    let asked = cut_again.clone();
                    let snippet_view = dyn_container(
                        move || snippet.get(),
                        move |block| match block {
                            Some(block) => {
                                let has_divider = block.divider.is_some();
                                let divider = match block.divider {
                                    Some(divider) => file_divider_row(
                                        state,
                                        snippet_open.clone(),
                                        snippet_path.clone(),
                                        side == Side::Left,
                                        divider,
                                    )
                                    .into_any(),
                                    None => Empty::new().into_any(),
                                };
                                if block.lines.is_empty() {
                                    return divider;
                                }
                                let code_and_more = Snippet {
                                    app,
                                    state,
                                    backend: snippet_backend.clone(),
                                    thread_id: expand_key.clone(),
                                    path: snippet_path.clone(),
                                    side,
                                    hunk_commit: block.hunk_commit,
                                }
                                .view(
                                    block.lines,
                                    block.preview,
                                    asked.clone(),
                                );
                                Stack::vertical((divider, code_and_more))
                                    .debug_name("thread-lines")
                                    .style(move |s| {
                                        s.flex_col()
                                            .width_full()
                                            .apply_if(ci > 0 && !has_divider, |s| {
                                                s.border_top(1.0).border_color(theme::border())
                                            })
                                    })
                                    .into_any()
                            }
                            None => Empty::new().into_any(),
                        },
                    );
                    let snippet_id = snippet_view.id();
                    let snippet_view = snippet_view
                        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
                            if cut_again.replace(false) {
                                snippet_id.scroll_to(None);
                            }
                        })
                        .style(|s| s.width_full());

                    let thread_views: Vec<floem::AnyView> = cluster
                        .threads
                        .iter()
                        .map(|thread| {
                            nested_thread_view(
                                app,
                                state,
                                backend.clone(),
                                open_file.clone(),
                                thread.clone(),
                                !all_local,
                                beside_line,
                            )
                            .into_any()
                        })
                        .collect();
                    let threads_box = Stack::vertical_from_iter(thread_views).style(move |s| {
                        s.flex_col()
                            .width_full()
                            .gap(8.0)
                            .padding_horiz(theme::THREAD_INSET)
                            .padding_bottom(10.0)
                            .padding_top(if ci == 0 || has_block.get() {
                                10.0
                            } else {
                                0.0
                            })
                    });

                    Stack::vertical((snippet_view, threads_box))
                        .style(|s| s.flex_col().width_full())
                        .into_any()
                })
                .collect();

            Stack::vertical_from_iter(sections)
                .style(|s| s.flex_col().width_full())
                .into_any()
        },
    )
    .style(|s| s.width_full());

    Stack::vertical((header, body)).style(|s| {
        s.flex_col()
            .width_full()
            .background(theme::file_group_bg())
            .border(1.0)
            .border_color(theme::border())
            .border_radius(theme::CARD_RADIUS)
    })
}

/// Header across a grouped file card: chevron to fold the whole file, the
/// file path (opening Code), comment count, Perch only when every thread is
/// local, running spinner if any thread is active, and Show/Hide resolved
/// when every thread in the file card is settled.
#[allow(clippy::too_many_arguments)]
fn file_threads_header(
    state: ReviewState,
    open_file: OpenFile,
    first_anchor: Anchor,
    count: String,
    all_local: bool,
    thread_ids: Vec<String>,
    group_key: String,
    folded: Memo<bool>,
    all_settled: Memo<bool>,
) -> impl IntoView {
    let chevron_key = group_key.clone();
    let chevron_ids = thread_ids.clone();
    let toggle_key = group_key;
    let toggle_ids = thread_ids.clone();
    let test_ids = thread_ids.clone();
    Stack::horizontal((
        threads::chevron_button(
            move || !folded.get(),
            theme::THREAD_HEADER_BUTTON,
            16.0,
            move || state.toggle_file_group(&chevron_key, &chevron_ids),
        ),
        path_link(state, open_file, first_anchor),
        Label::new(count)
            .debug_name("file-threads-count")
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .margin_left(8.0)
                    .flex_shrink(0.0_f32)
                    .selectable(false)
            }),
        threads::test_code_pill_when(
            Some(state.comment_filter),
            move || {
                folded.get()
                    && !test_ids.is_empty()
                    && test_ids.iter().all(|id| state.is_test_thread(id))
            },
            8.0,
        ),
        threads::local_chip(all_local),
        crate::review::run_view::running_mark_any(state, thread_ids),
        Empty::new().style(|s| s.flex_grow(1.0_f32).min_width(12.0)),
        threads::resolved_toggle_when(
            move || all_settled.get(),
            move || folded.get(),
            ThreadFace::Card,
            move || state.toggle_file_group(&toggle_key, &toggle_ids),
        ),
    ))
    .debug_name("file-threads-header")
    .style(move |s| {
        s.items_center()
            .width_full()
            .padding(theme::THREAD_HEADER_PADDING)
            .background(theme::perch_bg())
            .border_top_left_radius(theme::CARD_RADIUS - 1.0)
            .border_top_right_radius(theme::CARD_RADIUS - 1.0)
            .apply_if(!folded.get(), |s| {
                s.border_bottom(1.0).border_color(theme::border())
            })
    })
}

/// Clicking a file card's divider opens Code at the next snippet or folded
/// anchor.
fn file_divider_row(
    state: ReviewState,
    open_file: OpenFile,
    path: String,
    base: bool,
    divider: FileDivider,
) -> impl IntoView {
    let (text, next_line) = match divider {
        FileDivider::HiddenLines { count, next_line } => {
            (count_of(count, "hidden line", "hidden lines"), next_line)
        }
        FileDivider::Break { label, next_line } => {
            (label.unwrap_or("\u{22ef}").to_string(), next_line)
        }
    };
    let jump = jump_to_line(state, open_file, path, next_line, base);
    tip(
        Stack::horizontal((
            Container::new(
                sidebar_glyph(SidebarIcon::ExpandAll, theme::diff_divider_fg)
                    .style(|s| s.size(13.0, 13.0)),
            )
            .style(|s| {
                s.width(theme::CODE_ROW_NUMBER_WIDTH)
                    .items_center()
                    .justify_center()
                    .flex_shrink(0.0_f32)
            }),
            Label::new(text).style(|s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_BADGE)
                    .color(theme::diff_divider_fg())
                    .padding_left(8.0)
                    .selectable(false)
                    .text_ellipsis()
                    .min_width(0.0)
            }),
        ))
        .on_event_stop(el::Click, move |cx, _| jump(OpenIn::for_click(cx)))
        .debug_name("file-threads-divider")
        .style(|s| {
            clickable(s)
                .items_center()
                .width_full()
                .height(theme::CODE_ROW_HEIGHT + 4.0)
                .background(theme::diff_divider_bg())
                .border_top(1.0)
                .border_bottom(1.0)
                .border_color(theme::border())
        }),
        "Open in Code".to_string(),
    )
    .style(|s| s.width_full())
}

/// One thread inside a grouped file card: an inset rounded box mirroring
/// Code's inline thread cards, with its own fold toggle, surface tint,
/// focus flash, and scroll target.
fn nested_thread_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    thread: CommentThread,
    show_local_chip: bool,
    beside_line: Memo<bool>,
) -> impl IntoView {
    let origin = thread.origin;
    let card_id = crate::review::doc::CardId::Thread(thread.id.clone());
    let folded = {
        let id = thread.id.clone();
        Memo::new(move |_| state.is_folded(&id))
    };
    let settled = {
        let id = thread.id.clone();
        Memo::new(move |_| state.is_settled(&id))
    };
    let flashing = RwSignal::new(false);
    threads::wire_flash(state, card_id.clone(), flashing);

    let inner_thread = thread.clone();
    let content = dyn_container(
        move || (folded.get(), settled.get()),
        move |(is_folded, is_settled)| {
            if is_folded && is_settled {
                nested_resolved_row(
                    app,
                    state,
                    open_file.clone(),
                    inner_thread.clone(),
                    show_local_chip,
                )
                .into_any()
            } else if is_folded {
                nested_collapsed_row(app, state, inner_thread.clone(), show_local_chip).into_any()
            } else {
                nested_open_thread(
                    app,
                    state,
                    backend.clone(),
                    open_file.clone(),
                    inner_thread.clone(),
                    show_local_chip,
                    beside_line,
                )
                .into_any()
            }
        },
    )
    .style(|s| s.width_full());

    let view = Container::new(content)
        .debug_name("nested-thread")
        .style(move |s| {
            threads::thread_frame(s, origin, ThreadFace::Card, flashing.get())
                .width_full()
                .border_radius(theme::RADIUS)
        });

    crate::review::conversation::focusable(view, state, card_id)
}

/// Click action that opens `anchor`'s file on Code at its starting line.
fn jump_to_anchor(state: ReviewState, open_file: OpenFile, anchor: Anchor) -> Rc<dyn Fn(OpenIn)> {
    let line = anchor.start_line.min(anchor.line) as usize;
    let base = anchor.side == perch_core::Side::Left;
    jump_to_line(state, open_file, anchor.path, line, base)
}

fn jump_to_line(
    state: ReviewState,
    open_file: OpenFile,
    path: String,
    line: usize,
    base: bool,
) -> Rc<dyn Fn(OpenIn)> {
    let line = line.saturating_sub(1);
    Rc::new(move |open_in| {
        if open_in == OpenIn::NewWindow {
            let target = CodeLink::File {
                path: path.clone(),
                at: Some((line, 0)),
                base,
            };
            return crate::windows::open_code(state, target);
        }
        state.one_move(|| {
            state.show_tab(ItemTab::Code);
            open_file(&path);
        });
        state.jump_base.set(base);
        state.jump_to_line.set(Some(line));
    })
}

/// Reactive `...` thread menu for a nested thread inside a grouped file
/// card so adding or removing private messages on a remote thread updates
/// the menu without rebuilding the enclosing file card.
fn reactive_thread_menu(
    state: ReviewState,
    thread: &CommentThread,
    size: f64,
    open: impl Fn() + 'static,
) -> impl IntoView {
    let github_bound = thread.is_github_bound();
    let tid = thread.id.clone();
    let has_menu = Memo::new(move |_| {
        if !github_bound {
            return true;
        }
        state.comment_threads.with(|ts| {
            ts.iter()
                .find(|t| t.id == tid)
                .is_some_and(|t| t.messages.iter().any(|m| m.is_private()))
        })
    });
    let fallback = thread.clone();
    let tid = thread.id.clone();
    let open = Rc::new(open);
    dyn_container(
        move || has_menu.get(),
        move |show| {
            if !show {
                return Empty::new().into_any();
            }
            let live = state
                .comment_threads
                .with_untracked(|ts| ts.iter().find(|t| t.id == tid).cloned())
                .unwrap_or_else(|| fallback.clone());
            let open = open.clone();
            threads::thread_menu(state, &live, size, move || open()).into_any()
        },
    )
    .style(|s| s.items_center().flex_shrink(0.0_f32))
}

/// An open thread inside a grouped file card: compact line header, finding
/// controls / delete confirmation, messages, other reviews, and follow-up.
fn nested_open_thread(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    open_file: OpenFile,
    thread: CommentThread,
    show_local_chip: bool,
    beside_line: Memo<bool>,
) -> impl IntoView {
    let origin = thread.origin;
    let chevron_id = thread.id.clone();
    let header_id = thread.id.clone();
    let toggle_id = thread.id.clone();
    let jump = thread
        .anchor
        .clone()
        .map(|anchor| jump_to_anchor(state, open_file, anchor));
    let header = Stack::horizontal((
        threads::chevron_button(
            || true,
            theme::CARD_CHEVRON_SLOT,
            theme::CARD_CHEVRON_GLYPH,
            move || state.toggle_fold(&chevron_id),
        ),
        threads::lines_heading_with_jump(app, state, &thread, jump, Some(beside_line)),
        threads::test_code_pill(state, thread.id.clone()),
        threads::outdated_pill(thread.outdated),
        threads::local_chip(show_local_chip && !thread.is_github_bound()),
        crate::review::run_view::running_mark(state, thread.id.clone()),
        Stack::horizontal((
            header_review(app, state, backend.clone(), &thread),
            threads::resolved_toggle(
                state,
                thread.id.clone(),
                || false,
                ThreadFace::Inline,
                move || state.toggle_fold(&toggle_id),
            ),
            reactive_thread_menu(state, &thread, theme::COLLAPSED_CARD_MENU, || {})
                .style(|s| s.margin_left(4.0)),
        ))
        .style(header_controls),
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_fold(&header_id))
    .debug_name("thread-header")
    .style(move |s| {
        threads::open_header(clickable(s), origin, theme::RADIUS)
            .items_center()
            .width_full()
            .min_height(theme::INLINE_THREAD_HEADER)
            .flex_wrap(FlexWrap::Wrap)
            .padding_vert(3.0)
            .padding_horiz(theme::COLLAPSED_CARD_PADDING)
    });

    Stack::vertical((
        header,
        threads::notices(app, state, backend.clone(), &thread, ThreadFace::Card),
        threads::messages_view(
            app,
            state,
            backend.clone(),
            thread.id.clone(),
            ThreadFace::Card,
        ),
        other_reviews(
            app,
            state,
            backend.clone(),
            thread.id.clone(),
            ThreadFace::Card,
        ),
        threads::follow_up(app, state, backend, thread.id.clone(), ThreadFace::Card),
    ))
    .style(|s| s.flex_col().width_full())
}

/// A settled (resolved, fixed, or dismissed) thread folded inside a grouped
/// file card, mirroring Code's resolved inline row.
fn nested_resolved_row(
    app: AppState,
    state: ReviewState,
    open_file: OpenFile,
    thread: CommentThread,
    show_local_chip: bool,
) -> impl IntoView {
    let chevron_id = thread.id.clone();
    let row_id = thread.id.clone();
    let toggle_id = thread.id.clone();
    let open_id = thread.id.clone();
    let jump = thread
        .anchor
        .clone()
        .map(|anchor| jump_to_anchor(state, open_file, anchor));
    Stack::horizontal((
        threads::chevron_button(
            || false,
            theme::CARD_CHEVRON_SLOT,
            theme::CARD_CHEVRON_GLYPH,
            move || state.toggle_fold(&chevron_id),
        ),
        threads::lines_heading_with_jump(app, state, &thread, jump, None),
        threads::test_code_pill(state, thread.id.clone()),
        threads::outdated_pill(thread.outdated),
        threads::local_chip(show_local_chip && !thread.is_github_bound()),
        Empty::new().style(|s| s.flex_grow(1.0_f32).min_width(12.0)),
        threads::resolved_toggle(
            state,
            thread.id.clone(),
            || true,
            ThreadFace::Inline,
            move || state.toggle_fold(&toggle_id),
        ),
        reactive_thread_menu(state, &thread, theme::COLLAPSED_CARD_MENU, move || {
            if state.is_folded(&open_id) {
                state.toggle_fold(&open_id);
            }
        })
        .style(|s| s.margin_left(theme::COLLAPSED_CARD_PILL_GAP)),
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_fold(&row_id))
    .debug_name("resolved-row")
    .style(|s| {
        clickable(s)
            .items_center()
            .width_full()
            .height(theme::INLINE_THREAD_HEADER)
            .padding_horiz(theme::COLLAPSED_CARD_PADDING)
    })
}

/// An open thread manually folded by the reader inside a grouped file card:
/// chevron, line range, author, first line of the first message, reply
/// count, and pills.
fn nested_collapsed_row(
    app: AppState,
    state: ReviewState,
    thread: CommentThread,
    show_local_chip: bool,
) -> impl IntoView {
    let chevron_id = thread.id.clone();
    let row_id = thread.id.clone();
    let open_id = thread.id.clone();
    let summary_id = thread.id.clone();
    let fallback_first = thread.messages.first().cloned();
    let fallback_len = thread.messages.len();
    let line_badge = thread.anchor.as_ref().map(|a| {
        let side = match a.side {
            perch_core::Side::Left => "L",
            perch_core::Side::Right => "R",
        };
        let start = a.start_line.min(a.line);
        let end = a.start_line.max(a.line);
        if start == end {
            format!("{side}{start}")
        } else {
            format!("{side}{start}\u{2013}{side}{end}")
        }
    });

    // Read the first message's summary and reply count live without waking
    // on streaming step updates.
    let summary = Memo::new(move |_| {
        state.comment_threads.with(|ts| {
            let live = ts.iter().find(|t| t.id == summary_id);
            let first = live
                .and_then(|t| t.messages.first())
                .or(fallback_first.as_ref());
            let author = first
                .map(|m| m.author.clone())
                .unwrap_or(perch_core::Author::User);
            let run_id = first.and_then(|m| m.run.as_ref().map(|r| r.id.clone()));
            let line = first
                .map(|m| crate::review::timeline::first_line(&m.body))
                .unwrap_or_default();
            let more = live
                .map(|t| t.messages.len())
                .unwrap_or(fallback_len)
                .saturating_sub(1);
            (author, run_id, line, more)
        })
    });

    let tid_for_run = thread.id.clone();
    let preview = dyn_container(
        move || summary.get(),
        move |(author, _run_id, line, more)| {
            let run = state.comment_threads.with_untracked(|ts| {
                ts.iter()
                    .find(|t| t.id == tid_for_run)
                    .and_then(|t| t.messages.first())
                    .and_then(|m| m.run.clone())
            });
            let av = threads::author_avatar(
                app,
                state,
                &author,
                run.as_deref(),
                theme::COLLAPSED_CARD_AVATAR,
            );
            Stack::horizontal((
                av.style(|s| s.margin_left(6.0).flex_shrink(0.0_f32)),
                crate::ui::widgets::name_label(
                    move || threads::author_name(app, &author, run.as_deref()),
                    |s| {
                        s.font_size(theme::TEXT_META)
                            .font_weight(theme::weight_strong())
                            .color(theme::fg())
                            .selectable(false)
                            .margin_left(6.0)
                            .flex_shrink(0.0_f32)
                    },
                ),
                Label::derived(move || line.clone()).style(|s| {
                    s.font_size(theme::TEXT_META)
                        .color(theme::fg_muted())
                        .selectable(false)
                        .margin_left(6.0)
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_grow(1.0_f32)
                }),
                threads::more_pill(more),
            ))
            .style(|s| s.items_center().min_width(0.0).flex_grow(1.0_f32))
            .into_any()
        },
    )
    .style(|s| s.items_center().min_width(0.0).flex_grow(1.0_f32));

    Stack::horizontal((
        threads::chevron_button(
            || false,
            theme::CARD_CHEVRON_SLOT,
            theme::CARD_CHEVRON_GLYPH,
            move || state.toggle_fold(&chevron_id),
        ),
        match line_badge {
            Some(badge) => Label::new(badge)
                .style(|s| {
                    s.font_family(theme::CODE_FONT_STACK.to_string())
                        .font_size(theme::TEXT_BADGE)
                        .color(theme::fg_muted())
                        .margin_left(6.0)
                        .flex_shrink(0.0_f32)
                        .selectable(false)
                })
                .into_any(),
            None => Empty::new().into_any(),
        },
        preview,
        threads::test_code_pill(state, thread.id.clone()),
        threads::outdated_pill(thread.outdated),
        threads::local_chip(show_local_chip && !thread.is_github_bound()),
        crate::review::run_view::running_mark(state, thread.id.clone()),
        reactive_thread_menu(state, &thread, theme::COLLAPSED_CARD_MENU, move || {
            if state.is_folded(&open_id) {
                state.toggle_fold(&open_id);
            }
        })
        .style(|s| s.margin_left(theme::COLLAPSED_CARD_PILL_GAP)),
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_fold(&row_id))
    .debug_name("collapsed-row")
    .style(|s| {
        clickable(s)
            .items_center()
            .width_full()
            .height(theme::INLINE_THREAD_HEADER)
            .padding_horiz(theme::COLLAPSED_CARD_PADDING)
    })
}

/// The review finding a thread is the discussion of: from the historical
/// review being read, or else from the item's. `None` for an ordinary
/// thread. Tracked.
pub(crate) fn finding_of(
    app: AppState,
    state: ReviewState,
    thread_id: &str,
) -> Option<ReviewFindingSummary> {
    let item_id = state
        .item
        .with(|item| item.as_ref().map(|item| item.id.clone()))?;
    match state.historical_findings.get() {
        Some(findings) => findings
            .iter()
            .find(|summary| summary.finding.thread_id == thread_id)
            .cloned(),
        None => app.review_finding_for_thread(&item_id, thread_id),
    }
}

/// An agent's original report can carry the review details on its byline.
/// A published, replaced or deleted draft may no longer have that byline.
pub(crate) fn has_review_byline(thread: &CommentThread) -> bool {
    thread.messages.first().is_some_and(|message| {
        message.is_private()
            && message.run.is_none()
            && matches!(message.author, perch_core::Author::Agent { .. })
    })
}

fn header_severity(app: AppState, state: ReviewState, thread: &CommentThread) -> floem::AnyView {
    if !has_review_byline(thread) {
        return absent();
    }
    let id = thread.id.clone();
    let severity = Memo::new(move |_| finding_of(app, state, &id).map(|summary| summary.severity));
    dyn_container(
        move || severity.get(),
        |level| match level {
            Some(level) => finding_severity(level)
                .style(|s| s.margin_left(8.0))
                .into_any(),
            None => absent(),
        },
    )
    .into_any()
}

pub(crate) fn finding_severity(level: perch_core::FindingSeverity) -> impl IntoView {
    use perch_core::FindingSeverity;
    let (icon, ink): (_, ChipInk) = match level {
        FindingSeverity::Critical => (SidebarIcon::Caution, theme::review_error),
        FindingSeverity::High => (SidebarIcon::Warning, theme::review_error),
        FindingSeverity::Medium => (SidebarIcon::Warning, theme::notice_fg),
        FindingSeverity::Low => (SidebarIcon::Note, theme::fg_muted),
        FindingSeverity::Note => (SidebarIcon::Note, theme::review_accent),
        FindingSeverity::Unknown => (SidebarIcon::Thread, theme::fg_muted),
    };
    let severity = finding_severity_label(level);
    Stack::horizontal((
        sidebar_glyph(icon, ink).style(|s| s.size(16.0, 16.0).flex_shrink(0.0_f32)),
        Label::new(severity)
            .debug_name("finding-severity")
            .style(move |s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_strong())
                    .color(ink())
                    .margin_left(5.0)
                    .flex_shrink(0.0_f32)
                    .selectable(false)
            }),
    ))
    .style(|s| s.items_center().flex_shrink(0.0_f32))
}

/// Fallback for findings without a private agent comment.
fn finding_byline(summary: &ReviewFindingSummary) -> impl IntoView {
    let reviewer = if summary.attributions.is_empty() {
        match (&summary.backend, &summary.model) {
            (Some(backend), Some(model)) => threads::model_name(backend, model),
            (Some(backend), None) => {
                crate::review::review_launch::backend_label_from_name(backend).to_string()
            }
            _ => "Unknown reviewer".to_string(),
        }
    } else {
        summary
            .attributions
            .iter()
            .map(|(backend, model, effort)| threads::agent_name(backend, model, effort))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Stack::horizontal((
        finding_severity(summary.severity),
        Empty::new().style(|s| {
            s.size(1.0, 14.0)
                .margin_horiz(10.0)
                .background(theme::border())
                .flex_shrink(0.0_f32)
        }),
        tip(
            Label::new(&reviewer)
                .debug_name("finding-reviewer")
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg())
                        .text_ellipsis()
                        .min_width(0.0)
                        .selectable(false)
                }),
            reviewer,
        )
        .style(|s| s.min_width(0.0).flex_shrink(1.0_f32)),
    ))
    .style(|s| {
        s.items_center()
            .min_width(0.0)
            .flex_shrink(1.0_f32)
            .max_width_full()
    })
}

/// The review link opens the snapshot that first reported the finding.
/// When later reviews also saw it (and it has not been verified fixed),
/// their numbers follow quietly beside it.
fn finding_review(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    summary: &ReviewFindingSummary,
    original_group: Option<ReviewGroupSummary>,
    fixed: bool,
) -> floem::AnyView {
    let original = original_group
        .as_ref()
        .map(|g| g.group.number)
        .or(summary.original_review_number);
    let Some(number) = original.or_else(|| summary.seen_in_reviews.first().copied()) else {
        return Label::new("Original review unavailable")
            .style(finding_meta)
            .into_any();
    };
    let all_others: Vec<String> = summary
        .seen_in_reviews
        .iter()
        .filter(|n| **n != number)
        .map(|n| format!("#{n}"))
        .collect();
    let has_later = !all_others.is_empty();
    // A fixed finding was re-checked to confirm the fix rather than
    // re-reported, so list only the review that first reported it.
    let others = if fixed { Vec::new() } else { all_others };
    let (prefix, title) = if others.is_empty() {
        (None, format!("Review #{number}"))
    } else {
        (Some("Reviews"), format!("#{number}"))
    };
    let original_tip = if has_later {
        format!("First reported in Review #{number} \u{2014} open snapshot")
    } else {
        format!("Reported in Review #{number} \u{2014} open snapshot")
    };
    let label = Label::new(title).style(finding_meta);
    let review = match original_group {
        Some(group) => tip(
            label
                .debug_name("view-original")
                .on_event_stop(el::Click, move |cx, _| {
                    if OpenIn::for_click(cx) == OpenIn::NewWindow {
                        return crate::windows::open_snapshot(app, group.clone());
                    }
                    let request_id =
                        backend.open_review_snapshot(&group.group.item_id, &group.group.id);
                    app.begin_historical_review(state, group.clone(), request_id);
                })
                .style(finding_link),
            original_tip,
        )
        .into_any(),
        None => label.into_any(),
    };
    let more = if others.is_empty() {
        absent()
    } else {
        let numbers = others.join(", ");
        let also_tip =
            if summary.finding.verification == perch_core::FindingVerification::NotVerified {
                format!("Also checked in {numbers}")
            } else {
                format!("Also seen in {numbers}")
            };
        tip(
            Label::new(format!(", {numbers}")).style(|s| {
                finding_meta(s)
                    .text_ellipsis()
                    .min_width(0.0)
                    .flex_shrink(1.0_f32)
            }),
            also_tip,
        )
        .style(|s| s.min_width(0.0))
        .into_any()
    };
    let lead = match prefix {
        Some(word) => Label::new(word)
            .style(|s| finding_meta(s).margin_right(4.0))
            .into_any(),
        None => absent(),
    };
    Stack::horizontal((lead, review, more))
        .style(|s| s.items_center().min_width(0.0).max_width_full())
        .into_any()
}

fn finding_link(s: floem::style::Style) -> floem::style::Style {
    underlined_link(finding_meta(s))
        .color(theme::review_accent())
        .hover(|s| s.border_color(theme::review_accent()))
        .keyboard_navigable()
        .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
}

const USER_DISMISSAL: &str = "Dismissed by the user in Perch";

/// Keep the actions together, including when they wrap below the byline.
fn finding_actions(backend: Rc<Backend>, summary: &ReviewFindingSummary) -> floem::AnyView {
    let finding = &summary.finding;
    let mut actions = Vec::new();
    let id = finding.id.clone();
    let change = backend.clone();
    if summary.is_actionable() {
        actions.push(thread_action("Dismiss", move || {
            change.dismiss_review_finding(&id, USER_DISMISSAL);
        }));
    } else if finding.disposition == perch_core::FindingDisposition::Dismissed {
        actions.push(thread_action("Reopen", move || {
            change.reopen_review_finding(&id);
        }));
    }
    let id = finding.id.clone();
    if finding.duplicate_of.is_some() {
        actions.push(thread_action("Unlink", move || {
            backend.unlink_review_duplicate(&id);
        }));
    } else if let Some(candidate) = finding.possible_duplicate_of.clone() {
        actions.push(thread_action("Link duplicate", move || {
            backend.link_review_duplicate(&id, &candidate);
        }));
    }
    if actions.is_empty() {
        return absent();
    }
    Stack::horizontal_from_iter(actions)
        .style(|s| {
            s.items_center()
                .gap(6.0)
                .margin_left(LengthAuto::Auto)
                .flex_wrap(FlexWrap::Wrap)
        })
        .into_any()
}

fn rechecked(summary: &ReviewFindingSummary) -> bool {
    // The first observation reports presence. Only a later review checks it.
    match summary.original_review_number {
        Some(original) => summary.seen_in_reviews.iter().any(|n| *n != original),
        None => summary.seen_in_reviews.len() > 1,
    }
}

fn verified_fixed(finding: &perch_core::Finding) -> bool {
    finding.verification == perch_core::FindingVerification::Fixed
        || finding.disposition == perch_core::FindingDisposition::VerifiedFixed
}

fn finding_details(
    summary: &ReviewFindingSummary,
    head: Option<&str>,
) -> (floem::AnyView, floem::AnyView, floem::AnyView, bool) {
    let finding = &summary.finding;
    let fixed = verified_fixed(finding);
    let rechecked = rechecked(summary);
    // The checkout has moved past where the finding was last
    // looked at, so what it says may no longer hold.
    let last_looked = finding
        .last_checked_head_sha
        .as_ref()
        .or(finding.last_verified_head_sha.as_ref());
    let moved = !fixed
        && finding.disposition == perch_core::FindingDisposition::Open
        && head.zip(last_looked).is_some_and(|(head, sha)| head != sha);
    let status_info = finding_status(finding, rechecked);
    let has_status = status_info.is_some();
    let status = match status_info {
        Some((text, detail, ink, fill)) => {
            let chip = crate::ui::widgets::badge(move || text.clone(), ink, fill, None)
                .debug_name("finding-status");
            match detail {
                Some(detail) => tip(chip, detail).into_any(),
                None => chip.into_any(),
            }
        }
        None => absent(),
    };
    // The Dismissed chip already covers a manual dismissal.
    let reason = match finding.dismissal_reason.as_deref() {
        Some(reason)
            if reason != USER_DISMISSAL
                && finding.disposition == perch_core::FindingDisposition::Dismissed =>
        {
            tip(
                Label::new(reason).style(|s| {
                    finding_meta(s)
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_shrink(1.0_f32)
                }),
                reason.to_owned(),
            )
            .style(|s| s.min_width(0.0).max_width_full())
            .into_any()
        }
        _ => absent(),
    };

    let moved_notice = Label::new("Code changed since review")
        .debug_name("finding-moved")
        .style(move |s| {
            finding_meta(s)
                .color(theme::notice_fg())
                .apply_if(!moved, |s| s.hide())
        });
    (status, reason, moved_notice.into_any(), has_status)
}

fn effort_gauge(raw: &str) -> floem::AnyView {
    let raw = raw.trim();
    if raw.is_empty() {
        return absent();
    }
    let effort = perch_agent::Effort::parse(raw)
        .map(|e| e.label())
        .unwrap_or(raw);
    tip(
        Stack::horizontal((
            sidebar_glyph(SidebarIcon::Gauge, theme::review_accent).style(|s| s.size(15.0, 15.0)),
            Label::new(effort).style(|s| {
                finding_meta(s)
                    .color(theme::activity_muted())
                    .font_weight(theme::weight_emphasis())
            }),
        ))
        .style(|s| s.items_center().gap(4.0)),
        format!("{effort} effort"),
    )
    .debug_name("finding-effort")
    .style(|s| s.flex_shrink(0.0_f32))
    .into_any()
}

fn reviewer_details(author: &perch_core::Author, summary: &ReviewFindingSummary) -> floem::AnyView {
    let perch_core::Author::Agent { backend, model } = author else {
        return absent();
    };
    if summary.attributions.is_empty() {
        return absent();
    }
    // Do not attribute another reviewer's effort to the author.
    let current = summary.reviewer_index(backend, model);
    let effort = current
        .map(|i| effort_gauge(&summary.attributions[i].2))
        .unwrap_or_else(absent);
    let others = summary
        .attributions
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != current)
        .map(|(_, (b, m, e))| threads::agent_name(b, m, e))
        .collect::<Vec<_>>();
    let more = if others.is_empty() {
        absent()
    } else {
        tip(
            Label::new(format!("+{}", others.len())).style(finding_meta),
            others.join(", "),
        )
        .into_any()
    };
    Stack::horizontal((effort, more, Label::new("·").style(finding_meta)))
        .style(|s| s.items_center().gap(6.0).margin_left(9.0))
        .into_any()
}

/// The reviewer's avatar and byline share a hover card. Keep verification
/// details together when they need a second line in a narrow diff.
pub(crate) fn review_byline(
    app: AppState,
    state: ReviewState,
    thread: &CommentThread,
    (avatar, name): (floem::AnyView, floem::AnyView),
    after: Vec<floem::AnyView>,
    actions: floem::AnyView,
    width: RwSignal<f64>,
) -> (floem::AnyView, floem::AnyView) {
    let id = thread.id.clone();
    let author = thread.messages[0].author.clone();
    let summary = Memo::new(move |_| finding_of(app, state, &id));
    let (avatar, name) = match &author {
        perch_core::Author::Agent { backend, model } => {
            let card = super::agent_card::reviewer(app, backend.clone(), model.clone(), summary);
            (
                with_card(avatar, card.clone()).into_any(),
                with_card(name, card).into_any(),
            )
        }
        _ => (avatar, name),
    };
    let reviewer = dyn_container(
        move || summary.get(),
        move |summary| match summary {
            Some(summary) => reviewer_details(&author, &summary),
            None => absent(),
        },
    );
    let name = name.style(|s| s.text_ellipsis().min_width(0.0).flex_shrink(1.0_f32));
    let mut children = vec![name, reviewer.into_any()];
    children.extend(after);
    let identity = Stack::horizontal_from_iter(children).style(|s| {
        s.items_center()
            .min_height(24.0)
            .min_width(0.0)
            .max_width_full()
            .flex_grow(1.0_f32)
    });
    let head = Memo::new(move |_| {
        state.item.with(|item| {
            item.as_ref()?
                .checkout
                .as_ref()
                .map(|checkout| checkout.head_sha.clone())
        })
    });
    let details = dyn_container(
        move || (summary.get(), head.get()),
        |(summary, head)| {
            let Some(summary) = summary else {
                return absent();
            };
            let (status, reason, moved, _) = finding_details(&summary, head.as_deref());
            Stack::horizontal((status, reason, moved))
                .style(|s| {
                    s.items_center()
                        .gap(8.0)
                        .min_width(0.0)
                        .max_width_full()
                        .flex_wrap(FlexWrap::Wrap)
                })
                .into_any()
        },
    )
    .style(|s| s.min_width(0.0));
    let trailing = Stack::horizontal((details, actions))
        .style(|s| s.items_center().min_width(0.0).max_width_full().gap(6.0));
    let row = Stack::horizontal((identity, trailing))
        .debug_name("comment-byline")
        .style(|s| {
            s.items_center()
                .width_full()
                .min_width(0.0)
                .flex_wrap(FlexWrap::Wrap)
        });
    (avatar, threads::measure_byline(row, width))
}

/// Keep the menu beside the review actions when the header wraps.
pub(crate) fn header_controls(s: floem::style::Style) -> floem::style::Style {
    s.items_center()
        .margin_left(LengthAuto::Auto)
        .min_width(0.0)
        .max_width_full()
}

pub(crate) fn header_review(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
) -> floem::AnyView {
    if !has_review_byline(thread) {
        return absent();
    }
    finding_row(app, state, backend, thread.id.clone(), None).into_any()
}

/// Provenance and explicit lifecycle controls for a durable review finding.
/// Ordinary user-created threads have no finding record and render no row.
pub(crate) fn finding_controls(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    inset: f64,
) -> impl IntoView {
    finding_row(app, state, backend, thread_id, Some(inset))
}

/// Without a separate band, only the links and actions go in the header.
fn finding_row(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    inset: Option<f64>,
) -> impl IntoView {
    // Memoized so updates to unrelated review groups or findings do not
    // rebuild this thread's controls.
    let controls = Memo::new(move |_| {
        let item_id = state
            .item
            .with(|item| item.as_ref().map(|item| item.id.clone()))?;
        let summary = finding_of(app, state, &thread_id)?;
        let original_group = summary
            .finding
            .created_group_id
            .as_deref()
            .and_then(|group_id| {
                app.review_groups_for(&item_id)
                    .iter()
                    .find(|group| group.group.id == group_id)
                    .cloned()
            });
        // The checkout's head too, so a push redraws whether the
        // code has moved past where the finding was looked at.
        let head = state.item.with(|item| {
            item.as_ref()
                .and_then(|item| item.checkout.as_ref())
                .map(|checkout| checkout.head_sha.clone())
        });
        Some((
            summary,
            state.historical_review.with(Option::is_some),
            original_group,
            head,
        ))
    });
    dyn_container(
        move || controls.get(),
        move |summary| match summary {
            Some((summary, historical, original_group, head)) => {
                let finding = &summary.finding;
                let rechecked = rechecked(&summary);
                let fixed = verified_fixed(finding);
                let review = finding_review(
                    app,
                    state,
                    backend.clone(),
                    &summary,
                    original_group.filter(|_| !historical),
                    fixed,
                );
                let revision = match &finding.last_verified_head_sha {
                    Some(sha) => {
                        let open = sha.clone();
                        let short = short_sha(sha);
                        let not_verified =
                            finding.verification == perch_core::FindingVerification::NotVerified;
                        let sha_tip = if fixed {
                            format!("Verified fixed at commit {short}")
                        } else if not_verified {
                            format!("Last verified at commit {short}")
                        } else if rechecked {
                            format!("Last checked at commit {short}")
                        } else {
                            format!("Reported at commit {short}")
                        };
                        let qualifier = if fixed {
                            Some("fixed")
                        } else if not_verified && rechecked {
                            Some("verified")
                        } else {
                            None
                        };
                        let qualifier_view = match qualifier {
                            Some(word) => Label::new(word)
                                .style(|s| finding_meta(s).margin_right(4.0))
                                .into_any(),
                            None => absent(),
                        };
                        let link = tip(
                            sha_link(
                                Label::new(short).debug_name("finding-checked-sha"),
                                move |open_in| open_commit(state, &open, open_in),
                            )
                            .style(|s| {
                                finding_link(s)
                                    .font_family(theme::CODE_FONT_STACK.to_string())
                                    .selectable(true)
                            }),
                            sha_tip,
                        );
                        Stack::horizontal((
                            Label::new("(").style(finding_meta),
                            qualifier_view,
                            link,
                            Label::new(")").style(finding_meta),
                        ))
                        .style(|s| s.items_center().flex_shrink(0.0_f32))
                        .into_any()
                    }
                    None => absent(),
                };
                let provenance = Stack::horizontal((review, revision))
                    .debug_name("finding-provenance")
                    .style(|s| {
                        s.items_center()
                            .gap(4.0)
                            .flex_wrap(FlexWrap::Wrap)
                            .min_width(0.0)
                            .max_width_full()
                    });
                let actions = if historical {
                    absent()
                } else {
                    finding_actions(backend.clone(), &summary)
                };
                let trailing = Stack::horizontal((provenance, actions)).style(move |s| {
                    s.items_center()
                        .row_col_gap(10.0, 4.0)
                        .flex_wrap(FlexWrap::Wrap)
                        .apply_if(inset.is_some(), |s| s.flex_grow(1.0_f32))
                        .min_width(0.0)
                        .max_width_full()
                });
                let Some(inset) = inset else {
                    return trailing.debug_name("finding-header-actions").into_any();
                };
                let (status, reason, moved_notice, has_status) =
                    finding_details(&summary, head.as_deref());
                let primary =
                    Stack::horizontal((finding_byline(&summary), status)).style(move |s| {
                        s.items_center()
                            .gap(8.0)
                            .flex_grow(1000.0_f32)
                            .flex_shrink(1.0_f32)
                            // Keep room for severity and a readable reviewer prefix
                            // (plus any status chip) before wrapping provenance and
                            // actions onto a second line.
                            .flex_basis(if has_status { 300.0 } else { 220.0 })
                            .min_width(0.0)
                            .max_width_full()
                    });
                Stack::horizontal((primary, reason, moved_notice, trailing))
                    .debug_name("finding-band")
                    // When wide, provenance and actions sit flush right. In a
                    // split diff, they wrap together as a balanced second row.
                    .style(move |s| {
                        s.items_center()
                            .width_full()
                            .row_col_gap(10.0, 6.0)
                            .flex_wrap(FlexWrap::Wrap)
                            .padding_vert(7.0)
                            .padding_horiz(inset)
                            .background(theme::perch_bg())
                            .border_bottom(1.0)
                            .border_color(theme::border())
                    })
                    .into_any()
            }
            None => Empty::new().into_any(),
        },
    )
    .style(move |s| {
        s.apply_if(inset.is_some(), |s| s.width_full())
            .min_width(0.0)
            .max_width_full()
    })
}

/// Other reviewers' reports and verification notes consolidated beneath a
/// winning finding, collapsed by default so the reader sees only the winning
/// review comment first and can expand to compare, swap into the draft, copy,
/// or unlink.
pub(crate) fn other_reviews(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    face: ThreadFace,
) -> impl IntoView {
    let inset = face.inset();
    let summary_thread = thread_id.clone();
    let data = Memo::new(move |_| {
        let summary = finding_of(app, state, &summary_thread)?;
        if summary.other_reviews.is_empty() {
            return None;
        }
        let historical = state.historical_review.with(Option::is_some);
        let can_use_as_draft = !historical
            && state.comment_threads.with(|threads| {
                threads
                    .iter()
                    .find(|t| t.id == summary_thread)
                    .and_then(|t| t.messages.first())
                    .is_some_and(|m| m.is_draft())
            });
        Some((
            summary.finding.id,
            summary.other_reviews,
            summary.original_review_number,
            historical,
            can_use_as_draft,
        ))
    });
    let has_any = Memo::new(move |_| data.with(Option::is_some));
    dyn_container(
        move || data.get(),
        move |entry| {
            let Some((
                canonical_finding_id,
                reviews,
                original_review,
                historical,
                can_use_as_draft,
            )) = entry
            else {
                return Empty::new().into_any();
            };
            let count = reviews.len();
            let mut reviewer_names = Vec::new();
            for review in &reviews {
                let name = threads::model_name(&review.backend, &review.model);
                if !reviewer_names.contains(&name) {
                    reviewer_names.push(name);
                }
            }
            let summary_label = format!(
                "{count} other {} \u{b7} {}",
                if count == 1 { "review" } else { "reviews" },
                reviewer_names.join(", ")
            );
            let expand_thread = thread_id.clone();
            let expanded = Memo::new(move |_| state.other_reviews_expanded(&expand_thread));
            let toggle_thread = thread_id.clone();
            let toggle_key_thread = thread_id.clone();
            let header = Stack::horizontal((
                crate::ui::widgets::dynamic_sidebar_glyph(
                    move || {
                        if expanded.get() {
                            SidebarIcon::ChevronDown
                        } else {
                            SidebarIcon::ChevronRight
                        }
                    },
                    theme::fg_subtle,
                )
                .style(|s| s.size(14.0, 14.0).flex_shrink(0.0_f32)),
                Label::new(summary_label).style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg_muted())
                        .text_ellipsis()
                        .min_width(0.0)
                        .selectable(false)
                }),
            ))
            .on_event_stop(el::Click, move |_, _| {
                state.toggle_other_reviews(&toggle_thread);
            })
            .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
                if matches!(key.code, Code::Enter | Code::Space) {
                    state.toggle_other_reviews(&toggle_key_thread);
                    EventPropagation::Stop
                } else {
                    EventPropagation::Continue
                }
            })
            .debug_name("other-reviews-toggle")
            .style(move |s| {
                clickable(s)
                    .items_center()
                    .gap(6.0)
                    .width_full()
                    .padding_vert(8.0)
                    .padding_horiz(inset)
                    .keyboard_navigable()
                    .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                    .hover(|s| s.background(theme::canvas_hover()))
            });

            let list_backend = backend.clone();
            let list_finding = canonical_finding_id;
            let list = dyn_container(
                move || expanded.get(),
                move |is_open| {
                    if !is_open {
                        return Empty::new().into_any();
                    }
                    let items = reviews.iter().cloned().map(|alt| {
                        alternate_review_row(
                            state,
                            list_backend.clone(),
                            list_finding.clone(),
                            alt,
                            original_review,
                            historical,
                            can_use_as_draft,
                            inset,
                        )
                    });
                    Stack::vertical_from_iter(items)
                        .debug_name("other-reviews-list")
                        .style(|s| s.flex_col().width_full())
                        .into_any()
                },
            )
            .style(move |s| s.width_full().apply_if(!expanded.get(), |s| s.hide()));

            Stack::vertical((header, list))
                .debug_name("other-reviews")
                .style(|s| {
                    s.flex_col()
                        .width_full()
                        .background(theme::perch_bg())
                        .border_top(1.0)
                        .border_color(theme::border_muted())
                })
                .into_any()
        },
    )
    .style(move |s| s.width_full().apply_if(!has_any.get(), |s| s.hide()))
}

#[allow(clippy::too_many_arguments)]
fn alternate_review_row(
    state: ReviewState,
    backend: Rc<Backend>,
    canonical_finding_id: String,
    alt: AlternateReview,
    original_review: Option<u64>,
    historical: bool,
    can_use_as_draft: bool,
    inset: f64,
) -> floem::AnyView {
    let reviewer = threads::model_name(&alt.backend, &alt.model);
    let is_report = alt.kind == AlternateReviewKind::Report;
    let (badge_label, badge_tip, badge_ink, badge_fill, badge_debug): (
        &'static str,
        Option<&'static str>,
        ChipInk,
        ChipInk,
        &'static str,
    ) = match alt.kind {
        AlternateReviewKind::Report => {
            let (ink, fill) = severity_inks(alt.severity);
            (
                finding_severity_label(alt.severity),
                None,
                ink,
                fill,
                "other-review-severity",
            )
        }
        AlternateReviewKind::VerifiedPresent => (
            "Verified",
            Some("Confirmed present in a prior-finding verification pass"),
            theme::news_fg,
            theme::news_bg,
            "other-review-verified",
        ),
        AlternateReviewKind::VerifiedFixed => (
            "\u{2713} Verified fixed",
            Some("Verified fixed in a prior-finding verification pass"),
            theme::open,
            theme::diff_added_bg,
            "other-review-verified-fixed",
        ),
        AlternateReviewKind::NotVerified => (
            "Couldn't verify",
            Some("Could not verify in a prior-finding verification pass"),
            theme::fg_muted,
            theme::badge_bg,
            "other-review-not-verified",
        ),
    };
    let badge_view = {
        let chip =
            crate::ui::widgets::badge(move || badge_label.to_string(), badge_ink, badge_fill, None)
                .debug_name(badge_debug);
        match badge_tip {
            Some(detail) => tip(chip, detail.to_string()).into_any(),
            None => chip.into_any(),
        }
    };
    let formatted = if is_report {
        format!(
            "**{} \u{b7} {}**\n\n{}",
            finding_severity_label(alt.severity),
            alt.title,
            alt.body
        )
    } else {
        alt.body.clone()
    };
    let review_tag = alt
        .review_number
        .filter(|num| Some(*num) != original_review)
        .map(|num| format!("\u{b7} #{num}"));
    let location_tag = alt.anchor.as_ref().map(|a| {
        if a.start_line == a.end_line {
            format!("\u{b7} {}:{}", a.path, a.start_line)
        } else {
            format!("\u{b7} {}:{}-{}", a.path, a.start_line, a.end_line)
        }
    });

    let use_as_draft = if can_use_as_draft && is_report {
        let use_backend = backend.clone();
        let finding_id = canonical_finding_id;
        let observation_id = alt.observation_id.clone();
        quiet_action("Use as draft", "other-review-use-draft", move || {
            use_backend.use_review_alternate(&finding_id, &observation_id);
        })
        .into_any()
    } else {
        absent()
    };
    let copy_text = formatted.clone();
    let copy = quiet_action("Copy", "other-review-copy", move || {
        copy_to_clipboard(copy_text.clone());
    });
    let unlink = if alt.can_unlink && !historical {
        let finding_id = alt.finding_id.clone();
        let unlink_backend = backend.clone();
        thread_action("Unlink", move || {
            unlink_backend.unlink_review_duplicate(&finding_id);
        })
        .debug_name("other-review-unlink")
        .into_any()
    } else {
        absent()
    };

    let meta_row = Stack::horizontal((
        threads::agent_avatar(perch_agent::Backend::parse(&alt.backend), 18.0),
        Label::derived(move || reviewer.clone()).style(|s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_emphasis())
                .color(theme::review_accent())
                .flex_shrink(0.0_f32)
                .selectable(false)
        }),
        effort_gauge(&alt.effort),
        badge_view,
        match review_tag {
            Some(tag) => Label::derived(move || tag.clone())
                .style(finding_meta)
                .into_any(),
            None => absent(),
        },
        match location_tag {
            Some(loc) => Label::derived(move || loc.clone())
                .style(|s| {
                    finding_meta(s)
                        .font_family(theme::CODE_FONT_STACK.to_string())
                        .text_ellipsis()
                        .min_width(0.0)
                        .flex_shrink(1.0_f32)
                })
                .into_any(),
            None => absent(),
        },
        Empty::new().style(|s| s.flex_grow(1.0_f32).min_width(8.0)),
        use_as_draft,
        copy,
        unlink,
    ))
    .style(|s| {
        s.items_center()
            .gap(6.0)
            .width_full()
            .min_height(24.0)
            .min_width(0.0)
    });

    let body_md = if is_report {
        format!("**{}**\n\n{}", alt.title, alt.body)
    } else {
        alt.body
    };
    let body = Container::new(markdown::render_linked(&body_md, state))
        .style(|s| s.width_full().padding_left(24.0).min_width(0.0));

    Stack::vertical((meta_row, body))
        .debug_name("other-review-row")
        .style(move |s| {
            s.flex_col()
                .width_full()
                .background(theme::private_bg())
                .gap(6.0)
                .padding_vert(10.0)
                .padding_horiz(inset)
                .border_top(1.0)
                .border_color(theme::border_muted())
        })
        .into_any()
}

/// A chip's ink or fill, read as it is drawn so it follows the appearance.
pub(crate) type ChipInk = fn() -> Color;

/// The byline already says who reported a new finding. Give the status
/// its own chip only when it adds information, such as a later review
/// confirming that the problem is still present.
fn finding_status(
    finding: &perch_core::Finding,
    rechecked: bool,
) -> Option<(String, Option<String>, ChipInk, ChipInk)> {
    use perch_core::{FindingDisposition, FindingVerification};
    if let Some(canonical) = finding.duplicate_of.as_deref() {
        return Some((
            "Duplicate".into(),
            Some(format!("Duplicate of {}", short_finding(canonical))),
            theme::news_fg,
            theme::news_bg,
        ));
    }
    if let Some(candidate) = finding.possible_duplicate_of.as_deref() {
        return Some((
            "Possible duplicate".into(),
            Some(format!(
                "Possible duplicate of {}",
                short_finding(candidate)
            )),
            theme::news_fg,
            theme::news_bg,
        ));
    }
    if finding.disposition == FindingDisposition::Dismissed {
        return Some(("Dismissed".into(), None, theme::fg_muted, theme::badge_bg));
    }
    if finding.verification == FindingVerification::Fixed
        || finding.disposition == FindingDisposition::VerifiedFixed
    {
        return Some((
            "\u{2713} Verified fixed".into(),
            None,
            theme::open,
            theme::diff_added_bg,
        ));
    }
    Some(match finding.verification {
        FindingVerification::Present if rechecked => (
            "Still present".into(),
            None,
            theme::fg_muted,
            theme::badge_bg,
        ),
        FindingVerification::Present if finding.last_verified_head_sha.is_some() => return None,
        FindingVerification::Disputed => {
            ("Disputed".into(), None, theme::notice_fg, theme::notice_bg)
        }
        FindingVerification::NotVerified => (
            "Couldn't verify".into(),
            None,
            theme::fg_muted,
            theme::badge_bg,
        ),
        _ => (
            "Not yet checked".into(),
            None,
            theme::fg_muted,
            theme::badge_bg,
        ),
    })
}

/// A severity chip's ink and fill: High and Critical in red, Medium in
/// the notice's yellow, the rest grey.
pub(crate) fn severity_inks(severity: perch_core::FindingSeverity) -> (ChipInk, ChipInk) {
    use perch_core::FindingSeverity;
    match severity {
        FindingSeverity::Critical | FindingSeverity::High => {
            (theme::closed, theme::diff_deleted_bg)
        }
        FindingSeverity::Medium => (theme::notice_fg, theme::notice_bg),
        _ => (theme::fg_muted, theme::badge_bg),
    }
}

/// What stands in for an action a finding does not offer: hidden, so it
/// takes no share of the row's gap, which would push the rest in from
/// the band's edge.
fn absent() -> floem::AnyView {
    Empty::new().style(|s| s.hide()).into_any()
}

/// Secondary text in a finding's byline.
fn finding_meta(s: floem::style::Style) -> floem::style::Style {
    s.font_size(theme::TEXT_BADGE)
        .color(theme::fg_muted())
        .flex_shrink(0.0_f32)
        .selectable(false)
}

/// An action said in a word, not a button: the one a finding offers
/// besides what is done to it, the checks chip's Details and the merge
/// card's Hide. Pressed by a click, and by Enter or Space once it has
/// the keyboard.
pub(crate) fn quiet_action(
    label: &'static str,
    debug: &'static str,
    action: impl Fn() + 'static,
) -> Label {
    let action: Rc<dyn Fn()> = Rc::new(action);
    let click = action.clone();
    Label::derived(move || label.to_string())
        .on_event_stop(el::Click, move |_, _| click())
        .on_event(el::KeyDown, move |_, key: &KeyboardEvent| {
            if matches!(key.code, Code::Enter | Code::Space) {
                action();
                EventPropagation::Stop
            } else {
                EventPropagation::Continue
            }
        })
        .debug_name(debug)
        .style(|s| {
            clickable(s)
                .font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .padding_horiz(6.0)
                .height(24.0)
                .items_center()
                .flex_shrink(0.0_f32)
                .border_radius(theme::RADIUS)
                .selectable(false)
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .hover(|s| s.color(theme::fg()).background(theme::canvas_hover()))
        })
}

/// The same button as on the review form, sized for the byline.
fn thread_action(label: &'static str, action: impl Fn() + 'static) -> floem::AnyView {
    crate::ui::widgets::action_button(
        move || label.to_string(),
        "finding-action",
        false,
        || true,
        action,
    )
    .style(|s| s.height(24.0).padding_horiz(8.0))
    .into_any()
}

fn short_finding(value: &str) -> String {
    format!("finding {}", &value[..value.len().min(8)])
}

/// The lines a thread is on, under its header. They come from the loaded
/// file, which is asked for when nothing has loaded it yet; a load fills
/// `files` without opening a tab. A thread from GitHub brings the hunk
/// its comment was left on, `hunk`, which stands in for the file when
/// the thread is outdated or the checkout is not at the pull request's
/// head, since GitHub's line numbers are the head's: a root ahead of the
/// pull request, or a checkout left stale, would put the comment's number
/// on another line. The window is then the hunk's: the commented line
/// and the few above it.
fn anchor_block(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    anchor: Anchor,
    outdated: bool,
    hunk: Option<String>,
) -> impl IntoView {
    let path = anchor.path.clone();
    let loaded = Memo::new(move |_| state.files.with(|m| m.contains_key(&path)));
    let hunk = hunk
        .map(|h| hunk_tail(&h, theme::HUNK_LINES))
        .filter(|h| !h.is_empty());
    let at_head = Memo::new(move |_| {
        let checkout = state.item.with(|i| {
            i.as_ref()
                .and_then(|i| i.checkout.as_ref())
                .map(|c| c.head_sha.clone())
        });
        let pr = state
            .pull_request
            .with(|p| p.as_ref().map(|p| p.head_sha.clone()));
        checkout.is_some() && checkout == pr && state.stale_head.with(Option::is_none)
    });
    // The file's lines are wanted when there is no hunk to fall back on,
    // or when the file is where the hunk's numbers count.
    let has_hunk = hunk.is_some();
    let from_file = move || !has_hunk || (!outdated && at_head.get());
    // Asked for once there are files to ask of: a pull request shown
    // before its checkout has none, and a read of the checkout that is
    // not there yet fails.
    {
        let path = anchor.path.clone();
        let backend = backend.clone();
        floem::reactive::Effect::new(move |asked: Option<bool>| {
            if asked == Some(true) || state.files_pending.with(Option::is_some) {
                return asked.unwrap_or(false);
            }
            if from_file() && state.begin_load(&path) {
                backend.open_file(&path);
            }
            true
        });
    }
    // A comment from GitHub on one line is shown with the few above it,
    // as its hunk would show them, so the line is not alone.
    let lines_anchor = if has_hunk && anchor.start_line == anchor.line {
        Anchor {
            start_line: anchor
                .line
                .saturating_sub(theme::HUNK_LINES as u32 - 1)
                .max(1),
            ..anchor.clone()
        }
    } else {
        anchor.clone()
    };
    let cut_again = Rc::new(Cell::new(false));
    let asked = cut_again.clone();
    let block = dyn_container(
        move || (loaded.get(), from_file()),
        move |(loaded, from_file)| {
            let file = (loaded && from_file)
                .then(|| state.file(&lines_anchor.path))
                .flatten()
                .filter(|f| !has_hunk || f.scope == perch_git::Scope::Branch);
            let (lines, hunk_commit) = match (file, &hunk) {
                (Some(file), _) => (anchored_lines(&file, &lines_anchor, usize::MAX).0, None),
                (None, Some(hunk)) => (hunk.clone(), Some(lines_anchor.commit_sha.clone())),
                (None, None) => return Empty::new().into_any(),
            };
            Snippet {
                app,
                state,
                backend: backend.clone(),
                thread_id: thread_id.clone(),
                path: lines_anchor.path.clone(),
                side: lines_anchor.side,
                hunk_commit,
            }
            .view(lines, theme::ANCHOR_LINES, asked.clone())
        },
    )
    .debug_name("thread-lines");
    let id = block.id();
    block
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if cut_again.replace(false) {
                id.scroll_to(None);
            }
        })
        .style(|s| s.width_full())
}

// ---------------------------------------------------------------------
// The composer's place
// ---------------------------------------------------------------------

/// A row that opens the composer when nothing is in it: the box the
/// question will go in, with its placeholder, before it is a box.
/// What the ask box says: what it asks about, or, while a composer is
/// open in the code, where that is, since a click goes back to it.
fn ask_box_label(state: ReviewState) -> String {
    if state.composer_in_code() {
        let lines = state.composer.with(|c| {
            c.as_ref()
                .and_then(|c| c.anchor.as_ref())
                .map(|a| a.label())
        });
        return match lines {
            Some(lines) => format!("Your comment on {lines} is open in Code…"),
            None => "Your comment is open in Code…".to_string(),
        };
    }
    format!("Ask about this {}…", threads::subject_word(state))
}

pub fn ask_box(app: AppState, state: ReviewState) -> impl IntoView {
    Stack::horizontal((
        sidebar_glyph(SidebarIcon::Thread, theme::fg_subtle)
            .style(|s| s.size(13.0, 13.0).margin_right(8.0)),
        Label::derived(move || ask_box_label(state)).style(|s| {
            s.font_size(theme::TEXT_BODY)
                .color(theme::fg_subtle())
                .selectable(false)
        }),
    ))
    .on_event_stop(el::Click, move |_, _| {
        state.ask_on_page(threads::defaults(app));
    })
    .style(|s| {
        s.items_center()
            .width_full()
            .height(theme::ASK_BOX_HEIGHT)
            .padding_horiz(18.0)
            .background(theme::perch_bg())
            .border(1.0)
            .border_color(theme::border_muted())
            .border_radius(14.0)
            .hover(|s| {
                s.background(theme::canvas_hover())
                    .border_color(theme::border())
                    .cursor(CursorStyle::Text)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use floem::action::add_overlay;
    use floem::headless::{HeadlessHarness, TestRoot};

    use crate::review::header::tests::{named, rect};

    #[test]
    fn summary_credit_ends_with_the_model_name_at_every_speed() {
        for model in [
            "gpt-6.3-astra",
            "gpt-6.3-astra (Fast)",
            "gpt-6.3-astra (Ultrafast)",
        ] {
            let root = TestRoot::new();
            let row = Stack::horizontal((summary_credit(model.into()),));
            let mut harness = HeadlessHarness::new_with_size(root, row, 300.0, 40.0);
            harness.rebuild();
            harness.paint();

            let name = rect(&harness, "\"Astra 6.3\"");
            let credit = rect(&harness, "description-summary-model");
            assert!(
                (credit.x1 - name.x1).abs() < 1.0,
                "{model}: {credit:?} {name:?}"
            );
        }
    }

    fn hearts(count: u32, mine: bool, reactors: &[&str]) -> ReactionGroup {
        ReactionGroup {
            kind: ReactionKind::Heart,
            count,
            viewer_reacted: mine,
            reactors: reactors.iter().map(|r| r.to_string()).collect(),
        }
    }

    /// A reviewer who only approved, with no comment anywhere, has their
    /// face from the review itself.
    #[test]
    fn a_reviewer_who_only_approved_has_their_face() {
        let state = ReviewState::new();
        state
            .discussion
            .set(Some(std::sync::Arc::new(perch_core::Discussion {
                reviews: vec![perch_core::Review {
                    id: 1,
                    remote_id: None,
                    handle: None,
                    user: "nomiero".into(),
                    user_avatar_url: "https://avatars/nomiero".into(),
                    body: "Thanks, LGTM".into(),
                    state: "APPROVED".into(),
                    submitted_at: None,
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: false,
                }],
                ..Default::default()
            })));
        assert_eq!(avatar_url_for(state, "nomiero"), "https://avatars/nomiero");
        assert_eq!(avatar_url_for(state, "someone"), "");
    }

    fn finding(
        disposition: perch_core::FindingDisposition,
        verification: perch_core::FindingVerification,
    ) -> perch_core::Finding {
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        perch_core::Finding {
            id: "f-1".into(),
            item_id: "pr".into(),
            stable_key: "k".into(),
            thread_id: "t".into(),
            created_group_id: Some("group-3".into()),
            disposition,
            verification,
            dismissal_reason: None,
            possible_duplicate_of: None,
            duplicate_of: None,
            primary_observation_id: None,
            last_verified_snapshot_id: None,
            last_verified_head_sha: Some("d1dc594".into()),
            last_checked_snapshot_id: None,
            last_checked_head_sha: Some("d1dc594".into()),
            created_at: at,
            updated_at: at,
        }
    }

    #[test]
    fn a_finding_is_still_present_only_once_a_later_review_saw_it() {
        use perch_core::{FindingDisposition, FindingVerification};
        let present = finding(FindingDisposition::Open, FindingVerification::Present);
        assert!(finding_status(&present, false).is_none());
        assert_eq!(finding_status(&present, true).unwrap().0, "Still present");
        let fixed = finding(
            FindingDisposition::VerifiedFixed,
            FindingVerification::Fixed,
        );
        assert_eq!(
            finding_status(&fixed, false).unwrap().0,
            "\u{2713} Verified fixed"
        );
        let dismissed = finding(FindingDisposition::Dismissed, FindingVerification::Present);
        assert_eq!(finding_status(&dismissed, true).unwrap().0, "Dismissed");
    }

    #[test]
    fn a_finding_wraps_in_a_split_diff_and_its_number_opens_the_original_review() {
        use crate::backend::Command;
        use crate::ui::agents::test_support::{click, review, set_reviews, settle, shown};
        use perch_core::{FindingDisposition, FindingSeverity, FindingVerification};

        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut summary = ReviewFindingSummary {
            finding: finding(FindingDisposition::Open, FindingVerification::Present),
            severity: FindingSeverity::Note,
            primary_attempt_id: None,
            attributions: vec![("gemini".into(), "gemini-4-neon".into(), "xhigh".into())],
            seen_in_reviews: vec![3],
            backend: None,
            model: None,
            original_review_number: Some(3),
            title: "Check the empty prefix".into(),
            other_reviews: Vec::new(),
        };
        let mut item = perch_core::Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            summary.finding.created_at,
        );
        item.id = "pr".into();
        state.item.set(Some(std::sync::Arc::new(item)));
        set_reviews(app, vec![review(4, &[]), review(3, &[])]);
        app.update_review_finding("pr".into(), summary.clone());
        let (backend, mut commands) = Backend::recording();
        let view = finding_controls(
            app,
            state,
            Rc::new(backend),
            "t".into(),
            theme::THREAD_INSET,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 844.0, 220.0);
        settle(&mut harness);

        let first = rect(&harness, "finding-severity");
        let sha = rect(&harness, "finding-checked-sha");
        assert!((first.center().y - sha.center().y).abs() < 2.0);
        assert!(!shown(&harness, "finding-status"));
        assert!(shown(&harness, "Gemini Neon 4 (xhigh)"));
        assert!(shown(&harness, "Review #3"));

        harness.set_size(342.0, 220.0);
        summary.attributions.push((
            "opencode".into(),
            "provider/a-very-long-model-id".into(),
            "high".into(),
        ));
        summary.seen_in_reviews.push(4);
        app.update_review_finding("pr".into(), summary);
        settle(&mut harness);
        let band = rect(&harness, "finding-band");
        let reviewer = rect(&harness, "finding-reviewer");
        let dismiss = rect(&harness, "finding-action");
        let original = rect(&harness, "view-original");
        assert!(reviewer.x1 <= band.x1 && dismiss.x1 <= band.x1);
        assert!(original.y0 >= reviewer.y1);
        assert!((original.center().y - dismiss.center().y).abs() < 2.0);
        assert!(shown(&harness, "Still present"));
        assert!(shown(&harness, "\"Reviews\""));
        click(&mut harness, "\"Dismiss\"");
        assert!(
            matches!(commands.try_recv(), Ok(Command::DismissReviewFinding { finding_id, .. }) if finding_id == "f-1")
        );
        click(&mut harness, "view-original");
        assert!(
            matches!(commands.try_recv(), Ok(Command::OpenReviewSnapshot { group_id, .. }) if group_id == "group-3")
        );
        assert!(shown(&harness, "\"#3\""));
        assert!(!shown(&harness, "view-original"));
        assert!(!shown(&harness, "\"Dismiss\""));
    }

    #[test]
    fn a_finding_keeps_multi_reviewer_provenance_on_one_line_and_wraps_cleanly() {
        use crate::ui::agents::test_support::{review, set_reviews, settle, shown};
        use perch_core::{FindingDisposition, FindingSeverity, FindingVerification};

        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut f = finding(FindingDisposition::Open, FindingVerification::Present);
        f.created_group_id = Some("group-1".into());
        f.last_verified_head_sha = Some("a3e6d1e".into());
        f.last_checked_head_sha = Some("a3e6d1e".into());
        let summary = ReviewFindingSummary {
            finding: f,
            severity: FindingSeverity::Medium,
            primary_attempt_id: None,
            attributions: vec![
                ("gemini".into(), "gemini-4-neon".into(), "xhigh".into()),
                (
                    "claude-code".into(),
                    "claude-fable-5-2".into(),
                    "medium".into(),
                ),
                ("codex".into(), "codex-astra-6-3".into(), "max".into()),
            ],
            seen_in_reviews: vec![1],
            backend: None,
            model: None,
            original_review_number: Some(1),
            title: "Ranges >= 4 GiB".into(),
            other_reviews: Vec::new(),
        };
        let mut item = perch_core::Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            summary.finding.created_at,
        );
        item.id = "pr".into();
        state.item.set(Some(std::sync::Arc::new(item)));
        set_reviews(app, vec![review(1, &[])]);
        app.update_review_finding("pr".into(), summary);
        let (backend, _commands) = Backend::recording();
        let view = Stack::vertical((finding_controls(
            app,
            state,
            Rc::new(backend),
            "t".into(),
            theme::THREAD_INSET,
        ),))
        .style(|s| s.flex_col().width_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 844.0, 220.0);
        settle(&mut harness);

        let band = rect(&harness, "finding-band");
        let severity = rect(&harness, "finding-severity");
        let reviewer = rect(&harness, "finding-reviewer");
        let provenance = rect(&harness, "finding-provenance");
        let sha = rect(&harness, "finding-checked-sha");
        let dismiss = rect(&harness, "finding-action");
        assert!((severity.center().y - provenance.center().y).abs() < 2.0);
        assert!((severity.center().y - sha.center().y).abs() < 2.0);
        assert!((severity.center().y - dismiss.center().y).abs() < 2.0);
        assert!(reviewer.x1 <= provenance.x0);
        assert!(provenance.x1 <= dismiss.x0 && dismiss.x1 <= band.x1);
        assert!(
            band.height() < 46.0,
            "expected single-row band height, got {}",
            band.height()
        );
        assert!(shown(&harness, "Review #1"));
        assert!(shown(&harness, "\"(\""));
        assert!(shown(&harness, "\")\""));
        assert!(!shown(&harness, "reported in"));

        // In a split diff, provenance and actions wrap together onto a balanced second row.
        harness.set_size(342.0, 220.0);
        settle(&mut harness);
        let band = rect(&harness, "finding-band");
        let reviewer = rect(&harness, "finding-reviewer");
        let provenance = rect(&harness, "finding-provenance");
        let dismiss = rect(&harness, "finding-action");
        assert!(provenance.y0 >= reviewer.y1);
        assert!((provenance.center().y - dismiss.center().y).abs() < 2.0);
        assert!((provenance.x0 - (band.x0 + theme::THREAD_INSET)).abs() < 2.0);
        assert!((band.x1 - theme::THREAD_INSET - dismiss.x1).abs() < 2.0);
        assert!(provenance.x1 <= dismiss.x0);
    }

    #[test]
    fn a_fixed_finding_cites_its_original_review_and_fix_commit() {
        use crate::ui::agents::test_support::{review, set_reviews, settle, shown};
        use perch_core::{FindingDisposition, FindingSeverity, FindingVerification};

        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut f = finding(
            FindingDisposition::VerifiedFixed,
            FindingVerification::Fixed,
        );
        f.created_group_id = Some("group-1".into());
        f.last_verified_head_sha = Some("b7f92c1".into());
        f.last_checked_head_sha = Some("b7f92c1".into());
        let summary = ReviewFindingSummary {
            finding: f,
            severity: FindingSeverity::High,
            primary_attempt_id: None,
            attributions: vec![("gemini".into(), "gemini-4-neon".into(), "xhigh".into())],
            seen_in_reviews: vec![1, 2],
            backend: None,
            model: None,
            original_review_number: Some(1),
            title: "Fixed issue".into(),
            other_reviews: Vec::new(),
        };
        let mut item = perch_core::Item::new(
            &"slatedb/slatedb".parse().unwrap(),
            summary.finding.created_at,
        );
        item.id = "pr".into();
        state.item.set(Some(std::sync::Arc::new(item)));
        set_reviews(app, vec![review(2, &[]), review(1, &[])]);
        app.update_review_finding("pr".into(), summary);
        let (backend, _commands) = Backend::recording();
        let view = finding_controls(
            app,
            state,
            Rc::new(backend),
            "t".into(),
            theme::THREAD_INSET,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 844.0, 220.0);
        settle(&mut harness);

        assert!(shown(&harness, "Verified fixed"));
        assert!(shown(&harness, "Review #1"));
        assert!(shown(&harness, "\"fixed\""));
        assert!(shown(&harness, "b7f92c1"));
        assert!(!shown(&harness, "\"Reviews\""));
        assert!(!shown(&harness, ", #2"));
        assert!(!shown(&harness, "\"Dismiss\""));
        let band = rect(&harness, "finding-band");
        let severity = rect(&harness, "finding-severity");
        let provenance = rect(&harness, "finding-provenance");
        assert!((severity.center().y - provenance.center().y).abs() < 2.0);
        assert!((band.x1 - theme::THREAD_INSET - provenance.x1).abs() < 2.0);
        assert!(theme::dark_check::light_left(&mut harness).is_empty());
    }

    /// A pill's tip names who left it as GitHub's does, the reader as
    /// You, first, whether or not GitHub has caught up with a toggle.
    #[test]
    fn a_reactions_tip_names_who_left_it() {
        let me = Some("me");
        let tip = |g: ReactionGroup| reacted_tip(&g, me);
        assert_eq!(
            tip(hearts(1, false, &["octocat"])),
            "octocat reacted with heart emoji"
        );
        assert_eq!(
            tip(hearts(2, false, &["a", "b"])),
            "a and b reacted with heart emoji"
        );
        assert_eq!(
            tip(hearts(3, false, &["a", "b", "c"])),
            "a, b, and c reacted with heart emoji"
        );
        assert_eq!(
            tip(hearts(12, false, &["a", "b"])),
            "a, b, and 10 more reacted with heart emoji"
        );
        assert_eq!(
            tip(hearts(5, false, &["a"])),
            "a and 4 more reacted with heart emoji"
        );
        assert_eq!(
            tip(hearts(2, true, &["a", "me"])),
            "You and a reacted with heart emoji"
        );
        // Just added, and GitHub not yet asked: You, counted in.
        assert_eq!(
            tip(hearts(2, true, &["a"])),
            "You and a reacted with heart emoji"
        );
        // Just taken back: the reader's name goes before GitHub's answer.
        assert_eq!(
            tip(hearts(1, false, &["me", "a"])),
            "a reacted with heart emoji"
        );
        // Nobody named, as an older build kept it.
        assert_eq!(
            tip(hearts(1, false, &[])),
            "1 person reacted with heart emoji"
        );
        assert_eq!(
            tip(hearts(3, false, &[])),
            "3 people reacted with heart emoji"
        );
        assert_eq!(tip(hearts(1, true, &[])), "You reacted with heart emoji");
        // The reader not known yet: GitHub's names as they are.
        assert_eq!(
            reacted_tip(&hearts(2, true, &["me", "a"]), None),
            "me and a reacted with heart emoji"
        );
        assert_eq!(
            reacted_tip(
                &ReactionGroup {
                    kind: ReactionKind::ThumbsUp,
                    ..hearts(1, false, &["a"])
                },
                me
            ),
            "a reacted with thumbs up emoji"
        );
    }

    /// Where a tip opened at `at` in a 400 by 300 window lands, and the
    /// view under a point beside it. The frame is given the class and
    /// place floem's tooltip gives it.
    fn tip_at(at: (f64, f64)) -> (Rect, Option<floem::ViewId>) {
        let root = TestRoot::new();
        let page = Empty::new().debug_name("page").style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, page, 400.0, 300.0);
        add_overlay(
            within_window(tip_body(|| "Agents".to_string()).debug_name("tip"))
                .class(TooltipClass)
                .style(move |s| s.inset_left(at.0).inset_top(at.1)),
        );
        for _ in 0..2 {
            harness.rebuild();
            harness.paint();
        }
        let page = named(harness.root_id(), "page").unwrap();
        let hit = harness
            .element_id_at(5.0, 5.0)
            .map(|e| e.owning_id())
            .filter(|id| *id == page);
        (rect(&harness, "tip"), hit)
    }

    /// A card drawn while its pull request waits for a checkout asks for
    /// its file once the checkout is here, not of the one that is not.
    #[test]
    fn a_card_waits_for_the_checkout_to_ask_for_its_file() {
        let _root = TestRoot::new();
        let state = ReviewState::new();
        state
            .files_pending
            .set(Some(crate::review::model::Preparing::Working {
                message: String::new(),
                percent: None,
            }));
        let anchor = Anchor {
            path: "src/x.rs".into(),
            start_line: 1,
            line: 1,
            side: perch_core::Side::Right,
            commit_sha: String::new(),
        };
        let _card = anchor_block(
            AppState::new(),
            state,
            Rc::new(Backend::detached()),
            "t1".into(),
            anchor,
            false,
            None,
        );
        assert!(!state.is_loading("src/x.rs"), "no checkout to ask of");

        state.files_pending.set(None);
        assert!(state.is_loading("src/x.rs"), "asked once it is here");
    }

    #[test]
    fn a_tip_stays_inside_the_window() {
        let (tip, hit) = tip_at((20.0, 20.0));
        assert_eq!(
            (tip.x0, tip.y0),
            (20.0, 20.0),
            "room to spare: at the point"
        );
        assert!(hit.is_some(), "the frame lets the pointer through");

        let (tip, _) = tip_at((390.0, 20.0));
        assert_eq!(
            (tip.x1.round(), tip.y0),
            (400.0, 20.0),
            "moved left to the right edge"
        );

        let (tip, _) = tip_at((20.0, 295.0));
        assert_eq!(
            (tip.x0, tip.y1.round()),
            (20.0, 300.0),
            "moved up to the bottom edge"
        );
    }

    #[test]
    fn a_tip_wraps_a_long_url_inside_its_box() {
        use floem::style::LineHeight;
        use floem::text::{Attrs, AttrsList, LineHeightValue, TextLayout, TextWrapMode};

        let url = "https://discord.com/channels/1232385660460204122/1463597603357986837/1463599957406777526";
        let measure = |wrap: OverflowWrap, leading: LineHeightValue, width: f64| {
            let mut layout = TextLayout::new();
            layout.set_text_wrap_mode(TextWrapMode::Wrap);
            layout.set_overflow_wrap(wrap);
            layout.set_text(
                url,
                AttrsList::new(
                    Attrs::new()
                        .font_size(theme::TEXT_BADGE)
                        .line_height(leading),
                ),
                None,
            );
            layout.set_size(width as f32, f32::MAX);
            layout.size()
        };

        for at in [(20.0, 20.0), (390.0, 20.0)] {
            let root = TestRoot::new();
            let page = Empty::new().debug_name("page").style(|s| s.size_full());
            let mut harness = HeadlessHarness::new_with_size(root, page, 400.0, 300.0);
            add_overlay(
                within_window(tip_body(move || url.to_string()).debug_name("tip"))
                    .class(TooltipClass)
                    .style(move |s| s.inset_left(at.0).inset_top(at.1)),
            );
            for _ in 0..2 {
                harness.rebuild();
                harness.paint();
            }
            let tip_id = named(harness.root_id(), "tip").expect("tip is drawn");
            let outer = tip_id.get_visual_rect_no_clip();
            let content = harness.get_content_rect(tip_id);
            let leading = harness.get_computed_style(tip_id).get(LineHeight);
            let taffy = tip_id.taffy();
            let text = taffy
                .borrow()
                .layout(taffy.borrow().children(tip_id.taffy_node()).unwrap()[0])
                .unwrap()
                .size;
            assert!(
                outer.width() <= 320.5,
                "tip at {at:?} stays within max width: outer={outer:?}"
            );
            assert!(
                outer.x0 >= -0.5 && outer.x1 <= 400.5,
                "tip at {at:?} stays inside the window: outer={outer:?}"
            );
            assert!(
                f64::from(text.width) <= content.width() + 0.5,
                "text stays inside tip at {at:?}: text={text:?} content={content:?}"
            );

            let normal = measure(OverflowWrap::Normal, leading, content.width());
            let wrapped = measure(OverflowWrap::Anywhere, leading, content.width());
            assert!(
                normal.width > content.width() + 1.0,
                "precondition: normal wrap would overflow ({normal:?} vs {content:?})"
            );
            assert!(
                wrapped.width <= content.width() + 0.5,
                "emergency-wrapped URL fits in content width: wrapped={wrapped:?} content={content:?}"
            );
            assert!(
                (content.height() - wrapped.height).abs() < 0.5,
                "tip height matches wrapped lines ({}) at {at:?}, not {}",
                wrapped.height,
                content.height()
            );
        }
    }

    #[test]
    fn a_hunks_last_lines_are_numbered_on_the_side_they_count_in() {
        let hunk = "@@ -40,3 +40,4 @@ fn write()\n let a = 1;\n-let b = 2;\n+let b = 3;\n+let c = 4;\n let d = 5;\n\\ No newline at end of file";
        let lines = hunk_tail(hunk, 4);
        assert_eq!(
            lines,
            vec![
                CodeLine {
                    number: Some(41),
                    tint: Tint::Removed,
                    text: "let b = 2;".into(),
                    spans: Vec::new(),
                },
                CodeLine {
                    number: Some(41),
                    tint: Tint::Added,
                    text: "let b = 3;".into(),
                    spans: Vec::new(),
                },
                CodeLine {
                    number: Some(42),
                    tint: Tint::Added,
                    text: "let c = 4;".into(),
                    spans: Vec::new(),
                },
                CodeLine {
                    number: Some(43),
                    tint: Tint::Plain,
                    text: "let d = 5;".into(),
                    spans: Vec::new(),
                },
            ]
        );
        // The whole hunk when it is short, and nothing from nothing.
        assert_eq!(hunk_tail(hunk, 10).len(), 5);
        assert_eq!(
            hunk_tail(hunk, 10)[0].number,
            Some(40),
            "a context line counts on the head side"
        );
        assert!(hunk_tail("", 4).is_empty());
        assert!(hunk_tail("@@ -1 +1 @@", 4).is_empty());
    }

    #[test]
    fn a_hunk_without_a_header_has_lines_but_no_numbers() {
        let lines = hunk_tail(" a\n+b", 4);
        assert_eq!(
            lines.iter().map(|l| l.number).collect::<Vec<_>>(),
            [None, None]
        );
        assert_eq!(lines[1].tint, Tint::Added);
    }

    #[test]
    fn anchored_lines_come_from_the_buffer_with_the_removed_lines_between() {
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nb2\nc\nd\n".into(),
            "a\nb\nc\nd\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        let anchor = |start, line| Anchor {
            path: "src/x.rs".into(),
            start_line: start,
            line,
            side: perch_core::Side::Right,
            commit_sha: "h".into(),
        };
        let (lines, more) = anchored_lines(&file, &anchor(1, 3), 8);
        assert_eq!(more, 0);
        assert_eq!(
            lines
                .iter()
                .map(|l| (l.number, l.tint, l.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (Some(1), Tint::Plain, "a"),
                (Some(2), Tint::Removed, "b"),
                (Some(2), Tint::Modified, "b2"),
                (Some(3), Tint::Plain, "c")
            ]
        );
        let (lines, more) = anchored_lines(&file, &anchor(1, 4), 2);
        assert_eq!(
            (lines.len(), more),
            (2, 3),
            "cut to the cap, and the rest counted"
        );
        assert!(
            anchored_lines(&file, &anchor(40, 50), 8).0.is_empty(),
            "past the end is nothing"
        );

        // The same numeric line on the base side is the old b alone, not
        // the old/new pair that occupies head line 2 in the unified view.
        let mut base_anchor = anchor(2, 2);
        base_anchor.side = perch_core::Side::Left;
        let (lines, more) = anchored_lines(&file, &base_anchor, 8);
        assert_eq!(more, 0);
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.number, line.tint, line.text.as_str()))
                .collect::<Vec<_>>(),
            [(Some(2), Tint::Removed, "b")]
        );
    }

    /// Lines carry the editor's colours: a head line its head spans, a
    /// removed one its base spans, on either side.
    #[test]
    fn anchored_lines_carry_their_sides_spans() {
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "fn a() {}\nfn c() {}\n".into(),
            "fn a() {}\nfn b() {}\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        let anchor = |side| Anchor {
            path: "src/x.rs".into(),
            start_line: 1,
            line: 2,
            side,
            commit_sha: "h".into(),
        };
        let (lines, _) = anchored_lines(&file, &anchor(perch_core::Side::Right), 8);
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert!(!line.spans.is_empty(), "{line:?}");
        }
        assert_eq!(lines[1].tint, Tint::Removed);
        assert_eq!(lines[1].spans, file.base_spans.line(1));
        assert_eq!(lines[2].spans, file.head_spans.line(1));
        let (lines, _) = anchored_lines(&file, &anchor(perch_core::Side::Left), 8);
        assert_eq!(lines[1].spans, file.base_spans.line(1));
    }

    #[test]
    fn the_key_follows_what_github_can_edit_and_not_a_threads_messages() {
        use crate::review::timeline::tests::at;
        let comment = |edited: Option<&str>| {
            Card::Comment(IssueComment {
                remote_id: None,
                handle: None,
                reactions: Default::default(),
                id: 7,
                user: "chris".into(),
                user_avatar_url: String::new(),
                body: "q".into(),
                created_at: at("2026-09-15T09:14:00Z"),
                updated_at: edited.map(at),
                html_url: String::new(),
                viewer_can_delete: false,
                viewer_can_update: false,
            })
        };
        assert_ne!(
            key(&comment(None)),
            key(&comment(Some("2026-09-16T09:14:00Z")))
        );
        let event = |kind| Card::Event(PullEvent::new(kind, at("2026-09-15T09:14:00Z"), "rohan"));
        assert_ne!(
            key(&event(PullEventKind::Opened)),
            key(&event(PullEventKind::Closed))
        );
    }

    /// The picker opens the way its face prefers while the window has room
    /// there, and turns on an axis only when the other way has room.
    #[test]
    fn the_picker_turns_only_where_it_would_leave_the_window() {
        let window = Size::new(1000.0, 800.0);
        let face = |x: f64, y: f64| Rect::new(x, y, x + 26.0, y + 26.0);
        let row = Placement::preferred(false);
        let byline = Placement::preferred(true);
        let at = |above, rightward| Placement { above, rightward };

        assert_eq!(row.fitted(face(100.0, 400.0), window), at(true, true));
        assert_eq!(byline.fitted(face(700.0, 400.0), window), at(false, false));
        // Too near the top for the row's, too near the bottom for the
        // byline's.
        assert_eq!(row.fitted(face(100.0, 20.0), window), at(false, true));
        assert_eq!(byline.fitted(face(700.0, 760.0), window), at(true, false));
        // Too near the right for the row's, too near the left for the
        // byline's.
        assert_eq!(row.fitted(face(900.0, 400.0), window), at(true, false));
        assert_eq!(byline.fitted(face(100.0, 400.0), window), at(false, true));
        // A window with room on neither side keeps the face's own way.
        let small = Size::new(200.0, 60.0);
        assert_eq!(row.fitted(face(100.0, 20.0), small), row);
        assert_eq!(byline.fitted(face(100.0, 20.0), small), byline);
    }

    #[test]
    fn more_row_expands_and_collapses_truncated_anchor_lines() {
        use crate::ui::agents::test_support::{click, settle, shown};

        let root = TestRoot::new();
        let state = ReviewState::new();
        let body: String = (1..=12).map(|i| format!("line-{i:02}\n")).collect();
        let file = crate::backend::build_loaded_file(
            "notes.txt".into(),
            body,
            String::new(),
            Some(perch_git::ChangeStatus::Added),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.files.update(|files| {
            files.insert("notes.txt".into(), std::sync::Arc::new(file));
        });

        let anchor = |start, end| Anchor {
            path: "notes.txt".into(),
            start_line: start,
            line: end,
            side: perch_core::Side::Right,
            commit_sha: String::new(),
        };
        let backend = Rc::new(Backend::detached());
        let app = AppState::new();
        let view = Stack::vertical((
            anchor_block(
                app,
                state,
                backend.clone(),
                "t-long".into(),
                anchor(1, 12),
                false,
                None,
            )
            .debug_name("long-anchor"),
            anchor_block(
                app,
                state,
                backend.clone(),
                "t-one".into(),
                anchor(1, 9),
                false,
                None,
            )
            .debug_name("one-anchor"),
            anchor_block(
                app,
                state,
                backend,
                "t-short".into(),
                anchor(1, 8),
                false,
                None,
            )
            .debug_name("short-anchor"),
        ))
        .style(|s| s.flex_col().width(480.0));

        let mut harness = HeadlessHarness::new_with_size(root, view, 500.0, 800.0);
        settle(&mut harness);

        let long_id = named(harness.root_id(), "long-anchor").unwrap();
        let one_id = named(harness.root_id(), "one-anchor").unwrap();
        let short_id = named(harness.root_id(), "short-anchor").unwrap();

        // Short anchor (<= ANCHOR_LINES) has no toggle row.
        assert!(named(short_id, "thread-lines-more").is_none());

        // Singular vs plural labels on truncated anchors.
        assert!(named(one_id, "Label: \"Show 1 more line\"").is_some());
        assert!(named(long_id, "Label: \"Show 4 more lines\"").is_some());
        assert!(named(long_id, "Label: \"line-08\"").is_some());
        assert!(named(long_id, "Label: \"line-09\"").is_none());

        let collapsed_height = long_id.get_visual_rect_no_clip().height();

        // Clicking expands the long anchor without affecting the sibling.
        let toggle = named(long_id, "thread-lines-more").unwrap();
        let center = toggle.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        settle(&mut harness);

        assert!(state.anchor_expanded("t-long"));
        assert!(!state.anchor_expanded("t-one"));
        assert!(named(long_id, "Label: \"line-09\"").is_some());
        assert!(named(long_id, "Label: \"line-12\"").is_some());
        assert!(named(long_id, "Label: \"Show less\"").is_some());
        assert!(named(one_id, "Label: \"Show 1 more line\"").is_some());
        let expanded_height = long_id.get_visual_rect_no_clip().height();
        assert!(
            ((expanded_height - collapsed_height) - 4.0 * theme::CODE_ROW_HEIGHT).abs() < 1.0,
            "expanded by 4 rows: {collapsed_height} -> {expanded_height}"
        );

        // Clicking Show less collapses back to the preview cap.
        let toggle = named(long_id, "thread-lines-more").unwrap();
        let center = toggle.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        settle(&mut harness);

        assert!(!state.anchor_expanded("t-long"));
        assert!(named(long_id, "Label: \"line-09\"").is_none());
        assert!(named(long_id, "Label: \"Show 4 more lines\"").is_some());
        assert!((long_id.get_visual_rect_no_clip().height() - collapsed_height).abs() < 1.0);

        // Keyboard Enter and Space toggle expansion and keep the toggle usable.
        let press = |code: Code| {
            floem::event::Event::Key(KeyboardEvent {
                state: KeyState::Down,
                key: match code {
                    Code::Enter => floem::prelude::Key::Named(floem::prelude::NamedKey::Enter),
                    Code::Space => floem::prelude::Key::Character(" ".into()),
                    _ => unreachable!(),
                },
                code,
                location: Default::default(),
                modifiers: Modifiers::empty(),
                repeat: false,
                is_composing: false,
            })
        };
        let one_toggle = named(one_id, "thread-lines-more").unwrap();
        one_toggle.request_focus();
        settle(&mut harness);
        harness.dispatch_event(press(Code::Enter));
        settle(&mut harness);
        assert!(state.anchor_expanded("t-one"));
        assert!(named(one_id, "Label: \"line-09\"").is_some());
        assert!(named(one_id, "Label: \"Show less\"").is_some());

        // Focus remains on the toggle, so pressing Space collapses it again.
        harness.dispatch_event(press(Code::Space));
        settle(&mut harness);
        assert!(!state.anchor_expanded("t-one"));
        assert!(named(one_id, "Label: \"line-09\"").is_none());
        assert!(shown(&harness, "Label: \"Show 1 more line\""));

        // Verify clicking helper also hits the first toggle cleanly.
        click(&mut harness, "thread-lines-more");
        assert!(state.anchor_expanded("t-long"));
    }

    fn snippet_thread(
        id: &str,
        start: u32,
        end: u32,
        side: perch_core::Side,
        outdated: bool,
        hunk: Option<&str>,
    ) -> CommentThread {
        use perch_core::{Author, CommentMessage, ThreadOrigin};
        let origin = if hunk.is_some() {
            ThreadOrigin::Remote
        } else {
            ThreadOrigin::Local
        };
        CommentThread {
            id: id.into(),
            worktree_id: "wt".into(),
            origin,
            remote: None,
            anchor: Some(Anchor {
                path: "src/vfs_uring.rs".into(),
                start_line: start,
                line: end,
                side,
                commit_sha: "h".into(),
            }),
            outdated,
            resolved: false,
            can_resolve: false,
            created_at: crate::review::timeline::tests::at("2026-09-16T12:00:00Z"),
            messages: vec![CommentMessage {
                id: format!("{id}-m0"),
                thread_id: id.into(),
                origin,
                author: Author::User,
                body: format!("body {id}"),
                created_at: crate::review::timeline::tests::at("2026-09-16T12:00:00Z"),
                run: None,
                remote_id: hunk.map(|_| perch_core::RemoteId::new(format!("gh:rc:{id}"))),
                handle: None,
                html_url: None,
                diff_hunk: hunk.map(str::to_string),
                reactions: Default::default(),
            }],
        }
    }

    fn numbered_file(lines: usize) -> LoadedFile {
        let text: String = (1..=lines)
            .map(|i| format!("let line_{i} = {i};\n"))
            .collect();
        crate::backend::build_loaded_file(
            "src/vfs_uring.rs".into(),
            text.clone(),
            text,
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        )
    }

    #[test]
    fn a_question_keeps_its_jump_until_its_line_is_visible() {
        use crate::ui::agents::test_support::{settle, shown};
        let root = TestRoot::new();
        let state = ReviewState::new();
        let path = "src/vfs_uring.rs";
        // A range and a single-line question share the same snippet.
        let threads = vec![
            snippet_thread("question", 12, 12, Side::Right, false, None),
            snippet_thread("range", 1, 12, Side::Right, false, None),
        ];
        state.set_comment_threads(Arc::new(threads.clone()));
        let view = file_threads_card(
            AppState::new(),
            state,
            Rc::new(Backend::detached()),
            Rc::new(|_| {}),
            FileThreads {
                fold_key: file_group_fold_key(path, &threads),
                path: path.into(),
                total: threads.len(),
                threads,
            },
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 750.0, 1100.0);
        settle(&mut harness);
        assert!(shown(&harness, "lines-jump"), "file still loading");
        state.finish_load(path, Arc::new(numbered_file(12)));
        settle(&mut harness);
        assert!(
            shown(&harness, "lines-jump"),
            "line 12 is beyond the preview"
        );
        state.toggle_anchor_lines("question");
        settle(&mut harness);
        assert!(!shown(&harness, "lines-jump"), "line 12 is now visible");
        assert!(shown(&harness, "on lines"), "the range keeps its label");
        state.toggle_anchor_lines("question");
        settle(&mut harness);
        assert!(shown(&harness, "lines-jump"));
    }

    #[test]
    fn plan_snippets_emits_hidden_lines_divider_between_disjoint_ranges() {
        let file = numbered_file(100);
        let clusters = cluster_threads(vec![
            snippet_thread("t1", 10, 12, perch_core::Side::Right, false, None),
            snippet_thread("t2", 50, 52, perch_core::Side::Right, false, None),
        ]);
        assert_eq!(clusters.len(), 2);
        let planned = plan_snippets(&clusters, &[vec![true], vec![true]], Some(&file), true);
        let first = planned[0].as_ref().expect("first snippet");
        assert_eq!(first.divider, None);
        assert_eq!(
            first
                .lines
                .iter()
                .filter_map(|l| l.number)
                .collect::<Vec<_>>(),
            vec![10, 11, 12]
        );
        let second = planned[1].as_ref().expect("second snippet");
        assert_eq!(
            second.divider,
            Some(FileDivider::HiddenLines {
                count: 37,
                next_line: 50
            })
        );
        assert_eq!(
            second
                .lines
                .iter()
                .filter_map(|l| l.number)
                .collect::<Vec<_>>(),
            vec![50, 51, 52]
        );
    }

    #[test]
    fn plan_snippets_bridges_small_gaps_and_continues_overlaps_without_divider() {
        let file = numbered_file(60);
        let clusters = cluster_threads(vec![
            snippet_thread("t1", 10, 12, perch_core::Side::Right, false, None),
            // Gap of 2 lines (13, 14) <= 2 * CONTEXT_LINES: bridged cleanly.
            snippet_thread("t2", 15, 17, perch_core::Side::Right, false, None),
            // Overlaps 16..=17: only continuation lines 18..=19 shown.
            snippet_thread("t3", 16, 19, perch_core::Side::Right, false, None),
        ]);
        let planned = plan_snippets(
            &clusters,
            &[vec![true], vec![true], vec![true]],
            Some(&file),
            true,
        );
        assert_eq!(
            planned[0]
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .filter_map(|l| l.number)
                .collect::<Vec<_>>(),
            vec![10, 11, 12]
        );
        assert_eq!(planned[1].as_ref().unwrap().divider, None);
        assert_eq!(
            planned[1]
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .filter_map(|l| l.number)
                .collect::<Vec<_>>(),
            vec![13, 14, 15, 16, 17]
        );
        assert_eq!(planned[2].as_ref().unwrap().divider, None);
        assert_eq!(
            planned[2]
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .filter_map(|l| l.number)
                .collect::<Vec<_>>(),
            vec![18, 19]
        );
    }

    #[test]
    fn plan_snippets_keeps_the_gaps_on_both_sides_of_a_folded_cluster() {
        let file = numbered_file(100);
        let clusters = cluster_threads(vec![
            snippet_thread("t1", 10, 12, perch_core::Side::Right, false, None),
            snippet_thread("t2", 11, 12, perch_core::Side::Right, false, None),
            snippet_thread("t3", 30, 32, perch_core::Side::Right, false, None),
            snippet_thread("t4", 50, 52, perch_core::Side::Right, false, None),
        ]);
        assert_eq!(clusters.len(), 3, "t1 and t2 share end_line 12");
        assert_eq!(clusters[0].threads.len(), 2);

        // t1 folded, t2 open -> cluster 0 still renders t2's lines (11..=12).
        // Folding t3 hides its code but leaves both 17-line gaps intact.
        let planned = plan_snippets(
            &clusters,
            &[vec![false, true], vec![false], vec![true]],
            Some(&file),
            true,
        );
        assert_eq!(
            planned[0]
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .filter_map(|l| l.number)
                .collect::<Vec<_>>(),
            vec![11, 12]
        );
        let folded = planned[1].as_ref().expect("divider before t3");
        assert!(folded.lines.is_empty());
        assert_eq!(
            folded.divider,
            Some(FileDivider::HiddenLines {
                count: 17,
                next_line: 30
            })
        );
        assert_eq!(
            planned[2].as_ref().unwrap().divider,
            Some(FileDivider::HiddenLines {
                count: 17,
                next_line: 50
            })
        );

        // When cluster 0 and 1 are both folded, cluster 2 is the first shown
        // snippet so it has no divider above it.
        let planned = plan_snippets(
            &clusters,
            &[vec![false, false], vec![false], vec![true]],
            Some(&file),
            true,
        );
        assert_eq!(planned[0], None);
        assert_eq!(planned[1], None);
        assert_eq!(planned[2].as_ref().unwrap().divider, None);
    }

    #[test]
    fn plan_snippets_separates_only_the_first_folded_row_after_an_open_thread() {
        let clusters = cluster_threads(vec![
            snippet_thread("open", 175, 186, perch_core::Side::Right, false, None),
            snippet_thread("folded", 281, 282, perch_core::Side::Right, false, None),
            snippet_thread("later", 300, 300, perch_core::Side::Right, false, None),
        ]);
        let flags = [vec![true], vec![false], vec![false]];
        let file = numbered_file(300);
        for loaded in [None, Some(&file)] {
            let planned = plan_snippets(&clusters, &flags, loaded, true);
            let folded = planned[1].as_ref().expect("gap before the folded rows");
            assert_eq!(
                folded.divider,
                Some(FileDivider::HiddenLines {
                    count: 94,
                    next_line: 281,
                })
            );
            assert!(folded.lines.is_empty());
            assert_eq!(planned[2], None);
        }
    }

    #[test]
    fn plan_snippets_marks_outdated_hunk_section_with_outdated_break() {
        let file = numbered_file(40);
        let clusters = cluster_threads(vec![
            snippet_thread("t1", 10, 12, perch_core::Side::Right, false, None),
            snippet_thread(
                "t2",
                5,
                6,
                perch_core::Side::Right,
                true,
                Some("@@ -5,2 +5,2 @@\n-old\n+new"),
            ),
        ]);
        let planned = plan_snippets(&clusters, &[vec![true], vec![true]], Some(&file), true);
        assert_eq!(planned[0].as_ref().unwrap().divider, None);
        let second = planned[1].as_ref().expect("outdated hunk snippet");
        assert_eq!(
            second.divider,
            Some(FileDivider::Break {
                label: Some("Outdated"),
                next_line: 5
            })
        );
        assert_eq!(second.lines.len(), 2);
    }

    #[test]
    fn avatar_url_map_resolves_all_sources_and_updates_reactively() {
        let now: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        let state = ReviewState::new();
        assert_eq!(avatar_url_for(state, "alice"), "");

        state
            .discussion
            .set(Some(std::sync::Arc::new(perch_core::Discussion {
                reviews: vec![perch_core::Review {
                    id: 1,
                    remote_id: None,
                    handle: None,
                    user: "bob".into(),
                    user_avatar_url: "https://avatars/bob".into(),
                    body: String::new(),
                    state: "APPROVED".into(),
                    submitted_at: None,
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: false,
                }],
                comments: vec![IssueComment {
                    id: 2,
                    remote_id: None,
                    handle: None,
                    user: "carol".into(),
                    user_avatar_url: "https://avatars/carol".into(),
                    body: "note".into(),
                    created_at: now,
                    updated_at: Some(now),
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: false,
                    viewer_can_delete: false,
                }],
                ..Default::default()
            })));
        assert_eq!(avatar_url_for(state, "bob"), "https://avatars/bob");
        assert_eq!(avatar_url_for(state, "carol"), "https://avatars/carol");
        assert_eq!(avatar_url_for(state, "dave"), "");

        // Updating discussion invalidates the memoized map.
        state
            .discussion
            .set(Some(std::sync::Arc::new(perch_core::Discussion {
                comments: vec![IssueComment {
                    id: 3,
                    remote_id: None,
                    handle: None,
                    user: "dave".into(),
                    user_avatar_url: "https://avatars/dave".into(),
                    body: "hi".into(),
                    created_at: now,
                    updated_at: Some(now),
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: false,
                    viewer_can_delete: false,
                }],
                ..Default::default()
            })));
        assert_eq!(avatar_url_for(state, "dave"), "https://avatars/dave");
        assert_eq!(avatar_url_for(state, "bob"), "");
    }

    #[test]
    fn description_slides_with_its_footer_and_scrolls_back_as_it_closes() {
        let root = TestRoot::new();
        let whole = RwSignal::new(false);
        let slide = RwSignal::new(None);
        // The headless harness skips timers. Hold each click halfway
        // through its slide until we let it finish.
        floem::reactive::Effect::new(move |was: Option<bool>| {
            let open = whole.get();
            if was.is_some() {
                slide.set(Some(0.5));
            }
            open
        });
        let text = Empty::new().style(|s| s.height(1120.0)).into_any();
        let view = Stack::vertical((
            clamped_with_slide(ReviewState::new(), text, whole, slide, || None),
            // Leave enough page below for the scroll to stay where it was.
            Empty::new().style(|s| s.height(1600.0)),
        ))
        .style(|s| s.width_full())
        .scroll()
        .style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 500.0, 600.0);
        harness.rebuild();
        let more = named(harness.root_id(), "description-more").unwrap();
        let body = named(harness.root_id(), "description-text").unwrap();
        let click = |harness: &mut HeadlessHarness| {
            let at = more.get_visual_rect_no_clip().center();
            harness.click(at.x, at.y);
            harness.rebuild();
            let text = body.get_visual_rect_no_clip();
            assert_eq!(text.height(), 720.0);
            assert_eq!(more.get_visual_rect_no_clip().y0 - text.y1, 7.0);
            assert_eq!(rect(harness, "description-fade").y1, text.y1);
        };
        click(&mut harness);
        assert!(whole.get());
        slide.set(None);
        harness.rebuild();
        assert_eq!(body.get_visual_rect_no_clip().height(), 1120.0);

        more.scroll_to(None);
        harness.rebuild();
        let top = body.get_visual_rect_no_clip().y0;
        assert!(top < -DESCRIPTION_CLAMP);
        click(&mut harness);
        assert!(!whole.get());
        assert!((body.get_visual_rect_no_clip().y0 - top / 2.0).abs() < 1.0);
        slide.set(None);
        harness.rebuild();
        let cut = body.get_visual_rect_no_clip();
        assert_eq!((cut.y0, cut.height()), (0.0, DESCRIPTION_CLAMP));
    }

    #[test]
    fn cut_fade_is_a_single_leaf_view() {
        let root = TestRoot::new();
        let fade = cut_fade(Memo::new(|_| 0.0)).into_view();
        let fade_id = fade.id();
        let mut harness = HeadlessHarness::new_with_size(root, fade, 200.0, 80.0);
        harness.rebuild();
        harness.paint();
        assert!(
            fade_id.children().is_empty(),
            "cut_fade should be a single custom leaf view instead of stacked Empty children"
        );
        assert!(
            (fade_id.get_visual_rect_no_clip().height() - CUT_FADE as f64).abs() < 0.5,
            "cut_fade should preserve its exact CUT_FADE height"
        );
    }
}

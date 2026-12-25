//! The popup at the window's bottom right: an agent run that finished, a
//! line the reader should see, such as something that could not be done
//! or a poll that failed, or an offer to install or start a language
//! server or to trust the code one would run, or the one ask for a star
//! on GitHub. One at a time, each up for a few seconds but an offer or
//! the ask, which wait. An error or a warning has
//! Report, which starts a bug report about it; a line that names somewhere
//! to go, such as a filed issue, goes there when clicked.

use std::rc::Rc;

use floem::peniko::Color;
use floem::prelude::*;
use floem::reactive::Memo;
use floem::style::{Opacity, Position, Transition};
use floem::views::{dyn_container, Container, Decorators, Empty, Label, Stack};

use crate::backend::Backend;
use crate::icons::SidebarIcon;
use crate::review::model::ReviewState;
use crate::state::{
    AppState, Checked, ServerOffer, ToastKind, ToastOpen, Tone, TrustAsk, TOAST_FADE,
};
use crate::theme;
use crate::ui::{agents, widgets, OpenIn};

pub fn toast(state: AppState, review: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    // The toast on show, with its run: the one fading out, or else the
    // front of the queue. A memo, so the card a dismissal starts fading
    // is not rebuilt at full strength by the write that took it down.
    let shown = Memo::new(move |_| {
        let toast = state
            .toast_leaving
            .get()
            .or_else(|| state.current_toast())?;
        // A run's toast waits for the run's summary.
        let run = match &toast.kind {
            ToastKind::AgentRun(id) => Some(state.agent_run(id)?),
            ToastKind::Message { .. } | ToastKind::Server(_) | ToastKind::Star => None,
        };
        Some((toast, run))
    });
    dyn_container(
        move || shown.get(),
        move |shown| {
            let Some((toast, run)) = shown else {
                return Empty::new().into_any();
            };
            let token = toast.token;
            let leaving = move || {
                state
                    .toast_leaving
                    .with(|leaving| leaving.as_ref().is_some_and(|l| l.token == token))
            };
            // An offer to trust says more, and its Always trust boxes name
            // the repository, so its card is wider.
            let width = match &toast.kind {
                ToastKind::Server(offer) if offer.trust.is_some() => 360.0,
                _ => 328.0,
            };
            // What clicking anywhere on the card does, for a toast that
            // goes somewhere. Its own close button stops the click.
            let (body, open) = match toast.kind {
                ToastKind::AgentRun(_) => match run {
                    Some(run) => {
                        let (body, open) =
                            agents::completion_toast(state, review, backend.clone(), token, run);
                        (body.into_any(), Some(open))
                    }
                    None => return Empty::new().into_any(),
                },
                ToastKind::Message {
                    text,
                    tone,
                    open,
                    mute_key,
                } => {
                    let reportable = tone != Tone::Success && open.is_none();
                    let go =
                        open.map(|open| destination(state, review, backend.clone(), token, open));
                    (
                        message(
                            state,
                            review,
                            backend.clone(),
                            token,
                            text,
                            tone,
                            reportable,
                            mute_key,
                        )
                        .into_any(),
                        go,
                    )
                }
                ToastKind::Server(offer) => (
                    server_offer(state, review, backend.clone(), token, offer).into_any(),
                    None,
                ),
                ToastKind::Star => (star_ask(state, backend.clone(), token).into_any(), None),
            };
            let clickable = open.is_some();
            let mut card = Container::new(body);
            if let Some(open) = open {
                card = card.on_event_stop(el::Click, move |cx, _| open(OpenIn::for_click(cx)));
            }
            card.style(move |s| {
                let s = s
                    .width(width)
                    .max_width_full()
                    .padding_left(13.0)
                    .padding_right(7.0)
                    .padding_vert(9.0)
                    .background(theme::canvas())
                    .border(1.0)
                    .border_color(theme::border())
                    .border_radius(8.0)
                    .box_shadow_blur(18.0)
                    .box_shadow_v_offset(5.0)
                    .box_shadow_color(theme::shadow())
                    // Fading out, it is gone as far as the pointer goes.
                    .opacity(if leaving() { 0.0_f32 } else { 1.0 })
                    .apply_if(leaving(), |s| s.pointer_events_none())
                    .apply_if(!TOAST_FADE.is_zero(), |s| {
                        s.transition(Opacity, Transition::ease_in_out(TOAST_FADE))
                    });
                if clickable {
                    widgets::clickable(s).hover(|s| s.background(theme::canvas_subtle()))
                } else {
                    s
                }
            })
            .debug_name("toast card")
            .into_any()
        },
    )
    .style(|s| {
        s.position(Position::Absolute)
            .inset_right(12.0)
            .inset_bottom(12.0)
            .z_index(80)
    })
    .debug_name("toast")
}

/// What clicking a toast that names somewhere does: it goes, and the
/// toast comes down.
fn destination(
    state: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    token: u64,
    open: ToastOpen,
) -> Rc<dyn Fn(OpenIn)> {
    Rc::new(move |open_in| {
        state.dismiss_toast(token);
        match &open {
            ToastOpen::Subject { repo, kind, number } => {
                if open_in == OpenIn::NewWindow {
                    return crate::windows::open_subject(state, repo, *kind, *number);
                }
                let navigation_id = backend.open_subject(repo, *kind, *number);
                state.begin_open(
                    super::open_box::reading(*kind, state.forge_kind_for_repo(repo)),
                    navigation_id,
                );
            }
            ToastOpen::FeedbackPreview => {
                crate::ui::feedback::open(state, review, crate::feedback::FeedbackKind::Bug, None)
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn message(
    state: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    token: u64,
    text: String,
    tone: Tone,
    reportable: bool,
    mute_key: Option<String>,
) -> impl IntoView {
    let color: fn() -> Color = match tone {
        Tone::Error => theme::closed,
        Tone::Warning => theme::draft,
        Tone::Success => theme::open,
    };
    let dismiss = widgets::icon_action(
        SidebarIcon::Close,
        "Dismiss message",
        || true,
        move || state.dismiss_toast(token),
    );
    let action_style = |s: floem::style::Style| {
        widgets::clickable(s)
            .font_size(theme::TEXT_BADGE)
            .font_weight(theme::weight_emphasis())
            .color(theme::fg_muted())
            .padding_horiz(7.0)
            .height(22.0)
            .items_center()
            .flex_shrink(0.0_f32)
            .border_radius(5.0)
            .hover(|s| s.color(theme::fg()).background(theme::badge_bg()))
    };
    let reported = text.clone();
    let report = Label::derived(|| "Report".to_string())
        .on_event_stop(el::Click, move |_, _| {
            state.dismiss_toast(token);
            crate::ui::feedback::report(state, review, reported.clone(), tone);
        })
        .style(move |s| action_style(s).apply_if(!reportable, |s| s.hide()))
        .debug_name("Report problem");
    let line = Label::derived(move || text.clone()).style(|s| {
        s.font_size(theme::TEXT_BODY)
            .color(theme::fg())
            .text_wrap()
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });
    if let Some(key) = mute_key {
        let lift = (28.0 - FIRST_LINE) / 2.0;
        let top = Stack::horizontal((
            dot(color).style(move |s| s.margin_top(lift + (FIRST_LINE - 9.0) / 2.0)),
            line.style(move |s| s.padding_top(lift)),
            dismiss,
        ))
        .style(|s| s.items_start().width_full().gap(9.0));
        let mute = Label::derived(|| "Don't show again".to_string())
            .on_event_stop(el::Click, move |_, _| {
                let serialized = state.mute_lsp_warning(token, &key);
                backend.set_meta(crate::backend::MUTED_LSP_WARNINGS_META_KEY, &serialized);
            })
            .style(action_style)
            .debug_name("Don't show again");
        let actions = Stack::horizontal((mute, report)).style(|s| {
            s.width_full()
                .justify_end()
                .items_center()
                .gap(4.0)
                .padding_right(6.0)
                .margin_top(6.0)
        });
        Stack::vertical((top, actions))
            .style(|s| s.width_full().padding_bottom(2.0))
            .into_any()
    } else {
        Stack::horizontal((dot(color), line, report, dismiss))
            .style(|s| s.items_center().width_full().gap(9.0))
            .into_any()
    }
}

/// An offer to install a language server, to start one that isn't
/// running, or to trust an item's code and start the servers held back
/// for it: its line, the button that runs the install, with the command
/// as its tip, or Start, or Trust and start, and the close that turns it
/// down for the session. While an install runs, the line says so and the
/// buttons go. An offer to trust has an Always trust box under its line
/// for each server it would start.
fn server_offer(
    state: AppState,
    review: ReviewState,
    backend: Rc<Backend>,
    token: u64,
    offer: ServerOffer,
) -> impl IntoView {
    let kind = offer.kind;
    let installs = offer.trust.is_none();
    let installing = move || installs && state.installing_servers.with(|i| i.contains(&kind));
    let text = offer.text.clone();
    let line = Label::derived(move || {
        if installing() {
            format!("Installing {}…", kind.name())
        } else {
            text.clone()
        }
    })
    .style(|s| {
        s.font_size(theme::TEXT_BODY)
            .color(theme::fg())
            .text_wrap()
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });
    let button = match (offer.trust.clone(), offer.install.clone()) {
        (Some(ask), _) => offer_button(offer.action, move || {
            let everywhere = state.trust_everywhere.get_untracked();
            trust_and_start(state, &backend, &ask.item_id, everywhere)
        })
        .into_any(),
        (None, Some(install)) => {
            let shown = install.shown();
            let run = move || {
                state.installing_servers.update(|i| _ = i.insert(kind));
                backend.install_language_server(kind, install.clone());
            };
            let button = offer_button(offer.action, run)
                .style(move |s| s.apply_if(installing(), |s| s.hide()));
            crate::review::cards::tip(button, shown).into_any()
        }
        // Starting says so at once, so a goto asked before the server's
        // own word comes says it is starting, not that it hasn't.
        (None, None) if offer.start => offer_button(offer.action, move || {
            state.dismiss_toast(token);
            review.set_server_status(kind, perch_lsp::Status::Starting);
            backend.start_language_server_here(kind);
        })
        .into_any(),
        (None, None) => Empty::new().into_any(),
    };
    let key = offer.key.clone();
    let close = widgets::icon_action(
        SidebarIcon::Close,
        "Dismiss message",
        || true,
        move || state.decline_offer(token, &key),
    )
    .style(move |s| s.apply_if(installing(), |s| s.hide()));
    match offer.trust {
        // The line is long, so it has the card's width, the close at its
        // first line, and the button goes under the boxes at the right.
        Some(ask) => {
            let lift = (28.0 - FIRST_LINE) / 2.0;
            let top = Stack::horizontal((
                dot(theme::draft).style(move |s| s.margin_top(lift + (FIRST_LINE - 9.0) / 2.0)),
                line.style(move |s| s.padding_top(lift)),
                close,
            ))
            .style(|s| s.items_start().width_full().gap(9.0));
            let actions = Container::new(button).style(|s| {
                s.width_full()
                    .justify_end()
                    .padding_right(6.0)
                    .margin_top(6.0)
            });
            Stack::vertical((top, always_trust(state, ask), actions))
                .style(|s| s.width_full().padding_bottom(4.0))
                .into_any()
        }
        None => Stack::horizontal((dot(theme::draft), line, button, close))
            .style(|s| s.items_center().width_full().gap(9.0))
            .into_any(),
    }
}

/// The ask for a star: its line, Star, which stars Perch as the reader
/// without leaving for a browser, and the close. Either takes it down
/// for good; Star Perch on GitHub in the Perch menu is there after.
fn star_ask(state: AppState, backend: Rc<Backend>, token: u64) -> impl IntoView {
    let line = Label::new(STAR_ASK).style(|s| {
        s.font_size(theme::TEXT_BODY)
            .color(theme::fg())
            .text_wrap()
            .min_width(0.0)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
    });
    let star = offer_button("Star", move || {
        state.dismiss_toast(token);
        if state.repo_supports(
            &perch_engine::feedback::REPO_KEY,
            perch_forge::ForgeCapabilities::STARS,
        ) {
            backend.star();
        }
    })
    .style(move |s| {
        s.apply_if(
            !state.repo_supports(
                &perch_engine::feedback::REPO_KEY,
                perch_forge::ForgeCapabilities::STARS,
            ),
            |s| s.hide(),
        )
    });
    let close = widgets::icon_action(
        SidebarIcon::Close,
        "Dismiss message",
        || true,
        move || state.dismiss_toast(token),
    );
    Stack::horizontal((dot(theme::draft), line, star, close))
        .style(|s| s.items_center().width_full().gap(9.0))
}

/// What the ask for a star says.
pub(crate) const STAR_ASK: &str = "Enjoying Perch? A star on GitHub helps others find it.";

/// The height of a line of body text, which a close at the top of a
/// wrapped line centres on.
const FIRST_LINE: f64 = 16.8;

/// The Always trust boxes under a trust offer's line, one for each server
/// held back. A box ticked when Trust and start is pressed trusts that
/// server on everything in the item's repository, so nothing there asks
/// for it again; one left empty trusts the item alone. A click on the
/// words ticks the box too.
fn always_trust(state: AppState, ask: TrustAsk) -> impl IntoView {
    let rows = ask.kinds.into_iter().map(move |kind| {
        let toggle = move || {
            state
                .trust_everywhere
                .update(|ticked| match ticked.iter().position(|k| *k == kind) {
                    Some(at) => _ = ticked.remove(at),
                    None => ticked.push(kind),
                })
        };
        let ticked = move || match state.trust_everywhere.with(|ticked| ticked.contains(&kind)) {
            true => Checked::Full,
            false => Checked::Empty,
        };
        let words = format!(
            "Always trust {} in {}",
            kind.name(),
            ask.repo.display_name()
        );
        Stack::horizontal((
            widgets::checkbox(ticked, toggle),
            Label::new(words.clone()).style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .text_wrap()
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
                    .flex_basis(0.0)
                    .margin_left(2.0)
                    .selectable(false)
            }),
        ))
        .on_event_stop(el::Click, move |_, _| toggle())
        .debug_name(words)
        .style(|s| widgets::clickable(s).items_center().width_full())
    });
    // The box under the line's first letter: the dot and the gap after it
    // are 18px, and the box sits 5px into its 26px target.
    Stack::vertical_from_iter(rows).style(|s| s.width_full().padding_left(13.0).margin_top(2.0))
}

/// Trust and start, from the toast or the worktree menu: trust `item_id`'s
/// code for good, and `everywhere` on all of its repository, and start
/// what was held back for it. The offers to trust go either way. The ask was about the item it named, so once another is
/// open a click only takes them down; the backend checks again that the
/// item is still on show before it records anything.
pub(crate) fn trust_and_start(
    state: AppState,
    backend: &Backend,
    item_id: &str,
    everywhere: Vec<perch_lsp::ServerKind>,
) {
    state.drop_trust_offers(None);
    if state.open_item.get_untracked().as_deref() == Some(item_id) {
        backend.trust_language_servers(item_id, everywhere);
    }
}

/// A toast's small bordered button.
fn offer_button(label: &'static str, on_click: impl Fn() + 'static) -> impl View {
    Container::new(Label::new(label).style(|s| {
        s.font_size(theme::TEXT_META)
            .color(theme::fg())
            .selectable(false)
    }))
    .on_event_stop(el::Click, move |_, _| on_click())
    .style(|s| {
        widgets::clickable(s)
            .height(26.0)
            .items_center()
            .padding_horiz(10.0)
            .flex_shrink(0.0_f32)
            .background(theme::canvas())
            .border(1.0)
            .border_color(theme::border())
            .border_radius(theme::RADIUS)
            .hover(|s| s.background(theme::canvas_hover()))
    })
    .debug_name(label)
}

/// The coloured dot at a toast's left.
pub(crate) fn dot(color: impl theme::Ink) -> impl IntoView {
    Empty::new().style(move |s| {
        s.size(9.0, 9.0)
            .border_radius(5.0)
            .background(color())
            .flex_shrink(0.0_f32)
    })
}

#[cfg(test)]
mod tests {
    use crate::review::header::tests::{named, pull_request_harness};

    /// A long message wraps inside the card, sitting in the window's
    /// bottom right corner, and the close button takes it down.
    #[test]
    fn a_long_message_wraps_in_the_corner_and_closes() {
        let (mut harness, app, _) = pull_request_harness();
        app.complain(
            "Could not archive the worktree: it has uncommitted changes in \
             three files, and archiving it would lose them",
        );
        harness.rebuild();
        harness.paint();
        let toast = named(harness.root_id(), "toast").expect("no toast");
        let card = toast.get_visual_rect_no_clip();
        assert!((card.x1 - (1400.0 - 12.0)).abs() < 1.0, "{card:?}");
        assert!((card.y1 - (900.0 - 12.0)).abs() < 1.0, "{card:?}");
        let text = named(toast, "Could not archive").expect("no text");
        let text = text.get_visual_rect_no_clip();
        assert!(text.height() > 30.0, "more than one line: {text:?}");
        assert!(text.x1 <= card.x1, "inside the card: {text:?} {card:?}");

        let close = named(toast, "Dismiss message").expect("no close button");
        let at = close.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert!(app.current_toast().is_none());
        assert!(named(harness.root_id(), "Could not archive").is_none());
    }

    /// A toast taken down stays up, fading and out of the pointer's way,
    /// with the next one waiting behind it until the fade ends.
    #[test]
    fn a_toast_taken_down_fades_before_the_next_shows() {
        use floem::prelude::*;
        use floem::style::{Opacity, PointerEvents, PointerEventsProp};
        let (mut harness, app, _) = pull_request_harness();
        app.complain("Could not archive the worktree");
        harness.rebuild();
        let toast = named(harness.root_id(), "toast").expect("no toast");
        let card = named(toast, "toast card").expect("no card");
        assert_eq!(harness.get_computed_style(card).get(Opacity), 1.0);

        // As a dismissal leaves it outside a test, where the fade has a
        // length: in `toast_leaving`, then off the queue.
        let leaving = app.current_toast().unwrap();
        app.toast_leaving.set(Some(leaving.clone()));
        app.dismiss_toast(leaving.token);
        app.complain("Could not fetch");
        harness.rebuild();
        assert_eq!(
            named(harness.root_id(), "toast card"),
            Some(card),
            "the same card, not a new one at full strength"
        );
        let style = harness.get_computed_style(card);
        assert_eq!(style.get(Opacity), 0.0);
        assert_eq!(style.get(PointerEventsProp), Some(PointerEvents::None));
        assert!(named(harness.root_id(), "Could not fetch").is_none());

        app.toast_leaving.set(None);
        harness.rebuild();
        assert!(named(harness.root_id(), "Could not archive").is_none());
        assert!(named(harness.root_id(), "Could not fetch").is_some());
    }

    /// An offer shows its line and Install. Pressing it says the install is
    /// under way and takes the buttons away until it ends.
    #[test]
    fn an_offer_installs_from_its_button() {
        use floem::prelude::*;
        let (mut harness, app, _) = pull_request_harness();
        let missing = perch_lsp::Missing {
            kind: perch_lsp::ServerKind::RustAnalyzer,
            needs: None,
            install: Some(Box::new(perch_lsp::Install::Command {
                program: "rustup".into(),
                args: vec!["component".into(), "add".into(), "rust-analyzer".into()],
                env: Vec::new(),
                into: None,
            })),
            toolchain: Some("1.98.1-aarch64-apple-darwin".into()),
        };
        app.offer_server(crate::state::ServerOffer::missing(&missing, None), false);
        harness.rebuild();
        harness.paint();
        let toast = named(harness.root_id(), "toast").expect("no toast");
        assert!(named(toast, "rust-analyzer isn't installed for Rust 1.98.1.").is_some());
        let install = named(toast, "Install").expect("no Install");
        let at = install.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert!(app
            .installing_servers
            .with_untracked(|i| i.contains(&perch_lsp::ServerKind::RustAnalyzer)));
        let toast = named(harness.root_id(), "toast").expect("the toast stays");
        assert!(named(toast, "Installing rust-analyzer…").is_some());
    }

    /// Trust and start sends the item its toast names and takes the toast
    /// down. Once another item is open, a click only takes it down.
    #[test]
    fn trust_and_start_sends_the_open_item_to_the_backend() {
        use std::rc::Rc;

        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::prelude::*;

        use crate::backend::{Backend, Command};
        use crate::review::model::ReviewState;
        use crate::state::{AppState, ServerOffer};

        let state = AppState::new();
        let review = ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        let root = TestRoot::new();
        let view = crate::ui::app_view(state, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = perch_core::Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "pr".into();
        item.subject = Some(perch_core::ItemSubject::PullRequest(
            crate::review::header::tests::pull_request(812),
        ));
        let offer = ServerOffer::held(&item, &[perch_lsp::ServerKind::RustAnalyzer]);
        let mut press = |open: &str| {
            state.open_item.set(Some(open.into()));
            state.offer_server(offer.clone(), false);
            harness.rebuild();
            harness.paint();
            let toast = named(harness.root_id(), "toast").expect("no toast");
            assert!(named(
                toast,
                "rust-analyzer would run the build scripts and proc macros in \
                 slatedb/slatedb#812 by @u. Trusting it covers later pushes too."
            )
            .is_some());
            let button = named(toast, "Trust and start").expect("no Trust and start");
            let at = button.get_visual_rect_no_clip().center();
            harness.click(at.x, at.y);
            harness.rebuild();
            harness.paint();
            assert!(state.current_toast().is_none(), "the toast goes");
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|command| match command {
                    Command::TrustLanguageServers { item_id, .. } => Some(item_id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(press("pr"), ["pr"]);
        assert!(
            press("other").is_empty(),
            "the toast was about another item"
        );
    }

    /// Start takes the toast down, says the server is starting, and asks
    /// the backend to start it.
    #[test]
    fn start_starts_the_server_its_toast_names() {
        use std::rc::Rc;

        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::prelude::*;

        use crate::backend::{Backend, Command};
        use crate::review::model::ReviewState;
        use crate::state::{AppState, ServerOffer};

        let state = AppState::new();
        let review = ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        let root = TestRoot::new();
        let view = crate::ui::app_view(state, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        let text = "No definition found for `alpha` (rust-analyzer not started)";
        state.offer_server(ServerOffer::start(rust, text.into()), true);
        harness.rebuild();
        harness.paint();
        let toast = named(harness.root_id(), "toast").expect("no toast");
        assert!(named(toast, text).is_some());
        let button = named(toast, "Start").expect("no Start");
        let at = button.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert!(state.current_toast().is_none(), "the toast goes");
        assert_eq!(
            review.lsp_status.get_untracked().get(rust),
            Some(&perch_lsp::Status::Starting)
        );
        let started = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::StartLanguageServer { kind, .. } => Some(kind),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(started, [rust]);
    }

    /// The ask for a star waits behind news, and Star takes it down and
    /// has the backend star. Added, it says thanks; not, Perch's page
    /// opens in the browser.
    #[test]
    fn the_ask_for_a_star_stars_from_its_button() {
        use std::rc::Rc;

        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::prelude::*;

        use crate::backend::{Backend, Command, Event};
        use crate::review::model::ReviewState;
        use crate::state::{AppState, ToastKind};

        let state = AppState::new();
        let review = ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        let root = TestRoot::new();
        let view = crate::ui::app_view(state, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        state.apply(Event::StarAsk);
        state.complain("Could not fetch");
        assert!(
            matches!(
                state.current_toast().unwrap().kind,
                ToastKind::Message { .. }
            ),
            "news shows over the ask"
        );
        state.dismiss_toast(state.current_toast().unwrap().token);
        harness.rebuild();
        harness.paint();
        let toast = named(harness.root_id(), "toast").expect("no toast");
        assert!(named(toast, super::STAR_ASK).is_some());
        let button = named(toast, "Star").expect("no Star");
        let at = button.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        harness.rebuild();
        assert!(state.current_toast().is_none(), "the toast goes");
        let starred = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|command| matches!(command, Command::Star))
            .count();
        assert_eq!(starred, 1);

        state.apply(Event::Starred { added: true });
        assert_eq!(
            state.notice().as_deref(),
            Some("Starred Perch on GitHub. Thank you!")
        );
        assert!(crate::ui::widgets::opened().is_empty());
        state.apply(Event::Starred { added: false });
        assert_eq!(crate::ui::widgets::opened(), [crate::feedback::REPO_URL]);
    }

    /// Under the line, an Always trust box for each server held, the box
    /// under the line's first letter, inside the card. A click on the
    /// words ticks it, and Trust and start then sends the server to trust
    /// on the whole repository. A new ask starts with it empty.
    #[test]
    fn always_trust_is_ticked_and_sent_with_trust_and_start() {
        use std::rc::Rc;

        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::prelude::*;

        use crate::backend::{Backend, Command};
        use crate::review::model::ReviewState;
        use crate::state::{AppState, ServerOffer};

        let state = AppState::new();
        let review = ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        let root = TestRoot::new();
        let view = crate::ui::app_view(state, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let settle = |harness: &mut HeadlessHarness| {
            harness.rebuild();
            harness.paint();
        };
        let now = "2026-09-20T12:00:00Z".parse().unwrap();
        let mut item = perch_core::Item::new(&"slatedb/slatedb".parse().unwrap(), now);
        item.id = "pr".into();
        item.subject = Some(perch_core::ItemSubject::PullRequest(
            crate::review::header::tests::pull_request(2125),
        ));
        let rust = perch_lsp::ServerKind::RustAnalyzer;
        let jdtls = perch_lsp::ServerKind::Jdtls;
        state.open_item.set(Some("pr".into()));
        state.offer_server(ServerOffer::held(&item, &[rust, jdtls]), false);
        settle(&mut harness);

        let toast = named(harness.root_id(), "toast").expect("no toast");
        let card = toast.get_visual_rect_no_clip();
        let line = named(toast, &ServerOffer::held(&item, &[rust, jdtls]).text)
            .expect("no line")
            .get_visual_rect_no_clip();
        let row = named(toast, "Always trust rust-analyzer in slatedb/slatedb")
            .expect("no box for rust-analyzer")
            .get_visual_rect_no_clip();
        assert!(named(toast, "Always trust jdtls in slatedb/slatedb").is_some());
        assert!(row.y0 >= line.y1, "under the line");
        assert!(row.y1 <= card.y1, "inside the card");
        // The drawn box is 16px, 5px into the row's 26px target.
        assert!((row.x0 + 5.0 - line.x0).abs() < 1.0, "{row:?} {line:?}");
        // The line has the card's width but the close's; the close centres
        // on its first line; Trust and start sits
        // under the boxes, 13px in from the card's right and bottom.
        let close = named(toast, "Dismiss message")
            .expect("no close")
            .get_visual_rect_no_clip();
        let button = named(toast, "Trust and start")
            .expect("no Trust and start")
            .get_visual_rect_no_clip();
        let jdtls_row = named(toast, "Always trust jdtls in slatedb/slatedb")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(line.x1 >= close.x0 - 10.0, "{line:?} {close:?}");
        let first = line.y0 + (28.0 - super::FIRST_LINE) / 2.0;
        assert!((close.center().y - (first + super::FIRST_LINE / 2.0)).abs() < 0.5);
        assert!(button.y0 >= jdtls_row.y1, "{button:?} {jdtls_row:?}");
        assert!(
            (card.x1 - button.x1 - 14.0).abs() < 1.0,
            "{button:?} {card:?}"
        );
        assert!(
            (card.y1 - button.y1 - 14.0).abs() < 1.0,
            "{button:?} {card:?}"
        );

        harness.click(row.x1 - 20.0, row.center().y);
        settle(&mut harness);
        assert_eq!(state.trust_everywhere.get_untracked(), [rust]);
        let toast = named(harness.root_id(), "toast").expect("the toast stays");
        let button = named(toast, "Trust and start").expect("no Trust and start");
        let at = button.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        settle(&mut harness);
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::TrustLanguageServers { everywhere, .. } => Some(everywhere),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [vec![rust]]);

        state.offer_server(ServerOffer::held(&item, &[rust]), false);
        assert!(
            state.trust_everywhere.get_untracked().is_empty(),
            "a new ask starts empty"
        );
    }

    /// Clicking "Don't show again" on an LSP warning dismisses the toast,
    /// persists the exact warning under `lsp.muted_warnings`, and keeps it
    /// silent on later sessions.
    #[test]
    fn dont_show_again_mutes_an_lsp_warning_and_persists_it() {
        use std::rc::Rc;

        use floem::headless::{HeadlessHarness, TestRoot};
        use floem::prelude::*;

        use crate::backend::{Backend, Command, Event, MUTED_LSP_WARNINGS_META_KEY};
        use crate::review::model::ReviewState;
        use crate::state::AppState;

        let state = AppState::new();
        let review = ReviewState::new();
        state.review.set(Some(review));
        let (backend, mut commands) = Backend::recording();
        let root = TestRoot::new();
        let view = crate::ui::app_view(state, review, Rc::new(backend));
        let mut harness = HeadlessHarness::new_with_size(root, view, 1400.0, 900.0);
        let settle = |harness: &mut HeadlessHarness| {
            harness.rebuild();
            harness.paint();
        };

        state.begin_item_review(review, "Open", "pr", 91);
        state.apply_with_review(
            Event::LspWarning {
                navigation_id: 91,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "invalid config value:\ncheck/overrideCommand: unexpected field\n;".into(),
            },
            review,
        );
        settle(&mut harness);

        let toast = named(harness.root_id(), "toast").expect("no toast");
        let mute = named(toast, "Don't show again").expect("no Don't show again button");
        assert!(named(toast, "Report problem").is_some());
        let at = mute.get_visual_rect_no_clip().center();
        harness.click(at.x, at.y);
        settle(&mut harness);
        assert!(state.current_toast().is_none(), "toast dismissed");

        let saved: Vec<(String, String)> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::SetMeta { key, value } if key == MUTED_LSP_WARNINGS_META_KEY => {
                    Some((key, value))
                }
                _ => None,
            })
            .collect();
        assert_eq!(saved.len(), 1);
        let expected =
            "rust-analyzer: invalid config value: check/overrideCommand: unexpected field";
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&saved[0].1).unwrap(),
            vec![expected]
        );

        // Reloading the saved meta into a new session keeps that warning muted.
        let reloaded = AppState::new();
        let reloaded_review = ReviewState::new();
        reloaded.apply(Event::Meta {
            key: MUTED_LSP_WARNINGS_META_KEY.into(),
            value: Some(saved[0].1.clone()),
        });
        reloaded.begin_item_review(reloaded_review, "Open", "pr", 92);
        reloaded.apply_with_review(
            Event::LspWarning {
                navigation_id: 92,
                kind: perch_lsp::ServerKind::RustAnalyzer,
                message: "invalid config value:\ncheck/overrideCommand: unexpected field\n;".into(),
            },
            reloaded_review,
        );
        assert!(reloaded.current_toast().is_none());
    }
}

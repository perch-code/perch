//! Model and effort selection for drafting a pull request or an issue.
use floem::prelude::*;
use floem::reactive::{Memo, RwSignal, SignalGet, SignalWith};
use floem::views::{dyn_container, Container, Decorators, Label, Stack};

use super::model::{AgentChoice, ReviewState};
use super::threads::{agent_face, agent_menu, defaults, model_label};
use super::{cards, run_view};
use crate::icons::SidebarIcon;
use crate::state::AppState;
use crate::theme;
use crate::ui::menu::MenuExt;
use crate::ui::widgets::{self, clickable, dynamic_sidebar_glyph, sidebar_glyph};

fn offered_choice(
    agent: &perch_core::AgentConfig,
    (backend, model, effort): AgentChoice,
) -> Option<AgentChoice> {
    agent
        .models_for(backend.name())
        .iter()
        .any(|candidate| candidate == &model)
        .then(|| {
            let effort = effort.nearest_for(agent, backend, &model);
            (backend, model, effort)
        })
}

pub(super) fn choice(
    app: AppState,
    state: ReviewState,
    explicit: Option<AgentChoice>,
) -> AgentChoice {
    if let Some(choice) = explicit.and_then(|c| app.agent.with(|agent| offered_choice(agent, c))) {
        return choice;
    }
    if let Some(choice) = state
        .agent_last
        .get()
        .and_then(|c| app.agent.with(|agent| offered_choice(agent, c)))
    {
        return choice;
    }
    defaults(app)
}

/// The same split button drafts a pull request or an issue. Only the
/// arrow opens the menu, so choosing a model never starts a run.
#[derive(Clone, Copy)]
pub(super) struct Writer {
    pub app: AppState,
    pub debug: &'static str,
    pub selected: Memo<AgentChoice>,
    pub writing: RwSignal<bool>,
}

impl Writer {
    pub(super) fn view(
        self,
        available: impl Fn() -> bool + Copy + 'static,
        choose: impl Fn(AgentChoice) + Clone + 'static,
        write: impl Fn(AgentChoice) + Clone + 'static,
        stop: impl Fn() + Clone + 'static,
    ) -> impl IntoView {
        dyn_container(
            move || self.writing.get(),
            move |writing| {
                if writing {
                    self.progress(stop.clone()).into_any()
                } else {
                    let enabled = move || !self.writing.get() && available();
                    self.button(enabled, choose.clone(), write.clone())
                        .into_any()
                }
            },
        )
        .style(|s| s.min_width(0.0))
    }

    fn button(
        self,
        enabled: impl Fn() -> bool + Copy + 'static,
        choose: impl Fn(AgentChoice) + Clone + 'static,
        write: impl Fn(AgentChoice) + 'static,
    ) -> impl IntoView {
        let Self {
            app,
            debug,
            selected,
            ..
        } = self;
        let face = agent_face(
            move || selected.with(|(_, model, _)| model_label(model)),
            move || {
                selected.with(|(backend, model, effort)| {
                    if app
                        .agent
                        .with(|agent| agent.has_efforts_for(backend.name(), model))
                    {
                        effort.label().to_owned()
                    } else {
                        String::new()
                    }
                })
            },
        );
        let main = Stack::horizontal((
            dynamic_sidebar_glyph(
                move || SidebarIcon::Agent(selected.with(|c| c.0)),
                theme::fg_muted,
            )
            .style(|s| {
                s.size(14.0, 14.0)
                    .margin_right(2.0)
                    .flex_shrink(0.0_f32)
                    .pointer_events_none()
            }),
            Label::new("Write with").style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg())
                    .flex_shrink(0.0_f32)
                    .pointer_events_none()
            }),
            face,
        ));
        let main = widgets::on_press(main, move || {
            if enabled() {
                write(selected.get_untracked());
            }
        })
        .debug_name(debug)
        .style(move |s| {
            s.height_full()
                .min_width(0.0)
                .items_center()
                .gap(4.0)
                .padding_horiz(10.0)
                .border_top_left_radius(theme::RADIUS - 1.0)
                .border_bottom_left_radius(theme::RADIUS - 1.0)
                .set_disabled(!enabled())
                .hover(|s| s.background(theme::canvas_hover()))
        });
        let main = cards::tip_with(main, move || {
            selected.with(|(backend, model, _)| {
                format!("Write with {} · {}", backend.label(), model_label(model))
            })
        })
        .style(|s| s.height_full().min_width(0.0));

        let arrow = Container::new(
            sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_muted)
                .style(|s| s.size(11.0, 11.0).pointer_events_none()),
        )
        .dropdown(move || {
            let (backend, model, effort) = selected.get_untracked();
            let choose = choose.clone();
            agent_menu(
                &app.agent.get_untracked(),
                Some((backend, model.as_str())),
                effort,
                enabled(),
                move |backend, model, effort| {
                    if enabled() {
                        choose((backend, model, effort));
                    }
                },
            )
        })
        .debug_name(format!("{debug}-model"))
        .style(move |s| {
            clickable(s)
                .height_full()
                .width(30.0)
                .items_center()
                .justify_center()
                .border_left(1.0)
                .border_color(theme::border())
                .border_top_right_radius(theme::RADIUS - 1.0)
                .border_bottom_right_radius(theme::RADIUS - 1.0)
                .keyboard_navigable()
                .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
                .set_disabled(!enabled())
                .hover(|s| s.background(theme::canvas_hover()))
        });
        let arrow = cards::tip(arrow, "Choose model and effort".into())
            .style(|s| s.height_full().flex_shrink(0.0_f32));
        Stack::horizontal((main, arrow)).style(move |s| {
            s.height(30.0)
                .min_width(0.0)
                .items_center()
                .background(theme::canvas())
                .border(1.0)
                .border_color(theme::border())
                .border_radius(theme::RADIUS)
                .apply_if(!enabled(), |s| s.opacity(widgets::DISABLED_ALPHA))
        })
    }

    fn progress(self, stop: impl Fn() + 'static) -> impl IntoView {
        // Another composer can change the default model during this run.
        let model = self
            .selected
            .with_untracked(|(_, model, _)| model_label(model));
        Stack::horizontal((
            run_view::spinner(theme::running).style(|s| s.size(13.0, 13.0).flex_shrink(0.0_f32)),
            Label::new(format!("Writing with {model}…")).style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .selectable(false)
                    .text_ellipsis()
                    .min_width(0.0)
                    .margin_right(4.0)
            }),
            widgets::action_button_with_icon(
                || SidebarIcon::Stop,
                || "Stop".to_string(),
                format!("{}-stop", self.debug),
                false,
                move || self.writing.get(),
                stop,
            ),
        ))
        .style(|s| s.items_center().gap(6.0).min_width(0.0))
    }
}

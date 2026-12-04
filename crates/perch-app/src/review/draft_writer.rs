//! Model and effort selection for drafting a pull request or an issue.
use floem::prelude::*;
use floem::reactive::{Memo, SignalGet, SignalWith};
use floem::views::Decorators;

use super::model::{AgentChoice, ReviewState};
use super::threads::{agent_face, agent_menu, defaults, model_label, quiet_menu_button_when};
use crate::state::AppState;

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

pub(super) fn picker(
    app: AppState,
    debug: &'static str,
    selected: Memo<AgentChoice>,
    choose: impl Fn(AgentChoice) + Clone + 'static,
    enabled: impl Fn() -> bool + Clone + 'static,
) -> impl IntoView {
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
    let current = enabled.clone();
    quiet_menu_button_when(
        face,
        move || {
            let (backend, model, effort) = selected.get_untracked();
            let choose = choose.clone();
            let current = current.clone();
            agent_menu(
                &app.agent.get_untracked(),
                Some((backend, model.as_str())),
                effort,
                current(),
                move |backend, model, effort| {
                    if current() {
                        choose((backend, model, effort));
                    }
                },
            )
        },
        enabled,
    )
    .style(|s| s.keyboard_navigable())
    .debug_name(debug)
}

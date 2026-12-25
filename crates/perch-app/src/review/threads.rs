//! Thread views: questions anchored to lines, and the agent's answers.
//!
//! A thread is a comment thread, not a chat: short questions, short
//! answers, tied to lines. Anchored threads are cards in the code, and the
//! complete item history is on Conversation. A composer sits in the code
//! under selected lines or on Conversation for an item-level question; a
//! follow-up's composer sits under its thread.
//!
//! Both faces are drawn as github.com draws a thread: a box with a
//! header, each message laid out as a comment under its author's face and
//! byline, the Follow up box where GitHub has Reply, and a foot with
//! Resolve. The message, the run's steps and footer, the foot and the
//! composer are one set of views here, taking a [`ThreadFace`] for the
//! sizes that differ, so Conversation and inline cards cannot drift apart.

use std::rc::Rc;
use std::sync::Arc;

use floem::prelude::*;
use floem::reactive::{Effect, Memo, RwSignal, SignalGet, SignalUpdate, SignalWith};
use floem::style::CursorStyle;
use floem::views::{dyn_container, dyn_stack, Container, Decorators, Empty, Label, Stack};
use perch_core::{
    Author, CommentMessage, CommentThread, IssueCloseReason, RunRecord, RunStatus, ThreadOrigin,
};

pub use perch_engine::review::threads::{
    agent_backend, agent_name, model_label, model_name, run_agent_name,
};

use crate::backend::Backend;
use crate::icons::{self, SidebarIcon};
use crate::review::agent_card::with_agent_card;
use crate::review::cards;
use crate::review::doc::CardId;
use crate::review::markdown::{self, BodyKind};
use crate::review::model::{AgentChoice, CommentFilter, Composer, Destination, ReviewState};
use crate::review::run_view::{run_header, RunLayout};
use crate::review::timeline::count_of;
use crate::state::AppState;
use crate::theme;
use crate::ui::menu::MenuExt;
use crate::ui::widgets::{
    action_button, badge, clickable, editor_box, icon_button, name_label, prose_editor,
    sidebar_glyph, text_button, Name,
};

/// What an agent run may do past reading, as its hover card says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPermission {
    /// An Ask run: it reads the worktree and writes nowhere.
    ReadOnly,
    /// A Work run, and who approves its requests to leave the sandbox.
    Work(perch_core::Approvals),
}

impl RunPermission {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => READ_ONLY,
            Self::Work(approvals) => approvals.label(),
        }
    }
}

/// The level confirmed by this run. Old Work runs may have no record of it.
pub fn run_permission(run: &RunRecord) -> Option<RunPermission> {
    match run.mode {
        perch_core::RunMode::Ask => Some(RunPermission::ReadOnly),
        perch_core::RunMode::Work => run.approvals.map(RunPermission::Work),
    }
}

/// Whether the command a box's keymap resolved a key to is Cmd-Enter
/// (Ctrl-Enter off macOS), which sends. floem binds Cmd-Enter to
/// `NewLineBelow`, and Ctrl-Enter on Linux and Windows to `NewLineAbove`,
/// commands of their own, not to Enter's `InsertNewLine` with the
/// modifier held; a box for a question has no use for a line opened by
/// the caret, so any of them with the command key held is Send.
pub fn cmd_enter(cmd: &floem::views::editor::text_document::PreCommand<'_>) -> bool {
    use floem::views::editor::command::Command;
    use floem::views::editor::core::command::EditCommand;

    let opens_a_line = match cmd.cmd {
        Command::Edit(EditCommand::InsertNewLine | EditCommand::NewLineBelow) => true,
        Command::Edit(EditCommand::NewLineAbove) => !cfg!(target_os = "macos"),
        _ => false,
    };
    opens_a_line && cmd.mods.contains(crate::ui::OS_MOD)
}

/// What a fresh composer starts on: the last thing sent, else config.
pub fn defaults(app: AppState) -> AgentChoice {
    app.agent.with(default_choice)
}

/// Config's model and effort, unless that model is not on offer, which
/// happens when its agent is not installed: then the first model that is,
/// at the nearest effort it takes. With nothing installed the config's
/// own choice stands, and the run says what is missing.
fn default_choice(agent: &perch_core::AgentConfig) -> AgentChoice {
    let offered = agent
        .models
        .iter()
        .chain(agent.codex_models())
        .chain(agent.gemini_models())
        .chain(&agent.opencode.models)
        .any(|m| *m == agent.model);
    let model = if offered {
        agent.model.clone()
    } else {
        model_groups(agent)
            .into_iter()
            .flatten()
            .next()
            .map(|(_, m)| m)
            .unwrap_or_else(|| agent.model.clone())
    };
    let backend = crate::ask::backend_for(agent, &model);
    let effort = perch_agent::Effort::parse(agent.effort_for(backend.name())).unwrap_or_default();
    (
        backend,
        model.clone(),
        nearest_effort(agent, backend, &model, effort),
    )
}

/// Where a thread is drawn: as a card on Conversation, or inline in the
/// code under the lines it is about. The views are the same; the face picks
/// the room they take and the surface they sit on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadFace {
    Card,
    Inline,
}

impl ThreadFace {
    /// The face's slot in `ReviewState::last_destination`.
    pub fn index(self) -> usize {
        match self {
            ThreadFace::Inline => 0,
            ThreadFace::Card => 1,
        }
    }

    /// The avatar beside a comment.
    fn avatar(self) -> f64 {
        match self {
            ThreadFace::Inline => theme::INLINE_THREAD_AVATAR,
            ThreadFace::Card => theme::THREAD_AVATAR,
        }
    }

    /// The room at a thread's sides, and over its first comment.
    pub(crate) fn inset(self) -> f64 {
        match self {
            ThreadFace::Inline => theme::INLINE_THREAD_INSET,
            ThreadFace::Card => theme::THREAD_INSET,
        }
    }

    /// The room above and below a comment.
    fn comment_space(self) -> f64 {
        match self {
            ThreadFace::Inline => theme::INLINE_THREAD_COMMENT_SPACE,
            ThreadFace::Card => theme::THREAD_COMMENT_SPACE,
        }
    }
}

/// Where a message is in its thread: the first, over which the line down
/// the avatars starts, and the last, under which it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Place {
    pub first: bool,
    pub last: bool,
}

impl Place {
    /// Where the message with `id` is in `thread`; one the thread does not
    /// hold is taken for a message on its own.
    fn of(thread: &CommentThread, id: &str) -> Place {
        match thread.messages.iter().position(|m| m.id == id) {
            Some(i) => Place {
                first: i == 0,
                last: i + 1 == thread.messages.len(),
            },
            None => Place {
                first: true,
                last: true,
            },
        }
    }
}

/// In mixed threads, each private message carries a Perch only badge.
/// A wholly private thread has one badge in the header. Its messages
/// still get the same background as private messages in a mixed thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    Flush,
    PrivateStart,
    PrivateContinue,
}

impl Lane {
    /// Whether each message of `thread` is marked Perch only, in order.
    pub fn of(thread: &CommentThread) -> Vec<Lane> {
        let mixed = thread.has_github_message();
        let mut after_private = false;
        thread
            .messages
            .iter()
            .map(|m| {
                let private = mixed && m.is_private();
                let lane = match (private, after_private) {
                    (false, _) => Lane::Flush,
                    (true, false) => Lane::PrivateStart,
                    (true, true) => Lane::PrivateContinue,
                };
                after_private = private;
                lane
            })
            .collect()
    }
}

// ---------------------------------------------------------------------
// Composer
// ---------------------------------------------------------------------

/// The box a question is typed into, with where it is anchored above and
/// the model, the effort and Send below. In the column it sits in a
/// margin of its own; as a card on Conversation it fills its place; in
/// the code it is a card under the lines it is about, placed by the
/// layer that draws the cards. Send closes it; a card in the code leaves
/// its rows for the thread's card to take when the thread arrives.
pub fn composer_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    composer: Composer,
    face: ThreadFace,
) -> impl IntoView {
    use floem::views::editor::command::CommandExecuted;
    use floem::views::editor::core::cursor::{Cursor, CursorAffinity, CursorMode};
    use floem::views::editor::core::selection::Selection;

    let footer_backend = backend.clone();
    let outdated = composer
        .thread_id
        .as_ref()
        .and_then(|id| {
            state
                .comment_threads
                .with(|t| t.iter().find(|t| &t.id == id).map(|t| t.outdated))
        })
        .unwrap_or(false);
    let follow_up = composer.thread_id.is_some();
    // Under a thread whose agent is at work, what is typed goes to that
    // run, which reads it after its current step. The box is built again
    // when the run ends, as a follow-up's. An edit is never a steer: it
    // saves the message it is in place of.
    let edit_kind = edit_kind(app, state, &composer);
    let save_label = edit_kind.clone().and_then(|kind| kind.save_label(state));
    let editing = composer.editing.is_some();
    let steering_run = composer
        .thread_id
        .as_ref()
        .filter(|_| !editing)
        .and_then(|id| {
            state.comment_threads.with_untracked(|threads| {
                threads
                    .iter()
                    .find(|t| &t.id == id)
                    .and_then(|t| t.running_run().map(|run| run.id.clone()))
            })
        });
    let steering = steering_run.is_some();
    let editing_placeholder = edit_kind.as_ref().and_then(EditKind::placeholder);
    let placeholder = if let Some(placeholder) = editing_placeholder {
        placeholder.to_string()
    } else if steering {
        "Steer…".to_string()
    } else if follow_up {
        "Follow up…".to_string()
    } else if composer.anchor.is_some() {
        "Ask about these lines…".to_string()
    } else {
        format!("Ask about this {}…", subject_word(state))
    };

    // The box starts on what has been typed so far, not on the draft the
    // composer opened with: the view is rebuilt when the tab changes, and
    // the question must not go with it.
    let draft = state.composer_draft.get_untracked();
    // Markdown as it is typed: bold, italics, code and links take their
    // styles in the box, the way they will in the thread.
    let editor = prose_editor(draft.clone(), placeholder.clone(), Some(state.next_token()));
    let doc_editor = editor.editor().clone();
    let read_text = Rc::new(move || doc_editor.doc().text().to_string());
    // `@` offers people and files. A file goes to an agent as `@path`, as
    // Claude Code and Codex take one, and to GitHub as a code span, where
    // `@` would mention someone.
    let mentioner =
        crate::review::mention::attach(app, state, backend.clone(), editor.editor(), move |path| {
            let github = state
                .composer
                .with_untracked(|c| c.as_ref().is_some_and(|c| c.destination.is_github()));
            if github {
                format!("`{path}` ")
            } else {
                format!("@{path} ")
            }
        });
    let focus_mentioner = mentioner.clone();
    let blur_mentioner = mentioner.clone();
    let key_mentioner = mentioner.clone();
    // Whether this box has the keyboard. A box taken down with its page,
    // Conversation going for Code, is never told it lost focus, and the
    // flag would stand the code's keys down with no composer there.
    let focused = std::rc::Rc::new(std::cell::Cell::new(false));
    let (gained, lost, gone) = (focused.clone(), focused.clone(), focused);
    // A draft the box starts with, a retried question or a quoted comment,
    // is typed under, not into.
    if !draft.is_empty() {
        let end = editor.editor().doc().text().len();
        editor.editor().cursor.set(Cursor::new(
            CursorMode::Insert(Selection::caret(end, CursorAffinity::Backward)),
            None,
            None,
        ));
    }

    // Whether this composer's issue comment is on its way: the box and
    // the buttons are still until the answer. Another composer's comment
    // in flight is not this one's concern.
    let opening = composer.opening;
    let posting_here = move || state.posting_from(opening);
    let posting_here_now = move || floem::reactive::Effect::untrack(posting_here);

    let send: Rc<dyn Fn()> = {
        let read_text = read_text.clone();
        let backend = backend.clone();
        Rc::new(move || {
            // Nothing sends twice: the box is still until the answer.
            if posting_here_now() {
                return;
            }
            let question = read_text();
            // A close needs nothing said, nor does a description, which
            // may be emptied; everything else does.
            let closing =
                state.composer_confirming.get_untracked() && state.composer_closing.get_untracked();
            let description = edit_kind.as_ref().is_some_and(EditKind::edits_description);
            if question.trim().is_empty() && !closing && !description {
                return;
            }
            // A run that has ended since takes it as a follow-up.
            if let Some(run_id) = &steering_run {
                if !question.trim().is_empty() {
                    backend.steer_run(run_id, question.trim());
                    state.composer_sent();
                }
                return;
            }
            let Some(composer) = state.composer.get() else {
                return;
            };
            let Some(item_id) = state.item.with(|i| i.as_ref().map(|i| i.id.clone())) else {
                return;
            };
            // A reviewer's words, edited, stay where they are, Perch's. A
            // comment on GitHub shows its new words at once and goes back
            // to GitHub with them, keeping the whitespace it opens with,
            // an indented code block's. One nothing placed when the box
            // opened may be placed by now; until it is, the box keeps
            // what was typed and says why nothing went.
            let edit_kind = match &edit_kind {
                Some(EditKind::Unplaced) => self::edit_kind(app, state, &composer),
                kind => kind.clone(),
            };
            match (&edit_kind, &composer.editing) {
                (Some(EditKind::Reviewer), Some(id)) => {
                    backend.edit_reviewer_message(&item_id, id, question.trim());
                    state.composer_sent();
                    return;
                }
                (Some(EditKind::Posted { target, place }), _) => {
                    let body = question.trim_end();
                    state.rewrite_github_comment(target, body);
                    let id = perch_core::RemoteId::new(target);
                    backend.update_remote_comment(&item_id, &id, *place, body);
                    state.composer_sent();
                    return;
                }
                (Some(EditKind::Unplaced), _) => {
                    state.composer_error.set(Some(
                        "Perch does not know where this comment is on the item yet. \
                         Try again once the item is read again"
                            .into(),
                    ));
                    return;
                }
                _ => {}
            }
            // An issue comment posts at once, so it is asked about first:
            // the footer names the pull request or issue, and the next
            // send goes.
            // A close was asked about when its button was clicked.
            if composer.destination.is_github() && state.posts_issue_comment(&composer) {
                if !state.composer_confirming.get_untracked() {
                    state.composer_closing.set(false);
                    state.composer_confirming.set(true);
                    return;
                }
                let body = question.trim().to_string();
                if closing {
                    if !close_offered(app, state) {
                        state.composer_closing.set(false);
                        state.composer_confirming.set(false);
                        return;
                    }
                    let token = if state.pull_request.with_untracked(Option::is_some) {
                        backend.close_pull_request(&item_id, &body)
                    } else {
                        let reason = state.composer_close_reason.get_untracked();
                        backend.close_issue(&item_id, &body, reason)
                    };
                    state.last_destination[face.index()].set(Some(composer.destination.clone()));
                    state.start_closing(token, body);
                    return;
                }
                let token = backend.post_issue_comment(&item_id, &body);
                state.last_destination[face.index()].set(Some(composer.destination.clone()));
                state.start_posting(token, body);
                return;
            }
            // A reply under GitHub's thread posts at once too, as
            // github.com's Reply does, unasked: it lands where it was
            // written.
            if composer.destination.is_github() && state.posts_reply(&composer) {
                if let Some(thread_id) = &composer.thread_id {
                    let body = question.trim().to_string();
                    let token = backend.reply_to_thread(&item_id, thread_id, &body);
                    state.last_destination[face.index()].set(Some(composer.destination.clone()));
                    state.start_posting(token, body);
                }
                return;
            }
            // On a worktree GitHub has no pull request for, a suggestion
            // is the reader's own edit: it goes into the file at once,
            // as Commit suggestion puts it there on github.com.
            if composer.anchor.is_some() && state.pull_request.with_untracked(Option::is_none) {
                if let Some((range, lines)) =
                    crate::review::suggestion::single_suggestion(&question)
                        .filter(|(range, _)| range.supported_on(state.forge_kind()))
                {
                    match Effect::untrack(|| composer_original(state, range)) {
                        Some((anchor, original)) => {
                            let token =
                                backend.apply_suggestion(&item_id, &anchor.path, original, lines);
                            state.start_applying(token, question);
                        }
                        None => state.composer_error.set(Some(
                            "Perch could not read the lines this suggestion replaces".into(),
                        )),
                    }
                    return;
                }
            }
            // Work on an issue is Start work: a branch of the reader's own
            // from the default branch, whose composer waits with what was
            // written here.
            if composer.mode == perch_core::RunMode::Work
                && Effect::untrack(|| start_work_offered(state))
            {
                let mut instructions = question.trim().to_string();
                if let Some(anchor) = &composer.anchor {
                    instructions = format!("About `{}`:\n\n{instructions}", anchor.label());
                }
                state.composer_sent();
                crate::review::start_work::start_work_with(
                    app,
                    &backend,
                    &item_id,
                    Some(instructions),
                );
                return;
            }
            match &composer.destination {
                Destination::Agent {
                    backend: agent,
                    model,
                    effort,
                } => {
                    if let Some(thread_id) = &composer.thread_id {
                        let already_active = state.comment_threads.with_untracked(|threads| {
                            threads
                                .iter()
                                .find(|t| &t.id == thread_id)
                                .is_some_and(|t| t.running_run().is_some())
                        });
                        if already_active {
                            state
                                .composer_error
                                .set(Some("That discussion already has an active answer".into()));
                            return;
                        }
                    }
                    let body = question.trim().to_string();
                    let mode = sending_mode(app, state, composer.mode);
                    state.agent_last.set(Some((*agent, model.clone(), *effort)));
                    if let Some(draft_id) = composer.editing.clone() {
                        let token = backend.ask_replacing_draft(
                            &item_id,
                            composer.thread_id.clone(),
                            composer.anchor.clone(),
                            draft_id,
                            &body,
                            *agent,
                            model,
                            *effort,
                            mode,
                        );
                        state.last_destination[face.index()]
                            .set(Some(composer.destination.clone()));
                        state.start_asking(token, body);
                        return;
                    }
                    backend.ask(
                        &item_id,
                        composer.thread_id.clone(),
                        composer.anchor.clone(),
                        &body,
                        *agent,
                        model,
                        *effort,
                        mode,
                    );
                }
                // A new thread's lines picked under a scope other than
                // Branch are numbered by its diff, which GitHub does not
                // have: they are moved to GitHub's first, and the box
                // waits for that.
                Destination::GitHub
                    if composer.editing.is_none()
                        && composer.picked.is_some()
                        && composer.anchor.is_some() =>
                {
                    let (Some(anchor), Some(picked)) =
                        (composer_anchor(state, &composer), composer.picked.clone())
                    else {
                        return;
                    };
                    let body = question.trim().to_string();
                    let token = backend.save_draft_in_scope(&item_id, anchor, &body, picked);
                    state.last_destination[face.index()].set(Some(composer.destination.clone()));
                    state.start_posting(token, body);
                    return;
                }
                // A draft: written and shown, and nothing asked. The
                // review form posts it.
                Destination::GitHub => backend.save_draft(
                    &item_id,
                    composer
                        .thread_id
                        .clone()
                        .filter(|_| single_remote_line(state, &composer).is_none()),
                    composer_anchor(state, &composer),
                    question.trim(),
                    composer.editing.clone(),
                ),
            }
            state.last_destination[face.index()].set(Some(composer.destination.clone()));
            state.composer_sent();
        })
    };
    let key_send = send.clone();
    let escape_text = read_text.clone();

    // The box is still while an issue comment is posting; the text stays
    // for the answer to keep or give back.
    // A composer on lines has Suggest, on its thread's lines where it is
    // a follow-up, since those are the ones GitHub's hunk has.
    let tabs = crate::review::markdown_toolbar::Tabs::new(editor.editor(), posting_here)
        .suggesting(move |range| {
            let remote = state
                .composer
                .with(|c| c.as_ref().is_some_and(|c| c.destination.is_github()));
            if remote && !state.supports(perch_forge::ForgeCapabilities::SUGGESTIONS) {
                return None;
            }
            composer_original(state, range).map(|(_, original)| original)
        });
    let key_tabs = tabs.clone();
    let editor = editor
        // Cmd-Enter sends, before the editor can take it for a line. While
        // the footer is asking whether to post, Enter alone is the yes;
        // while the comment goes, the box is read-only and neither sends.
        .pre_command(move |cmd| {
            if posting_here_now() {
                return CommandExecuted::No;
            }
            if cmd_enter(&cmd) || (plain_enter(&cmd) && state.composer_confirming.get_untracked()) {
                key_send();
                return CommandExecuted::Yes;
            }
            CommandExecuted::No
        })
        // The draft, for Escape and for the root key handler, neither of
        // which can reach into the document. A change to the text is a
        // new try, so a refusal under it goes; and there is nothing to
        // ask about posting once the text is gone.
        .update(move |update| {
            if let Some(editor) = update.editor {
                let text = editor.doc().text().to_string();
                let empty = text.trim().is_empty();
                state.composer_draft.set(text);
                if state.composer_error.with_untracked(Option::is_some) {
                    state.composer_error.set(None);
                }
                if empty
                    && state.composer_confirming.get_untracked()
                    && !state.composer_closing.get_untracked()
                {
                    state.composer_confirming.set(false);
                }
            }
        })
        .on_event_cont(el::FocusGained, move |_, _| {
            gained.set(true);
            state.composer_focused.set(true);
            state.clear_composer_restored();
            focus_mentioner.focus(true);
        })
        .on_event_cont(el::FocusLost, move |_, _| {
            lost.set(false);
            state.composer_focused.set(false);
            blur_mentioner.focus(false);
        })
        .on_cleanup(move || {
            if gone.get() {
                state.composer_focused.set(false);
            }
        })
        // Escape closes an empty composer, or one editing a draft: the
        // draft's saved words come back as the message row, and whatever
        // was typed over them since is dropped, as the edit was never
        // sent. In the capture phase, because the editor stops every key
        // once it has focus and this has to run first.
        .on_event_with_config(
            el::KeyDown,
            floem::context::EventCallbackConfig {
                phases: floem::context::Phases::CAPTURE,
            },
            move |_, key: &KeyboardEvent| {
                // An `@`'s list has the keys it moves and takes by, and
                // Escape puts it away before anything else.
                if key_mentioner.key(key) {
                    return floem::event::EventPropagation::Stop;
                }
                if key_tabs.key(key, state) {
                    return floem::event::EventPropagation::Stop;
                }
                if key.code == Code::Escape && key.modifiers.is_empty() {
                    // Escape takes the question back first, with the
                    // text intact; while posting there is nothing to do.
                    if posting_here_now() {
                        return floem::event::EventPropagation::Stop;
                    }
                    if state.close_menu.with_untracked(Option::is_some) {
                        crate::review::close_menu::back(state);
                        return floem::event::EventPropagation::Stop;
                    }
                    if state.composer_confirming.get_untracked() {
                        state.composer_confirming.set(false);
                        return floem::event::EventPropagation::Stop;
                    }
                    let editing = state
                        .composer
                        .with_untracked(|c| c.as_ref().is_some_and(|c| c.editing.is_some()));
                    if editing || escape_text().trim().is_empty() {
                        state.close_composer();
                    }
                    return floem::event::EventPropagation::Stop;
                }
                floem::event::EventPropagation::Continue
            },
        )
        .style(|s| {
            s.size_full()
                .font_family(theme::FONT_STACK.to_string())
                .font_size(theme::TEXT_BODY)
        })
        // The box draws its placeholder itself, in no view of its own. The
        // name is lower-cased and dashed, so a search for words as the
        // screen shows them does not find it.
        .debug_name(format!(
            "composer-placeholder:{}",
            placeholder.to_lowercase().replace(' ', "-")
        ));
    // Take the keyboard as soon as the composer appears.
    //
    // Two things have to be right for that. Focus is asked of the editor's
    // inner view, the one that is focusable and owns the key handler;
    // asking the wrapper finds no focusable ancestor and does nothing. And
    // it is asked from the first layout pass rather than at construction:
    // a request queued while the view is being built is processed before
    // the view is in the box tree, where it is invisible and dropped.
    //
    // A composer laid in place on Conversation also leaves its box where
    // `a` can find it and scrolls the page to the whole of itself, Send
    // included: it sits over the timeline, or under a thread, and may
    // have opened off screen or only its top on it.
    let inner = editor.editor().editor_view_id;
    let whole = std::rc::Rc::new(std::cell::Cell::new(None::<floem::ViewId>));
    let whole_set = whole.clone();
    let asked = std::rc::Rc::new(std::cell::Cell::new(false));
    let registered = std::rc::Rc::new(std::cell::Cell::new(None));
    let unregister = registered.clone();
    let editor = editor
        .on_event_cont(el::UpdatePhaseLayout, move |_, _| {
            if asked.replace(true) {
                return;
            }
            let Some(id) = inner.get_untracked() else {
                return;
            };
            // The box `a` finds again is Conversation's; a follow-up's box
            // inside an inline card is under its thread, where the reader
            // just clicked.
            if face == ThreadFace::Card {
                registered.set(Some(id));
                state.composer_box.set(Some(id));
                if !composer.restored {
                    whole.get().unwrap_or(id).scroll_to(None);
                }
            }
            if !composer.restored
                && state.composer_autofocus.get_untracked()
                && !app.settings.open.get_untracked()
                && !state.find_focused.get_untracked()
            {
                id.request_focus();
            }
        })
        .on_cleanup(move || {
            mentioner.cleanup();
            if let Some(id) = unregister.get() {
                if state.composer_box.get_untracked() == Some(id) {
                    state.composer_box.set(None);
                }
            }
        });

    // A new line comment can outlive its snippet, e.g. when the reader
    // folds it. Name the line once it is no longer above the box.
    let title = match &composer.anchor {
        Some(anchor) if face == ThreadFace::Card && !follow_up && composer.snippet.is_none() => {
            Label::new(anchor.label())
                .style(|s| {
                    s.font_family(theme::CODE_FONT_STACK.to_string())
                        .font_size(theme::TEXT_BADGE)
                        .color(theme::fg_muted())
                        .min_width(0.0)
                        .text_ellipsis()
                })
                .into_any()
        }
        _ => outdated_pill(outdated).into_any(),
    };
    // Put the box away. Nothing typed into it is kept. The button is the
    // size of the thread's `...` and sits where it sits, since the
    // thread's card takes the composer's place. While the comment goes
    // there is no putting it away.
    let close = icon_button(
        || SidebarIcon::Close,
        theme::fg_subtle,
        move || {
            if !posting_here_now() {
                state.close_composer();
            }
        },
    )
    .debug_name("composer-close")
    .style(move |s| {
        s.size(theme::THREAD_MENU, theme::THREAD_MENU)
            .apply_if(posting_here(), |s| s.hide())
    });
    let unboxed = follow_up && (!editing || face == ThreadFace::Inline);
    let destination_note = Memo::new(move |_| {
        state.composer.with(|c| {
            let c = c.as_ref()?;
            if c.editing.is_some() && !c.destination.is_github() {
                return Some("Sending privately removes this draft from your review.".to_string());
            }
            single_remote_line(state, c)
                .map(|line| format!("This forge will attach the comment to line {line}."))
        })
    });
    let whole_box = Stack::vertical((
        tabs.view_titled(
            state,
            resizable_editor_box(
                Grip::composer(state),
                editor,
                unboxed || face == ThreadFace::Inline,
            ),
            theme::COMPOSER_MAX_HEIGHT,
            title,
            close,
        ),
        dyn_container(
            move || destination_note.get(),
            |note| match note {
                Some(note) => Label::new(note)
                    .style(|s| {
                        s.width_full()
                            .text_wrap()
                            .margin_top(6.0)
                            .font_size(theme::TEXT_META)
                            .color(theme::fg_muted())
                            .selectable(false)
                    })
                    .into_any(),
                None => Empty::new().style(|s| s.hide()).into_any(),
            },
        ),
        composer_error_line(state),
        composer_footer(
            app,
            state,
            footer_backend,
            send,
            posting_here,
            steering,
            save_label,
        ),
        resize_cursor_sheet(Grip::composer(state)),
    ))
    .debug_name("composer-box")
    .style(move |s| {
        let base = s
            .flex_col()
            .padding_horiz(12.0)
            .padding_vert(theme::COMPOSER_GAP)
            .border(1.0)
            .border_radius(14.0);
        let base = match face {
            ThreadFace::Card => base
                .width_full()
                .background(theme::canvas_subtle())
                .border_color(theme::border_muted()),
            // A card in the code is placed by its edges, and its width
            // follows from them.
            ThreadFace::Inline => base
                .background(theme::canvas())
                .border_color(theme::accent_ring()),
        };
        // A message edited in place among the comments on Conversation
        // has no bar rules around its row, so the form keeps its own box.
        let base = base.apply_if(follow_up && !unboxed, |s| {
            s.background(theme::canvas())
                .border_color(theme::border())
                .border_radius(theme::RADIUS)
        });
        // Under a thread, its reply bar is framed by rules above and below
        // and the editor has a border of its own: a container between the
        // two is one too many. With no border it takes no fill either, so
        // the bar and the pickers sit on the card's own: white on GitHub's,
        // grey on a thread only Perch has, where white was a slab.
        base.apply_if(unboxed, |s| {
            s.padding(0.0)
                .border(0.0)
                .background(floem::peniko::Color::TRANSPARENT)
        })
    });
    whole_set.set(Some(floem::View::id(&whole_box)));
    whole_box
}

/// A box the reader drags taller or shorter by the grip along the
/// inside of its bottom edge: where the dragged height is kept, and the
/// heights the box keeps to.
///
/// Until it is dragged the box opens at `opens_at` and grows with what
/// is typed as far as `grows_to`, as GitHub's does. A drag fixes it at a
/// height of the reader's, between `shortest` and `tallest`, which it
/// keeps whatever is typed into it, and which the next such box opens at.
#[derive(Clone, Copy)]
pub(crate) struct Grip {
    pub height: RwSignal<Option<f64>>,
    /// Whether the box's bottom edge is being dragged, for the sheet
    /// that keeps the cursor up.
    pub resizing: RwSignal<bool>,
    pub opens_at: f64,
    pub grows_to: f64,
    pub shortest: f64,
    pub tallest: f64,
}

impl Grip {
    /// The composer's box, five lines tall until dragged.
    pub(crate) fn composer(state: ReviewState) -> Self {
        Self {
            height: state.composer_height,
            resizing: state.composer_resizing,
            opens_at: theme::COMPOSER_HEIGHT,
            grows_to: theme::COMPOSER_GROWN_HEIGHT,
            shortest: theme::COMPOSER_MIN_HEIGHT,
            tallest: theme::COMPOSER_MAX_HEIGHT,
        }
    }
}

/// An editor in its box, with the grip along the inside of its bottom
/// edge that drags it taller or shorter.
pub(crate) fn resizable_editor_box(
    grip: Grip,
    editor: impl IntoView + 'static,
    bordered: bool,
) -> impl IntoView {
    let boxed = editor_box(
        editor,
        move || match grip.height.get() {
            Some(height) => (height, height),
            None => (grip.opens_at, grip.grows_to),
        },
        bordered,
    );
    let box_id = floem::View::id(&boxed);
    Stack::vertical((boxed, resize_handle(grip, box_id)))
        .debug_name("composer editor box")
        .style(|s| s.width_full())
}

/// The band along the inside of the box's bottom edge that drags it
/// taller or shorter, with the grip that says so drawn in the middle of
/// it. It lies in the room under the last line, so it takes nothing
/// from the lines and no room of its own.
///
/// The band sits inside the box rather than over its bottom edge: the
/// error line and the footer are drawn after the box and take the
/// pointer from anything of the box's that hangs below it.
///
/// The height the drag sets is the box's at the grab plus how far the
/// pointer has gone since, measured from the grab rather than from the
/// last move, so a fast drag cannot drift. A box that has not been
/// dragged is grabbed at whatever height it has grown to.
fn resize_handle(grip: Grip, box_id: floem::ViewId) -> impl IntoView {
    use floem::event::DragConfig;
    use floem::style::Position;

    let grab = RwSignal::new(grip.opens_at);
    let hovered = RwSignal::new(false);

    // The grip is drawn by a child of the band and takes no pointer
    // events of its own: capture goes to whatever the pointer went down
    // on, and a drag from the middle of the band must be the band's like
    // one from either end.
    Container::new(Empty::new().style(move |s| {
        s.width(theme::COMPOSER_GRIP_WIDTH)
            .height(theme::COMPOSER_GRIP_MARK)
            .border_radius(theme::COMPOSER_GRIP_MARK / 2.0)
            .pointer_events_none()
            .background(match (grip.resizing.get(), hovered.get()) {
                (true, _) => theme::accent(),
                (false, true) => theme::fg_subtle(),
                (false, false) => theme::border(),
            })
    }))
    .on_event_cont(el::PointerEnter, move |_, _| hovered.set(true))
    .on_event_cont(el::PointerLeave, move |_, _| hovered.set(false))
    .on_event_stop(el::PointerDown, move |cx, e: &PointerButtonEvent| {
        grab.set(
            grip.height
                .get_untracked()
                .or_else(|| box_id.get_size().map(|size| size.height))
                .unwrap_or(grip.opens_at),
        );
        if let Some(pointer) = e.pointer.pointer_id {
            if pointer.is_primary_pointer() {
                cx.request_pointer_capture(pointer);
            }
        }
    })
    .on_event_stop(el::GainedPointerCapture, |cx, token| {
        // No ghost and no snap-back animation: this is an edge being
        // moved, not a card being carried somewhere.
        cx.start_drag(
            *token,
            DragConfig {
                threshold: 1.0,
                animation_duration: std::time::Duration::ZERO,
                easing: Rc::new(floem::easing::Linear),
                custom_data: None,
                track_targets: false,
            },
            false,
        );
    })
    .on_event_stop(el::DragStart, move |_, _: &floem::event::DragStartEvent| {
        grip.resizing.set(true);
    })
    .on_event_stop(el::DragMove, move |_, e: &floem::event::DragMoveEvent| {
        let dy = e.current_state.logical_point().y - e.start_state.logical_point().y;
        let height = (grab.get_untracked() + dy).clamp(grip.shortest, grip.tallest);
        grip.height.set(Some(height));
    })
    .on_event_stop(el::DragEnd, move |_, _: &floem::event::DragEndEvent| {
        grip.resizing.set(false);
    })
    .on_event_stop(
        el::DragCancel,
        move |_, _: &floem::event::DragCancelEvent| {
            grip.resizing.set(false);
        },
    )
    .debug_name("composer resize handle")
    .style(|s| {
        s.position(Position::Absolute)
            .inset_left(0.0)
            .inset_right(0.0)
            .inset_bottom(0.0)
            .height(theme::COMPOSER_GRIP)
            .items_center()
            .justify_center()
            .z_index(10)
            .hover(|s| s.cursor(CursorStyle::RowResize))
    })
}

/// A sheet over the card while the grip is being dragged, so the cursor
/// stays the row-resize one. The cursor belongs to whatever is under the
/// pointer, and the grip is only there once layout has caught up with
/// the last move; on a fast drag, or past either limit, the pointer is
/// over the lines being typed or the footer instead. The sheet reaches
/// as far above and below the box as the drag can take the pointer.
/// Pointer events still go to the grip, which holds capture; the sheet
/// only takes the hover.
pub(crate) fn resize_cursor_sheet(grip: Grip) -> impl IntoView {
    use floem::style::Position;

    Empty::new()
        .debug_name("composer resize cursor sheet")
        .style(move |s| {
            s.position(Position::Absolute)
                .inset_left(0.0)
                .inset_right(0.0)
                .inset_top(-grip.tallest)
                .inset_bottom(-grip.tallest)
                .z_index(100)
                .cursor(CursorStyle::RowResize)
                .apply_if(!grip.resizing.get(), |s| s.hide())
        })
}

/// Whether the command a box's keymap resolved a key to is Enter on its
/// own, which the confirm under the box takes for a yes.
fn plain_enter(cmd: &floem::views::editor::text_document::PreCommand<'_>) -> bool {
    use floem::views::editor::command::Command;
    use floem::views::editor::core::command::EditCommand;

    matches!(cmd.cmd, Command::Edit(EditCommand::InsertNewLine)) && cmd.mods.is_empty()
}

/// Why the last issue comment did not post, under the box. Nothing
/// while there is nothing to say.
fn composer_error_line(state: ReviewState) -> impl IntoView {
    dyn_container(
        move || state.composer_error.get(),
        |error| match error {
            Some(error) => Label::derived(move || error.clone())
                .style(|s| {
                    s.width_full()
                        .font_size(theme::TEXT_BADGE)
                        .color(theme::closed())
                        .text_wrap()
                        .margin_top(6.0)
                })
                .debug_name("composer-error")
                .into_any(),
            None => Empty::new().into_any(),
        },
    )
}

/// What the composer is in the middle of, for its footer: taking text,
/// asking whether to post an issue comment, or posting one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FooterMode {
    Ready,
    Confirming,
    Posting,
}

/// The line under the box: the destination, the effort, a Work run's
/// approvals and Send. When
/// Comment was clicked once, the same line asks `Post to
/// github.com/owner/repo/pull/12?` (or `.../issues/12`) with Post and
/// Cancel, and after Close
/// with comment it asks whether to close; while this composer's comment
/// or close goes, it says so and offers nothing. A reviewer's message
/// or a comment on GitHub being edited has nowhere else to go, so it has
/// `save` alone.
fn composer_footer(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    send: Rc<dyn Fn()>,
    posting: impl Fn() -> bool + Copy + 'static,
    steering: bool,
    save: Option<&'static str>,
) -> impl IntoView {
    if let Some(save) = save {
        return Stack::horizontal((
            Empty::new().style(|s| s.flex_grow(1.0_f32)),
            send_button(move || save.to_string(), send).debug_name("composer-send"),
        ))
        .debug_name("composer-edit-footer")
        .style(|s| {
            s.items_center()
                .width_full()
                .gap(6.0)
                .margin_top(theme::COMPOSER_GAP)
        })
        .into_any();
    }
    // A steer goes to the agent at work, whatever the pickers say, so it
    // has none: only when the agent reads it.
    if steering {
        return Stack::horizontal((
            Label::derived(|| "The agent reads this after its current step".to_string()).style(
                |s| {
                    s.font_size(theme::TEXT_META)
                        .color(theme::fg_muted())
                        .text_ellipsis()
                        .min_width(0.0)
                        .selectable(false)
                },
            ),
            Empty::new().style(|s| s.flex_grow(1.0_f32)),
            send_button(|| "Send".to_string(), send).debug_name("composer-send"),
        ))
        .debug_name("composer-steer-footer")
        .style(|s| {
            s.items_center()
                .width_full()
                .gap(6.0)
                .margin_top(theme::COMPOSER_GAP)
        })
        .into_any();
    }
    let mode = Memo::new(move |_| {
        if posting() {
            FooterMode::Posting
        } else if state.composer_confirming.get() {
            FooterMode::Confirming
        } else {
            FooterMode::Ready
        }
    });
    dyn_container(
        move || mode.get(),
        move |mode| match mode {
            FooterMode::Ready => Stack::horizontal((
                agent_picker(app, state),
                access_picker(app, state, backend.clone()),
                Empty::new().style(|s| s.flex_grow(1.0_f32)),
                crate::review::close_menu::split_button(app, state),
                send_button(move || send_label(state), send.clone()).debug_name("composer-send"),
            ))
            // In a narrow column the buttons that close go under the pickers,
            // at the right, rather than past the card's edge.
            .style(|s| {
                s.items_center()
                    .width_full()
                    .gap(6.0)
                    .flex_wrap(floem::taffy::FlexWrap::Wrap)
                    .justify_end()
                    .margin_top(theme::COMPOSER_GAP)
            })
            .into_any(),
            FooterMode::Confirming => Stack::horizontal((
                Label::derived(move || {
                    let target = state
                        .pull_request
                        .with(|pull| {
                            pull.as_ref().map(|p| {
                                (p.repo.clone(), perch_core::ItemKind::PullRequest, p.number)
                            })
                        })
                        .or_else(|| {
                            state.issue.with(|issue| {
                                issue.as_ref().map(|i| {
                                    (i.repo.clone(), perch_core::ItemKind::Issue, i.number)
                                })
                            })
                        })
                        .map(|(repo, kind, number)| {
                            app.subject_web_url(&repo, kind, number)
                                .and_then(|s| {
                                    s.split_once("://").map(|(_, target)| target.to_owned())
                                })
                                .unwrap_or_else(|| {
                                    format!(
                                        "{}{}",
                                        repo.display_name(),
                                        kind.reference(app.forge_kind_for_repo(&repo), number)
                                    )
                                })
                        })
                        .unwrap_or_else(|| state.forge_name().to_owned());
                    // An issue says why it closes, but for completed, the
                    // close GitHub takes a plain one for.
                    let why = if state.issue.with(Option::is_some) {
                        match state.composer_close_reason.get() {
                            IssueCloseReason::Completed => String::new(),
                            IssueCloseReason::NotPlanned => " as not planned".to_string(),
                            IssueCloseReason::Duplicate(n) => format!(" as a duplicate of #{n}"),
                        }
                    } else {
                        String::new()
                    };
                    let decline = declining(state);
                    if !state.composer_closing.get() {
                        format!("Post to {target}?")
                    } else if state.composer_draft.with(|d| d.trim().is_empty()) {
                        format!(
                            "{} {target}{why}?",
                            if decline { "Decline" } else { "Close" }
                        )
                    } else {
                        format!(
                            "Comment on and {} {target}{why}?",
                            if decline { "decline" } else { "close" }
                        )
                    }
                })
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .font_weight(theme::weight_emphasis())
                        .color(theme::fg())
                        .text_ellipsis()
                        .min_width(0.0)
                        .selectable(false)
                })
                .debug_name("composer-confirm"),
                Empty::new().style(|s| s.flex_grow(1.0_f32)),
                text_button(
                    || "Cancel".to_string(),
                    SidebarIcon::Close,
                    move || state.composer_confirming.set(false),
                )
                .debug_name("composer-cancel-post"),
                send_button(
                    move || {
                        if state.composer_closing.get() {
                            if declining(state) { "Decline" } else { "Close" }.to_string()
                        } else {
                            "Post".to_string()
                        }
                    },
                    send.clone(),
                )
                .debug_name("composer-post"),
            ))
            .style(|s| {
                s.items_center()
                    .width_full()
                    .gap(6.0)
                    .margin_top(theme::COMPOSER_GAP)
            })
            .into_any(),
            FooterMode::Posting => Stack::horizontal((
                Label::derived(move || {
                    let (closing, applying, sending) = state.posting.with(|p| {
                        p.as_ref().map_or((false, false, false), |p| {
                            (p.closing, p.applying, p.sending)
                        })
                    });
                    if closing {
                        if declining(state) {
                            "Declining…"
                        } else {
                            "Closing…"
                        }
                        .to_string()
                    } else if applying {
                        "Applying\u{2026}".to_string()
                    } else if sending {
                        "Sending\u{2026}".to_string()
                    } else {
                        "Posting\u{2026}".to_string()
                    }
                })
                .style(|s| {
                    s.font_size(theme::TEXT_META)
                        .color(theme::fg_muted())
                        .selectable(false)
                })
                .debug_name("composer-posting"),
                Empty::new().style(|s| s.flex_grow(1.0_f32)),
            ))
            .style(|s| {
                s.items_center()
                    .width_full()
                    .height(30.0)
                    .margin_top(theme::COMPOSER_GAP)
            })
            .into_any(),
        },
    )
    .into_any()
}

/// Whether the open composer offers to close its pull request or issue.
/// Tracked.
pub(crate) fn close_offered(app: AppState, state: ReviewState) -> bool {
    pull_request_close_offered(app, state) || issue_close_offered(app, state)
}

/// Whether the open composer's text goes to the conversation as an issue
/// comment while GitHub is reachable, as a close from it needs. Tracked.
fn closes_from_composer(state: ReviewState) -> bool {
    let to_conversation = state.composer.with(|c| {
        c.as_ref()
            .is_some_and(|c| c.destination.is_github() && state.posts_issue_comment(c))
    });
    to_conversation && !state.offline.get()
}

/// Whether the open composer offers to close the issue: the issue is
/// open and GitHub says the reader may close it, or, until it says, the
/// reader wrote it. Tracked.
fn issue_close_offered(app: AppState, state: ReviewState) -> bool {
    closes_from_composer(state)
        && state
            .issue
            .with(|issue| issue.as_ref().is_some_and(|issue| issue.is_open()))
        && super::summary::may_change_state(app, state)
}

/// Whether the open composer offers to close the pull request: it goes
/// to the conversation, the pull request is open, and the reader wrote
/// it or may write to its repository. Tracked.
pub(crate) fn pull_request_close_offered(app: AppState, state: ReviewState) -> bool {
    closes_from_composer(state)
        && state
            .pull_request
            .with(|pr| pr.as_ref().is_some_and(|pr| pr.is_open()))
        && super::summary::may_change_state(app, state)
}

/// What the send does, on its button: `Send` to an agent, `Add to
/// review` for a draft, `Comment` for an issue comment that posts at
/// once. Tracked over the composer.
/// Whether the open item takes Work runs: a worktree of the reader's own,
/// or a pull request they opened, on disk, and not a past review's
/// snapshot, which is read-only.
fn work_offered(app: AppState, state: ReviewState) -> bool {
    if state.historical_review.with(Option::is_some) {
        return false;
    }
    let viewer = app
        .review_repo(state)
        .and_then(|repo| app.account_for_repo(&repo));
    state.item.with(|item| {
        item.as_ref()
            .is_some_and(|item| crate::items::work_allowed(item, viewer.as_ref()))
    })
}

/// Whether the composer's Work is Start work: a new question to an agent
/// on an issue there is a branch to cut for. Tracked.
fn start_work_offered(state: ReviewState) -> bool {
    let issue = state.item.with(|item| {
        item.as_ref().is_some_and(|item| {
            matches!(item.subject, Some(perch_core::ItemSubject::Issue(_)))
                && crate::review::start_work::can_start_work(item)
        })
    });
    issue
        && state.composer.with(|c| {
            c.as_ref().is_some_and(|c| {
                !c.destination.is_github() && c.thread_id.is_none() && c.editing.is_none()
            })
        })
}

/// The mode a send goes with: the composer's, where the item takes Work.
fn sending_mode(
    app: AppState,
    state: ReviewState,
    mode: perch_core::RunMode,
) -> perch_core::RunMode {
    if floem::reactive::Effect::untrack(|| work_offered(app, state)) {
        mode
    } else {
        perch_core::RunMode::Ask
    }
}

/// What a composer with `editing` set is editing.
#[derive(Debug, Clone, PartialEq)]
enum EditKind {
    /// A draft of the reader's, still on its way to GitHub.
    Draft,
    /// An open review finding's own draft: editing rewrites the finding's
    /// proposed comment without switching it to a private question.
    FindingDraft,
    /// What a reviewer said in a finding's thread, Perch's alone.
    Reviewer,
    /// A comment on the remote forge, by its `RemoteId`.
    Posted {
        target: String,
        place: perch_core::CommentPlace,
    },
    /// A comment on the remote forge that nothing shown places yet: a
    /// reply just posted in a thread on no line, before the discussion
    /// has it or any other message of its thread. Its edit goes to the
    /// forge once it is placed, and never becomes a draft.
    Unplaced,
}

impl EditKind {
    /// The footer's one button for an edit that has nowhere else to go; a
    /// draft's footer is a draft's as ever.
    fn save_label(self, state: ReviewState) -> Option<&'static str> {
        match self {
            EditKind::Draft => None,
            EditKind::FindingDraft => Some(
                if floem::reactive::Effect::untrack(|| {
                    state.supports(perch_forge::ForgeCapabilities::BATCH_REVIEWS)
                }) {
                    "Add to review"
                } else {
                    "Save draft"
                },
            ),
            EditKind::Reviewer => Some("Save"),
            EditKind::Posted { .. } | EditKind::Unplaced => Some("Update comment"),
        }
    }

    /// What the box says when emptied, for an edit of something on
    /// GitHub: what goes in it, not a question. An edit of the reader's
    /// draft or a reviewer's words says what the composer would.
    fn placeholder(&self) -> Option<&'static str> {
        match self {
            EditKind::Posted { .. } if self.edits_description() => Some("Add a description…"),
            EditKind::Posted {
                place: perch_core::CommentPlace::Review,
                ..
            } => Some("Leave a review…"),
            EditKind::Posted { .. } | EditKind::Unplaced => Some("Leave a comment…"),
            EditKind::Draft | EditKind::FindingDraft | EditKind::Reviewer => None,
        }
    }

    /// Whether this edits a pull request's or an issue's description,
    /// which may be empty, as it may when opened. A review's summary may
    /// not: GitHub wants one on a review that asks for changes, and a
    /// review with none has no Edit here to give it words again.
    fn edits_description(&self) -> bool {
        use perch_core::CommentPlace;
        matches!(
            self,
            EditKind::Posted {
                place: CommentPlace::PullRequestBody | CommentPlace::IssueBody,
                ..
            }
        )
    }
}

/// Whether `composer` is editing the opening draft of an open review finding.
/// Reply drafts under a finding return false and can still be switched to a model.
fn edits_open_finding_draft(app: AppState, state: ReviewState, composer: &Composer) -> bool {
    let (Some(thread_id), Some(editing_id)) =
        (composer.thread_id.as_deref(), composer.editing.as_deref())
    else {
        return false;
    };
    let is_open_finding = state
        .item
        .with_untracked(|item| item.as_ref().map(|i| i.id.clone()))
        .and_then(|item_id| {
            floem::reactive::Effect::untrack(|| app.review_finding_for_thread(&item_id, thread_id))
        })
        .is_some_and(|summary| summary.is_actionable());
    if !is_open_finding {
        return false;
    }
    state.comment_threads.with_untracked(|threads| {
        threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.messages.first())
            .is_some_and(|m| m.id == editing_id && m.is_draft())
    })
}

/// What `composer` edits: a message in a thread by its id, or what a card
/// shows of the forge's by its `RemoteId`, a comment in the conversation, the
/// description or a review's summary. `None` when it edits nothing.
fn edit_kind(app: AppState, state: ReviewState, composer: &Composer) -> Option<EditKind> {
    let id = composer.editing.as_deref()?;
    let message = state.comment_threads.with_untracked(|threads| {
        threads
            .iter()
            .flat_map(|t| &t.messages)
            .find(|m| m.id == id)
            .cloned()
    });
    match message {
        Some(m) if matches!(m.author, Author::Agent { .. }) => Some(EditKind::Reviewer),
        Some(m) if m.from_github() => {
            let target = m
                .remote_id
                .as_ref()
                .map(|id| id.as_str().to_owned())
                .filter(|n| !n.is_empty())?;
            Some(match state.github_comment_place(&target) {
                Some(place) => EditKind::Posted { target, place },
                None => EditKind::Unplaced,
            })
        }
        Some(_) if edits_open_finding_draft(app, state, composer) => Some(EditKind::FindingDraft),
        Some(_) => Some(EditKind::Draft),
        None => state
            .github_comment_place(id)
            .map(|place| EditKind::Posted {
                target: id.to_string(),
                place,
            }),
    }
}

fn send_label(state: ReviewState) -> String {
    state.composer.with(|c| match c.as_ref() {
        Some(c) if c.destination.is_github() => {
            if state.posts_issue_comment(c) {
                "Comment".to_string()
            } else if state.posts_reply(c) {
                "Reply".to_string()
            } else if state.supports(perch_forge::ForgeCapabilities::BATCH_REVIEWS) {
                "Add to review".to_string()
            } else {
                "Save draft".to_string()
            }
        }
        Some(c) if c.mode == perch_core::RunMode::Work && start_work_offered(state) => {
            "Start work".to_string()
        }
        _ => "Send".to_string(),
    })
}

/// The one high-contrast action in the composer, matching Codex's dark
/// primary controls while the model and effort remain quiet selectors.
/// `Send` to an agent; `Add to review` when the text is bound for GitHub;
/// `Reply` under GitHub's thread; `Comment`, then `Post`, for an issue
/// comment.
pub(crate) fn send_button(
    label: impl Fn() -> String + 'static,
    on_click: Rc<dyn Fn()>,
) -> impl IntoView {
    Container::new(
        Stack::horizontal((
            Label::derived(label).style(|s| {
                s.font_size(theme::TEXT_META)
                    .font_weight(theme::weight_emphasis())
                    .color(theme::canvas())
                    .margin_right(6.0)
                    .selectable(false)
            }),
            sidebar_glyph(SidebarIcon::ChevronRight, theme::canvas).style(|s| s.size(13.0, 13.0)),
        ))
        .style(|s| s.items_center()),
    )
    .on_event_stop(el::Click, move |_, _| on_click())
    .style(|s| {
        clickable(s)
            .height(30.0)
            .items_center()
            .padding_horiz(12.0)
            .background(theme::fg())
            .border_radius(9.0)
            .hover(|s| s.background(theme::action_hover()))
    })
}

/// What the item is, for a placeholder: "pull request", "issue" or
/// "worktree".
/// Whether the open composer is drawn on `face`: in the code when it is
/// drawn there, else on Conversation. It is drawn in one place, since two
/// boxes would type the same draft. Tracked.
pub fn composer_on(state: ReviewState, face: ThreadFace) -> bool {
    match face {
        ThreadFace::Inline => state.composer_in_code(),
        ThreadFace::Card => !state.composer_in_code(),
    }
}

pub fn subject_word(state: ReviewState) -> &'static str {
    if state.pull_request.with(Option::is_some) {
        state.presentation().change_request_name()
    } else if state.issue.with(Option::is_some) {
        "issue"
    } else {
        "worktree"
    }
}

/// Where the text goes and how hard the agent thinks, in one menu as
/// Claude's app has it: a submenu of models per maker, then Effort,
/// another, then GitHub under a line. The face is the model with the effort in grey
/// after it, `Sol 6.1 High`, or `GitHub`. A model carries its backend,
/// so picking one sets both, and keeps the effort where the model takes
/// it. GitHub can be picked for a review draft on an open pull request
/// or for an immediate reply or issue comment. While editing a draft,
/// choosing a model makes Send replace that draft with a private
/// follow-up. Switching back before sending still edits the same draft.
fn agent_picker(app: AppState, state: ReviewState) -> impl IntoView {
    use perch_core::ForgeKind;

    let choice = move || {
        state
            .composer
            .with(|c| c.as_ref().and_then(|c| c.destination.agent_choice()))
    };
    let forge_kind = move || {
        state
            .pull_request
            .with(|pr| pr.as_ref().and_then(|p| app.forge_kind_for_repo(&p.repo)))
            .or_else(|| {
                state.issue.with(|i| {
                    i.as_ref()
                        .and_then(|issue| app.forge_kind_for_repo(&issue.repo))
                })
            })
    };
    let name = move || match choice() {
        Some((_, model, _)) => model_label(&model),
        None => forge_kind()
            .map_or("forge", ForgeKind::display_name)
            .to_string(),
    };
    let effort = move || {
        choice()
            .filter(|(backend, model, _)| {
                app.agent
                    .with(|agent| agent.has_efforts_for(backend.name(), model))
            })
            .map(|(_, _, effort)| effort.label().to_string())
            .unwrap_or_default()
    };
    quiet_menu_button(agent_face(name, effort), move || {
        let Some(composer) = state.composer.get_untracked() else {
            return crate::ui::menu::Menu::new();
        };
        let chosen = composer.destination.agent_choice();
        // The effort stays where it was, or where it was last for an
        // agent when coming back from GitHub.
        let effort = chosen
            .as_ref()
            .map(|(_, _, e)| *e)
            .or_else(|| state.agent_last.get_untracked().map(|(_, _, e)| e))
            .unwrap_or_else(|| defaults(app).2);
        let menu = agent_menu(
            &app.agent.get_untracked(),
            chosen
                .as_ref()
                .map(|(backend, model, _)| (*backend, model.as_str())),
            effort,
            true,
            move |backend, model, effort| {
                state.set_destination(Destination::Agent {
                    backend,
                    model,
                    effort,
                })
            },
        );
        let github_offered = state.github_offered(&composer);
        let forge = forge_kind();
        menu.separator()
            .item(
                forge.map_or("forge", ForgeKind::display_name),
                move |item| {
                    let item = match forge.and_then(SidebarIcon::forge) {
                        Some(icon) => item.icon(icon),
                        None => item,
                    };
                    item.checked(composer.destination.is_github())
                        .enabled(github_offered)
                        .action(move || state.set_destination(Destination::GitHub))
                },
            )
            .return_focus(state.composer_box.get_untracked())
    })
    .debug_name("composer-destination")
}

/// The agent picker's face: the model, then the effort in grey.
pub(crate) fn agent_face(
    name: impl Fn() -> String + 'static,
    effort: impl Fn() -> String + 'static,
) -> impl IntoView {
    let face = |s: floem::style::Style| {
        s.font_size(theme::TEXT_META)
            .selectable(false)
            .pointer_events_none()
    };
    let effort = Memo::new(move |_| effort());
    Stack::horizontal((
        Label::derived(name)
            .style(move |s| face(s).color(theme::fg()).min_width(0.0).text_ellipsis()),
        Label::derived(move || effort.get()).style(move |s| {
            face(s)
                .color(theme::fg_subtle())
                .flex_shrink(0.0_f32)
                .apply_if(effort.with(String::is_empty), |s| s.hide())
        }),
    ))
    .style(|s| s.items_center().gap(5.0).min_width(0.0))
}

fn declining(state: ReviewState) -> bool {
    state.issue.with(Option::is_none)
        && state
            .forge_kind()
            .is_some_and(perch_core::ForgeKind::uses_decline_terminology)
}

/// Single-line forges publish a local thread at the last selected line.
fn single_remote_line(state: ReviewState, composer: &Composer) -> Option<u32> {
    let anchor = composer.anchor.as_ref()?;
    (composer.destination.is_github()
        && composer.editing.is_none()
        && !state.posts_reply(composer)
        && anchor.start_line != anchor.line
        && !state.supports(perch_forge::ForgeCapabilities::INLINE_MULTILINE_COMMENTS))
    .then_some(anchor.line)
}

fn composer_anchor(state: ReviewState, composer: &Composer) -> Option<perch_core::Anchor> {
    let mut anchor = composer.anchor.clone()?;
    if let Some(line) = single_remote_line(state, composer) {
        anchor.start_line = line;
    }
    Some(anchor)
}

/// The open composer's anchor and the lines under it, as a suggestion
/// replaces them: on its thread's lines where it is a follow-up, since
/// those are the ones GitHub's hunk has. Tracked.
fn composer_original(
    state: ReviewState,
    range: crate::review::suggestion::SuggestionRange,
) -> Option<(perch_core::Anchor, crate::review::suggestion::Original)> {
    let (thread_id, anchor) = state.composer.with(|c| {
        let c = c.as_ref()?;
        let anchor = composer_anchor(state, c)?;
        let thread_id = c
            .thread_id
            .clone()
            .filter(|_| c.anchor.as_ref() == Some(&anchor));
        Some((thread_id, anchor))
    })?;
    let thread = thread_id.and_then(|id| {
        state
            .comment_threads
            .with(|t| t.iter().find(|t| t.id == id).cloned())
    });
    let original = match thread {
        Some(thread) => crate::review::suggestion::original_of(state, &thread, range),
        None => crate::review::suggestion::original(state, &anchor, range, false, None),
    }?;
    Some((anchor, original))
}

/// Settings that persist just a model name use the implicit backend routing.
/// A menu that stores an explicit CLI uses `model_sections` instead.
pub(crate) fn model_groups(
    agent: &perch_core::AgentConfig,
) -> Vec<Vec<(perch_agent::Backend, String)>> {
    let mut seen = std::collections::HashSet::new();
    perch_agent::Backend::ALL
        .into_iter()
        .map(|backend| {
            agent
                .models_for(backend.name())
                .iter()
                .filter(|m| seen.insert(m.as_str()))
                .map(|m| (crate::ask::backend_for(agent, m), m.clone()))
                .collect::<Vec<_>>()
        })
        .filter(|group| !group.is_empty())
        .collect()
}

/// A model's family and its version, as the pickers split them: Sol and
/// `6.1` for `gpt-6.1-sol`, Opus and nothing for the alias `opus`.
pub(crate) fn model_family(model: &str) -> (String, String) {
    let label = model_label(model);
    match label.rsplit_once(' ') {
        Some((family, version)) if version.starts_with(|c: char| c.is_ascii_digit()) => {
            (family.to_string(), version.to_string())
        }
        _ => (label, String::new()),
    }
}

/// One row of the model picker: a family and the models in it, newest
/// first, each with the backend it runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelFamily {
    pub name: String,
    pub versions: Vec<(perch_agent::Backend, String)>,
}

/// The picker's sections as it draws them: whose models they are, and
/// the families among them in the order config lists their first model.
pub(crate) fn model_sections(
    agent: &perch_core::AgentConfig,
) -> Vec<(perch_agent::Backend, Vec<ModelFamily>)> {
    use perch_agent::Backend;
    Backend::ALL
        .into_iter()
        .map(|backend| (backend, agent.models_for(backend.name())))
        .filter(|(_, models)| !models.is_empty())
        .filter_map(|(maker, models)| {
            let mut families: Vec<ModelFamily> = Vec::new();
            for model in models {
                if picker_model(agent, maker, model) != model {
                    continue;
                }
                let name = model_family(model).0;
                let entry = (maker, model.clone());
                match families.iter_mut().find(|f| f.name == name) {
                    Some(family) => family.versions.push(entry),
                    None => families.push(ModelFamily {
                        name,
                        versions: vec![entry],
                    }),
                }
            }
            if families.is_empty() {
                return None;
            }
            for family in &mut families {
                // Newest first; an alias, with no version, is the newest.
                family.versions.sort_by_key(|(_, model)| {
                    let version = model_family(model).1;
                    let parts = version
                        .split('.')
                        .map(|part| part.parse::<u32>().unwrap_or(0))
                        .collect::<Vec<_>>();
                    std::cmp::Reverse((version.is_empty(), parts))
                });
            }
            Some((maker, families))
        })
        .collect()
}

/// Speed variants share one model row unless only the variant was pinned.
pub(crate) fn picker_model<'a>(
    agent: &perch_core::AgentConfig,
    backend: perch_agent::Backend,
    model: &'a str,
) -> &'a str {
    use perch_agent::{Backend, ModelSpeed};
    if matches!(backend, Backend::ClaudeCode | Backend::Codex) {
        if let (base, Some(_)) = ModelSpeed::split(model) {
            if agent.models_for(backend.name()).iter().any(|m| m == base) {
                return base;
            }
        }
    }
    model
}

/// Speed and effort are separate choices in both the composer and Settings.
pub(crate) fn speed_menu(
    agent: &perch_core::AgentConfig,
    backend: perch_agent::Backend,
    model: &str,
    pick: impl Fn(String) + Clone + 'static,
) -> Option<crate::ui::menu::Menu> {
    use perch_agent::{Backend, ModelSpeed};
    if !matches!(backend, Backend::Codex | Backend::ClaudeCode) {
        return None;
    }
    let offered = agent.models_for(backend.name());
    if !offered.iter().any(|choice| choice == model) {
        return None;
    }
    let (base, current) = ModelSpeed::split(model);
    let mut menu = crate::ui::menu::Menu::new();
    let mut count = 0;
    for speed in [None, Some(ModelSpeed::Fast), Some(ModelSpeed::Ultrafast)] {
        let choice = speed.map_or_else(|| base.to_owned(), |s| s.selection(base));
        if offered.contains(&choice) {
            let pick = pick.clone();
            menu = menu.item(speed.map_or("Default", ModelSpeed::label), move |item| {
                item.checked(speed == current)
                    .action(move || pick(choice.clone()))
            });
            count += 1;
        }
    }
    (count > 1).then(|| menu.detail(current.map_or("Default", ModelSpeed::label)))
}

pub(crate) fn effort_menu(
    agent: &perch_core::AgentConfig,
    backend: perch_agent::Backend,
    model: &str,
    effort: perch_agent::Effort,
    pick: impl Fn(perch_agent::Effort) + Clone + 'static,
) -> Option<crate::ui::menu::Menu> {
    let mut menu = crate::ui::menu::Menu::new();
    for level in perch_agent::Effort::ALL {
        if agent.effort_supported_for(backend.name(), model, level.name()) {
            let pick = pick.clone();
            menu = menu.item(level.label(), move |item| {
                item.checked(level == effort).action(move || pick(level))
            });
        }
    }
    (!menu.is_empty()).then(|| menu.detail(effort.label()))
}

/// The agent picker's menu, without GitHub: a row per maker, each a
/// submenu of its models, the newest of each family and then, under a
/// line, the older versions, with the model chosen at the end of its
/// maker's row. Effort lists only the levels the selected model supports
/// and shows the chosen level at the end of its row.
/// `selected` is the model chosen, none when the text is for
/// GitHub, which leaves Effort out. Picking a model keeps `effort`, or
/// the nearest the model takes. With `models_enabled` off the makers are
/// greyed.
pub(crate) fn agent_menu(
    agent: &perch_core::AgentConfig,
    selected: Option<(perch_agent::Backend, &str)>,
    effort: perch_agent::Effort,
    models_enabled: bool,
    pick: impl Fn(perch_agent::Backend, String, perch_agent::Effort) + Clone + 'static,
) -> crate::ui::menu::Menu {
    use crate::ui::menu::Menu;

    let selected_base =
        selected.map(|(backend, model)| (backend, picker_model(agent, backend, model)));
    let model_row = |menu: Menu, backend: perch_agent::Backend, model: &str| {
        let checked = selected_base == Some((backend, model));
        let chosen_model = if checked {
            selected.map_or(model, |(_, selected_model)| selected_model)
        } else {
            model
        };
        let effort = nearest_effort(agent, backend, chosen_model, effort);
        let pick = pick.clone();
        let label = model_label(model);
        let chosen_model = chosen_model.to_string();
        menu.item(label, move |item| {
            item.checked(checked)
                .action(move || pick(backend, chosen_model.clone(), effort))
        })
    };
    let sections = model_sections(agent);
    let mut menu = Menu::new();
    for (maker, families) in &sections {
        menu = menu.submenu(maker.label(), |mut sub| {
            for family in families {
                let (backend, model) = &family.versions[0];
                sub = model_row(sub, *backend, model);
            }
            let older = families.iter().flat_map(|f| &f.versions[1..]);
            for (i, (backend, model)) in older.enumerate() {
                if i == 0 {
                    sub = sub.separator();
                }
                sub = model_row(sub, *backend, model);
            }
            let chosen = families
                .iter()
                .flat_map(|f| &f.versions)
                .find(|(backend, model)| selected_base == Some((*backend, model.as_str())));
            if let Some((_, model)) = chosen {
                sub = sub.detail(model_label(model));
            }
            sub.icon(SidebarIcon::Agent(*maker)).enabled(models_enabled)
        });
    }
    if let Some((backend, model)) = selected {
        let offered = agent.models_for(backend.name());
        if !offered.iter().any(|choice| choice == model) {
            return menu;
        }
        let pick_speed = pick.clone();
        let speed = speed_menu(agent, backend, model, move |choice| {
            pick_speed(backend, choice, effort)
        });
        let selected = model.to_owned();
        let levels = effort_menu(agent, backend, model, effort, move |level| {
            pick(backend, selected.clone(), level)
        });
        if speed.is_some() || levels.is_some() {
            menu = menu.separator();
        }
        if let Some(speed) = speed {
            menu = menu.submenu("Speed", |_| speed.enabled(models_enabled));
        }
        if let Some(levels) = levels {
            menu = menu.submenu("Effort", |_| levels.enabled(models_enabled));
        }
    }
    menu
}

/// The effort a model keeps when the one chosen is not among those it
/// takes: the highest it does take, so a reader who asked for Ultra of a
/// model without it gets Max and sees so, rather than Codex quietly
/// running Max under the name Ultra.
pub(crate) fn nearest_effort(
    agent: &perch_core::AgentConfig,
    backend: perch_agent::Backend,
    model: &str,
    wanted: perch_agent::Effort,
) -> perch_agent::Effort {
    wanted.nearest_for(agent, backend, model)
}

/// What the run may do, after the effort, on an item that takes Work and
/// while the text is bound for an agent: Read only, which is Ask, or
/// Work with who decides its requests to leave the sandbox. A level is
/// config's for the repository until the reader picks one for the item,
/// which holds until Perch quits; Read only keeps it for the next Work.
/// Allow all reads in the caution colour, here and in the menu, so it is
/// not on unseen. On an issue the choice is Read only or a new branch,
/// which is Start work.
fn access_picker(app: AppState, state: ReviewState, backend: Rc<Backend>) -> impl IntoView {
    use crate::ui::menu::Menu;
    use perch_core::{Approvals, RunMode};

    // A memo, so a write to the composer that leaves this alone does not
    // build the picker again.
    let shown = Memo::new(move |_| {
        (work_offered(app, state)
            && state
                .composer
                .with(|c| c.as_ref().is_some_and(|c| !c.destination.is_github())))
            || start_work_offered(state)
    });
    let item = move || {
        state.item.with(|item| {
            item.as_ref()
                .map(|item| (item.id.clone(), item.repo.clone()))
        })
    };
    let mode = move || {
        state
            .composer
            .with(|c| c.as_ref().map_or(RunMode::Ask, |c| c.mode))
    };
    // The level a Work send goes with, None on Read only.
    let current = move || {
        if mode() == RunMode::Ask {
            return None;
        }
        let (id, repo) = item()?;
        Some(app.work_approvals.with(|a| a.for_item(&id, &repo)))
    };
    let face = move || {
        if mode() == RunMode::Ask {
            READ_ONLY.to_string()
        } else if start_work_offered(state) {
            NEW_BRANCH.to_string()
        } else {
            current().map(|a| a.label().to_string()).unwrap_or_default()
        }
    };
    let menu = move || {
        let read_only = floem::reactive::Effect::untrack(mode) == RunMode::Ask;
        let menu = Menu::new().item(READ_ONLY, move |item| {
            item.checked(read_only)
                .note("Reads and answers; changes nothing")
                .action(move || state.set_composer_mode(RunMode::Ask))
        });
        if floem::reactive::Effect::untrack(|| start_work_offered(state)) {
            return menu
                .item(NEW_BRANCH, move |item| {
                    item.checked(!read_only)
                        .note("Cuts a branch for the issue and starts the work there")
                        .action(move || state.set_composer_mode(RunMode::Work))
                })
                .return_focus(state.composer_box.get_untracked());
        }
        let Some((id, repo)) = floem::reactive::Effect::untrack(item) else {
            return menu;
        };
        let selected = (!read_only).then(|| {
            app.work_approvals
                .with_untracked(|a| a.for_item(&id, &repo))
        });
        let agent = state
            .composer
            .with_untracked(|c| c.as_ref().and_then(|c| c.destination.agent_choice()));
        let backend = backend.clone();
        let menu = approval_levels(
            menu,
            selected,
            agent
                .as_ref()
                .map(|(backend, model, _)| (*backend, model.as_str())),
            "Perch allows every request without asking",
            move |approvals| {
                state.set_composer_mode(RunMode::Work);
                app.work_approvals.update(|a| {
                    a.items.insert(id.clone(), approvals);
                });
                backend.set_approvals(&id, approvals);
            },
        );
        menu.return_focus(state.composer_box.get_untracked())
    };
    dyn_container(
        move || shown.get(),
        move |shown| {
            if !shown {
                return Empty::new().into_any();
            }
            tinted_menu_button(
                face,
                move || {
                    if current() == Some(Approvals::Never) {
                        theme::alert_caution()
                    } else {
                        theme::fg()
                    }
                },
                menu.clone(),
            )
            .debug_name("composer-access")
            .into_any()
        },
    )
}

/// The access picker's Ask.
const READ_ONLY: &str = "Read only";

/// The access picker's Work on an issue, which is Start work.
const NEW_BRANCH: &str = "New branch";

/// The composer and a running Work agent offer the same levels. Only
/// the composer can switch to Read only, which starts a different session.
fn approval_levels(
    mut menu: crate::ui::menu::Menu,
    selected: Option<perch_core::Approvals>,
    agent: Option<(perch_agent::Backend, &str)>,
    allow_all_note: &'static str,
    pick: impl Fn(perch_core::Approvals) + Clone + 'static,
) -> crate::ui::menu::Menu {
    use perch_core::Approvals;
    for approvals in Approvals::ALL {
        let pick = pick.clone();
        menu = menu.item(approvals.label(), |item| {
            let item = item
                .checked(Some(approvals) == selected)
                .action(move || pick(approvals));
            match approvals {
                Approvals::Ask => item.note("Requests that need approval come to you"),
                Approvals::Auto => item.note(auto_review_note(agent)),
                Approvals::Never => item.note(allow_all_note).tint(theme::alert_caution),
            }
        });
    }
    menu
}

fn auto_review_note(agent: Option<(perch_agent::Backend, &str)>) -> &'static str {
    use perch_agent::Backend;
    match agent {
        Some((Backend::ClaudeCode, model)) if model.to_ascii_lowercase().contains("haiku") => {
            "Haiku has no auto mode, so every request comes to you"
        }
        Some((Backend::Gemini, _)) => "Gemini has no auto mode, so every request comes to you",
        Some((Backend::OpenCode, _)) => "OpenCode sends approval requests to you",
        _ => "The agent reviews requests first and sends the rest to you",
    }
}

/// The shield beside Stop controls the whole run. Read the run again
/// when the menu opens so another window's changes are checked here too.
pub(super) fn run_access_picker(backend: Rc<Backend>, live: LiveRun) -> impl IntoView {
    use perch_core::{Approvals, RunMode};

    let level_run = live.clone();
    let level = Memo::new(move |_| {
        level_run.with(|run| {
            if run.mode == RunMode::Work && run.status == RunStatus::Running {
                run.approvals
            } else {
                None
            }
        })
    });
    let tint = move || {
        if level.get() == Some(Approvals::Never) {
            theme::alert_caution()
        } else {
            theme::fg_muted()
        }
    };
    let button = Stack::horizontal((
        sidebar_glyph(SidebarIcon::Shield, tint)
            .style(|s| s.size(14.0, 14.0).pointer_events_none()),
        sidebar_glyph(SidebarIcon::ChevronDown, tint)
            .style(|s| s.size(10.0, 10.0).pointer_events_none()),
    ))
    .debug_name("run-access")
    .dropdown(move || {
        live.with_untracked(|run| {
            let id = run.id.clone();
            let backend = backend.clone();
            let model = reported_or_requested(&run.model, &run.requested_model);
            approval_levels(
                crate::ui::menu::Menu::new(),
                run.approvals,
                run_backend(run).map(|backend| (backend, model)),
                "Allow all pending and future requests for this run only",
                move |approvals| backend.set_run_approvals(&id, approvals),
            )
        })
    })
    .style(|s| {
        clickable(s)
            .items_center()
            .gap(2.0)
            .height(26.0)
            .padding_horiz(5.0)
            .border_radius(theme::RADIUS)
            .hover(|s| s.background(theme::badge_bg()))
    });
    cards::tip_with(button, move || {
        let label = level.get().map(Approvals::label).unwrap_or_default();
        format!("Permissions for this run · {label}")
    })
    .style(move |s| {
        s.flex_shrink(0.0_f32)
            .apply_if(level.get().is_none(), |s| s.hide())
    })
}

/// A pop-up button under the composer's box: its face and a chevron in
/// a bordered white pill as tall as Send, so it reads as a control on
/// the card's grey and on a thread's white alike.
pub(super) fn quiet_menu_button(
    face: impl IntoView + 'static,
    menu: impl Fn() -> crate::ui::menu::Menu + 'static,
) -> impl IntoView {
    quiet_menu_button_when(face, menu, || true)
}

/// Like [`quiet_menu_button`], disabling hover affordances and pointer input
/// whenever `enabled()` returns `false`.
pub(super) fn quiet_menu_button_when(
    face: impl IntoView + 'static,
    menu: impl Fn() -> crate::ui::menu::Menu + 'static,
    enabled: impl Fn() -> bool + 'static,
) -> impl IntoView {
    Stack::horizontal((
        face,
        sidebar_glyph(SidebarIcon::ChevronDown, theme::fg_subtle)
            .style(|s| s.size(11.0, 11.0).pointer_events_none()),
    ))
    .dropdown(menu)
    .style(move |s| {
        let available = enabled();
        s.items_center()
            .flex_shrink(0.0_f32)
            .gap(6.0)
            .height(30.0)
            .padding_left(10.0)
            .padding_right(8.0)
            .background(theme::canvas())
            .border(1.0)
            .border_color(theme::border())
            .border_radius(9.0)
            .selectable(false)
            .set_disabled(!available)
            .apply_if(!available, |s| {
                s.opacity(0.5_f32).cursor(CursorStyle::Default)
            })
            .apply_if(available, |s| {
                s.hover(|s| {
                    s.background(theme::canvas_hover())
                        .cursor(CursorStyle::Pointer)
                })
            })
    })
}

/// `quiet_menu_button` with words for a face, in a colour of their own.
fn tinted_menu_button(
    label: impl Fn() -> String + 'static,
    color: impl Fn() -> floem::peniko::Color + 'static,
    menu: impl Fn() -> crate::ui::menu::Menu + 'static,
) -> impl IntoView {
    quiet_menu_button(
        Label::derived(label).style(move |s| {
            s.font_size(theme::TEXT_META)
                .color(color())
                .selectable(false)
                .pointer_events_none()
        }),
        menu,
    )
}

/// The Outdated mark beside an anchor whose lines have moved.
pub fn outdated_pill(outdated: bool) -> impl IntoView {
    if !outdated {
        return Empty::new().into_any();
    }
    badge(
        || "Outdated".to_string(),
        theme::notice_fg,
        theme::notice_bg,
        Some(theme::notice_border),
    )
    .style(|s| s.margin_left(8.0))
    .into_any()
}

/// Select just the tests or return to All. In the unfiltered submission
/// list the badge only identifies where the draft is anchored.
pub(crate) fn test_code_badge(filter: Option<RwSignal<CommentFilter>>) -> impl IntoView {
    let badge = badge(
        || "Test".to_string(),
        theme::fg_muted,
        theme::badge_bg,
        Some(theme::border),
    )
    .debug_name("test-code-pill");
    let Some(filter) = filter else {
        return cards::tip(badge, "Anchored to test code.".into()).into_any();
    };
    let selected = move || filter.get() == CommentFilter::Tests;
    let button = crate::ui::widgets::on_press(badge, move || {
        filter.set(if selected() {
            CommentFilter::All
        } else {
            CommentFilter::Tests
        });
    })
    .style(move |s| {
        s.apply_if(selected(), |s| s.background(theme::accent_subtle()))
            .hover(|s| s.border_color(theme::accent()))
    });
    cards::tip_with(button, move || {
        if selected() {
            "Show all review comments".into()
        } else {
            "Show only comments on test code".into()
        }
    })
    .into_any()
}

/// The `Test` pill shown when `shown()` is true, hidden otherwise so parents
/// with a flex gap leave no empty space.
pub(crate) fn test_code_pill_when(
    filter: Option<RwSignal<CommentFilter>>,
    shown: impl Fn() -> bool + 'static,
    margin_left: f64,
) -> impl IntoView {
    let shown = Memo::new(move |_| shown());
    dyn_container(
        move || shown.get(),
        move |is_test| {
            if !is_test {
                return Empty::new().style(|s| s.hide()).into_any();
            }
            test_code_badge(filter)
                .style(move |s| s.apply_if(margin_left > 0.0, |s| s.margin_left(margin_left)))
                .into_any()
        },
    )
    .style(move |s| s.flex_shrink(0.0_f32).apply_if(!shown.get(), |s| s.hide()))
}

/// The `Test` pill beside a thread whose anchored lines sit in test code.
pub(crate) fn test_code_pill(state: ReviewState, thread_id: String) -> impl IntoView {
    test_code_pill_when(
        Some(state.comment_filter),
        move || state.is_test_thread(&thread_id),
        8.0,
    )
}

// ---------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------

/// The header and reply bar share the theme's neutral control surface.
/// A jump from the gutter briefly lights the frame.
pub(crate) fn thread_frame(
    s: floem::style::Style,
    origin: ThreadOrigin,
    face: ThreadFace,
    flashing: bool,
) -> floem::style::Style {
    let background = match (origin, face) {
        (ThreadOrigin::Local, _) => theme::perch_bg(),
        (ThreadOrigin::Remote, ThreadFace::Card) => theme::canvas(),
        (ThreadOrigin::Remote, ThreadFace::Inline) => theme::review_comment_bg(),
    };
    s.background(background)
        .border(1.0)
        .border_color(if flashing {
            theme::accent()
        } else {
            theme::border()
        })
}

pub(crate) fn open_header(
    s: floem::style::Style,
    origin: ThreadOrigin,
    radius: f64,
) -> floem::style::Style {
    s.background(match origin {
        ThreadOrigin::Local => theme::perch_bg(),
        ThreadOrigin::Remote => theme::canvas_subtle(),
    })
    .border_top_left_radius(radius - 1.0)
    .border_top_right_radius(radius - 1.0)
    .border_bottom(1.0)
    .border_color(theme::border())
}

/// A thread inline in the code, as github.com's Files changed draws one:
/// a box under the lines it is about, headed "Comment on line R12" with
/// the chevron that collapses it to one row, then its comments, the
/// Follow up box and the foot with Resolve. A gutter marker click
/// flashes its border.
pub fn thread_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: CommentThread,
) -> impl IntoView {
    let card_id = CardId::Thread(thread.id.clone());
    let flashing = RwSignal::new(false);
    let origin = thread.origin;

    let collapsed = {
        let card_id = card_id.clone();
        Memo::new(move |_| state.is_collapsed(&card_id))
    };
    let resolved = {
        let id = thread.id.clone();
        Memo::new(move |_| state.is_resolved(&id))
    };
    let open_thread = thread.clone();
    let open_backend = backend.clone();
    let card = dyn_container(
        move || (collapsed.get(), resolved.get()),
        move |(collapsed, resolved)| {
            if collapsed && resolved {
                resolved_row(app, state, open_thread.clone()).into_any()
            } else if collapsed {
                collapsed_row(app, state, open_thread.clone()).into_any()
            } else {
                open_inline_card(app, state, open_backend.clone(), open_thread.clone()).into_any()
            }
        },
    )
    .style(move |s| {
        // Collapsed, it is exactly as tall as its rows less the inset it
        // sits inside them. The layer sets its width from the edges it is
        // placed against.
        let folded = collapsed.get();
        thread_frame(s, origin, ThreadFace::Inline, flashing.get())
            .apply_if(folded, |s| {
                s.height(
                    crate::review::doc::COLLAPSED_ROWS as f64 * theme::code_line_height() as f64
                        - 2.0 * theme::COLLAPSED_CARD_INSET,
                )
            })
            .border_radius(theme::RADIUS)
    });

    // The editor layer scrolls to inline cards before asking them to flash.
    wire_flash(state, card_id, flashing);
    card
}

/// A gutter marker was clicked on the card's thread: `flashing` goes on
/// for the flash's length. The first run only subscribes: a card built
/// after a click must not take the click for its own.
pub(crate) fn wire_flash(state: ReviewState, card_id: CardId, flashing: RwSignal<bool>) {
    Effect::new(move |first: Option<()>| {
        let focused = state.focus_card.with(|f| f.as_ref() == Some(&card_id));
        if first.is_none() || !focused {
            return;
        }
        flashing.set(true);
        floem::action::exec_after(
            std::time::Duration::from_millis(theme::CARD_FLASH_MILLIS),
            move |_| {
                flashing.set(false);
            },
        );
    });
}

/// A thread's card open: its header, a finding's controls and the delete
/// confirmation when one is asked for, the comments, and the foot. The
/// card is as tall as its thread, however long: nothing in it scrolls.
fn open_inline_card(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: CommentThread,
) -> impl IntoView {
    let menu = thread_menu(state, &thread, theme::THREAD_MENU, || {}).into_any();
    let local = thread.origin == ThreadOrigin::Local;
    let messages = messages_view(
        app,
        state,
        backend.clone(),
        thread.id.clone(),
        ThreadFace::Inline,
    )
    .style(move |s| s.apply_if(local, |s| s.background(theme::canvas())));
    Stack::vertical((
        inline_header(app, state, backend.clone(), &thread, menu).style(|s| s.flex_shrink(0.0_f32)),
        notices(app, state, backend.clone(), &thread, ThreadFace::Inline)
            .style(|s| s.flex_shrink(0.0_f32)),
        messages,
        cards::other_reviews(
            app,
            state,
            backend.clone(),
            thread.id.clone(),
            ThreadFace::Inline,
        )
        .style(|s| s.flex_shrink(0.0_f32)),
        follow_up(app, state, backend, thread.id.clone(), ThreadFace::Inline)
            .style(|s| s.flex_shrink(0.0_f32)),
    ))
    .style(|s| s.flex_col().width_full())
}

/// The header across a thread in the code, as Files changed has it: the
/// chevron that collapses the card, the lines the thread is on,
/// Outdated, Local on one of the reader's own, Hide resolved on one that
/// is resolved, and the `...` menu. The chevron sits where the collapsed
/// row has it, so it does not move out from under the pointer. A click
/// anywhere on the header that is not on one of its controls collapses
/// the card, as the chevron does.
fn inline_header(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
    menu: floem::AnyView,
) -> impl IntoView {
    let origin = thread.origin;
    let anchored = !thread.outdated;
    let card_id = CardId::Thread(thread.id.clone());
    let toggle_id = card_id.clone();
    let header_id = card_id.clone();
    Stack::horizontal((
        chevron(state, card_id, true),
        lines_heading_with_jump(app, state, thread, None, Some(Memo::new(move |_| anchored))),
        test_code_pill(state, thread.id.clone()),
        outdated_pill(thread.outdated),
        local_chip(!thread.is_github_bound()),
        crate::review::run_view::running_mark(state, thread.id.clone()),
        Stack::horizontal((
            cards::header_review(app, state, backend, thread),
            resolved_toggle(
                state,
                thread.id.clone(),
                || false,
                ThreadFace::Inline,
                move || state.toggle_card(&toggle_id),
            ),
            menu,
        ))
        .style(cards::header_controls),
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_card(&header_id))
    .debug_name("thread-header")
    .style(move |s| {
        open_header(clickable(s), origin, theme::RADIUS)
            .items_center()
            .width_full()
            .min_height(theme::INLINE_THREAD_HEADER)
            .flex_wrap(floem::style::FlexWrap::Wrap)
            .padding_vert(3.0)
            .padding_horiz(theme::COLLAPSED_CARD_PADDING)
    })
}

/// What a folded thread is on. Keep its location visible even when
/// folding the thread also removes the code snippet above it.
pub(crate) fn lines_heading(
    app: AppState,
    state: ReviewState,
    thread: &CommentThread,
) -> floem::AnyView {
    lines_heading_with_jump(app, state, thread, None, None)
}

/// Like [`lines_heading`], optionally making the line numbers a clickable
/// jump target (for grouped file cards on Conversation to open Code at the
/// thread's line).
pub(crate) fn lines_heading_with_jump(
    app: AppState,
    state: ReviewState,
    thread: &CommentThread,
    jump: Option<Rc<dyn Fn(crate::ui::OpenIn)>>,
    beside_line: Option<Memo<bool>>,
) -> floem::AnyView {
    let Some(anchor) = thread.anchor.clone() else {
        return Empty::new().into_any();
    };
    let side = match anchor.side {
        perch_core::Side::Left => "L",
        perch_core::Side::Right => "R",
    };
    let id = thread.id.clone();
    let github = thread.is_github_bound();
    let range = anchor.start_line != anchor.line;
    // A range and a line hidden by folding still need their location.
    let compact = !github && !range;
    let is_report = cards::has_review_byline(thread) && beside_line.is_some();
    let severity = Memo::new(move |_| cards::finding_of(app, state, &id).map(|f| f.severity));
    let muted = |s: floem::style::Style| {
        s.font_size(theme::TEXT_META)
            .color(theme::fg_muted())
            .selectable(false)
            .flex_shrink(0.0_f32)
    };
    let clickable_lines = jump.is_some();
    let strong = move |s: floem::style::Style| {
        let base = s
            .font_size(theme::TEXT_META)
            .font_weight(theme::weight_strong())
            .selectable(false)
            .margin_left(4.0)
            .flex_shrink(0.0_f32);
        if clickable_lines {
            crate::ui::widgets::underlined_link(base).color(theme::review_accent())
        } else {
            base.color(theme::fg())
        }
    };
    let first = format!("{side}{}", anchor.start_line);
    let last = format!("{side}{}", anchor.line);
    let numbers = Stack::horizontal((
        Label::derived(move || first.clone()).style(strong),
        if range {
            Stack::horizontal((
                Label::derived(|| "to".to_string()).style(move |s| muted(s).margin_left(4.0)),
                Label::derived(move || last.clone()).style(strong),
            ))
            .style(|s| s.items_center())
            .into_any()
        } else {
            Empty::new().into_any()
        },
    ))
    .style(|s| s.items_center());
    let numbers = match jump {
        Some(jump) => numbers
            .on_event_stop(el::Click, move |cx, _| {
                jump(crate::ui::OpenIn::for_click(cx))
            })
            .debug_name("lines-jump")
            .into_any(),
        None => numbers.into_any(),
    };
    let kind = dyn_container(
        move || severity.get(),
        move |severity| {
            if let Some(level) = severity.filter(|_| is_report) {
                return cards::finding_severity(level).into_any();
            }
            let word = if github {
                "Comment"
            } else if severity.is_some() {
                "Finding"
            } else {
                "Question"
            };
            Label::new(word)
                .style(move |s| {
                    muted(s)
                        .font_weight(theme::weight_strong())
                        .color(if github {
                            theme::fg()
                        } else {
                            theme::review_accent()
                        })
                })
                .into_any()
        },
    );
    let numbers = Container::new(numbers).style(move |s| {
        s.apply_if(
            compact && beside_line.is_some_and(|shown| shown.get()),
            |s| s.hide(),
        )
    });
    let preposition = if compact {
        Empty::new().into_any()
    } else {
        Label::new(if range { "on lines" } else { "on line" })
            .style(move |s| muted(s).margin_left(4.0))
            .into_any()
    };
    Stack::horizontal((kind, preposition, numbers))
        .debug_name("lines-heading")
        .style(|s| s.items_center().margin_left(6.0).min_width(0.0))
        .into_any()
}

fn private_badge(text: impl Fn() -> String + 'static) -> Container {
    badge(
        text,
        theme::review_accent,
        theme::private_bg,
        Some(theme::activity_line),
    )
}

/// Mark a private thread when the surrounding file doesn't already say so.
pub(crate) fn local_chip(shown: bool) -> floem::AnyView {
    if !shown {
        return Empty::new().into_any();
    }
    cards::tip(
        private_badge(|| "Perch only".to_string()).style(|s| s.margin_left(8.0)),
        "This thread is on this machine and has not been posted.".to_string(),
    )
    .into_any()
}

/// Show resolved on a resolved thread that is `folded` away, and Hide
/// resolved on one the reader opened, as github.com offers either at
/// the end of a resolved thread's header. A fixed or dismissed finding's
/// thread has it too. Hidden on any other thread.
pub(crate) fn resolved_toggle(
    state: ReviewState,
    thread_id: String,
    folded: impl Fn() -> bool + Copy + 'static,
    face: ThreadFace,
    toggle: impl Fn() + 'static,
) -> impl IntoView {
    let resolved = Memo::new(move |_| state.is_settled(&thread_id));
    resolved_toggle_when(move || resolved.get(), folded, face, toggle)
}

/// Show/Hide resolved button shown while `shown()` is true.
pub(crate) fn resolved_toggle_when(
    shown: impl Fn() -> bool + 'static,
    folded: impl Fn() -> bool + Copy + 'static,
    face: ThreadFace,
    toggle: impl Fn() + 'static,
) -> impl IntoView {
    let (height, size) = match face {
        ThreadFace::Card => (theme::THREAD_HEADER_BUTTON, theme::TEXT_META),
        ThreadFace::Inline => (theme::COLLAPSED_CARD_MENU, theme::TEXT_META),
    };
    let shown = Memo::new(move |_| shown());
    let toggle = Rc::new(toggle);
    dyn_container(
        move || shown.get(),
        move |visible| {
            if !visible {
                return Empty::new().into_any();
            }
            let toggle = toggle.clone();
            Stack::horizontal((
                crate::ui::widgets::dynamic_sidebar_glyph(
                    move || {
                        if folded() {
                            SidebarIcon::Unfold
                        } else {
                            SidebarIcon::Fold
                        }
                    },
                    theme::fg_muted,
                )
                .style(|s| s.size(14.0, 14.0).margin_right(4.0)),
                Label::derived(move || {
                    if folded() {
                        "Show resolved".to_string()
                    } else {
                        "Hide resolved".to_string()
                    }
                })
                .style(move |s| s.font_size(size).color(theme::fg_muted()).selectable(false)),
            ))
            .on_event_stop(el::Click, move |_, _| toggle())
            .debug_name("resolved-toggle")
            .style(move |s| {
                clickable(s)
                    .items_center()
                    .height(height)
                    .padding_horiz(6.0)
                    .border_radius(theme::RADIUS)
                    .flex_shrink(0.0_f32)
                    .hover(|s| s.background(theme::badge_bg()))
            })
            .into_any()
        },
    )
    .style(move |s| s.flex_shrink(0.0_f32).apply_if(!shown.get(), |s| s.hide()))
}

/// A resolved thread collapsed to its one row, as github.com folds one:
/// the chevron, the lines it is on, Outdated, Local on one of the
/// reader's own, and Show resolved and the `...` menu at the end. It is
/// the open card's header with the chevron pointing right, so nothing
/// moves when Show resolved opens it. A click anywhere else on the row
/// opens it too.
fn resolved_row(app: AppState, state: ReviewState, thread: CommentThread) -> impl IntoView {
    let card_id = CardId::Thread(thread.id.clone());
    let toggle_id = card_id.clone();
    let open_id = card_id.clone();
    let row_id = card_id.clone();
    Stack::horizontal((
        chevron(state, card_id, false),
        lines_heading(app, state, &thread),
        test_code_pill(state, thread.id.clone()),
        outdated_pill(thread.outdated),
        local_chip(!thread.is_github_bound()),
        Empty::new().style(|s| s.flex_grow(1.0_f32).min_width(12.0)),
        resolved_toggle(
            state,
            thread.id.clone(),
            || true,
            ThreadFace::Inline,
            move || state.toggle_card(&toggle_id),
        ),
        thread_menu(state, &thread, theme::COLLAPSED_CARD_MENU, move || {
            state.expand_card(&open_id)
        })
        .style(|s| s.margin_left(theme::COLLAPSED_CARD_PILL_GAP)),
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_card(&row_id))
    .debug_name("resolved-row")
    .style(|s| {
        clickable(s)
            .items_center()
            .width_full()
            .height_full()
            .padding_horiz(theme::COLLAPSED_CARD_PADDING)
    })
}

/// A thread not resolved collapsed to its one row: who spoke first, the
/// first line of what they said, how many messages follow, Outdated, and
/// the `...` menu, smaller than the open card's so it fits the row.
fn collapsed_row(app: AppState, state: ReviewState, thread: CommentThread) -> impl IntoView {
    let first = thread.messages.first();
    let author = first.map(|m| m.author.clone()).unwrap_or(Author::User);
    let run = first.and_then(|m| m.run.clone());
    let line = first
        .map(|m| crate::review::timeline::first_line(&m.body))
        .unwrap_or_default();
    let card_id = CardId::Thread(thread.id.clone());
    let open_id = card_id.clone();
    // Keep the private count visible even with the thread folded.
    let private = if thread.has_github_message() {
        thread.messages.iter().filter(|m| m.is_private()).count()
    } else {
        0
    };
    // Set off from the pill before it as the pills are from what is
    // before them: the pill's fill and the menu's hover fill are one
    // colour, and would touch.
    let trailing = Stack::horizontal((
        match private {
            0 => Empty::new().into_any(),
            n => private_badge(move || format!("{n} Perch only"))
                .debug_name("perch-only-count")
                .style(|s| s.margin_left(theme::COLLAPSED_CARD_PILL_GAP))
                .into_any(),
        },
        crate::review::run_view::running_mark(state, thread.id.clone()),
        thread_menu(state, &thread, theme::COLLAPSED_CARD_MENU, move || {
            state.expand_card(&open_id)
        })
        .style(|s| {
            s.margin_left(theme::COLLAPSED_CARD_PILL_GAP)
                .flex_shrink(0.0_f32)
        }),
    ))
    .style(|s| s.items_center().flex_shrink(0.0_f32))
    .into_any();
    let avatar = author_avatar(
        app,
        state,
        &author,
        run.as_deref(),
        theme::COLLAPSED_CARD_AVATAR,
    );
    collapsed_card_row(
        state,
        card_id,
        avatar,
        move || author_name(app, &author, run.as_deref()),
        line,
        thread.messages.len().saturating_sub(1),
        test_code_pill(state, thread.id.clone()).into_any(),
        thread.outdated,
        trailing,
    )
}

/// A card in the code collapsed to its one row: the chevron, the face
/// and name of the `author`, the first `line` of the first message, how
/// many `more` messages follow, Test, Outdated, and at the end whatever the
/// card puts there. The author is read each time it is drawn, since who
/// the reader is can land after the card is built. A click anywhere on
/// the row that is not on one of its controls opens the card.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collapsed_card_row(
    state: ReviewState,
    card_id: CardId,
    avatar: floem::AnyView,
    author: impl Fn() -> Name + 'static,
    line: String,
    more: usize,
    test_pill: floem::AnyView,
    outdated: bool,
    trailing: floem::AnyView,
) -> impl IntoView {
    let row_id = card_id.clone();
    Stack::horizontal((
        chevron(state, card_id, false),
        avatar.style(|s| s.margin_left(6.0).flex_shrink(0.0_f32)),
        name_label(author, |s| {
            s.font_size(theme::TEXT_META)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .selectable(false)
                .margin_left(6.0)
                .flex_shrink(0.0_f32)
        }),
        Label::derived(move || line.clone()).style(|s| {
            s.font_size(theme::TEXT_META)
                .color(theme::fg_muted())
                .selectable(false)
                .margin_left(6.0)
                .text_ellipsis()
                .min_width(0.0)
                .flex_grow(1.0_f32)
        }),
        more_pill(more),
        test_pill,
        outdated_pill(outdated),
        trailing,
    ))
    .on_event_stop(el::Click, move |_, _| state.toggle_card(&row_id))
    .debug_name("collapsed-row")
    .style(|s| {
        clickable(s)
            .items_center()
            .width_full()
            .height_full()
            .padding_horiz(theme::COLLAPSED_CARD_PADDING)
    })
}

/// The author's display name. In a collapsed card, passing the agent's
/// `run` includes its model and effort. A login links to its profile.
pub(crate) fn author_name(app: AppState, author: &Author, run: Option<&RunRecord>) -> Name {
    match author {
        Author::User => app
            .current_viewer()
            .map(|(login, _)| login)
            .filter(|l| !l.is_empty())
            .map(Name::Login)
            .unwrap_or_else(|| Name::Plain("You".into())),
        Author::Agent { backend, model } => Name::Plain(match run {
            Some(run) => run_agent_name(run),
            None => model_name(backend, model),
        }),
        Author::RemoteUser(login) => Name::Login(login.clone()),
    }
}

fn run_model_name(run: &RunRecord) -> Name {
    let model = reported_or_requested(&run.model, &run.requested_model);
    Name::Plain(model_name(&run.backend, model))
}

pub(super) fn run_backend(run: &RunRecord) -> Option<perch_agent::Backend> {
    let model = reported_or_requested(&run.model, &run.requested_model);
    agent_backend(&run.backend, model)
}

pub(super) fn reported_or_requested<'a>(reported: &'a str, requested: &'a str) -> &'a str {
    if reported.trim().is_empty() {
        requested
    } else {
        reported
    }
}

/// The face beside a message, `size` across: a login's picture, the
/// reader's own, or an agent's mark.
pub(crate) fn author_avatar(
    app: AppState,
    state: ReviewState,
    author: &Author,
    run: Option<&RunRecord>,
    size: f64,
) -> floem::AnyView {
    match author {
        Author::RemoteUser(login) => crate::ui::widgets::avatar(
            app,
            cards::avatar_url_of(state, login.clone()),
            size,
            login.clone(),
        )
        .into_any(),
        Author::User => viewer_avatar(app, size).into_any(),
        Author::Agent { backend, model } => {
            let resolved = run
                .and_then(run_backend)
                .or_else(|| agent_backend(backend, model));
            agent_avatar(resolved, size).into_any()
        }
    }
}

/// The reader's face, once GitHub has said who the token belongs to, and
/// their initial on a tint until then. Read live, since that answer can
/// land after the view is built.
fn viewer_avatar(app: AppState, size: f64) -> impl IntoView {
    let viewer = move || app.current_viewer().filter(|(l, _)| !l.is_empty());
    let seed = viewer().map(|(l, _)| l).unwrap_or_else(|| "you".into());
    crate::ui::widgets::avatar(
        app,
        move || viewer().map(|(_, a)| a).unwrap_or_default(),
        size,
        seed,
    )
}

/// The reader's login, once GitHub has said it.
fn viewer_login(app: AppState) -> Option<String> {
    app.current_viewer()
        .map(|(login, _)| login)
        .filter(|l| !l.is_empty())
}

/// An agent's mark in place of a face: its provider's mark on a tinted disc,
/// or the generic agent sparkles when the provider has none.
pub(crate) fn agent_avatar(backend: Option<perch_agent::Backend>, size: f64) -> impl IntoView {
    let logo_backend = backend.filter(|backend| icons::has_agent_logo(*backend));
    let mark_name = match logo_backend {
        Some(backend) => format!("agent-logo:{}", backend.name()),
        None => "agent-logo:generic".to_string(),
    };
    Container::new(
        crate::ui::widgets::agent_avatar_glyph(logo_backend, theme::review_accent)
            .debug_name(mark_name)
            .style(move |s| s.size(size * 0.6, size * 0.6)),
    )
    .debug_name("agent-avatar")
    .style(move |s| {
        s.size(size, size)
            .border_radius(size / 2.0)
            .background(theme::activity_bg())
            .items_center()
            .justify_center()
            .flex_shrink(0.0_f32)
    })
}

/// "3 more": how many messages a collapsed card's first line stands in
/// for. Nothing when none do.
pub(crate) fn more_pill(more: usize) -> impl IntoView {
    if more == 0 {
        return Empty::new().into_any();
    }
    badge(
        move || format!("{more} more"),
        theme::fg_subtle,
        theme::badge_bg,
        None,
    )
    .style(|s| s.margin_left(theme::COLLAPSED_CARD_PILL_GAP))
    .into_any()
}

/// The chevron at a card's left: pointing right while the card is
/// collapsed and down while it is open, as a run's steps have it, in a
/// slot the size of the gutter's controls. Click toggles the card.
fn chevron(state: ReviewState, card_id: CardId, open: bool) -> impl IntoView {
    chevron_button(
        move || open,
        theme::CARD_CHEVRON_SLOT,
        theme::CARD_CHEVRON_GLYPH,
        move || state.toggle_card(&card_id),
    )
}

/// A chevron `glyph` across in a square button `slot` across, pointing
/// down while what it opens is `open` and right while it is not. The
/// glyph is the one for the way it points rather than one turned: vger
/// draws an SVG square to the screen, and a turn would only move it.
pub(crate) fn chevron_button(
    open: impl Fn() -> bool + 'static,
    slot: f64,
    glyph: f64,
    toggle: impl Fn() + 'static,
) -> impl IntoView {
    let hovered = RwSignal::new(false);
    let color = move || {
        if hovered.get() {
            theme::accent()
        } else {
            theme::fg_subtle()
        }
    };
    Container::new(
        crate::ui::widgets::dynamic_sidebar_glyph(
            move || {
                if open() {
                    SidebarIcon::ChevronDown
                } else {
                    SidebarIcon::ChevronRight
                }
            },
            color,
        )
        .style(move |s| s.size(glyph, glyph)),
    )
    .on_event_stop(el::Click, move |_, _| toggle())
    .on_event_cont(el::PointerEnter, move |_, _| hovered.set(true))
    .on_event_cont(el::PointerLeave, move |_, _| hovered.set(false))
    .debug_name("thread-chevron")
    .style(move |s| {
        clickable(s)
            .size(slot, slot)
            .items_center()
            .justify_center()
            .border_radius(if slot > theme::CHEVRON_SLOT {
                theme::RADIUS
            } else {
                3.0
            })
            .flex_shrink(0.0_f32)
            .hover(|s| s.background(theme::badge_bg()))
    })
}

/// Ask inside the card, above the messages. On a remote thread only
/// Perch's private messages can be deleted here.
fn delete_confirmation(
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
    face: ThreadFace,
) -> impl IntoView {
    let thread_id = thread.id.clone();
    let github_bound = thread.is_github_bound();
    let (title, detail, action) = if github_bound {
        (
            "Delete private messages?",
            "Posted comments and drafts will stay in this thread.",
            "Delete messages",
        )
    } else {
        let detail = if thread.anchor.is_some() {
            "This removes the messages and line marker from Perch."
        } else {
            "This removes all messages in this thread from Perch."
        };
        ("Delete this thread?", detail, "Delete thread")
    };
    let asking = Memo::new(move |_| {
        state
            .confirm_thread
            .with(|c| c.as_deref() == Some(thread_id.as_str()))
    });
    dyn_container(
        move || asking.get(),
        move |show| {
            if !show {
                return Empty::new().into_any();
            }
            let backend = backend.clone();
            let cancel = action_button(
                || "Cancel".to_string(),
                "cancel-delete-thread",
                false,
                move || asking.get(),
                move || state.confirm_thread.set(None),
            );
            let delete = action_button(
                move || action.to_string(),
                "confirm-delete-thread",
                true,
                move || asking.get(),
                move || {
                    if let Some(id) = state.confirm_thread.get_untracked() {
                        if github_bound {
                            backend.delete_private_messages(&id);
                        } else {
                            backend.delete_comment_thread(&id);
                        }
                    }
                    state.confirm_thread.set(None);
                },
            )
            .style(|s| {
                s.background(theme::closed())
                    .border_color(theme::closed())
                    .hover(|s| {
                        s.background(theme::delete_hover())
                            .border_color(theme::delete_hover())
                    })
            });
            // Let the actions move together below the explanation in a
            // narrow pane, keeping Delete at the right edge in either case.
            Stack::horizontal((
                delete_explanation(title, detail)
                    .style(|s| s.flex_basis(320.0).flex_grow(1.0_f32).min_width(0.0)),
                Stack::horizontal((cancel, delete)).style(|s| {
                    s.gap(8.0)
                        .justify_end()
                        .flex_wrap(floem::style::FlexWrap::Wrap)
                }),
            ))
            .debug_name("delete-thread-confirmation")
            .on_event_stop(el::Click, |_, _| {})
            .style(move |s| {
                s.width_full()
                    .items_center()
                    .justify_end()
                    .flex_wrap(floem::style::FlexWrap::Wrap)
                    .gap(12.0)
                    .padding_horiz(face.inset())
                    .padding_vert(12.0)
                    .background(theme::canvas())
                    .border_bottom(1.0)
                    .border_color(theme::border())
                    .selectable(false)
            })
            .into_any()
        },
    )
    // Hidden rather than empty while nothing is asked, so it takes no
    // share of the card's gap.
    .style(move |s| s.width_full().apply_if(!asking.get(), |s| s.hide()))
}

fn delete_explanation(title: &'static str, detail: &'static str) -> impl IntoView {
    let icon = Container::new(sidebar_glyph(SidebarIcon::Trash, theme::closed)).style(|s| {
        s.size(32.0, 32.0)
            .flex_shrink(0.0_f32)
            .items_center()
            .justify_center()
            .border_radius(16.0)
            .background(theme::closed().with_alpha(0.09))
    });
    let text = Stack::vertical((
        Label::new(title).style(|s| {
            s.font_size(theme::TEXT_TITLE)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .text_wrap()
        }),
        Label::new(detail).style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .color(theme::fg_muted())
                .text_wrap()
        }),
    ))
    .style(|s| s.flex_col().gap(3.0).min_width(0.0));
    Stack::horizontal((icon, text)).style(|s| s.items_center().gap(10.0))
}

/// The `...` at the end of a thread's header, and the menu under it,
/// in a round button `size` across. A thread of the reader's own offers
/// Delete Thread. One of GitHub's offers to delete Perch's messages under
/// it, and only while there are any; with none, there is no menu at all,
/// since nothing here may touch what is on GitHub. The confirmation
/// shows inside the card, so the menu calls `open` first: a card drawn
/// as one row opens to show it.
pub fn thread_menu(
    state: ReviewState,
    thread: &CommentThread,
    size: f64,
    open: impl Fn() + 'static,
) -> impl IntoView {
    use crate::ui::menu::Menu;

    let github_bound = thread.is_github_bound();
    if github_bound && !thread.messages.iter().any(|m| m.is_private()) {
        return Empty::new().into_any();
    }
    let thread_id = thread.id.clone();
    let open = Rc::new(open);
    Container::new(
        sidebar_glyph(SidebarIcon::Ellipsis, theme::fg_subtle).style(|s| s.pointer_events_none()),
    )
    .dropdown(move || {
        let id = thread_id.clone();
        let label = if github_bound {
            "Delete Perch's Messages\u{2026}"
        } else {
            "Delete Thread\u{2026}"
        };
        // Delete asks first, under the byline, wherever the thread is
        // showing; the confirmation is the one thing that deletes.
        let open = open.clone();
        Menu::new().item(label, move |item| {
            let id = id.clone();
            let open = open.clone();
            item.icon(SidebarIcon::Trash).action(move || {
                open();
                state.confirm_thread.set(Some(id.clone()));
            })
        })
    })
    // The press opened the menu: the click that ends it is not one on
    // the header behind, which would collapse the card.
    .on_event_stop(el::Click, |_, _| {})
    .debug_name("thread-menu")
    .style(move |s| {
        clickable(s)
            .size(size, size)
            .items_center()
            .justify_center()
            .border_radius(size / 2.0)
            .flex_shrink(0.0_f32)
            .hover(|s| s.background(theme::badge_bg()))
    })
    .into_any()
}

/// A thread's messages, read from the state rather than from the thread
/// the caller was built with, so a run's steps and its answer show as they
/// arrive: the row that holds the thread keeps its key through a run, and
/// a kept row is not rebuilt. Set in from the thread's sides; in the code
/// the room at the right is less the scroll bar's, which draws there.
pub fn messages_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    face: ThreadFace,
) -> impl IntoView {
    let list_id = thread_id.clone();
    // Which draft the composer is editing, if any: that message's row
    // holds the composer instead of the message. On the opening as well,
    // so an edit opened again after Escape gets a fresh box.
    let editing = Memo::new(move |_| {
        if !composer_on(state, face) {
            return None;
        }
        state.composer.with(|c| {
            c.as_ref()
                .and_then(|c| c.editing.clone().map(|id| (id, c.opening)))
        })
    });
    type MessageKey = (
        String,
        &'static str,
        Option<perch_core::RemoteId>,
        u64,
        Option<(&'static str, Option<String>)>,
        Option<u64>,
        Lane,
        Place,
    );

    #[derive(Clone)]
    struct KeyedMessage {
        key: MessageKey,
        message: CommentMessage,
        editing: Option<u64>,
        lane: Lane,
        place: Place,
    }

    impl PartialEq for KeyedMessage {
        fn eq(&self, other: &Self) -> bool {
            self.key == other.key
        }
    }

    // Memoized by row key so streaming steps in this or any other thread do
    // not wake the `dyn_stack` on an empty diff.
    let rows = Memo::new(move |_| {
        let editing = editing.get();
        state.comment_threads.with(|t| {
            t.iter()
                .find(|t| t.id == list_id)
                .map(|t| {
                    let count = t.messages.len();
                    t.messages
                        .iter()
                        .zip(Lane::of(t))
                        .enumerate()
                        .map(|(i, (m, lane))| {
                            let opening = editing
                                .as_ref()
                                .filter(|(id, _)| *id == m.id)
                                .map(|(_, opening)| *opening);
                            let place = Place {
                                first: i == 0,
                                last: i + 1 == count,
                            };
                            let key = (
                                m.id.clone(),
                                m.origin.name(),
                                m.remote_id.clone(),
                                cards::body_hash(&m.body),
                                m.run.as_ref().map(|r| (r.status.name(), r.error.clone())),
                                opening,
                                lane,
                                place,
                            );
                            KeyedMessage {
                                key,
                                message: m.clone(),
                                editing: opening,
                                lane,
                                place,
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let card = CardId::Thread(thread_id.clone());
    let stack = dyn_stack(
        move || rows.get(),
        // The key follows what the row shows: an edit on GitHub changes
        // the body, a draft posted gains its id, a draft being edited is
        // the composer, a draft added to a thread that was wholly private
        // labels the rest of it Perch only, and a message answered is no
        // longer the last, under which the line down the avatars stops.
        // A run's status and error, but not its steps or words: the run
        // block reads those live, and a row built again for each would
        // throw the whole message away and draw it again.
        |row| row.key.clone(),
        move |KeyedMessage {
                  message: m,
                  editing,
                  lane,
                  place,
                  ..
              }| {
            let thread = state
                .comment_threads
                .with_untracked(|t| t.iter().find(|t| t.id == thread_id).cloned());
            let private = m.is_private();
            match (thread, editing) {
                // The room goes outside the box's border, not in place of
                // its own padding. The Follow up box is gone while a draft
                // is edited, so under the last one is the card's edge.
                (Some(_), Some(_)) => match state.composer.get_untracked() {
                    Some(c) => Container::new(
                        composer_view(app, state, backend.clone(), c, face)
                            .style(|s| s.width_full()),
                    )
                    .style(move |s| {
                        s.width_full()
                            .padding_horiz(face.inset())
                            .padding_top(face.comment_space())
                            .padding_bottom(if place.last {
                                face.inset()
                            } else {
                                face.comment_space()
                            })
                    })
                    .into_any(),
                    None => Empty::new().into_any(),
                },
                // Paint the full row, including any pending answer, even
                // when the thread header already carries the badge.
                (Some(thread), None) => Container::new(message_view(
                    app,
                    state,
                    backend.clone(),
                    thread,
                    m,
                    face,
                    lane,
                ))
                .debug_name(if private {
                    "private-band"
                } else {
                    "message-row"
                })
                .style(move |s| {
                    // In a wholly private thread the band starts at the first row.
                    let continued = private && !place.first && lane != Lane::PrivateStart;
                    s.width_full()
                        .apply_if(private, |s| s.background(theme::private_bg()))
                        .apply_if(continued, |s| {
                            s.margin_top(-ROW_OVERLAP).padding_top(ROW_OVERLAP)
                        })
                })
                .into_any(),
                (None, _) => Empty::new().into_any(),
            }
        },
    )
    .debug_name("thread-messages")
    .style(move |s| {
        s.flex_col()
            .width_full()
            .apply_if(face == ThreadFace::Card, |s| s.background(theme::canvas()))
    });
    if face == ThreadFace::Card {
        let stack_id = stack.id();
        Effect::new(move |first: Option<()>| {
            let focused = state.focus_card.with(|f| f.as_ref() == Some(&card));
            if first.is_none() || !focused {
                return;
            }
            let message = state.pending_focus_message.with_untracked(|m| {
                m.as_ref()
                    .filter(|m| m.card == card && !m.handled)
                    .map(|m| m.message.clone())
            });
            let Some(message) = message else {
                return;
            };
            let index =
                rows.with_untracked(|rows| rows.iter().position(|r| r.message.id == message));
            if let Some(row) = index.and_then(|i| stack_id.children().get(i).copied()) {
                state.pending_focus_message.update(|m| {
                    if let Some(m) = m.as_mut().filter(|m| m.card == card) {
                        m.handled = true;
                    }
                });
                row.scroll_to(None);
            }
        });
    }
    stack
}

/// What is said about a thread before its comments, each set in from its
/// sides: a finding's provenance and what can be done with it, and the
/// delete confirmation while one is asked for.
pub(crate) fn notices(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
    face: ThreadFace,
) -> impl IntoView {
    if cards::has_review_byline(thread) {
        return delete_confirmation(state, backend, thread, face).into_any();
    }
    let inset = face.inset();
    let finding_id = thread.id.clone();
    let finding = Memo::new(move |_| cards::finding_of(app, state, &finding_id).is_some());
    Stack::vertical((
        // A finding's band runs from one side of the box to the other,
        // so it sets its own room in from them.
        Container::new(cards::finding_controls(
            app,
            state,
            backend.clone(),
            thread.id.clone(),
            inset,
        ))
        .style(move |s| s.width_full().apply_if(!finding.get(), |s| s.hide())),
        delete_confirmation(state, backend, thread, face),
    ))
    .style(|s| s.flex_col().width_full())
    .into_any()
}

/// The foot of a thread: the Follow up box, or the composer when one is
/// open for the thread, and under it the foot with Resolve. On
/// Conversation the box sits in GitHub's grey reply bar beside the
/// reader's face; in the code it sits under the comments.
///
/// The composer is drawn in one place on the visible surface. A thread with
/// a card in the open file takes it inside that card; Conversation's card
/// always takes it when Conversation is visible.
pub fn follow_up(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    face: ThreadFace,
) -> impl IntoView {
    let composer_thread = thread_id.clone();
    let running_thread = thread_id.clone();
    let reply_thread = thread_id.clone();
    // Keyed on whether a run is going, and whether it is stopping, as well
    // as on the composer: while the agent works the box steers it, when
    // it is done the box follows up, and while it stops there is none,
    // which only the thread list says.
    let running = Memo::new(move |_| {
        state.comment_threads.with(|t| {
            t.iter()
                .find(|t| t.id == running_thread)
                .and_then(|t| t.running_run())
                .map(|run| run.status == RunStatus::Stopping)
        })
    });
    // Keyed on what the composer is about and which opening it is, not on
    // the composer: picking a destination writes the composer, and a
    // rebuild on that would throw the typed text away and drop the box's
    // focus.
    let composer = Memo::new(move |_| {
        let composer = state.composer.with(|c| {
            c.as_ref()
                .filter(|c| c.thread_id.as_deref() == Some(composer_thread.as_str()))
                .map(|c| (c.anchor.clone(), c.opening, c.editing.clone()))
        });
        // A draft being edited up among the messages keeps the bar hidden
        // on either face: Follow up… would only reopen the box that is
        // open.
        let drawn_here = composer_on(state, face);
        composer.filter(|(_, _, editing)| drawn_here || editing.is_some())
    });
    // The composer's box takes the foot; a draft edited up among the
    // messages leaves the box here, and Resolve under it.
    let composing = Memo::new(move |_| matches!(composer.get(), Some((_, _, None))));
    // Nothing in the box's place: an agent stopping with no composer
    // open, or a draft being edited up among the comments.
    let empty = Memo::new(move |_| match composer.get() {
        Some((_, _, Some(_))) => true,
        Some(_) => false,
        None => running.get() == Some(true),
    });
    let offered = resolve_offered(app, state, thread_id.clone());
    let foot_hidden = Memo::new(move |_| !offered.get() || composing.get());
    let reply_backend = backend.clone();
    let reply = dyn_container(
        move || (composer.get(), running.get()),
        move |(composer, _)| match composer {
            // A draft being edited has the composer in its own row, up
            // among the messages; nothing goes here.
            Some((_, _, Some(_))) => Empty::new().into_any(),
            // Under a thread the composer is a child of this container,
            // not a card placed by its edges, and takes the width here.
            Some(_) => match state.composer.get_untracked() {
                Some(c) => composer_view(app, state, reply_backend.clone(), c, face)
                    .style(|s| s.width_full())
                    .into_any(),
                None => Empty::new().into_any(),
            },
            None => {
                let thread = state
                    .comment_threads
                    .with_untracked(|t| t.iter().find(|t| t.id == reply_thread).cloned());
                match thread {
                    Some(thread) => reply_line(app, state, thread, face).into_any(),
                    None => Empty::new().into_any(),
                }
            }
        },
    )
    .style(|s| s.flex_grow(1.0_f32).min_width(0.0));
    let bar = match face {
        ThreadFace::Card => Stack::horizontal((
            viewer_avatar(app, theme::THREAD_AVATAR).style(move |s| {
                s.margin_right(theme::THREAD_AVATAR_GAP)
                    .flex_shrink(0.0_f32)
                    .apply_if(composing.get(), |s| s.hide())
            }),
            reply,
        ))
        .debug_name("reply-bar")
        .style(move |s| {
            s.items_center()
                .width_full()
                .padding_vert(theme::THREAD_CONTROL_SPACE)
                .padding_horiz(theme::THREAD_INSET)
                .border_top(1.0)
                .border_color(theme::border())
                .apply_if(empty.get(), |s| s.hide())
        })
        .into_any(),
        ThreadFace::Inline => Container::new(reply)
            .debug_name("reply-bar")
            .style(move |s| {
                s.width_full()
                    .padding_vert(theme::THREAD_CONTROL_SPACE)
                    .padding_horiz(theme::INLINE_THREAD_INSET)
                    .border_top(1.0)
                    .border_color(theme::border())
                    .apply_if(empty.get(), |s| s.hide())
            })
            .into_any(),
    };
    Stack::vertical((
        bar,
        resolve_foot(state, backend, thread_id, face, offered, foot_hidden),
    ))
    .style(|s| s.flex_col().width_full())
}

/// Whether a thread's foot offers Resolve: on one of GitHub's where
/// GitHub lets the reader, a published finding's too, on any other
/// always, and never on a finding's still in Perch, which has Dismiss and
/// Reopen instead. One GitHub lets the reader resolve that was kept without
/// the handle to resolve it by is offered too; the engine reads the item
/// again for the handle.
fn resolve_offered(app: AppState, state: ReviewState, thread_id: String) -> Memo<bool> {
    Memo::new(move |_| {
        let (resolvable, on_github) = state.comment_threads.with(|threads| {
            threads
                .iter()
                .find(|t| t.id == thread_id)
                .map_or((false, false), |t| (t.may_resolve(), t.on_github()))
        });
        resolvable
            && if on_github {
                state.supports(perch_forge::ForgeCapabilities::THREAD_RESOLUTION)
            } else {
                cards::finding_of(app, state, &thread_id).is_none()
            }
    })
}

/// The foot under a thread with Resolve in it, or Unresolve on one that
/// is resolved, as github.com words them: Resolve conversation on
/// Conversation and Resolve comment in the code. On one of GitHub's it
/// changes github.com at once, as the button there does; on any other it
/// changes only Perch. The thread shows the click before the answer, and
/// resolved, it folds, as one resolved on GitHub arrives. While the ask
/// is out the button is dimmed and takes no click. The foot is `hidden`
/// where Resolve is not `offered`, and while the composer has the
/// thread, whose own buttons are the ones to press.
fn resolve_foot(
    state: ReviewState,
    backend: Rc<Backend>,
    thread_id: String,
    face: ThreadFace,
    offered: Memo<bool>,
    hidden: Memo<bool>,
) -> impl IntoView {
    let resolved_id = thread_id.clone();
    let resolved = Memo::new(move |_| state.is_resolved(&resolved_id));
    let button = dyn_container(
        move || offered.get().then(|| resolved.get()),
        move |shown| {
            let Some(resolved) = shown else {
                return Empty::new().into_any();
            };
            let (label, name) = match (face, resolved) {
                (ThreadFace::Card, false) => ("Resolve conversation", "thread-resolve"),
                (ThreadFace::Card, true) => ("Unresolve conversation", "thread-unresolve"),
                (ThreadFace::Inline, false) => ("Resolve comment", "thread-resolve"),
                (ThreadFace::Inline, true) => ("Unresolve comment", "thread-unresolve"),
            };
            let backend = backend.clone();
            let id = thread_id.clone();
            let busy_id = thread_id.clone();
            foot_button(label, face, move || {
                if !offered.get_untracked() {
                    return;
                }
                let Some(item_id) = state
                    .item
                    .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
                else {
                    return;
                };
                if state.begin_resolve(&id, !resolved) {
                    backend.resolve_thread(&item_id, &id, !resolved);
                }
            })
            .debug_name(name)
            .style(move |s| {
                s.apply_if(state.is_resolving(&busy_id), |s| {
                    s.color(theme::fg_subtle()).cursor(CursorStyle::Default)
                })
            })
            .into_any()
        },
    );
    Container::new(button)
        .debug_name("thread-foot")
        .style(move |s| {
            s.width_full()
                .padding_vert(match face {
                    ThreadFace::Card => theme::THREAD_CONTROL_SPACE,
                    ThreadFace::Inline => 8.0,
                })
                .padding_horiz(face.inset())
                .border_top(1.0)
                .border_color(theme::border())
                .apply_if(hidden.get(), |s| s.hide())
        })
}

/// A button in a thread's foot, as GitHub draws a secondary one: the
/// word on grey, in a rule, with a box's corners. Smaller in the code.
fn foot_button(label: &'static str, face: ThreadFace, action: impl Fn() + 'static) -> Label {
    Label::derived(move || label.to_string())
        .on_event_stop(el::Click, move |_, _| action())
        .style(move |s| {
            let (height, size) = match face {
                ThreadFace::Card => (theme::THREAD_CONTROL, theme::TEXT_BODY),
                ThreadFace::Inline => (theme::THREAD_CONTROL - 4.0, theme::TEXT_META),
            };
            clickable(s)
                .height(height)
                .padding_horiz(12.0)
                .items_center()
                .font_size(size)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .background(theme::canvas_subtle())
                .border(1.0)
                .border_color(theme::border())
                .border_radius(theme::RADIUS)
                .hover(|s| s.background(theme::canvas_hover()))
        })
}

/// One message, laid out as github.com lays out a comment: a face, a
/// byline with the name, when it was said and its labels, and what was
/// said under it. A comment on GitHub, the reader's or anyone's, has
/// Reply, the reaction picker and a `⋯` menu at the end of its byline
/// under the pointer, and the reactions on it under its text. A draft has the
/// Draft mark, and edit and delete. The reader's question to an agent
/// and the agent's answer are Perch's alone; in a thread that has
/// something on GitHub each is labelled Perch only, so the reader never
/// wonders what a colleague can see.
pub fn message_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: CommentThread,
    message: CommentMessage,
    face: ThreadFace,
    lane: Lane,
) -> floem::AnyView {
    let place = Place::of(&thread, &message.id);
    if let (ThreadOrigin::Remote, Author::RemoteUser(login)) = (message.origin, &message.author) {
        let login = login.clone();
        return github_message_view(app, state, backend, &thread, &message, login, face, place);
    }
    if message.is_draft() {
        return draft_message_view(app, state, backend, &thread, &message, face, place);
    }
    if message.from_github() {
        return posted_message_view(app, state, backend, &thread, &message, face, place);
    }
    local_message_view(
        app,
        state,
        backend,
        thread,
        message,
        face,
        place,
        lane != Lane::Flush,
    )
}

/// The height of a comment's byline: the buttons at its end, which the
/// avatar beside it is centred on.
const BYLINE_ROW: f64 = 24.0;

/// The room between a comment's byline and its text.
const COMMENT_BODY_GAP: f64 = 6.0;

/// Overlap adjacent fills and avatar lines to avoid hairlines at fractional
/// row boundaries.
const ROW_OVERLAP: f64 = 1.0;

/// A message laid out as github.com lays out a comment: the avatar at the
/// left of its byline, and its text under the byline, indented past the
/// avatar, with a line down the avatars from each message to the next.
/// The first is laid out as the rest are, in the code too: set flush, as
/// Files changed sets the comment a thread opens with, it sat apart from
/// the replies and from a private band under it.
pub(crate) fn comment_frame(
    face: ThreadFace,
    place: Place,
    avatar: floem::AnyView,
    byline: floem::AnyView,
    body: floem::AnyView,
) -> floem::AnyView {
    let space = face.comment_space();
    let top = if place.first { face.inset() } else { space };
    // A reply's connector must cover the overlap painted by its background.
    let overlap = if place.first { 0.0 } else { ROW_OVERLAP };
    let rail = Stack::vertical((
        connector(!place.first).style(move |s| {
            s.height(top + overlap)
                .margin_top(-overlap)
                .flex_shrink(0.0_f32)
        }),
        Container::new(avatar).style(|s| {
            s.height(BYLINE_ROW)
                .items_center()
                .justify_center()
                .flex_shrink(0.0_f32)
        }),
        connector(!place.last).style(|s| s.flex_grow(1.0_f32)),
    ))
    .debug_name("comment-rail")
    .style(move |s| {
        s.flex_col()
            .items_center()
            .width(face.avatar())
            .flex_shrink(0.0_f32)
    });
    let content = Stack::vertical((byline, body)).style(move |s| {
        s.flex_col()
            .gap(COMMENT_BODY_GAP)
            .flex_grow(1.0_f32)
            .flex_basis(0.0)
            .min_width(0.0)
            .padding_top(top)
            .padding_bottom(space)
    });
    // Inset the contents so the row background reaches both edges.
    Stack::horizontal((rail, content))
        .debug_name("comment-frame")
        .style(move |s| {
            s.width_full()
                .padding_horiz(face.inset())
                .gap(theme::THREAD_AVATAR_GAP)
        })
        .into_any()
}

/// A stretch of the line down the avatars, where it is `shown`, or the
/// room it would take.
fn connector(shown: bool) -> impl IntoView {
    Empty::new().style(move |s| {
        s.width(theme::THREAD_CONNECTOR)
            .apply_if(shown, |s| s.background(theme::border()))
    })
}

/// The status shares the byline with the model. Measure the byline
/// itself so the controls also adapt to a narrow split in Code.
fn run_byline(
    app: AppState,
    backend: Rc<Backend>,
    name: floem::AnyView,
    after: Vec<floem::AnyView>,
    actions: floem::AnyView,
    active: Option<(RunLayout, LiveRun)>,
) -> floem::AnyView {
    let Some((layout, live)) = active else {
        return byline_row(name, after, actions);
    };
    let status = run_header(app, backend, live, layout);
    let name = name.style(|s| s.min_width(0.0).text_ellipsis().flex_shrink(1.0_f32));
    let identity = Stack::horizontal_from_iter(std::iter::once(name).chain(after)).style(|s| {
        s.items_center()
            .min_width(0.0)
            .max_width_full()
            .min_height(BYLINE_ROW)
            .flex_grow(1.0_f32)
    });
    let trailing = Stack::horizontal((status, actions)).style(move |s| {
        s.items_center()
            .min_width(0.0)
            .max_width_pct(if layout.compact() { 100.0 } else { 58.0 })
            .flex_shrink(0.0_f32)
    });
    // In a narrow split the private badge and the permissions picker
    // can take up most of the line. Keep the controls together below it.
    let row = Stack::horizontal((identity, trailing))
        .debug_name("comment-byline")
        .style(move |s| {
            s.items_center()
                .width_full()
                .min_width(0.0)
                .row_col_gap(4.0, 2.0)
                .apply_if(layout.compact(), |s| {
                    s.flex_wrap(floem::style::FlexWrap::Wrap)
                })
        });
    measure_byline(row, layout.width)
}

/// Use the space beside the avatar, which can be much narrower than the
/// window when reading a split diff.
pub(super) fn measure_byline(row: Stack, width: RwSignal<f64>) -> floem::AnyView {
    row.on_event_cont(
        floem::context::LayoutChanged::listener(),
        move |_, change: &floem::context::LayoutChanged| {
            let new_width = change.new_box.width();
            if width.get_untracked() != new_width {
                width.set(new_width);
            }
        },
    )
    .into_any()
}

/// A comment's byline: the `name`, then what comes `after` it, when it
/// was said and its labels, and at the end what can be done with it.
pub(crate) fn byline_row(
    name: impl IntoView + 'static,
    after: Vec<floem::AnyView>,
    trailing: floem::AnyView,
) -> floem::AnyView {
    let mut children = vec![name.into_any()];
    children.extend(after);
    children.push(Empty::new().style(|s| s.flex_grow(1.0_f32)).into_any());
    children.push(trailing);
    Stack::horizontal_from_iter(children)
        .debug_name("comment-byline")
        .style(|s| {
            s.items_center()
                .width_full()
                .min_width(0.0)
                .height(BYLINE_ROW)
        })
        .into_any()
}

/// A name as a comment's byline sets it: GitHub's semibold, a step down
/// in the code.
pub(crate) fn name_style(s: floem::style::Style, face: ThreadFace) -> floem::style::Style {
    let size = match face {
        ThreadFace::Card => theme::TEXT_BODY,
        ThreadFace::Inline => theme::TEXT_META,
    };
    s.font_size(size)
        .font_weight(theme::weight_strong())
        .color(theme::fg())
        .flex_shrink(0.0_f32)
}

/// When a message was said, "3 hours ago", kept current by the clock.
fn when_label(
    app: AppState,
    at: jiff::Timestamp,
    face: ThreadFace,
    name: &'static str,
    width: Option<RwSignal<f64>>,
) -> impl IntoView {
    // `now` ticks forward on refresh; a memo only tells the label when the
    // words change.
    let ago = Memo::new(move |_| {
        let now = app.now.get();
        if width.is_some_and(|w| w.get() < 480.0) {
            crate::timefmt::short(at, now)
        } else {
            crate::timefmt::relative(at, now)
        }
    });
    Label::derived(move || ago.get())
        .debug_name(name)
        .style(move |s| {
            let size = match face {
                ThreadFace::Card => theme::TEXT_META,
                ThreadFace::Inline => theme::TEXT_BADGE,
            };
            s.font_size(size)
                .color(theme::fg_muted())
                .margin_left(6.0)
                .text_ellipsis()
                .min_width(0.0)
        })
}

/// A label in a comment's byline, as GitHub sets Author and its kin: the
/// word in a pill with a rule round it.
fn byline_label(text: &'static str, name: &'static str) -> Container {
    badge(
        move || text.to_string(),
        theme::fg_muted,
        || floem::peniko::Color::TRANSPARENT,
        Some(theme::border),
    )
    .debug_name(name)
    .style(|s| s.margin_left(6.0))
}

/// Author, beside a comment by whoever opened the pull request or the
/// issue, as GitHub marks them. `login` is read as it is drawn.
fn author_label(state: ReviewState, login: impl Fn() -> Option<String> + 'static) -> impl IntoView {
    let is_author = Memo::new(move |_| {
        // Comment bylines carry display names only.
        if state
            .forge_kind()
            .is_some_and(|kind| !kind.has_unique_logins())
        {
            return false;
        }
        let Some(login) = login() else {
            return false;
        };
        let pull = state
            .pull_request
            .with(|p| p.as_ref().map(|p| p.author_login == login));
        pull.or_else(|| {
            state
                .issue
                .with(|i| i.as_ref().map(|i| i.author_login == login))
        })
        .unwrap_or(false)
    });
    dyn_container(
        move || is_author.get(),
        |show| {
            if show {
                byline_label("Author", "author-label").into_any()
            } else {
                Empty::new().into_any()
            }
        },
    )
    .style(move |s| {
        s.flex_shrink(0.0_f32)
            .apply_if(!is_author.get(), |s| s.hide())
    })
}

/// Perch only, in the byline of a message nobody on GitHub can see, in a
/// thread where they can see the rest.
pub(crate) fn perch_only_label() -> impl IntoView {
    cards::tip(
        private_badge(|| "Perch only".to_string())
            .debug_name("perch-only")
            .style(|s| s.margin_left(6.0)),
        "Only you can see this in Perch.".to_string(),
    )
}

/// After Review #N, in the byline of a message said after the past review
/// the item shows had ended. A mark rather than words in the text, so an
/// edit never carries it into the message.
fn after_review_label(state: ReviewState, at: jiff::Timestamp) -> impl IntoView {
    let number = Memo::new(move |_| {
        state.historical_review.with(|review| {
            let group = &review.as_ref()?.group;
            (at > group.ended_at?).then_some(group.number)
        })
    });
    dyn_container(
        move || number.get(),
        |num| match num {
            Some(n) => cards::tip(
                badge(
                    move || format!("After Review #{n}"),
                    theme::fg_muted,
                    || floem::peniko::Color::TRANSPARENT,
                    Some(theme::border),
                )
                .debug_name("after-review")
                .style(|s| s.margin_left(6.0)),
                "Said after this review ended; the code shown is what the review read.".to_string(),
            )
            .into_any(),
            None => Empty::new().into_any(),
        },
    )
    .style(move |s| {
        s.flex_shrink(0.0_f32)
            .apply_if(number.get().is_none(), |s| s.hide())
    })
}

/// The reader's question to an agent, or an agent's answer, under the
/// reader's face and name or the agent's mark and its model, `show_badge`
/// marking it Perch only. A finished run sits on the answer, and reads in
/// the order it went: what the agent did, then what it said, then what
/// it cost. While it runs, or when it failed, the run sits under the
/// question, in a comment of the agent's own. An answer that is done, or a finding, which has no run
/// of its own, has Post to GitHub and Copy at the end of its byline.
#[allow(clippy::too_many_arguments)]
fn local_message_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: CommentThread,
    message: CommentMessage,
    face: ThreadFace,
    place: Place,
    show_badge: bool,
) -> floem::AnyView {
    let hovered = RwSignal::new(false);
    let is_agent = matches!(message.author, Author::Agent { .. });
    let body: Arc<str> = Arc::from(message.body.as_str());
    let finished = message
        .run
        .as_ref()
        .is_some_and(|r| r.status == RunStatus::Completed);
    let settled = is_agent && !body.trim().is_empty() && (finished || message.run.is_none());
    let text = message_body(state, &thread, &message, None);
    let agent_run = message
        .run
        .as_deref()
        .filter(|_| is_agent)
        .map(|run| live_run(state, run.clone()));
    let layout = agent_run
        .as_ref()
        .and_then(|r| r.with_untracked(|run| run.status.is_active().then(RunLayout::new)));
    let actions = if settled {
        // Only what a reviewer said is the reader's to edit; an answer
        // stays as its run left it.
        let editable = message.run.is_none().then(|| message.id.clone());
        agent_actions(
            app,
            state,
            &thread,
            body.clone(),
            editable,
            text.id(),
            hovered,
        )
    } else {
        match &agent_run {
            Some(run) => unsettled_actions(state, run.clone(), body.clone(), hovered),
            None => Empty::new().into_any(),
        }
    };
    // A run on the reader's question is the answer on its way: it takes a
    // comment of its own under the question, as the answer will.
    let (content, pending) = match (message.run.as_deref(), &agent_run) {
        (Some(run), Some(_)) if finished => {
            // An answer can be read directly in Code or Conversation. A
            // mounted thread may still be clipped out of the viewport.
            let target = crate::state::AgentTarget::Run(run.id.clone());
            let answer = text.id();
            let text = text.on_event_cont(el::UpdatePhasePaintPresent, move |_, _| {
                if app
                    .unread_agent_results
                    .with_untracked(|unread| unread.contains(&target))
                    && answer.get_visual_rect().height() >= f64::from(theme::TEXT_BODY)
                {
                    app.read_agent_result(&target);
                }
            });
            (
                Stack::vertical((
                    crate::review::run_view::run_fold(state, run, steps_without_answer(run, &body)),
                    text,
                    run_footer(backend.clone(), run),
                ))
                .style(|s| s.flex_col().width_full().gap(8.0))
                .into_any(),
                None,
            )
        }
        (Some(run), Some(live)) => {
            let block = run_block(state, backend.clone(), run, live.clone(), layout);
            let content = if body.trim().is_empty() {
                block.into_any()
            } else {
                Stack::vertical((text, block))
                    .style(|s| s.flex_col().width_full().gap(8.0))
                    .into_any()
            };
            (content, None)
        }
        (pending, _) => (text, pending.cloned()),
    };
    let author = message.author.clone();
    let review_width =
        (place.first && cards::has_review_byline(&thread)).then(|| RwSignal::new(0.0));
    let width = review_width.or(layout.map(|l| l.width));
    let mut after =
        vec![when_label(app, message.created_at, face, "comment-when", width).into_any()];
    if show_badge {
        after.push(perch_only_label().into_any());
    }
    after.push(after_review_label(state, message.created_at).into_any());
    let avatar = author_avatar(app, state, &author, message.run.as_deref(), face.avatar());
    let name_run = agent_run.clone();
    let name = name_label(
        move || match &name_run {
            Some(run) => run.with(run_model_name),
            None => author_name(app, &author, None),
        },
        move |s| name_style(s, face).apply_if(is_agent, |s| s.color(theme::review_accent())),
    )
    .into_any();
    let active = layout.zip(agent_run.clone());
    let (avatar, name) = match agent_run {
        Some(run) => (
            with_agent_card(avatar, run.clone()).into_any(),
            with_agent_card(name, run).into_any(),
        ),
        None => (avatar, name),
    };
    let (avatar, byline) = if let Some(width) = review_width {
        cards::review_byline(app, state, &thread, (avatar, name), after, actions, width)
    } else {
        (
            avatar,
            run_byline(app, backend.clone(), name, after, actions, active),
        )
    };
    let Some(run) = pending else {
        let frame = comment_frame(face, place, avatar, byline, content);
        return cards::track_hover(frame, hovered).into_any();
    };
    let question = Place {
        first: place.first,
        last: false,
    };
    let answer = Place {
        first: false,
        last: place.last,
    };
    Stack::vertical((
        comment_frame(face, question, avatar, byline, content),
        pending_answer_view(app, state, backend, run, face, answer, show_badge),
    ))
    .style(|s| s.flex_col().width_full())
    .into_any()
}

/// The agent's comment while its answer is on the way, or when it never
/// came: its mark and model over the run, as the answer will have them.
fn pending_answer_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    run: RunRecord,
    face: ThreadFace,
    place: Place,
    show_badge: bool,
) -> floem::AnyView {
    let hovered = RwSignal::new(false);
    let at = run.started_at.unwrap_or(run.queued_at);
    // The model the CLI reports can land after the run starts.
    let live = live_run(state, run.clone());
    let layout = run.status.is_active().then(RunLayout::new);
    let model_live = live.clone();
    let model = move || model_live.with(run_model_name);
    let mut after =
        vec![when_label(app, at, face, "comment-when", layout.map(|l| l.width)).into_any()];
    if show_badge {
        after.push(perch_only_label().into_any());
    }
    let byline = run_byline(
        app,
        backend.clone(),
        with_agent_card(
            name_label(model, move |s| {
                name_style(s, face).color(theme::review_accent())
            }),
            live.clone(),
        )
        .into_any(),
        after,
        unsettled_actions(state, live.clone(), Arc::from(""), hovered),
        layout.map(|layout| (layout, live.clone())),
    );
    let frame = comment_frame(
        face,
        place,
        with_agent_card(agent_avatar(run_backend(&run), face.avatar()), live.clone()).into_any(),
        byline,
        run_block(state, backend, &run, live, layout).into_any(),
    );
    cards::track_hover(frame, hovered).into_any()
}

/// The `⋯` at the end of an agent's byline while its run goes, or after
/// it failed or was stopped: Copy alone, of the markdown it has said so
/// far, there once it has said anything. `body` is the message's own
/// text where it has any; the run's words otherwise.
fn unsettled_actions(
    state: ReviewState,
    live: LiveRun,
    body: Arc<str>,
    hovered: RwSignal<bool>,
) -> floem::AnyView {
    let said = Memo::new(move |_| {
        if !body.trim().is_empty() {
            return Some(body.to_string());
        }
        // Finished, its words are the answer's, which has its own Copy.
        live.with(|run| {
            run.final_result
                .clone()
                .filter(|text| run.status != RunStatus::Completed && !text.trim().is_empty())
        })
    });
    // Absent, not empty, until there is something to copy.
    let any = Memo::new(move |_| said.with(Option::is_some));
    let button = dyn_container(
        move || any.get(),
        move |any| {
            if !any {
                return Empty::new().into_any();
            }
            let more = cards::More {
                copy: Some(cards::copy_action(move || said.get())),
                ..cards::More::default()
            };
            cards::more_button(state, hovered, more)
                .style(|s| s.margin_right(-4.0))
                .into_any()
        },
    );
    Container::new(button)
        .debug_name("agent-actions")
        .style(|s| s.items_center().flex_shrink(0.0_f32))
        .into_any()
}

/// The `⋯` at the end of an agent's byline, under the pointer only, as a
/// comment's is, and its menu: Quote reply, Post to GitHub while the
/// thread has somewhere on GitHub to go, Copy, and Edit. Quote reply opens
/// the Follow up box with what is selected in `scope`, the answer's text, or else all of it,
/// quoted, bound for the agent. Post opens the composer under the
/// thread's last message, bound for GitHub, with the answer as the text.
/// The reader can edit it and send it as their own reply, review draft
/// or issue comment.
/// Nothing remembers where it came from. A reviewer's message, `editable`,
/// also has Edit, which opens the composer in its place, for the reader
/// to trim a finding before posting it.
fn agent_actions(
    app: AppState,
    state: ReviewState,
    thread: &CommentThread,
    body: Arc<str>,
    editable: Option<String>,
    scope: floem::ViewId,
    hovered: RwSignal<bool>,
) -> floem::AnyView {
    let thread_id: Arc<str> = Arc::from(thread.id.as_str());
    let anchor: Option<Arc<perch_core::Anchor>> = thread.anchor.clone().map(Arc::new);
    let edit = editable.map(|id| {
        let (thread_id, anchor, body) = (thread_id.clone(), anchor.clone(), body.clone());
        let edit: Rc<dyn Fn()> = Rc::new(move || {
            state.open_composer_with(
                Some(thread_id.to_string()),
                anchor.as_deref().cloned(),
                body.to_string(),
                Destination::GitHub,
                Some(id.clone()),
            );
        });
        cards::edit_action(|| true, edit)
    });
    let quote = {
        let (thread_id, anchor, whole) = (thread_id.clone(), anchor.clone(), body.clone());
        Rc::new(move |selected: Option<String>| {
            let text = selected.as_deref().unwrap_or(&whole);
            quote_to_agent(app, state, &thread_id, anchor.as_deref().cloned(), text);
        }) as Rc<dyn Fn(Option<String>)>
    };
    let post: Rc<dyn Fn()> = {
        let draft = body.clone();
        Rc::new(move || {
            state.open_composer_with(
                Some(thread_id.to_string()),
                anchor.as_deref().cloned(),
                draft.to_string(),
                Destination::GitHub,
                None,
            );
        })
    };
    let copy = cards::copy_action(move || Some(body.to_string()));
    // Absent, not greyed, where the message has nowhere to go: a branch,
    // an issue thread with lines, or a closed pull request under a thread
    // whose draft would need a review. The pull request lands after the
    // threads, so this follows it rather than the message's own rebuild.
    let more = cards::More {
        quote: Some(cards::Quote::new(scope, || true, quote)),
        post: Some(cards::edit_action(state.github_offered_on(thread), post)),
        copy: Some(copy),
        edit,
        ..cards::More::default()
    };
    Container::new(cards::more_button(state, hovered, more).style(|s| s.margin_right(-4.0)))
        .debug_name("agent-actions")
        .style(|s| s.items_center().flex_shrink(0.0_f32))
        .into_any()
}

/// Open the Follow up box under `thread_id` with `text` quoted, under
/// whatever the reader had typed there, bound for an agent: the one the
/// box was already bound for, or the last one asked. Never for GitHub;
/// that is what Post to GitHub is for.
fn quote_to_agent(
    app: AppState,
    state: ReviewState,
    thread_id: &str,
    anchor: Option<perch_core::Anchor>,
    text: &str,
) {
    let quote = crate::ask::quote_reply(text);
    let open = state.composer.with_untracked(|c| {
        c.as_ref()
            .filter(|c| c.thread_id.as_deref() == Some(thread_id) && c.editing.is_none())
            .map(|c| c.destination.clone())
    });
    let typed = open
        .is_some()
        .then(|| state.composer_draft.get_untracked())
        .filter(|d| !d.trim().is_empty());
    let draft = match typed {
        Some(typed) => format!("{}\n\n{quote}", typed.trim_end()),
        None => quote,
    };
    let destination = open.filter(|d| !d.is_github()).unwrap_or_else(|| {
        Destination::agent(
            state
                .agent_last
                .get_untracked()
                .unwrap_or_else(|| defaults(app)),
        )
    });
    state.open_composer_with(
        Some(thread_id.to_string()),
        anchor,
        draft,
        destination,
        None,
    );
}

/// Quote reply on a comment in a thread that is on GitHub, the reader's
/// or anyone's. Opens the composer under the thread, bound for GitHub,
/// whatever the thread's last message was, while it has somewhere on
/// GitHub to go, with what is selected in `scope`, the comment's text,
/// quoted — or the whole comment when nothing is selected — under
/// whatever the reader had typed there for GitHub.
fn quote_reply_action(
    state: ReviewState,
    thread: &CommentThread,
    body: Arc<str>,
    scope: floem::ViewId,
) -> cards::Quote {
    // To GitHub, whatever the thread's last message was: an answer to
    // the comment, under the agent's take on it if there is one. Absent
    // where it has nowhere to go, as Post to GitHub is.
    let (thread_id, anchor) = (thread.id.clone(), thread.anchor.clone());
    let reply_to: Rc<dyn Fn(Option<String>)> = Rc::new(move |selected| {
        let quote = crate::ask::quote_reply(selected.as_deref().unwrap_or(&body));
        // What the reader had typed for GitHub in this box stays,
        // the quote under it.
        let typed = state
            .composer
            .with_untracked(|c| {
                c.as_ref().is_some_and(|c| {
                    c.thread_id.as_deref() == Some(thread_id.as_str())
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
        state.open_composer_with(
            Some(thread_id.clone()),
            anchor.clone(),
            draft,
            Destination::GitHub,
            None,
        );
    });
    cards::Quote::new(scope, state.github_offered_on(thread), reply_to)
}

/// A comment from GitHub in a thread, under its author's face and
/// byline, with the reactions on it under its text, and the reaction
/// picker and a `⋯` menu on hover: Quote reply, its link, and Edit and
/// Delete where GitHub lets the reader.
#[allow(clippy::too_many_arguments)]
fn github_message_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
    message: &CommentMessage,
    login: String,
    face: ThreadFace,
    place: Place,
) -> floem::AnyView {
    let hovered = RwSignal::new(false);
    let body: Arc<str> = Arc::from(message.body.as_str());
    let text = message_body(state, thread, message, Some((app, backend.clone())));
    let quote = quote_reply_action(state, thread, body.clone(), text.id());
    let target = message
        .remote_id
        .as_ref()
        .map(|id| id.as_str().to_owned())
        .unwrap_or_default();
    let may = target.clone();
    let delete = cards::delete_action(state, target.clone(), move || {
        state
            .thread_comment_rights(&may)
            .is_some_and(|(_, delete)| delete)
    });
    let may = target.clone();
    let edit = cards::edit_action(
        move || {
            state
                .thread_comment_rights(&may)
                .is_some_and(|(edit, _)| edit)
        },
        edit_in_row(state, thread, message, body),
    );
    let confirm = cards::delete_comment_confirmation(app, state, backend.clone(), target.clone());
    let react = cards::reactable(&target);
    let more = cards::More {
        quote: Some(quote),
        url: message.html_url.clone().unwrap_or_default(),
        edit: Some(edit),
        delete: Some(delete),
        ..cards::More::default()
    };
    let reactions = cards::reactions_under(app, state, backend.clone(), &react);
    let name = login.clone();
    let author = login.clone();
    let byline = byline_row(
        name_label(
            move || Name::Login(name.clone()),
            move |s| name_style(s, face),
        ),
        vec![
            when_label(app, message.created_at, face, "comment-when", None).into_any(),
            author_label(state, move || Some(author.clone())).into_any(),
            after_review_label(state, message.created_at).into_any(),
        ],
        cards::actions(state, backend.clone(), hovered, react, more),
    );
    let avatar = crate::ui::widgets::avatar(
        app,
        cards::avatar_url_of(state, login.clone()),
        face.avatar(),
        login,
    )
    .into_any();
    let body = Stack::vertical((text, reactions, confirm))
        .style(|s| s.flex_col().width_full())
        .into_any();
    cards::track_hover(comment_frame(face, place, avatar, byline, body), hovered).into_any()
}

/// The reader's message on its way to GitHub, under their face and name
/// with the Draft mark after it and no time, since it has not gone
/// anywhere yet; a `⋯` on hover with Edit and Delete, and the text. Edit
/// opens the composer in this row with the text; Delete asks nothing, a
/// draft being Perch's alone.
fn draft_message_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
    message: &CommentMessage,
    face: ThreadFace,
    place: Place,
) -> floem::AnyView {
    let hovered = RwSignal::new(false);
    let body: Arc<str> = Arc::from(message.body.as_str());
    let edit = edit_in_row(state, thread, message, body.clone());
    let delete_id = message.id.clone();
    let delete: Rc<dyn Fn()> = Rc::new(move || {
        let Some(item_id) = state
            .item
            .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
        else {
            return;
        };
        backend.delete_draft(&item_id, &delete_id);
    });
    let more = cards::More {
        edit: Some(cards::edit_action(|| true, edit)),
        delete: Some(cards::delete_now(delete)),
        ..cards::More::default()
    };
    let actions = cards::more_button(state, hovered, more)
        .style(|s| s.margin_right(-4.0).flex_shrink(0.0_f32))
        .into_any();
    let byline = byline_row(
        name_label(
            move || author_name(app, &Author::User, None),
            move |s| name_style(s, face),
        ),
        vec![
            draft_pill().into_any(),
            author_label(state, move || viewer_login(app)).into_any(),
            after_review_label(state, message.created_at).into_any(),
        ],
        actions,
    );
    let body = message_body(state, thread, message, None);
    let avatar = viewer_avatar(app, face.avatar()).into_any();
    let frame = comment_frame(face, place, avatar, byline, body).debug_name("draft-message");
    cards::track_hover(frame, hovered).into_any()
}

/// A comment of the reader's that is on GitHub, under their face and
/// name with the comment's time, Quote reply, the reaction picker and the
/// `⋯` menu on hover, as anyone's comment has, and the reactions on it
/// under its text. The menu's Edit opens the composer in its row, and its
/// Delete asks first. No Draft mark.
fn posted_message_view(
    app: AppState,
    state: ReviewState,
    backend: Rc<Backend>,
    thread: &CommentThread,
    message: &CommentMessage,
    face: ThreadFace,
    place: Place,
) -> floem::AnyView {
    let hovered = RwSignal::new(false);
    let body: Arc<str> = Arc::from(message.body.as_str());
    let text = message_body(state, thread, message, Some((app, backend.clone())));
    let quote = quote_reply_action(state, thread, body.clone(), text.id());
    // A fresh write belongs to the reader; use the forge's permissions once its row arrives.
    let target = message
        .remote_id
        .as_ref()
        .map(|id| id.as_str().to_owned())
        .unwrap_or_default();
    let may = target.clone();
    let delete = cards::delete_action(state, target.clone(), move || {
        !may.is_empty()
            && state
                .thread_comment_rights(&may)
                .is_none_or(|(_, delete)| delete)
    });
    let may = target.clone();
    let edit = cards::edit_action(
        move || {
            !may.is_empty()
                && state
                    .thread_comment_rights(&may)
                    .is_none_or(|(edit, _)| edit)
        },
        edit_in_row(state, thread, message, body),
    );
    let confirm = cards::delete_comment_confirmation(app, state, backend.clone(), target.clone());
    let react = cards::reactable(&target);
    let more = cards::More {
        quote: Some(quote),
        url: message.html_url.clone().unwrap_or_default(),
        edit: Some(edit),
        delete: Some(delete),
        ..cards::More::default()
    };
    let reactions = cards::reactions_under(app, state, backend.clone(), &react);
    let byline = byline_row(
        name_label(
            move || author_name(app, &Author::User, None),
            move |s| name_style(s, face),
        ),
        vec![
            when_label(app, message.created_at, face, "posted-when", None).into_any(),
            author_label(state, move || viewer_login(app)).into_any(),
            after_review_label(state, message.created_at).into_any(),
        ],
        cards::actions(state, backend.clone(), hovered, react, more),
    );
    let body = Stack::vertical((text, reactions, confirm))
        .style(|s| s.flex_col().width_full())
        .into_any();
    let avatar = viewer_avatar(app, face.avatar()).into_any();
    cards::track_hover(comment_frame(face, place, avatar, byline, body), hovered).into_any()
}

/// Open the composer in `message`'s row with its text, to edit it: a
/// draft, a reviewer's words, or a comment on GitHub.
fn edit_in_row(
    state: ReviewState,
    thread: &CommentThread,
    message: &CommentMessage,
    body: Arc<str>,
) -> Rc<dyn Fn()> {
    let (thread_id, anchor) = (thread.id.clone(), thread.anchor.clone());
    let id = message.id.clone();
    Rc::new(move || {
        state.open_composer_with(
            Some(thread_id.clone()),
            anchor.clone(),
            body.to_string(),
            Destination::GitHub,
            Some(id.clone()),
        );
    })
}

/// A message's text, a suggestion in it drawn as the change it makes to
/// the thread's lines, which follow the file as it loads. A message on
/// GitHub, given `applying` with its backend, has Apply suggestion under
/// each suggestion.
fn message_body(
    state: ReviewState,
    thread: &CommentThread,
    message: &CommentMessage,
    applying: Option<(AppState, Rc<Backend>)>,
) -> floem::AnyView {
    let body = &message.body;
    let kind = if message.is_private() && matches!(message.author, Author::Agent { .. }) {
        BodyKind::Agent
    } else {
        BodyKind::Comment
    };
    let Some(anchor) = thread
        .anchor
        .as_ref()
        .filter(|_| crate::review::suggestion::has_suggestion(body, state.forge_kind()))
    else {
        return markdown::render_linked_as(body, state, kind);
    };
    let anchor = anchor.clone();
    let foot = applying.and_then(|(app, backend)| {
        crate::review::apply_suggestion::foot(app, state, backend, thread)
    });
    let outdated = thread.outdated;
    let hunk: Option<String> = thread
        .messages
        .first()
        .filter(|m| m.from_github())
        .and_then(|m| m.diff_hunk.clone());
    let original = Rc::new(move |range| {
        crate::review::suggestion::original(state, &anchor, range, outdated, hunk.as_deref())
    });
    markdown::render_suggesting(body, state, kind, original, foot).into_any()
}

/// The Draft mark after a draft's author, in GitHub's colour: this is
/// going there, and is not there yet.
pub fn draft_pill() -> impl IntoView {
    cards::tip(
        badge(
            || "Draft".to_string(),
            theme::github,
            theme::github_bg,
            None,
        )
        .debug_name("draft-pill")
        .style(|s| s.margin_left(8.0)),
        "Saved locally until you submit the review.".to_string(),
    )
}

/// The content below the byline. Only the steps fold while a run is
/// active. An approval or a retry must always remain reachable.
fn run_block(
    state: ReviewState,
    backend: Rc<Backend>,
    run: &RunRecord,
    live: LiveRun,
    layout: Option<RunLayout>,
) -> impl IntoView {
    use crate::review::run_view::{run_fold, timeline};

    // A run from before notes has only the text.
    let partial_live = live.clone();
    let partial = Memo::new(move |_| {
        partial_live.with(|run| {
            run.final_result.clone().filter(|text| {
                run.status != RunStatus::Completed
                    && !text.trim().is_empty()
                    && !run.steps.iter().any(|step| step.note)
            })
        })
    });
    let response = dyn_container(
        move || partial.get(),
        move |partial| match partial {
            Some(text) => Container::new(markdown::render_linked_as(&text, state, BodyKind::Agent))
                .style(|s| s.width_full().margin_top(8.0))
                .into_any(),
            None => Empty::new().into_any(),
        },
    )
    .style(|s| s.width_full());
    let changes = work_changes(state, backend.clone(), run);
    let asks = approval_cards(state, backend.clone(), run.id.clone());
    // Message rows are keyed by run status, but persist across step events.
    let body = if let Some(layout) = layout {
        let steps = Memo::new(move |_| live.with(|run| run.steps.clone()));
        timeline(state, move || steps.get(), || true)
            .style(move |s| s.apply_if(!layout.expanded.get(), |s| s.hide()))
            .into_any()
    } else {
        Stack::vertical((
            run_fold(state, run, run.steps.clone()),
            run_footer(backend, run),
        ))
        .style(|s| s.flex_col().width_full().gap(6.0))
        .into_any()
    };
    // No gap: each part below the body sets itself off while it shows,
    // since taffy gaps an empty child too.
    Stack::vertical((body, asks, response, changes))
        .debug_name("run-block")
        .style(|s| s.flex_col().width_full())
}

/// A run handle: terminal runs stay a plain `Arc<RunRecord>` with no reactive
/// `Memo` allocation, while active runs stream updates through a shared `Memo`.
#[derive(Clone)]
pub(crate) enum LiveRun {
    Fixed(Arc<RunRecord>),
    Streaming(Memo<Arc<RunRecord>>),
}

impl LiveRun {
    pub(crate) fn with<R>(&self, f: impl FnOnce(&RunRecord) -> R) -> R {
        match self {
            Self::Fixed(run) => f(run),
            Self::Streaming(memo) => memo.with(|r| f(r)),
        }
    }

    pub(crate) fn with_untracked<R>(&self, f: impl FnOnce(&RunRecord) -> R) -> R {
        match self {
            Self::Fixed(run) => f(run),
            Self::Streaming(memo) => memo.with_untracked(|r| f(r)),
        }
    }
}

/// A run as the thread list has it now, or as it was handed over when
/// the list no longer has it.
pub(crate) fn live_run(state: ReviewState, initial: RunRecord) -> LiveRun {
    // Terminal runs do not stream further updates; keep a plain `Arc` instead
    // of allocating a reactive `Memo` and cloning 816-byte `RunRecord`s.
    if !initial.status.is_active() {
        return LiveRun::Fixed(Arc::new(initial));
    }
    let initial = Arc::new(initial);
    LiveRun::Streaming(Memo::new(move |_| {
        state
            .comment_threads
            .with(|threads| {
                threads
                    .iter()
                    .flat_map(|t| &t.messages)
                    .find_map(|m| m.run.as_deref().filter(|r| r.id == initial.id).cloned())
            })
            .map(Arc::new)
            .unwrap_or_else(|| initial.clone())
    }))
}

/// One card for each pending request. The run's steps keep the question
/// and decision after the card goes away.
fn approval_cards(state: ReviewState, backend: Rc<Backend>, run_id: String) -> impl IntoView {
    let pending = floem::reactive::Memo::new(move |_| {
        state.approvals.with(|all| {
            all.iter()
                .filter(|a| a.run_id == run_id)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    floem::views::dyn_stack(
        move || pending.get(),
        |view| view.id.clone(),
        move |view| approval_card(state, backend.clone(), view),
    )
    // Set off from what is above only while there is a card: the run's
    // column has no gap, which taffy would leave around an empty stack.
    .style(move |s| {
        s.flex_col()
            .gap(8.0)
            .width_full()
            .apply_if(!pending.with(Vec::is_empty), |s| s.margin_top(8.0))
    })
}

fn approval_card(
    state: ReviewState,
    backend: Rc<Backend>,
    view: crate::backend::ApprovalView,
) -> impl IntoView {
    use floem::style::TextOverflow;
    use floem::text::{OverflowWrap, WordBreakStrength};

    // Commands, paths and hosts can contain strings with no natural
    // break. Keep the whole request visible even in a narrow code pane.
    const WRAP: TextOverflow = TextOverflow::Wrap {
        overflow_wrap: OverflowWrap::Anywhere,
        word_break: WordBreakStrength::Normal,
    };

    let actions = approval_actions(state, backend, &view);
    let shield = Container::new(
        sidebar_glyph(SidebarIcon::Shield, theme::alert_warning).style(|s| s.size(15.0, 15.0)),
    )
    .style(|s| {
        s.size(24.0, 24.0)
            .items_center()
            .justify_center()
            .flex_shrink(0.0_f32)
            .border_radius(12.0)
            .background(theme::draft_yellow().with_alpha(0.13))
    });
    let heading = Stack::horizontal((
        shield,
        Label::new(view.title).style(|s| {
            s.font_size(theme::TEXT_TITLE)
                .font_weight(theme::weight_strong())
                .color(theme::fg())
                .min_width(0.0)
                .padding_top(3.0)
                .text_overflow(WRAP)
        }),
    ))
    .style(|s| s.width_full().items_start().gap(8.0));
    let detail = match view.detail.filter(|text| !text.trim().is_empty()) {
        Some(text) => Label::new(text)
            .style(|s| {
                s.font_size(theme::TEXT_META)
                    .color(theme::fg_muted())
                    .text_overflow(WRAP)
                    .width_full()
            })
            .into_any(),
        None => Empty::new().style(|s| s.hide()).into_any(),
    };
    let command = match view.command {
        Some(text) => Stack::horizontal((
            sidebar_glyph(SidebarIcon::Terminal, theme::fg_muted)
                .style(|s| s.size(14.0, 14.0).margin_top(2.0).flex_shrink(0.0_f32)),
            Label::new(text).debug_name("approval-command").style(|s| {
                s.font_family(theme::CODE_FONT_STACK.to_string())
                    .font_size(theme::TEXT_META)
                    .line_height(theme::PROSE_LINE_HEIGHT)
                    .color(theme::fg())
                    .text_overflow(WRAP)
                    .min_width(0.0)
                    .flex_grow(1.0_f32)
            }),
        ))
        .style(|s| {
            s.width_full()
                .items_start()
                .gap(8.0)
                .padding_horiz(10.0)
                .padding_vert(8.0)
                .background(theme::canvas_subtle())
                .border_radius(theme::RADIUS)
        })
        .into_any(),
        None => Empty::new().style(|s| s.hide()).into_any(),
    };
    Stack::vertical((heading, detail, command, actions))
        .debug_name("approval-card")
        .style(|s| {
            s.flex_col()
                .gap(10.0)
                .width_full()
                .padding(12.0)
                .background(theme::canvas())
                .border(1.0)
                .border_color(theme::border())
                .border_radius(theme::CARD_RADIUS)
        })
}

/// Only the two choices in this menu go beyond a single decision.
/// A saved permission answers the current request. Changing the whole
/// run goes through the same confirmation as the shield beside Stop.
fn approval_actions(
    state: ReviewState,
    backend: Rc<Backend>,
    view: &crate::backend::ApprovalView,
) -> impl IntoView {
    use crate::backend::ApprovalAnswer;
    use crate::ui::menu::Menu;
    use floem::style::{FlexWrap, LengthAuto};

    let answer = {
        let backend = backend.clone();
        let (run_id, id) = (view.run_id.clone(), view.id.clone());
        Rc::new(move |how: ApprovalAnswer| {
            // Gone from the card at once, so a second click has nothing
            // to answer; the backend settles it once either way.
            state
                .approvals
                .update(|pending| pending.retain(|p| !(p.run_id == run_id && p.id == id)));
            backend.answer_approval(&run_id, &id, how);
        })
    };
    let saved_label = view.always.clone();
    let run_id = view.run_id.clone();
    let id = view.id.clone();
    let allow_all = move || {
        // Another window can settle the request while this menu is up.
        if state
            .approvals
            .with_untracked(|all| all.iter().any(|p| p.run_id == run_id && p.id == id))
        {
            backend.set_run_approvals(&run_id, perch_core::Approvals::Never);
        }
    };
    let (once, always, deny) = (answer.clone(), answer.clone(), answer);
    let open = Rc::new(std::cell::Cell::new(false));
    let menu_open = open.clone();
    let options = quiet_menu_button(
        Label::new("More options").style(|s| {
            s.font_size(theme::TEXT_BADGE)
                .font_weight(theme::weight_emphasis())
                .color(theme::fg())
                .pointer_events_none()
        }),
        move || {
            open.set(true);
            let open = open.clone();
            let always = always.clone();
            Menu::new()
                .on_close(move || open.set(false))
                .item(&saved_label, |item| {
                    item.icon(SidebarIcon::Repository)
                        .note("For every run in this repo")
                        .action(move || always(ApprovalAnswer::Always))
                })
                .item("Allow all requests", |item| {
                    item.icon(SidebarIcon::Shield)
                        .icon_tint(theme::alert_caution)
                        .tint(theme::alert_caution)
                        .note("For this run only")
                        .action(allow_all.clone())
                })
        },
    )
    .debug_name("approval-options")
    .style(|s| {
        s.border_radius(theme::RADIUS)
            .keyboard_navigable()
            .focus_visible(|s| s.outline(2.0).outline_color(theme::accent_ring()))
    })
    .on_cleanup(move || {
        if menu_open.get() {
            crate::ui::menu::close();
        }
    });
    // Keep the secondary actions together when they wrap in an inline thread.
    let secondary = Stack::horizontal((
        options,
        action_button(
            || "Deny".into(),
            "approval-deny",
            false,
            || true,
            move || deny(ApprovalAnswer::Deny),
        )
        .style(|s| {
            s.margin_left(LengthAuto::Auto)
                .padding_horiz(8.0)
                .border(0.0)
        }),
    ))
    .style(|s| {
        s.flex_grow(1.0_f32)
            .items_center()
            .gap(8.0)
            .flex_wrap(FlexWrap::Wrap)
    });
    Stack::horizontal((
        action_button(
            || "Allow once".into(),
            "approval-once",
            true,
            || true,
            move || once(ApprovalAnswer::Once),
        ),
        secondary,
    ))
    .style(|s| {
        s.width_full()
            .items_center()
            .gap(8.0)
            .flex_wrap(FlexWrap::Wrap)
    })
}

/// What a finished Work run changed, `4 files changed, +120 −30`: a
/// click shows it on Code as the Run scope. Nothing for a question, for
/// a run still going, or for one that changed nothing.
fn work_changes(state: ReviewState, backend: Rc<Backend>, run: &RunRecord) -> floem::AnyView {
    let (Some(before), Some(after)) = (run.work_before.clone(), run.work_after.clone()) else {
        return Empty::new().into_any();
    };
    if run.mode != perch_core::RunMode::Work || before == after {
        return Empty::new().into_any();
    }
    let id = run.id.clone();
    if !state.run_changes.with_untracked(|m| m.contains_key(&id)) {
        backend.run_changes(&id);
    }
    let counts =
        floem::reactive::Memo::new(move |_| state.run_changes.with(|m| m.get(&id).copied()));
    dyn_container(
        move || counts.get(),
        move |counts| {
            let Some((files, added, removed)) = counts.filter(|(files, _, _)| *files > 0) else {
                return Empty::new().into_any();
            };
            let (before, after) = (before.clone(), after.clone());
            let backend = backend.clone();
            let files = count_of(files as usize, "file", "files");
            Label::derived(move || format!("{files} changed, +{added} \u{2212}{removed}"))
                .on_event_stop(el::Click, move |_, _| {
                    let Some(item_id) = state
                        .item
                        .with_untracked(|i| i.as_ref().map(|i| i.id.clone()))
                    else {
                        return;
                    };
                    backend.set_scope(
                        &item_id,
                        perch_git::Scope::Run {
                            before: before.clone(),
                            after: after.clone(),
                        },
                    );
                    state.show_tab(crate::review::ItemTab::Code);
                })
                .debug_name("run-changes")
                .style(|s| {
                    clickable(s)
                        .margin_top(8.0)
                        .font_size(theme::TEXT_BADGE)
                        .color(theme::accent())
                        .hover(|s| s.color(theme::fg()))
                })
                .into_any()
        },
    )
    .into_any()
}

/// The footer under a run: cost and time once it is done, the error and
/// Retry when it is not. A run still going has its Stop on its header.
fn run_footer(backend: Rc<Backend>, run: &RunRecord) -> floem::AnyView {
    match run.status {
        RunStatus::Queued | RunStatus::Starting | RunStatus::Running | RunStatus::Stopping => {
            Empty::new().into_any()
        }
        RunStatus::Completed => {
            // The answer's byline names the model and how hard it thought,
            // and the steps line how long it took; the run says whether it
            // worked in the worktree and what it cost.
            let footer = [
                matches!(run.mode, perch_core::RunMode::Work).then(|| "Work".to_string()),
                run.cost_usd.map(|c| format!("${c:.2}")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" \u{00b7} ");
            if footer.is_empty() {
                return Empty::new().into_any();
            }
            Label::derived(move || footer.clone())
                .style(|s| {
                    s.font_size(theme::TEXT_SECTION)
                        .color(theme::activity_muted())
                        .selectable(false)
                })
                .into_any()
        }
        RunStatus::Stopped | RunStatus::Failed | RunStatus::Interrupted => {
            let error = run.error.clone().unwrap_or_else(|| "Failed".to_string());
            let retry_id = run.id.clone();
            Stack::horizontal((
                Label::derived(move || error.clone()).style(|s| {
                    s.font_size(theme::TEXT_BADGE)
                        .color(theme::review_error())
                        .text_wrap()
                        .min_width(0.0)
                        .flex_grow(1.0_f32)
                }),
                text_button(
                    || "Retry".to_string(),
                    SidebarIcon::Refresh,
                    move || {
                        backend.retry_run(&retry_id);
                    },
                ),
            ))
            .style(|s| s.items_center().width_full().gap(8.0))
            .into_any()
        }
    }
}

/// A finished run's steps less the notes its answer already says: the
/// closing words, and every word of a run from before notes, whose answer
/// held all it said.
fn steps_without_answer(run: &RunRecord, body: &str) -> Vec<perch_core::RunStep> {
    run.steps
        .iter()
        .filter(|step| !(step.note && body.contains(step.summary.as_str())))
        .cloned()
        .collect()
}

#[cfg(test)]
fn without_answer(mut run: RunRecord, body: &str) -> RunRecord {
    run.steps
        .retain(|step| !(step.note && body.contains(step.summary.as_str())));
    run
}

/// The folded steps line: "Working…" while the run goes, then how long
/// it worked, or what it did when that is unknown.
pub(crate) fn run_summary(run: &RunRecord) -> String {
    if run.status.is_active() {
        return "Working…".to_string();
    }
    let elapsed = run.duration_ms.or_else(|| {
        let (start, end) = (run.started_at?, run.ended_at?);
        u64::try_from(end.duration_since(start).as_millis()).ok()
    });
    match elapsed {
        Some(ms) => format!("Worked for {}", worked_for(ms)),
        None => steps_summary(&run.steps),
    }
}

/// "12s", "4m 12s", "1h 3m".
pub(crate) fn worked_for(ms: u64) -> String {
    let secs = (ms + 500) / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// "Read 3 files, ran 1 command, edited 1 file", from the step lines.
pub fn steps_summary(steps: &[perch_core::RunStep]) -> String {
    let steps: Vec<_> = steps.iter().filter(|s| !s.note && !s.user).collect();
    let count = |prefix: &str| {
        steps
            .iter()
            .filter(|s| s.summary.starts_with(prefix))
            .count()
    };
    let mut parts = Vec::new();
    let reads = count("Read ");
    let runs = count("Ran ");
    let searches = count("Searched ") + count("Listed ");
    let edits = steps
        .iter()
        .filter(|s| {
            s.ok && (s.summary.starts_with("Asked to edit ") || s.summary.starts_with("Edited "))
        })
        .count();
    let denied = steps.iter().filter(|s| !s.ok).count();
    if reads > 0 {
        parts.push(format!("read {}", count_of(reads, "file", "files")));
    }
    if runs > 0 {
        parts.push(format!("ran {}", count_of(runs, "command", "commands")));
    }
    if searches > 0 {
        parts.push(count_of(searches, "search", "searches"));
    }
    if edits > 0 {
        parts.push(format!("edited {}", count_of(edits, "file", "files")));
    }
    if denied > 0 {
        parts.push(format!("{denied} not allowed"));
    }
    if parts.is_empty() {
        return if steps.is_empty() {
            "No steps".to_string()
        } else {
            format!("{} steps", steps.len())
        };
    }
    let mut text = parts.join(", ");
    if let Some(first) = text.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    text
}

/// The Follow up box at the foot of a thread, where GitHub has Reply: a
/// click opens the composer in its place. While the thread's agent works
/// it is Steer, and while the agent stops there is none.
pub fn reply_line(
    app: AppState,
    state: ReviewState,
    thread: CommentThread,
    face: ThreadFace,
) -> impl IntoView {
    let steering = match thread.running_run() {
        Some(run) if run.status == RunStatus::Stopping => return Empty::new().into_any(),
        Some(_) => true,
        None => false,
    };
    let id = thread.id.clone();
    let anchor = thread.anchor.clone();
    Label::derived(move || if steering { "Steer…" } else { "Follow up…" }.to_string())
        .on_event_stop(el::Click, move |_, _| {
            let already = state.composer.with_untracked(|c| {
                c.as_ref()
                    .is_some_and(|c| c.thread_id.as_deref() == Some(id.as_str()))
            });
            if already {
                // Open under this thread on the other tab: brought here.
                state.move_composer(face == ThreadFace::Card);
            } else {
                state.open_composer(
                    Some(id.clone()),
                    anchor.clone(),
                    String::new(),
                    defaults(app),
                );
            }
        })
        .style(move |s| {
            let (height, size) = match face {
                ThreadFace::Card => (theme::THREAD_CONTROL, theme::TEXT_BODY),
                ThreadFace::Inline => (theme::THREAD_CONTROL - 4.0, theme::TEXT_META),
            };
            s.font_size(size)
                .color(theme::fg_muted())
                .width_full()
                .height(height)
                .padding_horiz(12.0)
                .items_center()
                .background(theme::canvas())
                .border(1.0)
                .border_color(theme::border())
                .border_radius(theme::RADIUS)
                .selectable(false)
                .hover(|s| s.border_color(theme::fg_subtle()).cursor(CursorStyle::Text))
        })
        .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_and_dismissing_approval_options_grants_nothing() {
        let root = TestRoot::new();
        let state = ReviewState::new();
        state.approvals.set(vec![crate::backend::ApprovalView {
            run_id: "neon".into(),
            id: "a1".into(),
            item_id: "item".into(),
            thread_id: "thread".into(),
            title: "Run this command outside the sandbox?".into(),
            command: Some("cargo test -p slatedb".into()),
            detail: None,
            always: "Allow this exact command".into(),
        }]);
        let (backend, mut commands) = Backend::recording();
        let view = approval_cards(state, Rc::new(backend), "neon".into());
        let mut harness = HeadlessHarness::new_with_size(root, view, 700.0, 440.0);
        harness.rebuild();
        harness.paint();
        click(&mut harness, "approval-options");
        let saved = find(harness.root_id(), "menu-row:Allow this exact command").unwrap();
        let run = find(harness.root_id(), "menu-row:Allow all requests").unwrap();
        assert!(find(saved, "For every run in this repo").is_some());
        assert!(find(run, "For this run only").is_some());
        harness.click(650.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(!crate::ui::menu::is_open());
        assert!(shown(&harness, "approval-card"));
        assert!(commands.try_recv().is_err());

        click(&mut harness, "approval-options");
        click(&mut harness, "menu-row:Allow all requests");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::SetRunApprovals { run_id, approvals: perch_core::Approvals::Never })
                if run_id == "neon"
        ));
        assert!(commands.try_recv().is_err());
        assert!(
            shown(&harness, "approval-card"),
            "wait for the agent to confirm the change"
        );

        // When the engine settles the request, an open menu goes with it.
        click(&mut harness, "approval-options");
        assert!(crate::ui::menu::is_open());
        state.approvals.set(Vec::new());
        harness.rebuild();
        harness.paint();
        assert!(!crate::ui::menu::is_open());
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn long_commands_wrap_and_approval_actions_stay_inside_the_card() {
        use crate::backend::{ApprovalAnswer, ApprovalView};
        use perch_agent::{ApprovalKind, ApprovalRequest};

        let root = TestRoot::new();
        let state = ReviewState::new();
        let (backend, mut commands) = Backend::recording();
        let request = ApprovalRequest {
            kind: ApprovalKind::Command,
            subject: format!("git show {}", "a".repeat(64)),
            detail: Some("Check the revision under review.".into()),
            suggestion: None,
        };
        let card = ApprovalView {
            run_id: "neon".into(),
            id: "a1".into(),
            item_id: "item".into(),
            thread_id: "thread".into(),
            title: perch_engine::approvals::title(&request),
            always: perch_engine::approvals::always_button(&request),
            command: Some(request.subject),
            detail: request.detail,
        };
        let view = approval_cards(state, Rc::new(backend), "neon".into());
        let mut harness = HeadlessHarness::new_with_size(root, view, 700.0, 440.0);
        let root_id = harness.root_id();
        let rect = |name: &str| find(root_id, name).unwrap().get_visual_rect_no_clip();

        for (width, button, expected) in [
            (700.0, "approval-once", ApprovalAnswer::Once),
            (260.0, "approval-deny", ApprovalAnswer::Deny),
        ] {
            harness.set_size(width, 440.0);
            state.approvals.set(vec![card.clone()]);
            harness.rebuild();
            harness.paint();
            assert!(shown(&harness, "More options"));
            let command = rect("approval-command");
            let once = rect("approval-once");
            let options = rect("approval-options");
            let deny = rect("approval-deny");
            for bounds in [command, once, options, deny] {
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= width, "{bounds:?}");
            }
            assert!(command.y1 < once.y0 && options.x1 < deny.x0);
            assert_eq!(options.y0, deny.y0);
            if width == 260.0 {
                assert!(command.height() > 30.0);
                assert!(once.y1 < options.y0);
            } else {
                assert_eq!(once.y0, options.y0);
            }
            click(&mut harness, button);
            assert!(matches!(
                commands.try_recv(),
                Ok(Command::AnswerApproval { run_id, approval_id, answer })
                    if run_id == "neon" && approval_id == "a1" && answer == expected
            ));
            assert!(commands.try_recv().is_err());
            assert!(state.approvals.with(Vec::is_empty));
        }
    }

    #[test]
    fn a_work_run_s_request_has_a_card_whose_buttons_answer_it() {
        use floem::headless::{HeadlessHarness, TestRoot};

        let state = ReviewState::new();
        state.approvals.set(vec![crate::backend::ApprovalView {
            run_id: "run-1".into(),
            id: "a1".into(),
            item_id: "i".into(),
            thread_id: "t".into(),
            title: "Run this command outside the sandbox?".into(),
            command: Some("git commit -m x".into()),
            detail: Some("The sandbox blocked .git/index.lock".into()),
            always: "Allow git add, commit and tag".into(),
        }]);
        let run = perch_core::RunRecord {
            id: "run-1".into(),
            status: perch_core::RunStatus::Running,
            mode: perch_core::RunMode::Work,
            ..Default::default()
        };
        let (backend, mut commands) = Backend::recording();
        let root = TestRoot::new();
        let view = run_block(
            state,
            Rc::new(backend),
            &run,
            live_run(state, run.clone()),
            Some(RunLayout::new()),
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 700.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "approval-card"));
        assert!(shown(&harness, "approval-command"));
        click(&mut harness, "approval-options");
        assert!(commands.try_recv().is_err());
        assert!(shown(&harness, "menu-row:Allow git add, commit and tag"));
        assert!(shown(&harness, "For every run in this repo"));
        click(&mut harness, "menu-row:Allow git add, commit and tag");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::AnswerApproval {
                run_id,
                approval_id,
                answer: crate::backend::ApprovalAnswer::Always,
            }) if run_id == "run-1" && approval_id == "a1"
        ));
        assert!(commands.try_recv().is_err());
        assert!(state.approvals.with(Vec::is_empty));
        assert!(!shown(&harness, "approval-card"));
    }

    use crate::backend::Command;
    use floem::headless::{HeadlessHarness, TestRoot};
    use floem::prelude::{Code, Key, KeyState, KeyboardEvent, NamedKey};
    use perch_core::RunStep;
    use std::sync::Arc;

    fn step(summary: &str, ok: bool) -> RunStep {
        RunStep {
            summary: summary.into(),
            ok,
            note: false,
            pending: false,
            user: false,
        }
    }

    #[test]
    fn steps_are_summarised_by_kind() {
        let steps = vec![
            step("Read a.rs", true),
            step("Read b.rs", true),
            step("Ran git log", true),
            step("Asked to edit a.rs: not allowed", false),
        ];
        assert_eq!(
            steps_summary(&steps),
            "Read 2 files, ran 1 command, 1 not allowed"
        );
        assert_eq!(steps_summary(&[]), "No steps");
        assert_eq!(steps_summary(&[step("Read a.rs", true)]), "Read 1 file");
    }

    fn note(text: &str) -> RunStep {
        RunStep {
            summary: text.into(),
            ok: true,
            note: true,
            pending: false,
            user: false,
        }
    }

    #[test]
    fn notes_are_not_counted_as_steps() {
        let steps = vec![note("Ran it once already."), step("Ran git log", true)];
        assert_eq!(steps_summary(&steps), "Ran 1 command");
        assert_eq!(steps_summary(&[note("Thinking.")]), "No steps");
    }

    #[test]
    fn a_run_is_labelled_by_how_long_it_worked() {
        let mut run = RunRecord {
            status: RunStatus::Running,
            ..RunRecord::default()
        };
        assert_eq!(run_summary(&run), "Working…");
        run.status = RunStatus::Completed;
        run.duration_ms = Some(252_400);
        assert_eq!(run_summary(&run), "Worked for 4m 12s");
        run.duration_ms = None;
        run.started_at = Some("2026-09-19T10:00:00Z".parse().unwrap());
        run.ended_at = Some("2026-09-19T10:00:09Z".parse().unwrap());
        assert_eq!(run_summary(&run), "Worked for 9s");
        run.started_at = None;
        run.steps = vec![step("Read a.rs", true)];
        assert_eq!(run_summary(&run), "Read 1 file");
        assert_eq!(worked_for(3_780_000), "1h 3m");
    }

    #[test]
    fn a_finished_run_drops_the_notes_its_answer_says() {
        let run = RunRecord {
            steps: vec![
                note("Checking the log."),
                step("Ran git log", true),
                note("It landed last week."),
            ],
            ..RunRecord::default()
        };
        let kept = without_answer(run, "It landed last week.");
        let kept: Vec<_> = kept.steps.iter().map(|s| s.summary.as_str()).collect();
        assert_eq!(kept, ["Checking the log.", "Ran git log"]);
    }

    #[test]
    fn a_runs_permission_tracks_its_own_changes_and_keeps_the_last_level() {
        use perch_core::{Approvals, RunMode};
        let mut run = RunRecord::default();
        assert_eq!(run_permission(&run), Some(RunPermission::ReadOnly));
        run.mode = RunMode::Work;
        assert_eq!(run_permission(&run), None, "old Work run");
        run.status = RunStatus::Running;
        run.approvals = Some(Approvals::Auto);
        for level in [Approvals::Never, Approvals::Ask] {
            crate::ask::apply_run_event(
                &mut run,
                &perch_agent::RunEvent::ApprovalsChanged(Ok(level)),
            );
            assert_eq!(run_permission(&run), Some(RunPermission::Work(level)));
        }
        run.status = RunStatus::Completed;
        assert_eq!(
            run_permission(&run),
            Some(RunPermission::Work(Approvals::Ask))
        );
    }

    #[test]
    fn a_running_work_agent_has_its_own_permission_picker() {
        use perch_core::{Approvals, RunMode};
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let run = RunRecord {
            id: "neon".into(),
            mode: RunMode::Work,
            backend: "gemini".into(),
            status: RunStatus::Running,
            approvals: Some(Approvals::Auto),
            ..RunRecord::default()
        };
        let mut thread = github_thread_with_private_messages();
        thread.messages[1].run = Some(Box::new(run.clone()));
        state.comment_threads.set(Arc::new(vec![thread]));
        let (backend, mut commands) = Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            "gh-31".into(),
            ThreadFace::Card,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 700.0, 400.0);
        let draw = |h: &mut HeadlessHarness| {
            h.rebuild();
            h.paint();
        };
        let rect = |h: &HeadlessHarness, name: &str| {
            find(h.root_id(), name).unwrap().get_visual_rect_no_clip()
        };
        draw(&mut harness);
        let button = rect(&harness, "run-access");
        assert!(button.width() > 0.0 && button.x1 <= rect(&harness, "run-stop").x0);
        for level in [Approvals::Never, Approvals::Ask, Approvals::Auto] {
            let at = rect(&harness, "run-access").center();
            harness.pointer_down(at.x, at.y);
            draw(&mut harness);
            assert!(find(harness.root_id(), "menu-row:Read only").is_none());
            assert!(find(harness.root_id(), "Gemini has no auto mode").is_some());
            assert!(find(
                harness.root_id(),
                "pending and future requests for this run only"
            )
            .is_some());
            let at = rect(&harness, &format!("menu-row:{}", level.label())).center();
            harness.click(at.x, at.y);
            draw(&mut harness);
            assert!(matches!(
                commands.try_recv(),
                Ok(Command::SetRunApprovals { run_id, approvals })
                    if run_id == "neon" && approvals == level
            ));
            assert!(commands.try_recv().is_err());
            assert!(state.composer.get().is_none());
            assert!(app.work_approvals.get().items.is_empty());
            state.apply_run_event("neon", &perch_agent::RunEvent::ApprovalsChanged(Ok(level)));
            draw(&mut harness);
            assert!(find(
                harness.root_id(),
                &format!("Changed permissions to {}", level.label())
            )
            .is_some());
        }
        state.apply_stopping(&RunRecord {
            id: "neon".into(),
            status: RunStatus::Stopping,
            ..RunRecord::default()
        });
        draw(&mut harness);
        assert_eq!(rect(&harness, "run-access").width(), 0.0);
    }

    fn enter(modifiers: Modifiers) -> floem::event::Event {
        floem::event::Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Named(NamedKey::Enter),
            code: Code::Enter,
            location: Default::default(),
            modifiers,
            repeat: false,
            is_composing: false,
        })
    }

    /// Enter breaks the line and Cmd-Enter sends. The keys go through the
    /// box rather than to the handler: floem's own keymap decides what a
    /// key is a command for, and Cmd-Enter is not Enter with a modifier
    /// to it.
    #[test]
    fn enter_breaks_the_line_and_cmd_enter_sends() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        state.open_composer(
            None,
            None,
            "why?".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box), "the box took the keyboard");

        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert_eq!(state.composer_draft.get(), "why?\n");
        assert!(commands.try_recv().is_err(), "Enter sent the question");

        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        match commands.try_recv() {
            Ok(Command::Ask { question, .. }) => assert_eq!(question, "why?"),
            other => panic!("Cmd-Enter did not send: {other:?}"),
        }
        assert!(
            state.composer.get().is_none(),
            "sending closes the composer"
        );
    }

    /// Picking a model from the chip under the box gives the keyboard back
    /// to the box, to go on typing, as the native menu never took it.
    #[test]
    fn picking_from_the_model_menu_gives_the_box_the_keyboard_back() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        state.open_composer(
            None,
            None,
            "why?".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));

        let chip = find(harness.root_id(), "composer-destination")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.pointer_down(chip.x, chip.y);
        harness.rebuild();
        harness.paint();
        assert!(crate::ui::menu::is_open());
        for row in ["menu-row:Claude", "menu-row:Opus"] {
            let at = find(harness.root_id(), row)
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            harness.click(at.x, at.y);
            harness.rebuild();
            harness.paint();
        }
        assert!(!crate::ui::menu::is_open());
        assert_eq!(
            state
                .composer
                .get()
                .and_then(|c| c.destination.agent_choice())
                .map(|(_, model, effort)| (model, effort)),
            Some(("opus".to_string(), perch_agent::Effort::Medium))
        );
        assert!(
            harness.is_focused(text_box),
            "the box has the keyboard back"
        );
    }

    /// The access picker sits beside the effort. On Work it shows config's
    /// level until a pick, which goes to the backend and holds for the
    /// item. Read only is Ask, and a level picked from it is Work again.
    #[test]
    fn the_access_picker_holds_read_only_and_the_approval_levels() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "chris/work".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/tmp/nowhere".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        state.item.set(Some(Arc::new(item)));
        app.work_approvals
            .update(|a| a.config.default = perch_core::Approvals::Ask);
        state.open_composer(
            None,
            None,
            "fix it".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        state.set_composer_mode(perch_core::RunMode::Work);
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();

        let agent = find(harness.root_id(), "composer-destination")
            .unwrap()
            .get_visual_rect_no_clip();
        let chip = find(harness.root_id(), "composer-access")
            .expect("a picker on Work")
            .get_visual_rect_no_clip();
        assert!(chip.x0 > agent.x1, "after the model and effort");
        assert!(find(harness.root_id(), "Label: \"Ask me\"").is_some());

        let at = chip.center();
        harness.pointer_down(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert!(crate::ui::menu::is_open());
        let all = find(harness.root_id(), "menu-row:Allow all")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.click(all.x, all.y);
        harness.rebuild();
        harness.paint();
        match commands.try_recv() {
            Ok(Command::SetApprovals { item_id, approvals }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(approvals, perch_core::Approvals::Never);
            }
            other => panic!("no pick sent: {other:?}"),
        }
        assert_eq!(
            app.work_approvals
                .with(|a| a.for_item("item-1", &"acme/repo".parse().unwrap())),
            perch_core::Approvals::Never
        );

        let pick = |harness: &mut HeadlessHarness, row: &str| {
            let at = find(harness.root_id(), "composer-access")
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            harness.pointer_down(at.x, at.y);
            harness.rebuild();
            harness.paint();
            let at = find(harness.root_id(), &format!("menu-row:{row}"))
                .unwrap()
                .get_visual_rect_no_clip()
                .center();
            harness.click(at.x, at.y);
            harness.rebuild();
            harness.paint();
        };
        let mode = || state.composer.get().unwrap().mode;

        pick(&mut harness, "Read only");
        assert_eq!(mode(), perch_core::RunMode::Ask);
        assert!(find(harness.root_id(), "Label: \"Read only\"").is_some());
        assert!(
            commands.try_recv().is_err(),
            "Read only leaves the level alone"
        );

        pick(&mut harness, "Ask me");
        assert_eq!(mode(), perch_core::RunMode::Work);
        match commands.try_recv() {
            Ok(Command::SetApprovals { approvals, .. }) => {
                assert_eq!(approvals, perch_core::Approvals::Ask);
            }
            other => panic!("no pick sent: {other:?}"),
        }
    }

    #[test]
    fn a_past_review_s_snapshot_offers_no_work() {
        let _root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "chris/work".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/tmp/nowhere".into(),
            owned: true,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        state.item.set(Some(Arc::new(item)));
        assert!(work_offered(app, state));
        assert_eq!(
            sending_mode(app, state, perch_core::RunMode::Work),
            perch_core::RunMode::Work
        );

        let created_at = "2026-09-19T12:00:00Z".parse().unwrap();
        state
            .historical_review
            .set(Some(crate::review::model::ReviewGroupSummary {
                group: perch_core::ReviewGroup {
                    id: "group".into(),
                    item_id: "item-1".into(),
                    snapshot_id: "snapshot".into(),
                    number: 1,
                    status: perch_core::ReviewGroupStatus::Completed,
                    new_findings: 0,
                    still_present: 0,
                    verified_fixed: 0,
                    not_verified: 0,
                    created_at,
                    started_at: Some(created_at),
                    ended_at: Some(created_at),
                    instructions: None,
                },
                snapshot: perch_core::ReviewSnapshot {
                    id: "snapshot".into(),
                    item_id: "item-1".into(),
                    repository: "acme/repo".into(),
                    branch_label: Some("chris/work".into()),
                    requested_base_ref: "main".into(),
                    base_tip_sha: "base".into(),
                    merge_base_sha: "base".into(),
                    head_sha: "h".into(),
                    dirty_edits_excluded: false,
                    retention_key: "snapshot".into(),
                    retained_ref: None,
                    manifest_path: None,
                    diff_path: None,
                    created_at,
                    worktree_parent_sha: None,
                },
                attempts: Vec::new(),
            }));
        assert!(!work_offered(app, state), "the snapshot is read-only");
        assert_eq!(
            sending_mode(app, state, perch_core::RunMode::Work),
            perch_core::RunMode::Ask
        );
    }

    #[test]
    fn the_auto_review_note_matches_the_model() {
        use perch_agent::Backend;
        assert!(auto_review_note(Some((Backend::ClaudeCode, "haiku"))).contains("no auto mode"));
        assert!(!auto_review_note(Some((Backend::ClaudeCode, "sonnet"))).contains("no auto mode"));
        assert!(auto_review_note(Some((Backend::Gemini, "neon"))).contains("no auto mode"));
    }

    /// The first view whose debug name contains `text`.
    fn find(id: floem::ViewId, text: &str) -> Option<floem::ViewId> {
        if id.debug_name().contains(text) {
            return Some(id);
        }
        id.children().into_iter().find_map(|c| find(c, text))
    }

    /// Every view whose debug name contains `text`, in tree order.
    fn find_all(id: floem::ViewId, text: &str) -> Vec<floem::ViewId> {
        let mut found = Vec::new();
        if id.debug_name().contains(text) {
            found.push(id);
        }
        for c in id.children() {
            found.extend(find_all(c, text));
        }
        found
    }

    fn rows_with_private_background(harness: &HeadlessHarness) -> Vec<bool> {
        find(harness.root_id(), "thread-messages")
            .unwrap()
            .children()
            .into_iter()
            .map(|row| {
                harness
                    .get_computed_style(row)
                    .get(floem::style::Background)
                    == Some(theme::private_bg().into())
            })
            .collect()
    }

    /// One of GitHub's threads with a comment by rohan and, after it, the
    /// reader's question and the agent's answer, which are Perch's alone.
    fn github_thread_with_private_messages() -> CommentThread {
        use perch_core::{Anchor, Side};
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        let message = |id: &str, origin: ThreadOrigin, author: Author, body: &str| CommentMessage {
            id: id.into(),
            thread_id: "gh-31".into(),
            origin,
            author,
            body: body.into(),
            created_at: at,
            run: None,
            remote_id: (origin == ThreadOrigin::Remote)
                .then(|| perch_core::RemoteId::new("gh:rc:31")),
            handle: None,
            html_url: None,
            diff_hunk: None,
            reactions: Default::default(),
        };
        CommentThread {
            id: "gh-31".into(),
            worktree_id: "item-1".into(),
            origin: ThreadOrigin::Remote,
            remote: Some(perch_core::RemoteThread {
                id: perch_core::RemoteId::new("gh:rc:31"),
                root_comment_id: perch_core::RemoteId::new("gh:rc:31"),
                reply_handle: Some(perch_core::RemoteHandle::new("gh:rc:31")),
                remote_state: None,
            }),
            anchor: Some(Anchor {
                path: "src/x.rs".into(),
                start_line: 7,
                line: 7,
                side: Side::Right,
                commit_sha: "h".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: vec![
                message(
                    "gh-31",
                    ThreadOrigin::Remote,
                    Author::RemoteUser("rohan".into()),
                    "epoch",
                ),
                message("q1", ThreadOrigin::Local, Author::User, "why?"),
                message(
                    "a1",
                    ThreadOrigin::Local,
                    Author::Agent {
                        backend: "claude-code".into(),
                        model: "sonnet".into(),
                    },
                    "because",
                ),
            ],
        }
    }

    /// A running run's lines follow the thread list: a step's result
    /// turns its line red, and the agent's words show, as they arrive and
    /// not with the next step; and the message holding them is kept, not
    /// built again for each.
    /// An answer still on its way, or one whose run never finished, has a
    /// `⋯` with Copy alone once the agent has said anything: the markdown
    /// it has said so far.
    #[test]
    fn an_unfinished_answer_offers_copy_of_what_the_agent_has_said() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages[2].body = String::new();
        thread.messages[2].run = Some(Box::new(RunRecord {
            id: "run-1".into(),
            status: RunStatus::Running,
            ..RunRecord::default()
        }));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let answer = find(harness.root_id(), "agent-actions").expect("the answer has actions");
        assert!(
            !cards::more::open(&mut harness, answer),
            "nothing to copy before the agent says anything"
        );

        for text in ["**No.**", "It is `not` exposed."] {
            state.apply_run_event("run-1", &perch_agent::RunEvent::Text(text.into()));
        }
        harness.rebuild();
        harness.paint();
        assert_eq!(cards::more::rows(&mut harness, answer), ["Copy"]);
        let _ = crate::ui::widgets::copied();
        cards::more::pick(&mut harness, answer, "Copy");
        assert_eq!(
            crate::ui::widgets::copied(),
            vec!["**No.**\n\nIt is `not` exposed.".to_string()]
        );
    }

    #[test]
    fn a_running_run_s_lines_follow_each_event_in_the_message_they_are_in() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages[2].body = String::new();
        thread.messages[2].run = Some(Box::new(RunRecord {
            id: "run-1".into(),
            status: RunStatus::Running,
            ..RunRecord::default()
        }));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        let settle = |harness: &mut HeadlessHarness| {
            harness.rebuild();
            harness.paint();
        };
        settle(&mut harness);
        // The line over the run, which a message built again would have
        // anew; it says what the run is doing now.
        let header = |harness: &HeadlessHarness| find(harness.root_id(), "run-header").unwrap();
        let before = header(&harness);
        assert!(find(harness.root_id(), "Label: \"Thinking\"").is_some());

        state.apply_run_event(
            "run-1",
            &perch_agent::RunEvent::ToolCall {
                id: "c1".into(),
                name: "Bash".into(),
                summary: "Ran cargo test".into(),
                parent_id: None,
            },
        );
        settle(&mut harness);
        assert!(
            find(harness.root_id(), "Label: \"Running\"").is_some(),
            "the step goes"
        );
        assert!(find(harness.root_id(), "Label: \"cargo test\"").is_some());
        assert!(find(harness.root_id(), "spinner").is_some());

        state.apply_run_event(
            "run-1",
            &perch_agent::RunEvent::ToolResult {
                id: "c1".into(),
                ok: false,
                summary: "exit 101".into(),
            },
        );
        state.apply_run_event(
            "run-1",
            &perch_agent::RunEvent::Text("It failed\nto build.".into()),
        );
        settle(&mut harness);
        assert!(
            find(harness.root_id(), "Label: \"cargo test: exit 101\"").is_some(),
            "the result reached the line"
        );
        assert!(find(harness.root_id(), "Label: \"Ran\"").is_some());
        assert!(
            find(harness.root_id(), "It failed to build.").is_some(),
            "the agent's words reflow as they arrive"
        );
        assert_eq!(header(&harness), before, "the message was built again");
    }

    /// A queued run's line says what it waits for when the scheduler
    /// says so, without the threads loading again.
    #[test]
    fn a_queued_run_s_line_says_what_it_waits_for() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages[2].body = String::new();
        let queued = RunRecord {
            id: "run-1".into(),
            status: RunStatus::Queued,
            ..RunRecord::default()
        };
        thread.messages[2].run = Some(Box::new(queued.clone()));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Queued\"").is_some());

        state.apply_queue_activity(&RunRecord {
            latest_activity: Some("Waiting for the Work run in this worktree".into()),
            ..queued
        });
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Waiting\"").is_some());
        assert!(find(
            harness.root_id(),
            "Label: \"for the Work run in this worktree\""
        )
        .is_some());
        // With no steps yet, the activity line is not a toggle: no chevron,
        // no pointer cursor, and clicking it does nothing.
        assert!(!shown(&harness, "run-chevron"));
        let toggle = find(harness.root_id(), "run-toggle").unwrap();
        let at = toggle.get_visual_rect_no_clip().center();
        harness.pointer_move(at.x, at.y);
        harness.recompute_styles();
        assert_ne!(
            harness.get_computed_style(toggle).get(floem::style::Cursor),
            Some(CursorStyle::Pointer)
        );
    }

    /// Stop shows at once on the run's line: the scheduler's word that
    /// the run is stopping reaches the thread without a step or a reload,
    /// and the line says Stopping where it said what the agent was on.
    #[test]
    fn a_stopped_run_s_line_says_stopping() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages[2].body = String::new();
        let running = RunRecord {
            id: "run-1".into(),
            status: RunStatus::Running,
            ..RunRecord::default()
        };
        thread.messages[2].run = Some(Box::new(running.clone()));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Thinking\"").is_some());

        // A later snapshot of the run still going changes nothing.
        state.apply_stopping(&running);
        state.apply_stopping(&RunRecord {
            status: RunStatus::Stopping,
            ..running.clone()
        });
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Stopping\"").is_some());
        assert!(find(harness.root_id(), "Label: \"Thinking\"").is_none());

        // One that has ended is not brought back to stopping.
        state.comment_threads.update(|threads| {
            let mut all = threads.as_ref().clone();
            all[0].messages[2].run.as_mut().unwrap().status = RunStatus::Stopped;
            *threads = Arc::new(all);
        });
        state.apply_stopping(&RunRecord {
            status: RunStatus::Stopping,
            ..running
        });
        let status = state
            .comment_threads
            .with_untracked(|threads| threads[0].messages[2].run.as_ref().unwrap().status);
        assert_eq!(status, RunStatus::Stopped);
    }

    /// A run on the reader's question draws as the agent's comment under
    /// it, with the agent's mark and the model, as its answer will.
    #[test]
    fn a_running_run_is_the_agents_comment_under_the_question() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages.truncate(2);
        thread.messages[1].run = Some(Box::new(RunRecord {
            id: "run-1".into(),
            status: RunStatus::Running,
            backend: "claude-code".into(),
            requested_model: "opus".into(),
            requested_effort: "high".into(),
            steps: (0..6)
                .map(|i| step(&format!("Read file{i}.rs"), true))
                .collect(),
            mode: perch_core::RunMode::Work,
            approvals: Some(perch_core::Approvals::Auto),
            ..RunRecord::default()
        }));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(find_all(harness.root_id(), "agent-avatar").len(), 1);
        assert!(
            find(harness.root_id(), "Label: \"Claude Opus\"").is_some(),
            "the requested model"
        );
        assert!(find(harness.root_id(), "Label: \"Auto-review\"").is_none());
        assert_eq!(
            find_all(harness.root_id(), "perch-only").len(),
            2,
            "the question and the answer on its way are both Perch's"
        );
        assert_eq!(
            find_all(harness.root_id(), "comment-rail").len(),
            3,
            "rohan, the reader and the agent"
        );
        assert_eq!(
            rows_with_private_background(&harness),
            [false, true],
            "the question and pending answer share one private row"
        );

        let rect = |h: &HeadlessHarness, text: &str| {
            find(h.root_id(), text).unwrap().get_visual_rect_no_clip()
        };
        let model = rect(&harness, "Label: \"Claude Opus\"");
        let activity = rect(&harness, "run-toggle");
        let stop = rect(&harness, "run-stop");
        assert!(shown(&harness, "run-chevron"));
        assert!(model.x1 <= activity.x0 && activity.x1 <= stop.x0);
        assert!((model.center().y - activity.center().y).abs() < 2.0);
        assert!((model.center().y - stop.center().y).abs() < 2.0);
        assert!(!shown(&harness, "file0.rs"));
        click(&mut harness, "run-fold");
        assert!(shown(&harness, "file0.rs"));
        click(&mut harness, "run-fold");
        assert!(!shown(&harness, "file0.rs"));
        click(&mut harness, "run-toggle");
        assert!(!shown(&harness, "run-timeline"));
        assert!(shown(&harness, "run-access") && shown(&harness, "run-stop"));
        click(&mut harness, "run-toggle");
        assert!(shown(&harness, "run-timeline"));
        assert!(commands.try_recv().is_err());
        click(&mut harness, "run-stop");
        assert!(
            matches!(commands.try_recv(), Ok(Command::CancelRun { run_id }) if run_id == "run-1")
        );

        state.comment_threads.update(|threads| {
            let run = Arc::make_mut(threads)[0].messages[1].run.as_mut().unwrap();
            run.model = "claude-opus-5-5".into();
        });
        harness.rebuild();
        harness.paint();
        assert!(
            find(harness.root_id(), "Label: \"Claude Opus 5.5\"").is_some(),
            "the model the CLI reported"
        );
    }

    /// While the thread's agent works its foot is Steer, whose box has no
    /// pickers and sends to the run. What is sent waits at the end of the
    /// steps until the agent reads it, and stays where it did. While the
    /// run stops there is no box; once it is over, Follow up is back.
    #[test]
    fn a_running_agent_is_steered_from_its_thread_s_foot() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        thread.messages[2].body = String::new();
        thread.messages[2].run = Some(Box::new(RunRecord {
            id: "run-1".into(),
            status: RunStatus::Running,
            ..RunRecord::default()
        }));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let view = Stack::vertical((
            messages_view(
                app,
                state,
                backend.clone(),
                thread.id.clone(),
                ThreadFace::Card,
            ),
            follow_up(app, state, backend, thread.id.clone(), ThreadFace::Card),
        ))
        .style(|s| s.flex_col().width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 800.0);
        let settle = |harness: &mut HeadlessHarness| {
            harness.rebuild();
            harness.paint();
        };
        settle(&mut harness);
        assert!(shown(&harness, "Steer"));
        assert!(!shown(&harness, "Follow up"));

        state.open_composer(
            Some(thread.id.clone()),
            thread.anchor.clone(),
            "Skip the tests".into(),
            sonnet_medium(),
        );
        settle(&mut harness);
        assert!(
            shown(&harness, "composer-steer-footer"),
            "no pickers: it goes to the run"
        );
        click(&mut harness, "composer-send");
        match commands.try_recv() {
            Ok(Command::SteerRun { run_id, text }) => {
                assert_eq!(
                    (run_id.as_str(), text.as_str()),
                    ("run-1", "Skip the tests")
                );
            }
            other => panic!("Send did not steer: {other:?}"),
        }
        assert!(
            state.composer.get_untracked().is_none(),
            "sent, the box goes"
        );

        state.apply_steer("run-1", "Skip the tests");
        state.apply_run_event(
            "run-1",
            &perch_agent::RunEvent::ToolCall {
                id: "c1".into(),
                name: "Bash".into(),
                summary: "Ran cargo build".into(),
                parent_id: None,
            },
        );
        settle(&mut harness);
        let steer =
            find(harness.root_id(), "run-steer").expect("the reader's words are among the steps");
        let step = find(harness.root_id(), "Label: \"cargo build\"").unwrap();
        assert!(
            steer.get_visual_rect_no_clip().y0 > step.get_visual_rect_no_clip().y1,
            "unread, it waits after what the agent does"
        );
        assert!(shown(&harness, "run-steer-unread"));

        state.apply_run_event(
            "run-1",
            &perch_agent::RunEvent::Steered("Skip the tests".into()),
        );
        state.apply_run_event(
            "run-1",
            &perch_agent::RunEvent::Text("Skipping them.".into()),
        );
        settle(&mut harness);
        assert!(
            find(harness.root_id(), "run-steer-unread").is_none(),
            "read"
        );
        let steer = find(harness.root_id(), "run-steer")
            .unwrap()
            .get_visual_rect_no_clip();
        let words = find(harness.root_id(), "Skipping them.")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            words.y0 > steer.y1,
            "what it says after reading comes after: {steer:?} {words:?}"
        );

        let set_status = |status: RunStatus| {
            state.comment_threads.update(|threads| {
                let mut all = threads.as_ref().clone();
                all[0].messages[2].run.as_mut().unwrap().status = status;
                *threads = Arc::new(all);
            });
        };
        set_status(RunStatus::Stopping);
        settle(&mut harness);
        assert!(!shown(&harness, "Steer"), "nothing to steer while it stops");
        set_status(RunStatus::Stopped);
        settle(&mut harness);
        assert!(shown(&harness, "Follow up"));
    }

    #[test]
    fn thread_delete_actions_wrap_together_and_only_delete_removes_the_thread() {
        let root = TestRoot::new();
        let state = ReviewState::new();
        let thread = finding_thread("Look here");
        let (backend, mut commands) = Backend::recording();
        let view = delete_confirmation(state, Rc::new(backend), &thread, ThreadFace::Inline);
        let mut harness = HeadlessHarness::new_with_size(root, view, 780.0, 400.0);
        let root_id = harness.root_id();
        let rect = |name: &str| find(root_id, name).unwrap().get_visual_rect_no_clip();

        state.confirm_thread.set(Some(thread.id.clone()));
        harness.rebuild();
        harness.paint();
        let cancel = rect("cancel-delete-thread");
        assert!(rect("line marker").x1 <= cancel.x0);
        assert!(cancel.y0 < rect("Delete this thread?").y1);

        harness.set_size(320.0, 400.0);
        harness.rebuild();
        harness.paint();
        let cancel = rect("cancel-delete-thread");
        let delete = rect("confirm-delete-thread");
        assert!(rect("line marker").y1 <= cancel.y0);
        assert_eq!(cancel.y0, delete.y0);
        assert!(cancel.x1 < delete.x0 && delete.x1 <= 320.0);

        click(&mut harness, "cancel-delete-thread");
        assert_eq!(state.confirm_thread.get(), None);
        assert!(!shown(&harness, "delete-thread-confirmation"));
        assert!(commands.try_recv().is_err());

        state.confirm_thread.set(Some(thread.id.clone()));
        harness.rebuild();
        harness.paint();
        click(&mut harness, "Delete thread");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::DeleteCommentThread { id }) if id == thread.id
        ));
        assert_eq!(state.confirm_thread.get(), None);
    }

    /// The delete under a thread of GitHub's takes Perch's messages and
    /// leaves the thread: the confirmation says so, and Delete asks the
    /// backend for that and not for the thread.
    #[test]
    fn deleting_under_a_github_thread_takes_perchs_messages_and_not_the_thread() {
        let root = TestRoot::new();
        let state = ReviewState::new();
        let thread = github_thread_with_private_messages();
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = delete_confirmation(state, Rc::new(backend), &thread, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(
            find(harness.root_id(), "delete-thread-confirmation").is_none(),
            "nothing asked yet"
        );

        state.confirm_thread.set(Some("gh-31".into()));
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Delete private messages?").is_some());
        assert!(find(
            root_id,
            "Posted comments and drafts will stay in this thread."
        )
        .is_some());
        click(&mut harness, "Delete messages");
        match commands.try_recv() {
            Ok(Command::DeletePrivateMessages { thread_id }) => assert_eq!(thread_id, "gh-31"),
            other => panic!("Delete did not ask for Perch's messages: {other:?}"),
        }
        assert_eq!(state.confirm_thread.get(), None);
    }

    /// The menu is offered on a thread of GitHub's only while Perch has
    /// put something under it; with nothing of Perch's there, there is
    /// Delete Thread on a card collapsed to its row opens the card, where
    /// the confirmation shows; left shut, the ask would not be seen.
    #[test]
    fn delete_on_a_collapsed_row_opens_the_card_to_ask() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let thread = finding_thread("Look here");
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let card = CardId::Thread(thread.id.clone());
        state.toggle_card(&card);
        assert!(state.is_collapsed(&card));
        let view = collapsed_row(app, state, thread.clone())
            .style(|s| s.width(600.0).height(theme::COLLAPSED_CARD_MENU + 8.0));
        let view = floem::views::Stack::new((view,)).style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        let settle = |harness: &mut HeadlessHarness| {
            for _ in 0..3 {
                harness.rebuild();
                harness.paint();
            }
        };
        settle(&mut harness);
        let center = |harness: &HeadlessHarness, name: &str| {
            find(harness.root_id(), name)
                .unwrap_or_else(|| panic!("no {name}"))
                .get_visual_rect_no_clip()
                .center()
        };
        let dots = center(&harness, "thread-menu");
        harness.pointer_down(dots.x, dots.y);
        settle(&mut harness);
        harness.pointer_up(1.0, 1.0);
        settle(&mut harness);
        let delete = center(&harness, "menu-row:Delete Thread");
        harness.click(delete.x, delete.y);
        settle(&mut harness);
        assert!(!state.is_collapsed(&card), "the card opens to ask");
        assert_eq!(state.confirm_thread.get(), Some(thread.id.clone()));
    }

    /// The menu is offered on a thread of GitHub's only while Perch has
    /// put something under it; with nothing of Perch's there, there is
    /// nothing it could delete.
    #[test]
    fn a_github_thread_has_a_menu_only_while_perch_has_messages_under_it() {
        let root = TestRoot::new();
        let state = ReviewState::new();
        let mut thread = github_thread_with_private_messages();
        let with = thread_menu(state, &thread, theme::THREAD_MENU, || {});
        thread.messages.truncate(1);
        let without = thread_menu(state, &thread, theme::THREAD_MENU, || {});
        let view = floem::views::Stack::vertical((
            with.debug_name("menu-with"),
            without.debug_name("menu-without"),
        ));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let with = find(harness.root_id(), "menu-with").unwrap();
        let without = find(harness.root_id(), "menu-without").unwrap();
        assert_eq!(harness.get_layout_rect(with).height(), theme::THREAD_MENU);
        assert_eq!(harness.get_layout_rect(without).height(), 0.0);
    }

    fn key(key: Key, code: Code, modifiers: Modifiers) -> floem::event::Event {
        floem::event::Event::Key(KeyboardEvent {
            state: KeyState::Down,
            key,
            code,
            location: Default::default(),
            modifiers,
            repeat: false,
            is_composing: false,
        })
    }

    /// Option-Left and Option-Right move the caret a word at a time, as in
    /// any native box, and the box keeps the keyboard through them. Alt
    /// with an arrow is also the key floem walks the focus with, and a
    /// button beside the box used to take it, with the next keystroke.
    /// Off macOS the word keys are Ctrl-Left and Ctrl-Right.
    #[test]
    fn word_arrows_move_the_caret_by_a_word_and_keep_the_keyboard() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        state.open_composer(
            None,
            None,
            "why not now".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let composer = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        // Somewhere for the focus to go on either side, as the window has.
        let button = |label: &'static str| {
            floem::views::Button::new(label).style(|s| s.keyboard_navigable().width(80.0))
        };
        let view =
            Stack::horizontal((button("left"), composer, button("right"))).style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box), "the box took the keyboard");

        let word_key = if cfg!(target_os = "macos") {
            Modifiers::ALT
        } else {
            Modifiers::CONTROL
        };
        let alt = |code: Code, name: NamedKey| key(Key::Named(name), code, word_key);
        let typed = |ch: &str, code: Code| key(Key::Character(ch.into()), code, Modifiers::empty());

        // The draft is typed under, so the caret starts at its end.
        harness.dispatch_event(alt(Code::ArrowLeft, NamedKey::ArrowLeft));
        harness.dispatch_event(typed("X", Code::KeyX));
        harness.rebuild();
        assert_eq!(
            state.composer_draft.get(),
            "why not Xnow",
            "back to the start of the word"
        );
        assert!(
            harness.is_focused(text_box),
            "and the box kept the keyboard"
        );

        harness.dispatch_event(alt(Code::ArrowRight, NamedKey::ArrowRight));
        harness.dispatch_event(typed("Y", Code::KeyY));
        harness.rebuild();
        assert_eq!(
            state.composer_draft.get(),
            "why not XnowY",
            "forward to the end of the word"
        );
        assert!(harness.is_focused(text_box));

        // Three words back is the front, and one more has nowhere to go.
        for _ in 0..4 {
            harness.dispatch_event(alt(Code::ArrowLeft, NamedKey::ArrowLeft));
        }
        harness.dispatch_event(typed("A", Code::KeyA));
        harness.rebuild();
        assert_eq!(state.composer_draft.get(), "Awhy not XnowY");
        assert!(
            harness.is_focused(text_box),
            "the box keeps the keyboard at its front too"
        );
    }

    /// `@` puts up the item's people and the worktree's files under the
    /// caret. Enter takes the pick, a press on a row takes that row, and
    /// Escape puts the list away and leaves the composer open. `#` puts
    /// up the repository's issues and pull requests the same way.
    #[test]
    fn an_at_offers_people_and_files_and_puts_the_pick_in_the_box() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.window_width.set(800.0);
        app.window_height.set(400.0);
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        let comment = |id: u64, user: &str| perch_core::IssueComment {
            id,
            remote_id: None,
            handle: None,
            user: user.into(),
            user_avatar_url: String::new(),
            body: "hi".into(),
            created_at: "2026-09-20T09:00:00Z".parse().unwrap(),
            updated_at: None,
            html_url: String::new(),
            reactions: Default::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        state
            .issue_comments
            .set(Arc::new(vec![comment(1, "cadonna"), comment(2, "agavra")]));
        let entry = |path: &str| perch_git::TreeEntry {
            path: path.into(),
            is_dir: false,
            depth: path.matches('/').count(),
        };
        state
            .tree
            .set(Arc::new(vec![entry("src/lib.rs"), entry("src/client.rs")]));
        state.open_composer(
            None,
            None,
            String::new(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let composer = composer_view(app, state, backend.clone(), composer, ThreadFace::Card);
        let view = Stack::vertical((composer, crate::review::mention::popup(app, state)))
            .style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));

        let typed = |ch: &str| {
            let code = match ch {
                "@" => Code::Digit2,
                _ => Code::KeyA,
            };
            key(Key::Character(ch.into()), code, Modifiers::empty())
        };
        let named = |name: NamedKey, code: Code| key(Key::Named(name), code, Modifiers::empty());
        let shown = || {
            state.mentions.shown.with(|s| {
                s.as_ref().map(|s| {
                    s.suggestions
                        .iter()
                        .map(|s| match s {
                            crate::review::mention::Suggestion::Person(p) => {
                                format!("@{}", p.person.login)
                            }
                            crate::review::mention::Suggestion::File(f) => f.path.clone(),
                            crate::review::mention::Suggestion::Reference(r) => {
                                format!("#{}", r.reference.number)
                            }
                            crate::review::mention::Suggestion::Emoji(e) => {
                                format!(":{}:", e.shortcode)
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
        };

        for ch in ["h", "i", " "] {
            harness.dispatch_event(typed(ch));
        }
        harness.rebuild();
        assert_eq!(shown(), None, "no list without an @");
        harness.dispatch_event(typed("@"));
        harness.rebuild();
        harness.paint();
        assert_eq!(
            shown().unwrap(),
            ["@cadonna", "@agavra"],
            "the item's people; nothing is open or changed, so no files yet"
        );
        // Under the @, inside the window.
        let list = find_mention_row(&harness, "mentions").get_visual_rect_no_clip();
        let text = text_box.get_visual_rect_no_clip();
        assert!(
            list.y0 > text.y0 && list.x0 > text.x0 + 10.0,
            "{list:?} {text:?}"
        );
        assert!(list.x1 <= 800.0 && list.y1 <= 400.0, "{list:?}");
        assert!(
            commands.try_recv().is_err(),
            "nothing typed is not asked of GitHub"
        );

        // Letters ask GitHub once typing rests, about the last of them;
        // meanwhile the list has who matches here, then the files.
        harness.dispatch_event(typed("c"));
        harness.dispatch_event(typed("a"));
        harness.rebuild();
        assert!(
            commands.try_recv().is_err(),
            "nothing is asked while typing"
        );
        let ask = |query: &str| crate::review::mention::Ask {
            item_id: "item-1".into(),
            repo: "acme/repo".parse().unwrap(),
            trigger: crate::review::mention::Trigger::At,
            query: query.into(),
        };
        // The timer for `c` finds typing moved on, and asks nothing.
        state.mentions.ask_if_waiting(&backend, &ask("c"));
        assert!(
            commands.try_recv().is_err(),
            "a query typed through is not asked"
        );
        harness.dispatch_event(named(NamedKey::Backspace, Code::Backspace));
        harness.rebuild();
        state.mentions.ask_if_waiting(&backend, &ask("c"));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::MentionableUsers { item_id, repo, query })
                if item_id == "item-1" && repo.display_name() == "acme/repo" && query == "c"
        ));
        assert_eq!(
            shown().unwrap(),
            ["@cadonna", "src/client.rs", "src/lib.rs"]
        );

        // GitHub's answer joins the list after the item's own.
        state.mentions.install(
            "c".into(),
            vec![
                perch_core::MentionableUser {
                    mention_username: None,
                    bitbucket_account: None,
                    login: "calavera".into(),
                    name: Some("David Calavera".into()),
                    avatar_url: String::new(),
                },
                perch_core::MentionableUser {
                    mention_username: None,
                    bitbucket_account: None,
                    login: "cadonna".into(),
                    name: Some("Bruno Cadonna".into()),
                    avatar_url: String::new(),
                },
            ],
        );
        harness.rebuild();
        assert_eq!(
            shown().unwrap(),
            ["@cadonna", "@calavera", "src/client.rs", "src/lib.rs"]
        );

        // Down to calavera, and Enter puts them in the box, where the
        // list goes away.
        harness.dispatch_event(named(NamedKey::ArrowDown, Code::ArrowDown));
        assert_eq!(state.mentions.selected.get(), 1);
        harness.dispatch_event(named(NamedKey::Enter, Code::Enter));
        harness.rebuild();
        assert_eq!(state.composer_draft.get(), "hi @calavera ");
        assert_eq!(shown(), None);

        // A path goes to an agent as `@path`; a press on its row takes it.
        for ch in ["@", "l", "i", "b"] {
            harness.dispatch_event(typed(ch));
        }
        harness.rebuild();
        harness.paint();
        assert_eq!(shown().unwrap(), ["src/lib.rs"]);
        let row = find_mention_row(&harness, "mention-row:src/lib.rs");
        let at = harness.get_layout_rect(row);
        assert!(at.width() > 0.0, "the row is drawn");
        let centre = row.get_visual_rect_no_clip().center();
        harness.click(centre.x, centre.y);
        harness.rebuild();
        assert_eq!(state.composer_draft.get(), "hi @calavera @src/lib.rs ");
        assert_eq!(shown(), None);
        assert!(
            harness.is_focused(text_box),
            "the box has the keyboard back"
        );

        // Escape puts the list away, not the composer, and it stays away
        // for this @ as more is typed.
        harness.dispatch_event(typed("@"));
        harness.rebuild();
        assert!(shown().is_some());
        harness.dispatch_event(named(NamedKey::Escape, Code::Escape));
        harness.rebuild();
        assert_eq!(shown(), None);
        assert!(state.composer.get().is_some(), "the composer is still open");
        harness.dispatch_event(typed("a"));
        harness.rebuild();
        assert_eq!(shown(), None);

        // `#` offers the repository's issues and pull requests: the recent
        // ones GitHub lists for nothing typed, then those the digits or
        // the letters name. Enter puts in the number.
        harness.dispatch_event(typed(" "));
        harness.dispatch_event(typed("#"));
        harness.rebuild();
        assert_eq!(shown(), None, "nothing until GitHub answers");
        state.mentions.ask_if_waiting(
            &backend,
            &crate::review::mention::Ask {
                trigger: crate::review::mention::Trigger::Hash,
                ..ask("")
            },
        );
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::IssueReferences { item_id, repo, query, merge_requests: false })
                if item_id == "item-1" && repo.display_name() == "acme/repo" && query.is_empty()
        ));
        let reference = |number: u64, title: &str| perch_core::IssueReference {
            number,
            title: title.into(),
            state: perch_core::SubjectState::PrOpen,
        };
        state.mentions.install_references(
            false,
            String::new(),
            vec![
                reference(634, "Add RFC for CDC"),
                reference(1794, "RFC 0029"),
                reference(1380, "Pluggable filter"),
            ],
        );
        harness.rebuild();
        harness.paint();
        assert_eq!(shown().unwrap(), ["#634", "#1794", "#1380"]);
        let row = find_mention_row(&harness, "mention-row:#634");
        assert!(
            harness.get_layout_rect(row).width() > 0.0,
            "the row is drawn"
        );
        harness.dispatch_event(typed("6"));
        harness.rebuild();
        assert_eq!(shown().unwrap(), ["#634"]);
        harness.dispatch_event(named(NamedKey::Enter, Code::Enter));
        harness.rebuild();
        assert_eq!(
            state.composer_draft.get(),
            "hi @calavera @src/lib.rs @a #634 "
        );
        assert_eq!(shown(), None);

        // `:` and a letter offer emoji by their shortcodes, and nothing is
        // asked of GitHub. Enter puts in the emoji.
        harness.dispatch_event(typed(":"));
        harness.rebuild();
        assert_eq!(shown(), None, "nothing until a letter");
        for ch in ["f", "i", "r"] {
            harness.dispatch_event(typed(ch));
        }
        harness.rebuild();
        harness.paint();
        assert_eq!(shown().unwrap()[0], ":fire:");
        let row = find_mention_row(&harness, "mention-row::fire:");
        assert!(
            harness.get_layout_rect(row).width() > 0.0,
            "the row is drawn"
        );
        harness.dispatch_event(named(NamedKey::Enter, Code::Enter));
        harness.rebuild();
        assert_eq!(
            state.composer_draft.get(),
            "hi @calavera @src/lib.rs @a #634 🔥 "
        );
        assert_eq!(shown(), None);
        assert!(commands.try_recv().is_err(), "nothing asked of GitHub");
    }

    fn find_mention_row(harness: &HeadlessHarness, name: &str) -> floem::ViewId {
        fn walk(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
            if id.debug_name().contains(name) {
                return Some(id);
            }
            id.children().into_iter().find_map(|c| walk(c, name))
        }
        walk(harness.root_id(), name).expect("the row is in the tree")
    }

    #[test]
    fn a_fresh_composer_starts_on_a_model_that_is_offered() {
        use perch_agent::{Backend, Effort};
        let mut agent = perch_core::AgentConfig {
            model: "sonnet".into(),
            effort: "ultra".into(),
            ..Default::default()
        };
        assert_eq!(
            default_choice(&agent),
            (Backend::ClaudeCode, "sonnet".to_string(), Effort::Ultra)
        );

        // Claude Code is not installed: its aliases are gone, and Codex is.
        agent.models.clear();
        agent.codex.models = vec!["gpt-5.5".into(), "gpt-6-astra".into()];
        agent.codex.effort = "ultra".into();
        agent.codex.efforts.insert(
            "gpt-5.5".into(),
            ["low", "xhigh"].map(String::from).to_vec(),
        );
        assert_eq!(
            default_choice(&agent),
            (Backend::Codex, "gpt-5.5".to_string(), Effort::XHigh)
        );

        // Nothing at all: config's choice stands, and the run will say so.
        agent.codex.models.clear();
        assert_eq!(
            default_choice(&agent),
            (Backend::ClaudeCode, "sonnet".to_string(), Effort::Ultra)
        );
    }

    #[test]
    fn picking_a_model_without_the_effort_drops_to_the_highest_it_takes() {
        use perch_agent::Effort;
        let mut agent = perch_core::AgentConfig::default();
        agent.codex.efforts.insert(
            "gpt-5.5".into(),
            ["low", "medium", "high", "xhigh"]
                .map(String::from)
                .to_vec(),
        );
        agent
            .codex
            .efforts
            .insert("odd".into(), vec!["medium".into()]);
        assert_eq!(
            nearest_effort(
                &agent,
                perch_agent::Backend::Codex,
                "gpt-5.5",
                Effort::Ultra
            ),
            Effort::XHigh
        );
        assert_eq!(
            nearest_effort(&agent, perch_agent::Backend::Codex, "gpt-5.5", Effort::High),
            Effort::High,
            "a level it takes is kept"
        );
        assert_eq!(
            nearest_effort(&agent, perch_agent::Backend::Codex, "odd", Effort::Low),
            Effort::Medium,
            "even upward, to the one it has"
        );
        assert_eq!(
            nearest_effort(
                &agent,
                perch_agent::Backend::ClaudeCode,
                "sonnet",
                Effort::Ultra
            ),
            Effort::Ultra,
            "no catalog, no doubt"
        );
    }

    #[test]
    fn the_picker_lists_claude_then_codex_and_each_model_knows_its_backend() {
        use perch_agent::Backend;
        let agent = perch_core::AgentConfig {
            models: vec!["opus".into(), "sonnet".into()],
            codex: perch_core::CodexConfig {
                binary: "codex".into(),
                models: vec!["gpt-5.6-sol".into()],
                ..Default::default()
            },
            ..perch_core::AgentConfig::default()
        };
        assert_eq!(
            model_groups(&agent),
            vec![
                vec![
                    (Backend::ClaudeCode, "opus".to_string()),
                    (Backend::ClaudeCode, "sonnet".to_string())
                ],
                vec![(Backend::Codex, "gpt-5.6-sol".to_string())],
            ]
        );

        let claude_only = perch_core::AgentConfig {
            models: vec!["sonnet".into()],
            ..perch_core::AgentConfig::default()
        };
        assert_eq!(
            model_groups(&claude_only),
            vec![vec![(Backend::ClaudeCode, "sonnet".to_string())]],
            "no separator without Codex"
        );

        let shared = perch_core::AgentConfig {
            models: vec!["shared".into()],
            codex: perch_core::CodexConfig {
                binary: "codex".into(),
                models: vec!["shared".into()],
                ..Default::default()
            },
            ..perch_core::AgentConfig::default()
        };
        assert_eq!(
            model_groups(&shared),
            vec![vec![(Backend::ClaudeCode, "shared".to_string())]],
            "name-only settings use implicit routing and deduplicate shared model names"
        );
    }

    /// Claude's aliases, Codex's catalog in its own order, and one Gemini
    /// model, as the screenshot that asked for families had them.
    fn versioned_agent() -> perch_core::AgentConfig {
        perch_core::AgentConfig {
            models: vec!["opus".into(), "sonnet".into()],
            codex: perch_core::CodexConfig {
                binary: "codex".into(),
                models: [
                    "gpt-6.1-sol",
                    "gpt-6-astra",
                    "gpt-5.6-sol",
                    "gpt-6-sol",
                    "gpt-5.6-luna",
                    "gpt-6-luna",
                ]
                .map(String::from)
                .to_vec(),
                ..Default::default()
            },
            ..perch_core::AgentConfig::default()
        }
    }

    #[test]
    fn a_model_splits_into_its_family_and_its_version() {
        let family = |m: &str| {
            let (family, version) = model_family(m);
            format!("{family}|{version}")
        };
        assert_eq!(family("gpt-6.1-sol"), "Sol|6.1");
        assert_eq!(family("gpt-6-astra"), "Astra|6");
        assert_eq!(family("opus"), "Opus|");
        assert_eq!(family("claude-opus-5-5"), "Opus|5.5");
        assert_eq!(family("gpt-5.5"), "GPT|5.5");
        assert_eq!(family("o3"), "o3|");
    }

    #[test]
    fn the_picker_lists_families_under_their_makers_newest_version_first() {
        use perch_agent::Backend;
        let agent = versioned_agent();
        let sections = model_sections(&agent);
        let names = |at: usize| {
            sections[at]
                .1
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(sections[0].0, Backend::ClaudeCode);
        assert_eq!(names(0), ["Opus", "Sonnet"]);
        assert_eq!(sections[1].0, Backend::Codex);
        assert_eq!(names(1), ["Sol", "Astra", "Luna"]);
        let sol = ["gpt-6.1-sol", "gpt-6-sol", "gpt-5.6-sol"]
            .map(|m| (Backend::Codex, m.to_string()))
            .to_vec();
        assert_eq!(sections[1].1[0].versions, sol);

        // An alias beside a pinned id of the same family is the newest.
        let pinned = perch_core::AgentConfig {
            models: vec!["claude-opus-5-5".into(), "opus".into()],
            ..perch_core::AgentConfig::default()
        };
        assert_eq!(
            model_sections(&pinned)[0].1[0].versions,
            [
                (Backend::ClaudeCode, "opus".to_string()),
                (Backend::ClaudeCode, "claude-opus-5-5".to_string())
            ]
        );
    }

    #[test]
    fn shared_models_keep_the_picked_cli_for_speed_effort_and_draft_commands() {
        use crate::backend::Command;
        use perch_agent::{Backend as Cli, Effort};
        let mut agent = perch_core::AgentConfig {
            models: vec!["shared".into(), "shared (Fast)".into()],
            ..Default::default()
        };
        agent.codex.models = agent.models.clone();
        agent
            .codex
            .efforts
            .insert("shared".into(), vec!["low".into(), "high".into()]);
        let chosen = Rc::new(std::cell::RefCell::new((
            Cli::ClaudeCode,
            "shared (Fast)".to_owned(),
            Effort::Ultra,
        )));
        let menu = || {
            let (backend, model, effort) = chosen.borrow().clone();
            let picked = chosen.clone();
            agent_menu(
                &agent,
                Some((backend, &model)),
                effort,
                true,
                move |cli, name, level| *picked.borrow_mut() = (cli, name, level),
            )
        };
        let from_claude = menu();
        assert_eq!(
            from_claude.submenu_named("Claude").unwrap().outline(),
            ["✓ Shared"]
        );
        assert_eq!(
            from_claude.submenu_named("Codex").unwrap().outline(),
            ["Shared"]
        );
        from_claude.submenu_named("Codex").unwrap().choose("Shared");
        assert_eq!(
            *chosen.borrow(),
            (Cli::Codex, "shared".into(), Effort::High)
        );
        let from_codex = menu();
        assert_eq!(
            from_codex.submenu_named("Claude").unwrap().outline(),
            ["Shared"]
        );
        assert_eq!(
            from_codex.submenu_named("Codex").unwrap().outline(),
            ["✓ Shared"]
        );
        from_codex.submenu_named("Speed").unwrap().choose("Fast");
        assert_eq!(
            *chosen.borrow(),
            (Cli::Codex, "shared (Fast)".into(), Effort::High)
        );
        let fast = menu();
        assert_eq!(
            fast.submenu_named("Effort").unwrap().outline(),
            ["Low", "✓ High"]
        );
        fast.submenu_named("Effort").unwrap().choose("Low");
        assert_eq!(
            *chosen.borrow(),
            (Cli::Codex, "shared (Fast)".into(), Effort::Low)
        );
        let (backend, mut commands) = crate::backend::Backend::recording();
        backend.write_issue_draft("issue", chosen.borrow().clone());
        assert!(
            matches!(commands.try_recv().unwrap(), Command::WriteIssueDraft {
            backend: Cli::Codex, model, effort: Effort::Low, ..
        } if model == "shared (Fast)")
        );
    }

    #[test]
    fn one_menu_picks_the_model_the_effort_and_the_older_versions() {
        use perch_agent::{Backend, Effort};
        let mut agent = versioned_agent();
        agent
            .codex
            .efforts
            .insert("gpt-5.6-sol".into(), vec!["low".into(), "medium".into()]);
        let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let pick = {
            let picked = picked.clone();
            move |backend: Backend, model: String, effort: Effort| {
                picked
                    .borrow_mut()
                    .push(format!("{} {model} {}", backend.name(), effort.name()))
            }
        };

        let menu = agent_menu(
            &agent,
            Some((Backend::Codex, "gpt-6-luna")),
            Effort::High,
            true,
            pick.clone(),
        );
        assert_eq!(menu.outline(), ["Claude ▸", "Codex ▸", "—", "Effort ▸"]);
        let claude = menu.submenu_named("Claude").unwrap();
        assert_eq!(
            claude.outline(),
            ["Opus", "Sonnet"],
            "Claude has nothing older, so no line"
        );
        let codex = menu.submenu_named("Codex").unwrap();
        assert_eq!(
            codex.outline(),
            [
                "Sol 6.1",
                "Astra 6",
                "✓ Luna 6",
                "—",
                "Sol 6",
                "Sol 5.6",
                "Luna 5.6"
            ]
        );
        let effort = menu.submenu_named("Effort").unwrap();
        assert_eq!(
            effort.outline(),
            ["Low", "Medium", "✓ High", "XHigh", "Max", "Ultra"]
        );

        codex.choose("Sol 6.1");
        effort.choose("Low");
        // A model keeps the effort, or the highest it takes.
        codex.choose("Sol 5.6");
        claude.choose("Opus");
        assert_eq!(
            *picked.borrow(),
            [
                "codex gpt-6.1-sol high",
                "codex gpt-6-luna low",
                "codex gpt-5.6-sol medium",
                "claude-code opus high"
            ]
        );

        // The older version is checked and only its supported efforts appear.
        let menu = agent_menu(
            &agent,
            Some((Backend::Codex, "gpt-5.6-sol")),
            Effort::Medium,
            true,
            pick.clone(),
        );
        assert_eq!(
            menu.submenu_named("Codex").unwrap().outline()[5],
            "✓ Sol 5.6"
        );
        assert_eq!(
            menu.submenu_named("Effort").unwrap().outline(),
            ["Low", "✓ Medium"]
        );

        agent.codex.models.push("gpt-6-luna (Fast)".into());
        agent.codex.models.push("gpt-6-luna (Ultrafast)".into());
        let menu = agent_menu(
            &agent,
            Some((Backend::Codex, "gpt-6-luna (Fast)")),
            Effort::High,
            true,
            pick.clone(),
        );
        assert_eq!(
            menu.outline(),
            ["Claude ▸", "Codex ▸", "—", "Speed ▸", "Effort ▸"]
        );
        let speed = menu.submenu_named("Speed").unwrap();
        assert_eq!(speed.outline(), ["Default", "✓ Fast", "Ultrafast"]);
        speed.choose("Ultrafast");
        assert_eq!(
            picked.borrow().last().unwrap(),
            "codex gpt-6-luna (Ultrafast) high"
        );
        speed.choose("Default");
        assert_eq!(picked.borrow().last().unwrap(), "codex gpt-6-luna high");
        // Re-selecting the checked base model keeps its active speed.
        menu.submenu_named("Codex").unwrap().choose("Luna 6");
        assert_eq!(
            picked.borrow().last().unwrap(),
            "codex gpt-6-luna (Fast) high"
        );
        // Switching to a different model starts on its default speed.
        menu.submenu_named("Codex").unwrap().choose("Sol 6.1");
        assert_eq!(picked.borrow().last().unwrap(), "codex gpt-6.1-sol high");

        // A model without advertised speed tiers omits the Speed submenu.
        let no_speed = agent_menu(
            &agent,
            Some((Backend::ClaudeCode, "opus")),
            Effort::High,
            true,
            pick.clone(),
        );
        assert_eq!(no_speed.outline(), ["Claude ▸", "Codex ▸", "—", "Effort ▸"]);

        // Pinning only a speed-suffixed model without its base still shows it
        // in the maker submenu and omits a broken Default option.
        let mut pinned_fast_only = perch_core::AgentConfig {
            models: vec!["opus (Fast)".into()],
            ..perch_core::AgentConfig::default()
        };
        pinned_fast_only.codex.models.clear();
        let pinned_menu = agent_menu(
            &pinned_fast_only,
            Some((Backend::ClaudeCode, "opus (Fast)")),
            Effort::High,
            true,
            pick.clone(),
        );
        assert_eq!(pinned_menu.outline(), ["Claude ▸", "—", "Effort ▸"]);
        assert_eq!(
            pinned_menu.submenu_named("Claude").unwrap().outline(),
            ["✓ Opus (Fast)"]
        );

        // GitHub has no effort, but the reader can still pick a model.
        let github = agent_menu(&agent, None, Effort::High, true, pick.clone());
        assert_eq!(github.outline(), ["Claude ▸", "Codex ▸"]);
        // A busy draft writer disables the whole menu.
        let locked = agent_menu(
            &agent,
            Some((Backend::Codex, "gpt-6-luna")),
            Effort::High,
            false,
            pick.clone(),
        );
        assert_eq!(
            locked.outline(),
            ["(Claude ▸)", "(Codex ▸)", "—", "(Speed ▸)", "(Effort ▸)"]
        );

        // A model with no configurable efforts (e.g. Pro Orchestrator) omits Effort.
        agent.gemini.models = vec![
            "gemini-pro-orchestrator-neon".into(),
            "gemini-4-neon".into(),
        ];
        agent
            .gemini
            .efforts
            .insert("gemini-pro-orchestrator-neon".into(), Vec::new());
        agent.gemini.efforts.insert(
            "gemini-4-neon".into(),
            ["low", "medium", "high"].map(String::from).to_vec(),
        );
        let orch_menu = agent_menu(
            &agent,
            Some((Backend::Gemini, "gemini-pro-orchestrator-neon")),
            Effort::Medium,
            true,
            pick.clone(),
        );
        assert_eq!(orch_menu.outline(), ["Claude ▸", "Codex ▸", "Gemini ▸"]);
        let neon_menu = agent_menu(
            &agent,
            Some((Backend::Gemini, "gemini-4-neon")),
            Effort::High,
            true,
            pick,
        );
        assert_eq!(
            neon_menu.outline(),
            ["Claude ▸", "Codex ▸", "Gemini ▸", "—", "Effort ▸"]
        );
    }

    #[test]
    fn the_destination_menu_lines_up_agent_and_github_marks_before_the_names() {
        let root = TestRoot::new();
        let app = AppState::new();
        let mut agent = versioned_agent();
        agent.gemini.models = vec!["gemini-4-neon".into()];
        agent.opencode.models = vec!["provider/model".into()];
        app.agent.set(agent);
        let state = state_with_pull_request();
        state.open_composer(None, None, String::new(), sonnet_medium());
        let view = Stack::horizontal((agent_picker(app, state),));
        let mut ui = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        ui.rebuild();
        ui.paint();
        click(&mut ui, "composer-destination");

        let rows =
            perch_agent::Backend::ALL.map(|backend| (backend.label(), SidebarIcon::Agent(backend)));
        let effort = find(ui.root_id(), "menu-row:Effort").unwrap();
        let left = find(effort, "Label: \"Effort\"")
            .unwrap()
            .get_visual_rect_no_clip()
            .x0;
        for (label, icon) in rows.into_iter().chain([("GitHub", SidebarIcon::GitHub)]) {
            let row = find(ui.root_id(), &format!("menu-row:{label}")).unwrap();
            let mark = find(row, &format!("menu-icon:{icon:?}"))
                .unwrap()
                .get_visual_rect_no_clip();
            let name = find(row, &format!("Label: {label:?}"))
                .unwrap()
                .get_visual_rect_no_clip();
            assert!(!mark.is_zero_area() && mark.x1 < name.x0, "{label}");
            assert_eq!(name.x0, left, "{label}");
        }

        click(&mut ui, "menu-row:GitHub");
        click(&mut ui, "composer-destination");
        assert!(shown(&ui, "menu-check:GitHub"));
        assert!(shown(&ui, "menu-icon:GitHub"));
        ui.dispatch_event(escape());
        ui.rebuild();

        let mut mr = pull();
        mr.repo = "gitlab.com/group/project".parse().unwrap();
        state.pull_request.set(Some(Arc::new(mr)));
        ui.rebuild();
        click(&mut ui, "composer-destination");
        assert!(shown(&ui, "menu-row:GitLab"));
        assert!(!shown(&ui, "menu-icon:GitHub"));
    }

    /// One button holds the model and the effort, the effort in grey,
    /// and the effort is picked from its submenu.
    #[test]
    fn the_agent_button_names_the_model_and_the_effort() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.agent.set(versioned_agent());
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        state.open_composer(
            None,
            None,
            "why?".into(),
            (
                perch_agent::Backend::Codex,
                "gpt-6.1-sol".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let button = find(harness.root_id(), "composer-destination").unwrap();
        assert!(find(button, "Label: \"Sol 6.1\"").is_some());
        assert!(find(button, "Label: \"Medium\"").is_some());

        let click = |harness: &mut HeadlessHarness, name: &str| {
            let at = find(harness.root_id(), name)
                .unwrap_or_else(|| panic!("no {name}"))
                .get_visual_rect_no_clip()
                .center();
            harness.click(at.x, at.y);
            harness.rebuild();
            harness.paint();
        };
        click(&mut harness, "composer-destination");
        assert!(crate::ui::menu::is_open());
        click(&mut harness, "menu-row:Effort");
        click(&mut harness, "menu-row:High");
        assert!(!crate::ui::menu::is_open());
        assert_eq!(
            state
                .composer
                .get()
                .and_then(|c| c.destination.agent_choice()),
            Some((
                perch_agent::Backend::Codex,
                "gpt-6.1-sol".to_string(),
                perch_agent::Effort::High
            ))
        );
        // The footer is built again after a pick.
        let button = find(harness.root_id(), "composer-destination").unwrap();
        assert!(find(button, "Label: \"High\"").is_some());

        // Switching to a model with no effort levels hides the effort label on the face.
        let mut agent = versioned_agent();
        agent.gemini.models = vec!["gemini-pro-orchestrator-neon".into()];
        agent
            .gemini
            .efforts
            .insert("gemini-pro-orchestrator-neon".into(), Vec::new());
        app.agent.set(agent);
        state.set_destination(Destination::Agent {
            backend: perch_agent::Backend::Gemini,
            model: "gemini-pro-orchestrator-neon".into(),
            effort: perch_agent::Effort::Medium,
        });
        harness.rebuild();
        harness.paint();
        let button = find(harness.root_id(), "composer-destination").unwrap();
        assert!(find(button, "Label: \"Pro Orchestrator Neon\"").is_some());
        let effort_label = find(button, "Label: \"\"").unwrap();
        assert!(effort_label.is_hidden());
    }

    fn sonnet_medium() -> AgentChoice {
        (
            perch_agent::Backend::ClaudeCode,
            "sonnet".into(),
            perch_agent::Effort::Medium,
        )
    }

    /// The reader's question under the pull request, as `a` opens it.
    fn state_with_item() -> ReviewState {
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        state
    }

    /// `a` on a selection opens the composer on the lines, on an agent.
    /// Picking GitHub turns the send into Add to review, takes the effort
    /// picker away, and sending asks the backend to keep a draft on those
    /// lines with no thread; the face remembers, so the next composer on
    /// lines opens on GitHub. On lines of a branch, or of a pull request
    /// no longer open, GitHub is not offered and the composer opens on an
    /// agent whatever the face remembers: a draft there could never post.
    #[test]
    fn a_composer_on_lines_sent_to_github_keeps_a_draft_with_the_anchor_and_no_thread() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let anchor = perch_core::Anchor {
            path: "src/x.rs".into(),
            start_line: 7,
            line: 8,
            side: perch_core::Side::Right,
            commit_sha: "h".into(),
        };
        state.open_composer(None, Some(anchor.clone()), "please".into(), sonnet_medium());
        let composer = state.composer.get().unwrap();
        assert_eq!(composer.destination, Destination::agent(sonnet_medium()));
        assert!(state.github_offered(&composer));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Send\"").is_some());
        assert!(
            find(root_id, "Label: \"Medium\"").is_some(),
            "the effort picker"
        );

        // As the picker's GitHub entry does.
        state.composer.update(|c| {
            if let Some(c) = c {
                c.destination = Destination::GitHub;
            }
        });
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Add to review\"").is_some());
        assert!(find(root_id, "Label: \"GitHub\"").is_some());
        assert!(
            find(root_id, "Label: \"Medium\"").is_none(),
            "no effort for GitHub"
        );
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box), "the flip kept the keyboard");

        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        match commands.try_recv() {
            Ok(Command::SaveDraft {
                item_id,
                thread_id,
                anchor: on,
                body,
                editing,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(thread_id, None);
                assert_eq!(on, Some(anchor.clone()));
                assert_eq!(body, "please");
                assert_eq!(editing, None);
            }
            other => panic!("Cmd-Enter did not keep a draft: {other:?}"),
        }
        assert!(
            state.composer.get().is_none(),
            "sending closes the composer"
        );
        assert_eq!(
            state.last_destination[ThreadFace::Card.index()].get(),
            Some(Destination::GitHub)
        );
        assert_eq!(state.agent_last.get(), None, "no agent was sent to");

        state.open_composer(None, Some(anchor.clone()), String::new(), sonnet_medium());
        assert_eq!(
            state.composer.get().unwrap().destination,
            Destination::GitHub
        );
        state.open_composer(None, None, String::new(), sonnet_medium());
        assert_eq!(
            state.composer.get().unwrap().destination,
            Destination::agent(sonnet_medium()),
            "about the item as a whole, an agent"
        );

        // A branch: no review to add to.
        state.pull_request.set(None);
        state.open_composer(None, Some(anchor.clone()), String::new(), sonnet_medium());
        let composer = state.composer.get().unwrap();
        assert!(!state.github_offered(&composer), "a branch takes no draft");
        assert_eq!(composer.destination, Destination::agent(sonnet_medium()));

        // A pull request that was closed: the same.
        let mut closed = pull();
        closed.state = "closed".into();
        closed.closed_at = Some("2026-09-20T10:00:00Z".parse().unwrap());
        state.pull_request.set(Some(Arc::new(closed)));
        state.open_composer(None, Some(anchor), String::new(), sonnet_medium());
        let composer = state.composer.get().unwrap();
        assert!(
            !state.github_offered(&composer),
            "a closed pull request takes no draft"
        );
        assert_eq!(composer.destination, Destination::agent(sonnet_medium()));
        state.open_composer(Some("gh-31".into()), None, String::new(), sonnet_medium());
        assert!(
            !state.github_offered(&state.composer.get().unwrap()),
            "a missing thread has no reply target"
        );
    }

    #[test]
    fn a_merged_pull_request_still_takes_inline_replies() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut merged = pull();
        merged.state = "closed".into();
        merged.merged = true;
        state.pull_request.set(Some(Arc::new(merged)));
        let thread = resolvable_thread(false);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        state.open_composer(
            Some(thread.id.clone()),
            thread.anchor.clone(),
            "I'll follow up".into(),
            sonnet_medium(),
        );
        assert_eq!(
            state.composer.get().unwrap().destination,
            Destination::GitHub
        );

        // The picker can also switch back to GitHub from an agent.
        state.set_destination(Destination::agent(sonnet_medium()));
        let (backend, mut commands) = Backend::recording();
        let composer = state.composer.get().unwrap();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Inline);
        let mut ui = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        ui.rebuild();
        ui.paint();
        click(&mut ui, "composer-destination");
        click(&mut ui, "menu-row:GitHub");
        assert!(shown(&ui, "Label: \"Reply\""));
        click(&mut ui, "composer-send");
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::ReplyToThread { thread_id, body, .. })
                if thread_id == thread.id && body == "I'll follow up"
        ));
    }

    #[test]
    fn single_line_forges_preserve_the_selection_when_switching_back_to_an_agent() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request().with_forges(app);
        app.apply(crate::backend::Event::Forges(
            perch_forge::ForgeSnapshot::empty(),
        ));
        let mut item = (*state.item.get().unwrap()).clone();
        item.checkout = Some(perch_core::ItemCheckout {
            branch: "feature".into(),
            base_ref: "main".into(),
            head_sha: "h".into(),
            path: "/tmp/nowhere".into(),
            owned: false,
            on_disk: true,
            churn: None,
            last_seen_head: None,
            divergence: None,
            source: None,
        });
        state.item.set(Some(Arc::new(item)));
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nb\nc\n".into(),
            "a\nb\nc\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.files.update(|m| {
            m.insert(file.path.clone(), Arc::new(file));
        });
        state.active.set(Some("src/x.rs".into()));
        state.selection.set(Some((0, 2)));
        let anchor = state.anchor_from_selection().unwrap();
        assert_eq!((anchor.start_line, anchor.line), (1, 3));
        let mut thread = finding_thread("review these lines");
        thread.anchor = Some(anchor.clone());
        let thread_id = thread.id.clone();
        state.comment_threads.set(Arc::new(vec![thread]));
        state.open_composer(
            Some(thread_id),
            Some(anchor.clone()),
            "please".into(),
            sonnet_medium(),
        );
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut ui = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        ui.rebuild();
        state.set_destination(Destination::GitHub);
        ui.rebuild();
        ui.paint();
        assert!(shown(&ui, "This forge will attach the comment to line 3."));
        state.set_destination(Destination::agent(sonnet_medium()));
        ui.rebuild();
        assert_eq!(
            composer_anchor(state, &state.composer.get().unwrap()),
            Some(anchor)
        );
        state.set_destination(Destination::GitHub);
        ui.rebuild();
        ui.dispatch_event(enter(crate::ui::OS_MOD));
        assert!(
            matches!(commands.try_recv(), Ok(Command::SaveDraft {thread_id: None, anchor: Some(a), ..}) if a.start_line == 3 && a.line == 3)
        );
    }

    /// On a branch with no pull request, a message that is only a
    /// suggestion goes into the file rather than to the agent, over the
    /// lines the composer is on, and the composer is still until the
    /// backend answers. Words beside it send it to the agent as before.
    #[test]
    fn a_suggestion_on_a_branch_applies_to_the_file() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let file = crate::backend::build_loaded_file(
            "src/x.rs".into(),
            "a\nb\nc\n".into(),
            "a\nb\nc\n".into(),
            Some(perch_git::ChangeStatus::Modified),
            false,
            perch_git::Scope::Branch,
            String::new(),
        );
        state.files.update(|m| {
            m.insert("src/x.rs".into(), Arc::new(file));
        });
        let anchor = perch_core::Anchor {
            path: "src/x.rs".into(),
            start_line: 2,
            line: 2,
            side: perch_core::Side::Right,
            commit_sha: "h".into(),
        };
        let suggestion = "```suggestion\nB\n```";
        state.open_composer(
            None,
            Some(anchor.clone()),
            suggestion.into(),
            sonnet_medium(),
        );
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        let token = match commands.try_recv() {
            Ok(Command::ApplySuggestion {
                item_id,
                token,
                path,
                original,
                lines,
                ..
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(path, "src/x.rs");
                assert_eq!(
                    original,
                    crate::review::suggestion::Original {
                        first: 2,
                        lines: vec!["b".into()]
                    }
                );
                assert_eq!(lines, vec!["B".to_string()]);
                token
            }
            other => panic!("the suggestion was not applied: {other:?}"),
        };
        assert!(state.composer.get().is_some(), "still until the answer");
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Applying\u{2026}\"").is_some());
        state.settle_issue_comment(token, Ok(()));
        assert!(state.composer.get().is_none(), "applied, the composer goes");

        let root = TestRoot::new();
        state.open_composer(
            None,
            Some(anchor),
            format!("why not?\n{suggestion}"),
            sonnet_medium(),
        );
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        assert!(matches!(commands.try_recv(), Ok(Command::Ask { .. })));
    }

    /// Over a past review, a draft said after it ended carries After
    /// Review #N in its byline, not in its text: edit opens on the words
    /// alone, so saving never writes the mark into the draft (issue 11).
    #[test]
    fn a_draft_after_a_past_review_is_marked_in_its_byline_not_its_text() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages.truncate(1);
        let said = thread.messages[0].created_at;
        let mut draft = thread.messages[0].clone();
        draft.id = "d1".into();
        draft.author = Author::User;
        draft.remote_id = None;
        draft.body = "I will fix it".into();
        draft.created_at = said + jiff::SignedDuration::from_hours(1);
        thread.messages.push(draft);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let ended = said + jiff::SignedDuration::from_mins(1);
        state
            .historical_review
            .set(Some(crate::review::model::ReviewGroupSummary {
                group: perch_core::ReviewGroup {
                    id: "group-1".into(),
                    item_id: "item-1".into(),
                    snapshot_id: "snapshot-1".into(),
                    number: 1,
                    status: perch_core::ReviewGroupStatus::Completed,
                    new_findings: 0,
                    still_present: 0,
                    verified_fixed: 0,
                    not_verified: 0,
                    created_at: said,
                    started_at: Some(said),
                    ended_at: Some(ended),
                    instructions: None,
                },
                snapshot: perch_core::ReviewSnapshot {
                    id: "snapshot-1".into(),
                    item_id: "item-1".into(),
                    repository: "slatedb/slatedb".into(),
                    branch_label: None,
                    requested_base_ref: "main".into(),
                    base_tip_sha: "base".into(),
                    merge_base_sha: "base".into(),
                    head_sha: "head".into(),
                    dirty_edits_excluded: false,
                    retention_key: "snapshot-1".into(),
                    retained_ref: None,
                    manifest_path: None,
                    diff_path: None,
                    created_at: said,
                    worktree_parent_sha: None,
                },
                attempts: Vec::new(),
            }));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        let shown = find_all(root_id, "after-review")
            .into_iter()
            .filter(|id| harness.get_layout_rect(*id).width() > 0.0)
            .count();
        assert_eq!(shown, 1, "only the draft came after the review");
        assert!(find(root_id, "Label: \"After Review #1\"").is_some());

        let draft = find(root_id, "draft-message").expect("the draft");
        cards::more::pick(&mut harness, draft, "Edit");
        assert_eq!(state.composer_draft.get(), "I will fix it");

        // Back on the live item, the mark goes.
        state.composer.set(None);
        state.clear_historical_review();
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find_all(root_id, "after-review")
            .into_iter()
            .all(|id| harness.get_layout_rect(id).width() == 0.0));
    }

    /// A draft under GitHub's thread: the reader's byline with the Draft
    /// mark, and a `⋯` under the pointer holding only Edit and Delete;
    /// Delete asks the backend straight away, Edit opens the composer in
    /// its row with the text, bound for GitHub.
    #[test]
    fn a_draft_draws_with_the_draft_mark_and_a_menu_under_the_pointer() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        thread.messages.truncate(1);
        thread.messages.push(draft_under(&thread));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        let pill = find(root_id, "draft-pill").expect("the Draft mark");
        assert!(harness.get_layout_rect(pill).width() > 0.0);
        let draft = find(root_id, "draft-message").expect("the draft");
        let more = find(draft, "comment-more").expect("its menu");
        assert_eq!(
            harness.get_layout_rect(more).width(),
            0.0,
            "hidden until hovered"
        );
        assert_eq!(cards::more::rows(&mut harness, draft), ["Edit", "Delete"]);

        cards::more::pick(&mut harness, draft, "Delete");
        match commands.try_recv() {
            Ok(Command::DeleteDraft {
                item_id,
                message_id,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(message_id, "d1");
            }
            other => panic!("delete did not ask for the draft: {other:?}"),
        }

        cards::more::pick(&mut harness, draft, "Edit");
        let composer = state.composer.get().expect("edit opened the composer");
        assert_eq!(composer.editing.as_deref(), Some("d1"));
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(composer.thread_id.as_deref(), Some("gh-31"));
        assert_eq!(composer.anchor, thread.anchor);
        assert_eq!(state.composer_draft.get(), "I will fix it");
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(
            find(root_id, "draft-pill").is_none(),
            "the composer took the draft's row"
        );
        assert!(find(root_id, "Label: \"Add to review\"").is_some());
        // The box keeps its own padding, and the room under the last row
        // is outside its border, so it does not sit on the card's edge.
        let composer_box = find(root_id, "composer-box").expect("the composer");
        let boxed = composer_box.get_visual_rect_no_clip();
        let row = composer_box.parent().unwrap().get_visual_rect_no_clip();
        assert_eq!(boxed.y0 - row.y0, theme::THREAD_COMMENT_SPACE);
        assert_eq!(row.y1 - boxed.y1, theme::THREAD_INSET);
        let first = composer_box.children()[0].get_visual_rect_no_clip();
        assert_eq!(
            first.y0 - boxed.y0,
            1.0 + theme::COMPOSER_GAP,
            "border and padding"
        );

        // Escape, with the text still in the box, gives the row back: the
        // words are safe in the cache.
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));
        harness.dispatch_event(key(
            Key::Named(NamedKey::Escape),
            Code::Escape,
            Modifiers::empty(),
        ));
        harness.rebuild();
        harness.paint();
        assert!(state.composer.get().is_none(), "Escape closed the edit");
        assert!(
            find(harness.root_id(), "draft-pill").is_some(),
            "the draft is back"
        );

        // Switching to a model and back still edits the same draft, even
        // in a thread where a new GitHub reply would post immediately.
        let draft = find(harness.root_id(), "draft-message").expect("the draft's row again");
        cards::more::pick(&mut harness, draft, "Edit");
        harness.rebuild();
        harness.paint();
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));
        harness.dispatch_event(key(
            Key::Character("a".into()),
            Code::KeyA,
            crate::ui::OS_MOD,
        ));
        harness.dispatch_event(key(
            Key::Named(NamedKey::Backspace),
            Code::Backspace,
            Modifiers::empty(),
        ));
        for ch in "I fixed it".chars() {
            harness.dispatch_event(key(
                Key::Character(ch.to_string()),
                Code::KeyA,
                Modifiers::empty(),
            ));
        }
        click(&mut harness, "composer-destination");
        click(&mut harness, "menu-row:Claude");
        click(&mut harness, "menu-row:Opus");
        assert!(shown(&harness, "Label: \"Send\""));
        click(&mut harness, "composer-destination");
        click(&mut harness, "menu-row:GitHub");
        assert!(shown(&harness, "Label: \"Add to review\""));
        assert!(!shown(&harness, "Sending privately removes"));
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        match commands.try_recv() {
            Ok(Command::SaveDraft {
                item_id,
                thread_id,
                anchor,
                body,
                editing,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(thread_id.as_deref(), Some("gh-31"));
                assert_eq!(anchor, thread.anchor);
                assert_eq!(body, "I fixed it");
                assert_eq!(editing.as_deref(), Some("d1"));
            }
            other => panic!("Cmd-Enter did not rewrite the draft: {other:?}"),
        }
        assert!(state.composer.get().is_none(), "sending closes the edit");
    }

    #[test]
    fn sending_a_draft_edit_to_a_model_replaces_only_that_draft_in_the_thread() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.agent.set(versioned_agent());
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        thread.messages.truncate(1);
        thread.messages.push(draft_under(&thread));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let saved = state.drafts();
        let (backend, mut commands) = Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut ui = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        ui.rebuild();
        ui.paint();
        let draft = find(ui.root_id(), "draft-message").unwrap();
        cards::more::pick(&mut ui, draft, "Edit");
        let editor = state.composer_box.get().unwrap();
        ui.dispatch_event(key(
            Key::Character("?".into()),
            Code::Slash,
            Modifiers::empty(),
        ));

        click(&mut ui, "composer-destination");
        click(&mut ui, "menu-row:Codex");
        click(&mut ui, "menu-row:Sol 6.1");
        assert!(ui.is_focused(editor));
        assert_eq!(state.composer_draft.get(), "I will fix it?");
        assert!(shown(&ui, "Label: \"Send\""));
        assert!(shown(&ui, "Sending privately removes"));
        assert_eq!(
            state.drafts(),
            saved,
            "choosing a model alone is reversible"
        );
        assert!(commands.try_recv().is_err());

        ui.dispatch_event(enter(crate::ui::OS_MOD));
        ui.rebuild();
        let token = match commands.try_recv() {
            Ok(Command::Ask {
                thread_id: Some(id),
                anchor,
                replace_draft: Some(draft),
                token: Some(token),
                question,
                backend: perch_agent::Backend::Codex,
                model,
                ..
            }) if id == thread.id
                && anchor == thread.anchor
                && draft == saved[0].message_id
                && question == "I will fix it?"
                && model == "gpt-6.1-sol" =>
            {
                token
            }
            other => panic!("unexpected command: {other:?}"),
        };
        assert!(commands.try_recv().is_err(), "no separate delete or post");
        assert!(
            state.composer.get().is_some(),
            "composer waits for admission before closing"
        );
        assert!(shown(&ui, "Label: \"Sending\u{2026}\""));

        // A refusal keeps the edited question and shows the error inline.
        let item_id = state.item.get().unwrap().id.clone();
        app.apply_with_review(
            crate::backend::Event::QuestionSent {
                item_id: item_id.clone(),
                token,
                result: Err("The checkout is still being prepared".into()),
            },
            state,
        );
        ui.rebuild();
        assert!(state.composer.get().is_some());
        assert_eq!(state.composer_draft.get(), "I will fix it?");
        assert_eq!(
            state.composer_error.get().as_deref(),
            Some("The checkout is still being prepared")
        );
        assert!(shown(&ui, "The checkout is still being prepared"));

        // Retrying and settling closes the composer.
        ui.dispatch_event(enter(crate::ui::OS_MOD));
        ui.rebuild();
        let retry_token = match commands.try_recv() {
            Ok(Command::Ask {
                replace_draft: Some(draft),
                token: Some(token),
                ..
            }) if draft == saved[0].message_id => token,
            other => panic!("unexpected retry command: {other:?}"),
        };
        app.apply_with_review(
            crate::backend::Event::QuestionSent {
                item_id,
                token: retry_token,
                result: Ok(()),
            },
            state,
        );
        ui.rebuild();
        assert!(state.composer.get().is_none());
    }

    #[test]
    fn switching_a_draft_to_a_model_keeps_the_edit_when_the_thread_has_an_active_run() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.agent.set(versioned_agent());
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        let mut running = thread.messages[1].clone();
        running.id = "q-active".into();
        running.run = Some(Box::new(RunRecord {
            id: "run-active".into(),
            status: RunStatus::Running,
            ..RunRecord::default()
        }));
        thread.messages.truncate(1);
        thread.messages.push(running);
        thread.messages.push(draft_under(&thread));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut ui = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        ui.rebuild();
        ui.paint();
        let draft = find(ui.root_id(), "draft-message").unwrap();
        cards::more::pick(&mut ui, draft, "Edit");
        ui.dispatch_event(key(
            Key::Character("?".into()),
            Code::Slash,
            Modifiers::empty(),
        ));
        click(&mut ui, "composer-destination");
        click(&mut ui, "menu-row:Codex");
        click(&mut ui, "menu-row:Sol 6.1");

        ui.dispatch_event(enter(crate::ui::OS_MOD));
        ui.rebuild();
        assert!(commands.try_recv().is_err(), "blocked before sending");
        assert!(state.composer.get().is_some(), "composer stays open");
        assert_eq!(state.composer_draft.get(), "I will fix it?");
        assert_eq!(
            state.composer_error.get().as_deref(),
            Some("That discussion already has an active answer")
        );
    }

    #[test]
    fn editing_an_open_findings_opening_draft_keeps_it_on_the_forge_while_a_reply_draft_can_switch()
    {
        let root = TestRoot::new();
        let app = AppState::new();
        app.agent.set(versioned_agent());
        let state = state_with_pull_request();
        let item_id = state.item.get().unwrap().id.clone();
        let mut thread = github_thread_with_private_messages();
        thread.origin = ThreadOrigin::Remote;
        thread.remote = None;
        let mut opening_draft = draft_under(&thread);
        opening_draft.id = "finding-draft".into();
        opening_draft.body = "Finding body".into();
        let mut reply_draft = draft_under(&thread);
        reply_draft.id = "reply-draft".into();
        reply_draft.body = "Wait, is this real".into();
        thread.messages = vec![opening_draft, reply_draft];
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        app.update_review_finding(
            item_id.clone(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-1".into(),
                    item_id,
                    stable_key: "lock".into(),
                    thread_id: thread.id.clone(),
                    created_group_id: None,
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Unverified,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: None,
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: at,
                    updated_at: at,
                },
                severity: perch_core::FindingSeverity::High,
                primary_attempt_id: None,
                attributions: vec![("claude-code".into(), "sonnet".into(), "high".into())],
                seen_in_reviews: Vec::new(),
                backend: None,
                model: None,
                original_review_number: Some(1),
                title: "Finding title".into(),
                other_reviews: Vec::new(),
            },
        );

        let (backend, mut commands) = Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut ui = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        ui.rebuild();
        ui.paint();

        let drafts = find_all(ui.root_id(), "draft-message");
        assert_eq!(drafts.len(), 2);
        cards::more::pick(&mut ui, drafts[0], "Edit");
        ui.rebuild();
        assert!(
            find(ui.root_id(), "composer-edit-footer").is_some(),
            "finding opening draft uses edit-only footer"
        );
        assert!(find(ui.root_id(), "composer-destination").is_none());
        state.close_composer();
        ui.rebuild();

        let drafts = find_all(ui.root_id(), "draft-message");
        cards::more::pick(&mut ui, drafts[1], "Edit");
        ui.rebuild();
        assert!(
            find(ui.root_id(), "composer-destination").is_some(),
            "a reply draft under a finding can still switch to a model"
        );
        click(&mut ui, "composer-destination");
        click(&mut ui, "menu-row:Codex");
        click(&mut ui, "menu-row:Sol 6.1");
        ui.dispatch_event(enter(crate::ui::OS_MOD));
        ui.rebuild();
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::Ask {
                replace_draft: Some(draft),
                ..
            }) if draft == "reply-draft"
        ));
    }

    /// Someone's comment on a line that GitHub says the reader may edit
    /// has Edit under the pointer, which opens the composer in its row
    /// with Update comment alone; sent, the new words show at once and
    /// the backend is asked to put them on GitHub. Without GitHub's say
    /// so there is no Edit.
    #[test]
    fn a_line_comment_the_reader_may_edit_is_edited_in_its_row() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        thread.messages.truncate(1);
        thread.messages[0].remote_id = Some(perch_core::RemoteId::new("PRRC_31"));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let line = perch_core::ReviewComment {
            remote_id: Some(perch_core::RemoteId::new("PRRC_31")),
            handle: Some(perch_core::RemoteHandle::new("PRRC_31")),
            reply_handle: None,
            reactions: Default::default(),
            id: 31,
            pull_request_review_id: None,
            in_reply_to_id: None,
            user: "rohan".into(),
            body: "epoch".into(),
            path: "src/x.rs".into(),
            line: Some(7),
            original_line: None,
            start_line: None,
            original_start_line: None,
            start_side: None,
            commit_id: String::new(),
            original_commit_id: String::new(),
            user_avatar_url: String::new(),
            diff_hunk: String::new(),
            side: perch_core::Side::Right,
            created_at: thread.created_at,
            updated_at: None,
            html_url: String::new(),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        let discussion = |updatable: bool| perch_core::Discussion {
            review_comments: vec![perch_core::ReviewComment {
                viewer_can_update: updatable,
                ..line.clone()
            }],
            ..Default::default()
        };
        state.discussion.set(Some(Arc::new(discussion(false))));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(
            !cards::more::rows(&mut harness, root_id).contains(&"Edit".to_string()),
            "not without GitHub's say so"
        );

        state.discussion.set(Some(Arc::new(discussion(true))));
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        // GitHub says the reader may.
        cards::more::pick(&mut harness, root_id, "Edit");
        let composer = state.composer.get().expect("Edit opened the composer");
        assert_eq!(composer.editing.as_deref(), Some("gh-31"));
        assert_eq!(state.composer_draft.get(), "epoch");
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Update comment\"").is_some());
        assert!(find(root_id, "Label: \"Add to review\"").is_none());

        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));
        harness.dispatch_event(key(
            Key::Character("a".into()),
            Code::KeyA,
            crate::ui::OS_MOD,
        ));
        harness.dispatch_event(key(
            Key::Named(NamedKey::Backspace),
            Code::Backspace,
            Modifiers::empty(),
        ));
        for ch in "epochs".chars() {
            harness.dispatch_event(key(
                Key::Character(ch.to_string()),
                Code::KeyA,
                Modifiers::empty(),
            ));
        }
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        match commands.try_recv() {
            Ok(Command::UpdateRemoteComment {
                item_id,
                target,
                place,
                body,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(target.as_str(), "PRRC_31");
                assert_eq!(place, perch_core::CommentPlace::Line);
                assert_eq!(body, "epochs");
            }
            other => panic!("Cmd-Enter did not edit the comment: {other:?}"),
        }
        assert!(state.composer.get().is_none(), "sending closes the edit");
        let shown = state.comment_threads.get()[0].messages[0].body.clone();
        assert_eq!(shown, "epochs", "shown before GitHub answers");
        let kept = state.discussion.get().unwrap();
        assert_eq!(kept.review_comments[0].body, "epochs");
    }

    #[test]
    fn a_gitlab_general_thread_edits_and_deletes_its_conversation_note() {
        for is_issue in [false, true] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            if is_issue {
                state.issue.set(Some(Arc::new(issue())));
            } else {
                state.pull_request.set(Some(Arc::new(pull())));
            }
            let node = "gl:note:31";
            let mut thread = github_thread_with_private_messages();
            thread.messages.truncate(1);
            thread.anchor = None;
            thread.messages[0].handle = Some(perch_core::RemoteHandle::new(node));
            thread.messages[0].remote_id = Some(perch_core::RemoteId::new(node));
            state.comment_threads.set(Arc::new(vec![thread.clone()]));
            let set_rights = |edit, delete| {
                let note = perch_core::IssueComment {
                    id: 31,
                    remote_id: Some(perch_core::RemoteId::new(node)),
                    handle: Some(perch_core::RemoteHandle::new(node)),
                    user: "rohan".into(),
                    body: "epoch".into(),
                    created_at: thread.created_at,
                    user_avatar_url: String::new(),
                    updated_at: None,
                    html_url: String::new(),
                    reactions: Default::default(),
                    viewer_can_update: edit,
                    viewer_can_delete: delete,
                };
                if is_issue {
                    state.issue_comments.set(Arc::new(vec![note]));
                } else {
                    state.discussion.set(Some(Arc::new(perch_core::Discussion {
                        comments: vec![note],
                        ..Default::default()
                    })));
                }
            };
            set_rights(false, false);
            let (backend, mut commands) = Backend::recording();
            let view = messages_view(
                app,
                state,
                Rc::new(backend),
                thread.id.clone(),
                ThreadFace::Card,
            )
            .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
            harness.rebuild();
            harness.paint();
            let card = harness.root_id();
            let rows = cards::more::rows(&mut harness, card);
            assert!(!rows.iter().any(|r| r == "Edit" || r.starts_with("Delete")));
            set_rights(true, true);
            harness.rebuild();
            cards::more::pick(&mut harness, card, "Edit");
            harness.dispatch_event(key(
                Key::Character("s".into()),
                Code::KeyS,
                Modifiers::empty(),
            ));
            harness.dispatch_event(enter(crate::ui::OS_MOD));
            harness.rebuild();
            assert!(
                matches!(commands.try_recv(),Ok(Command::UpdateRemoteComment { target, place:perch_core::CommentPlace::Conversation,..}) if target.as_str() == node)
            );
            cards::more::pick(&mut harness, card, "Delete…");
            click(&mut harness, "confirm-delete-comment");
            assert!(
                matches!(commands.try_recv(), Ok(Command::DeleteRemoteComment { target, place:perch_core::CommentPlace::Conversation,..}) if target.as_str() == node)
            );
            assert!(state.comment_threads.get().is_empty());
        }
    }

    /// A reply of the reader's just posted under a comment on a file,
    /// which the discussion does not have yet. Its Edit and Delete go to
    /// the forge where the rest of its thread is, on the file. Before the
    /// discussion has anything of the thread, nothing places it: Delete
    /// says so and leaves it, and an edit keeps what was typed and says
    /// so rather than becoming a draft, then goes once the thread is read.
    #[test]
    fn a_fresh_reply_on_a_file_is_edited_and_deleted_where_its_thread_is() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        thread.anchor = None;
        thread.messages.truncate(1);
        let mut reply = thread.messages[0].clone();
        reply.id = "d1".into();
        reply.author = Author::User;
        reply.remote_id = Some(perch_core::RemoteId::new("gh:rc:88"));
        reply.body = "I will fix it".into();
        thread.messages.push(reply);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let on_file = perch_core::ReviewComment {
            remote_id: Some(perch_core::RemoteId::new("gh:rc:31")),
            handle: Some(perch_core::RemoteHandle::new("PRRC_31")),
            reply_handle: None,
            reactions: Default::default(),
            id: 31,
            pull_request_review_id: None,
            in_reply_to_id: None,
            user: "rohan".into(),
            body: "epoch".into(),
            path: "src/x.rs".into(),
            line: None,
            original_line: None,
            start_line: None,
            original_start_line: None,
            start_side: None,
            commit_id: String::new(),
            original_commit_id: String::new(),
            user_avatar_url: String::new(),
            diff_hunk: String::new(),
            side: perch_core::Side::Right,
            created_at: thread.created_at,
            updated_at: None,
            html_url: String::new(),
            viewer_can_delete: false,
            viewer_can_update: false,
        };
        let (backend, mut commands) = Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        // The reply's menu is the last: rohan's comment has its own.
        let reply_menu = |harness: &HeadlessHarness| {
            *find_all(harness.root_id(), "comment-more").last().unwrap()
        };

        let menu = reply_menu(&harness);
        cards::more::pick(&mut harness, menu, "Delete\u{2026}");
        click(&mut harness, "confirm-delete-comment");
        assert!(commands.try_recv().is_err(), "nothing places it yet");
        assert!(app
            .notice()
            .is_some_and(|n| n.contains("does not know where")));
        assert_eq!(state.comment_threads.get()[0].messages.len(), 2);

        let menu = reply_menu(&harness);
        cards::more::pick(&mut harness, menu, "Edit");
        let composer = state.composer.get().expect("Edit opened the composer");
        assert_eq!(composer.editing.as_deref(), Some("d1"));
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Update comment\"").is_some());
        harness.dispatch_event(key(
            Key::Character("!".into()),
            Code::Digit1,
            Modifiers::empty(),
        ));
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        assert!(commands.try_recv().is_err(), "neither a draft nor an edit");
        assert!(state.composer.get().is_some(), "what was typed stays");
        assert!(state
            .composer_error
            .get()
            .is_some_and(|e| e.contains("does not know where")));

        // The thread is read: the reply is on the file, as its root is.
        state.discussion.set(Some(Arc::new(perch_core::Discussion {
            review_comments: vec![on_file],
            ..Default::default()
        })));
        harness.rebuild();
        harness.paint();
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        assert!(
            matches!(
                commands.try_recv(),
                Ok(Command::UpdateRemoteComment { target, place: perch_core::CommentPlace::FileComment, .. })
                    if target.as_str() == "gh:rc:88"
            ),
            "the edit goes to the forge"
        );
        assert!(state.composer.get().is_none(), "sending closes the edit");

        let menu = reply_menu(&harness);
        cards::more::pick(&mut harness, menu, "Delete\u{2026}");
        click(&mut harness, "confirm-delete-comment");
        assert!(
            matches!(
                commands.try_recv(),
                Ok(Command::DeleteRemoteComment { target, place: perch_core::CommentPlace::FileComment, .. })
                    if target.as_str() == "gh:rc:88"
            ),
            "the delete goes to the forge"
        );
        let left: Vec<_> = state.comment_threads.get()[0]
            .messages
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(left, ["gh-31"]);
    }

    /// A comment of the reader's that posted: their byline with the time,
    /// the link and the reactions, and no Draft mark, edit or delete,
    /// whether it opened its thread or answered someone's; the thread it
    /// opened has no byline of its own over it. Under the pointer it has
    /// Reply, the picker and the menu with Ask about this and its link,
    /// as anyone's comment has, and none of them otherwise.
    #[test]
    fn a_posted_comment_of_the_readers_keeps_its_byline_link_and_reactions() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut theirs = github_thread_with_private_messages();
        let mut posted = theirs.messages[0].clone();
        posted.id = "d1".into();
        posted.author = Author::User;
        posted.remote_id = Some(perch_core::RemoteId::new("gh:rc:88"));
        posted.handle = Some(perch_core::RemoteHandle::new("PRRC_88"));
        posted.html_url = Some("https://github.com/acme/repo/pull/42#discussion_r88".into());
        posted.body = "I will fix it".into();
        theirs.messages.push(posted.clone());
        let mut ours = theirs.clone();
        ours.id = "t1".into();
        ours.remote = Some(perch_core::RemoteThread {
            id: perch_core::RemoteId::new("gh:rc:88"),
            root_comment_id: perch_core::RemoteId::new("gh:rc:88"),
            reply_handle: Some(perch_core::RemoteHandle::new("gh:rc:88")),
            remote_state: None,
        });
        ours.messages = vec![CommentMessage {
            thread_id: "t1".into(),
            ..posted
        }];
        state
            .comment_threads
            .set(Arc::new(vec![theirs.clone(), ours.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let view = floem::views::Stack::vertical((
            messages_view(
                app,
                state,
                backend.clone(),
                theirs.id.clone(),
                ThreadFace::Card,
            )
            .debug_name("theirs"),
            cards::thread_card(app, state, backend, Rc::new(|_| {}), ours).debug_name("ours"),
        ))
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();
        for name in ["theirs", "ours"] {
            let card = find(harness.root_id(), name).unwrap();
            assert!(
                find(card, "posted-when").is_some(),
                "{name}: the comment's time"
            );
            assert!(find(card, "comment-more").is_some(), "{name}: its menu");
            assert!(find(card, "reactions").is_some(), "{name}: its reactions");
            assert!(
                find(card, "draft-pill").is_none(),
                "{name}: not a draft any more"
            );
            assert!(
                find(card, "draft-message").is_none(),
                "{name}: not a draft's row"
            );
            assert!(
                find(card, "Label: \"You\"").is_some(),
                "{name}: the reader's"
            );
        }
        assert!(
            {
                let theirs = find(harness.root_id(), "theirs").unwrap();
                cards::more::rows(&mut harness, theirs).contains(&"Quote Reply".to_string())
            },
            "rohan's comment offers Quote Reply"
        );
        assert!(
            find(find(harness.root_id(), "ours").unwrap(), "You asked").is_none(),
            "the thread the reader opened on GitHub has no byline over its comment"
        );

        let ours = find(harness.root_id(), "ours").unwrap();
        let actions = ["react-button", "comment-more"];
        let drawn = |harness: &HeadlessHarness| -> Vec<bool> {
            actions
                .iter()
                .map(|name| {
                    let id = find(ours, name).unwrap_or_else(|| panic!("the comment has {name}"));
                    harness.get_layout_rect(id).height() > 0.0
                })
                .collect()
        };
        assert_eq!(
            drawn(&harness),
            [false; 2],
            "nothing until the pointer is on it"
        );
        let at = find(ours, "posted-when")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.pointer_move(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(drawn(&harness), [true; 2], "both under the pointer");
        assert_eq!(
            cards::more::rows(&mut harness, ours),
            [
                "Quote Reply",
                "Copy Link",
                "Open on GitHub",
                "Edit",
                "Delete\u{2026}"
            ]
        );
        // The pointer leaves the comment for the menu, and the button
        // the menu hangs from stays until the menu goes.
        let more = find(ours, "comment-more").unwrap();
        let c = more.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        harness.pointer_move(700.0, 850.0);
        harness.rebuild();
        harness.paint();
        assert!(crate::ui::menu::is_open());
        assert_eq!(drawn(&harness), [false, true], "its menu is up");
        crate::ui::menu::close();
        harness.rebuild();
        harness.paint();
        assert_eq!(drawn(&harness), [false; 2], "the menu went");

        cards::more::pick(&mut harness, ours, "Copy Link");
        assert_eq!(
            crate::ui::widgets::copied(),
            ["https://github.com/acme/repo/pull/42#discussion_r88"]
        );
    }

    /// With words of a comment selected, its Reply quotes them into the
    /// box, as github.com's does, under what the reader had typed there
    /// for GitHub.
    #[test]
    fn reply_on_a_github_comment_quotes_the_selection() {
        use crate::review::linked_text::{shown_under, with_text};
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        thread.messages[0].body = "epoch is stale".into();
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let reply = |harness: &mut HeadlessHarness| {
            let leaf = shown_under(harness.root_id())
                .into_iter()
                .find(|id| with_text(*id, |t| t == "epoch is stale").unwrap_or(false))
                .expect("rohan's comment");
            let rect = leaf.get_visual_rect_no_clip();
            harness.double_click(rect.x0 + 3.0, rect.y0 + 8.0);
            harness.rebuild();
            harness.paint();
            let root = harness.root_id();
            cards::more::pick(harness, root, "Quote Reply");
        };
        reply(&mut harness);
        let composer = state
            .composer
            .get()
            .expect("Quote Reply opened the composer");
        assert_eq!(composer.thread_id.as_deref(), Some("gh-31"));
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(state.composer_draft.get(), "> epoch\n\n");

        state.composer_draft.set("> epoch\n\nAgreed.".into());
        reply(&mut harness);
        assert_eq!(
            state.composer_draft.get(),
            "> epoch\n\nAgreed.\n\n> epoch\n\n"
        );
    }

    /// Quote reply on a GitHub user's comment opens the composer under the
    /// thread bound for GitHub with the comment quoted, whatever the thread
    /// ends in: here the agent's answer, under which Follow up would open
    /// on the agent. Closing the pull request still leaves the reply.
    #[test]
    fn quote_reply_on_a_github_comment_goes_to_github_under_the_agents_answer() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = github_thread_with_private_messages();
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root = harness.root_id();
        cards::more::pick(&mut harness, root, "Quote Reply");
        let composer = state
            .composer
            .get()
            .expect("Quote Reply opened the composer");
        assert_eq!(composer.thread_id.as_deref(), Some("gh-31"));
        assert_eq!(composer.anchor, thread.anchor);
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(composer.editing, None);
        assert_eq!(state.composer_draft.get(), "> epoch\n\n");
        state.close_composer();

        // Follow up under the same thread is the agent's, as before.
        state.open_composer(
            Some("gh-31".into()),
            thread.anchor.clone(),
            String::new(),
            sonnet_medium(),
        );
        assert!(!state.composer.get().unwrap().destination.is_github());
        state.close_composer();

        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        harness.rebuild();
        harness.paint();
        cards::more::pick(&mut harness, root, "Quote Reply");
        let reply = state.composer.get().unwrap();
        assert_eq!(reply.destination, Destination::GitHub);
        assert!(state.posts_reply(&reply));
    }

    /// A follow-up follows the thread's last message: under rohan's
    /// comment it is bound for GitHub, under the agent's answer for that
    /// agent at its run's effort.
    #[test]
    fn a_follow_up_follows_the_last_message() {
        let _root = TestRoot::new();
        let state = state_with_pull_request();
        let thread = github_thread_with_private_messages();
        state.comment_threads.set(Arc::new(vec![thread.clone()]));

        // Under the agent's answer, which ends the thread: Opus at the
        // run's high, neither of which the defaults would give.
        let mut answered = thread.clone();
        let answer = answered.messages.last_mut().unwrap();
        answer.author = Author::Agent {
            backend: "claude-code".into(),
            model: "opus".into(),
        };
        answer.run = Some(Box::new(perch_core::RunRecord {
            id: "r1".into(),
            backend: "claude-code".into(),
            model: "opus".into(),
            effort: "high".into(),
            status: perch_core::RunStatus::Completed,
            ..Default::default()
        }));
        state.comment_threads.set(Arc::new(vec![answered.clone()]));
        state.open_composer(
            Some(answered.id.clone()),
            answered.anchor.clone(),
            String::new(),
            sonnet_medium(),
        );
        assert_eq!(
            state.composer.get().unwrap().destination,
            Destination::Agent {
                backend: perch_agent::Backend::ClaudeCode,
                model: "opus".into(),
                effort: perch_agent::Effort::High,
            }
        );
        state.close_composer();

        // Under rohan's comment alone.
        let mut theirs = thread.clone();
        theirs.messages.truncate(1);
        state.comment_threads.set(Arc::new(vec![theirs.clone()]));
        state.open_composer(
            Some(theirs.id.clone()),
            theirs.anchor.clone(),
            String::new(),
            sonnet_medium(),
        );
        assert_eq!(
            state.composer.get().unwrap().destination,
            Destination::GitHub
        );
        state.close_composer();
    }

    /// An agent's finished answer offers Post to GitHub and Copy at its
    /// top right, under the pointer only. Post opens the follow-up
    /// composer on the thread, bound for GitHub, with the answer's
    /// markdown as the text and nothing marked as its source; Copy puts
    /// the markdown on the clipboard.
    #[test]
    fn an_agents_answer_offers_post_to_github_and_copy_under_the_pointer() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = github_thread_with_private_messages();
        let answer = thread.messages.last_mut().unwrap();
        answer.run = Some(Box::new(perch_core::RunRecord {
            id: "r1".into(),
            backend: "claude-code".into(),
            model: "sonnet".into(),
            effort: "medium".into(),
            status: perch_core::RunStatus::Completed,
            mode: perch_core::RunMode::Work,
            approvals: Some(perch_core::Approvals::Auto),
            ..Default::default()
        }));
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = message_view(
            app,
            state,
            Rc::new(backend),
            thread.clone(),
            thread.messages[2].clone(),
            ThreadFace::Card,
            Lane::PrivateContinue,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Claude Sonnet\"").is_some());
        assert!(find(root_id, "Label: \"Auto-review\"").is_none());
        let more = find(root_id, "comment-more").expect("the answer has a \u{22ef}");
        assert_eq!(
            harness.get_layout_rect(more).width(),
            0.0,
            "hidden until hovered"
        );

        let at = harness.get_layout_rect(root_id).center();
        harness.pointer_move(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert_eq!(harness.get_layout_rect(more).width(), 24.0);
        // Over the message's top right corner, not in a row of its own.
        let corner = more.get_visual_rect_no_clip();
        assert!(corner.y0 < 20.0, "at the top: {corner:?}");
        assert!(corner.x1 > 600.0 - 60.0, "at the right: {corner:?}");
        assert_eq!(
            cards::more::rows(&mut harness, root_id),
            ["Quote Reply", "Post to GitHub", "Copy"],
            "an answer is not edited"
        );

        let _ = crate::ui::widgets::copied();
        cards::more::pick(&mut harness, root_id, "Copy");
        assert_eq!(crate::ui::widgets::copied(), vec!["because".to_string()]);

        cards::more::pick(&mut harness, root_id, "Post to GitHub");
        let composer = state
            .composer
            .get()
            .expect("Post to GitHub opened the composer");
        assert_eq!(composer.thread_id.as_deref(), Some("gh-31"));
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(composer.anchor, thread.anchor);
        assert_eq!(composer.editing, None, "a new reply");
        assert_eq!(state.composer_draft.get(), "because");
    }

    /// A finding's message has Edit under the pointer, so the reader can
    /// trim what the reviewer said before posting it.
    /// Edit opens the composer in the message's row with the text and
    /// Save alone, and a save asks the backend to rewrite that message.
    #[test]
    fn a_findings_message_is_edited_in_its_row_and_saved() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = finding_thread("**High · Lock**\n\nTaken twice.");
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        cards::more::pick(&mut harness, root_id, "Edit");
        let composer = state.composer.get().expect("Edit opened the composer");
        assert_eq!(composer.editing.as_deref(), Some("f1"));
        assert_eq!(composer.thread_id.as_deref(), Some("finding-1"));
        assert_eq!(state.composer_draft.get(), thread.messages[0].body);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(
            find(root_id, "comment-more").is_none(),
            "the composer took the row"
        );
        assert!(find(root_id, "Label: \"Save\"").is_some());
        assert!(find(root_id, "Label: \"Add to review\"").is_none());
        assert!(
            find(root_id, "composer-destination").is_none(),
            "it goes nowhere"
        );

        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));
        harness.dispatch_event(key(
            Key::Character("a".into()),
            Code::KeyA,
            crate::ui::OS_MOD,
        ));
        harness.dispatch_event(key(
            Key::Named(NamedKey::Backspace),
            Code::Backspace,
            Modifiers::empty(),
        ));
        for ch in "Taken twice.".chars() {
            harness.dispatch_event(key(
                Key::Character(ch.to_string()),
                Code::KeyA,
                Modifiers::empty(),
            ));
        }
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        match commands.try_recv() {
            Ok(Command::EditReviewerMessage {
                item_id,
                message_id,
                body,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(message_id, "f1");
                assert_eq!(body, "Taken twice.");
            }
            other => panic!("Cmd-Enter did not rewrite the finding: {other:?}"),
        }
        assert!(state.composer.get().is_none(), "saving closes the edit");
    }

    /// A finding's thread is Perch's own, on the lines the reviewer
    /// pointed at, and its message carries the finding's text with no
    /// run. It offers Post to GitHub as an answer does, and keeps its
    /// text clear of the corner the actions come to, so a pointer resting
    /// on the finding to read it never puts a glyph on a word.
    #[test]
    fn a_findings_message_offers_post_to_github_beside_its_text() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = finding_thread(
            "The lock is taken twice on the retry path, once in the caller and \
             once in the helper it calls, so a second attempt deadlocks the \
             writer; the retry has to drop it before it calls back in.",
        );
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = message_view(
            app,
            state,
            Rc::new(backend),
            thread.clone(),
            thread.messages[0].clone(),
            ThreadFace::Card,
            Lane::Flush,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        let at = harness.get_layout_rect(root_id).center();
        harness.pointer_move(at.x, at.y);
        harness.rebuild();
        harness.paint();
        let actions = find(root_id, "agent-actions")
            .unwrap()
            .get_visual_rect_no_clip();
        let prose = find(root_id, "RichText")
            .expect("the finding's text")
            .get_visual_rect_no_clip();
        assert!(prose.height() > 40.0, "the text wraps: {prose:?}");
        assert!(
            actions.intersect(prose).is_zero_area(),
            "the actions sit beside the text, not on it: {actions:?} over {prose:?}"
        );
        cards::more::pick(&mut harness, root_id, "Post to GitHub");
        let composer = state.composer.get().expect("the composer opened");
        assert_eq!(composer.thread_id.as_deref(), Some("finding-1"));
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(composer.anchor, thread.anchor);
        assert_eq!(state.composer_draft.get(), thread.messages[0].body);
    }

    /// Only a new line comment needs a review. An existing thread can
    /// take a reply even when it has no line on the diff.
    #[test]
    fn closing_a_pull_request_keeps_replies_and_comments_but_rules_out_new_drafts() {
        let state = state_with_pull_request();
        let mut lines = github_thread_with_private_messages();
        lines.origin = ThreadOrigin::Local;
        lines.remote = None;
        let draft = state.github_offered_on(&lines);
        let mut place = github_thread_with_private_messages();
        place.anchor = None;
        let reply = state.github_offered_on(&place);
        let mut neither = lines.clone();
        neither.anchor = None;
        let comment = state.github_offered_on(&neither);
        assert!(draft() && reply() && comment());

        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        assert!(!draft(), "no review to take the draft");
        assert!(reply(), "a reply on a file");
        assert!(comment(), "a closed pull request still takes a comment");

        state.pull_request.set(None);
        assert!(!reply(), "no pull request to reply on");
        assert!(!comment(), "a branch has nowhere to post");
        state.issue.set(Some(Arc::new(issue())));
        assert!(comment(), "an issue takes a comment");
        assert!(!draft(), "but no draft");
        assert!(!reply(), "nor a pull request reply");
    }

    fn record_finding(app: AppState) {
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        app.update_review_finding(
            "item-1".into(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-1".into(),
                    item_id: "item-1".into(),
                    stable_key: "lock".into(),
                    thread_id: "finding-1".into(),
                    created_group_id: None,
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Unverified,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: None,
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: at,
                    updated_at: at,
                },
                severity: perch_core::FindingSeverity::High,
                primary_attempt_id: None,
                attributions: vec![("claude-code".into(), "sonnet".into(), "xhigh".into())],
                seen_in_reviews: Vec::new(),
                backend: None,
                model: None,
                original_review_number: Some(2),
                title: "The lock is held across an await.".into(),
                other_reviews: Vec::new(),
            },
        );
    }

    #[test]
    fn a_findings_reviewer_card_opens_on_the_name_and_avatar() {
        use crate::ui::profile_card::tests::wait;

        for face in [ThreadFace::Inline, ThreadFace::Card] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_pull_request();
            let mut thread = finding_thread("Check the lock.");
            thread.messages[0].author = Author::Agent {
                backend: "gemini".into(),
                model: "gemini-4-neon".into(),
            };
            state.comment_threads.set(Arc::new(vec![thread.clone()]));
            let (backend, _commands) = Backend::recording();
            let view = messages_view(app, state, Rc::new(backend), thread.id.clone(), face)
                .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
            harness.rebuild();
            harness.paint();

            let hover = |harness: &mut HeadlessHarness, trigger: &str| {
                let at = find(harness.root_id(), trigger)
                    .unwrap()
                    .get_visual_rect_no_clip()
                    .center();
                harness.pointer_move(at.x, at.y);
                wait(harness);
                let card = find(harness.root_id(), "hover-card")
                    .unwrap_or_else(|| panic!("{face:?}: no card under {trigger}"));
                for detail in ["agent-logo:gemini", "Gemini Neon 4", "gemini-4-neon"] {
                    assert!(find(card, detail).is_some(), "{face:?}: missing {detail}");
                }
                card
            };

            // The comment can arrive before the finding. Neither missing
            // metadata nor another reviewer's attribution supplies effort.
            let card = hover(&mut harness, "Gemini Neon 4");
            assert!(!shown(&harness, "agent-effort"));
            record_finding(app);
            wait(&mut harness);
            assert!(!shown(&harness, "agent-effort"));

            let mut summary = app.review_finding_for_thread("item-1", &thread.id).unwrap();
            summary.primary_attempt_id = Some("neon".into());
            summary.backend = Some("gemini".into());
            summary.model = Some("gemini-4-neon".into());
            // The CLI can report a more specific id than the byline kept.
            let reported = "gemini-4-neon-20261201";
            summary
                .attributions
                .insert(0, ("gemini".into(), reported.into(), "xhigh".into()));
            app.update_review_finding("item-1".into(), summary);
            wait(&mut harness);
            assert!(find(card, reported).is_some());
            assert!(find(card, "XHigh effort").is_some());
            assert!(!shown(&harness, "agent-usage"));
            assert!(!shown(&harness, "agent-permission"));

            // The same model ran twice. Show only this report's run.
            for (attempt, tokens) in [("other", 999), ("neon", 255)] {
                app.update_agent_run(&RunRecord {
                    id: format!("run-{attempt}"),
                    owner: perch_core::RunOwner::Review {
                        item_id: "item-1".into(),
                        reviewer_run_id: attempt.into(),
                    },
                    purpose: perch_core::RunPurpose::WorktreeReview,
                    backend: "gemini".into(),
                    model: reported.into(),
                    status: RunStatus::Completed,
                    usage: Some(perch_core::RunUsage {
                        output_tokens: Some(tokens),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            }
            wait(&mut harness);
            assert!(find(card, "Read only").is_some());
            assert!(find(card, "255 out").is_some());

            harness.pointer_move(750.0, 350.0);
            wait(&mut harness);
            assert!(!shown(&harness, "hover-card"));
            let card = hover(&mut harness, "agent-avatar");
            for detail in ["XHigh effort", "Read only", "255 out"] {
                assert!(find(card, detail).is_some(), "{face:?}: missing {detail}");
            }
        }
    }

    #[test]
    fn the_finding_header_shares_one_row_and_effort_follows_the_author() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = finding_thread("Check the lock.");
        thread.anchor.as_mut().unwrap().start_line = 9;
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = Backend::recording();
        let view = open_inline_card(app, state, Rc::new(backend), thread);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "Question"));
        assert!(!shown(&harness, "R9"));

        record_finding(app);
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "Question") && !shown(&harness, "finding-band"));
        assert!(shown(&harness, "XHigh") && shown(&harness, "Not yet checked"));
        let rect = |h: &HeadlessHarness, name: &str| {
            find(h.root_id(), name).unwrap().get_visual_rect_no_clip()
        };
        let severity = rect(&harness, "finding-severity");
        let review = rect(&harness, "Review #2");
        let dismiss = rect(&harness, "finding-action");
        assert!(severity.x1 < review.x0 && review.x1 < dismiss.x0);
        assert!((severity.center().y - dismiss.center().y).abs() < 2.0);
        let author = rect(&harness, "Claude Sonnet");
        let effort = rect(&harness, "finding-effort");
        assert!(author.x1 <= effort.x0 && (author.center().y - effort.center().y).abs() < 2.0);
        assert!(effort.y0 > severity.y1);
        harness.set_size(342.0, 400.0);
        harness.rebuild();
        harness.paint();
        for name in ["finding-action", "finding-effort", "finding-status"] {
            let r = rect(&harness, name);
            assert!(r.x1 <= 342.5 && r.width() > 0.0, "{name} at {r:?}");
        }
        click(&mut harness, "finding-action");
        assert!(
            matches!(commands.try_recv(), Ok(Command::DismissReviewFinding { finding_id, .. }) if finding_id == "f-1")
        );
        assert!(!state.is_collapsed(&CardId::Thread("finding-1".into())));
    }

    /// A finding's thread as the reviewer leaves it: Perch's own, on the
    /// lines the finding is about, with the finding's text as an agent's
    /// message that no run produced.
    fn finding_thread(text: &str) -> CommentThread {
        use perch_core::{Anchor, Side};
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        CommentThread {
            id: "finding-1".into(),
            worktree_id: "item-1".into(),
            origin: ThreadOrigin::Local,
            remote: None,
            anchor: Some(Anchor {
                path: "src/x.rs".into(),
                start_line: 7,
                line: 9,
                side: Side::Right,
                commit_sha: "h".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: vec![CommentMessage {
                id: "f1".into(),
                thread_id: "finding-1".into(),
                origin: ThreadOrigin::Local,
                author: Author::Agent {
                    backend: "claude-code".into(),
                    model: "sonnet".into(),
                },
                body: text.into(),
                created_at: at,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        }
    }

    /// An answer asked from a pull request's Conversation sits in a
    /// thread of Perch's own with no lines and no place on GitHub, where a
    /// draft could not go. Post to GitHub is offered there all the same,
    /// since the composer it opens posts an issue comment: the same send
    /// Conversation's composer has, which is what the reader would
    /// otherwise paste into.
    /// With no pull request to comment on it goes, and Copy stays.
    #[test]
    fn post_to_github_is_offered_on_a_thread_of_perchs_own_and_posts_an_issue_comment() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut ours = github_thread_with_private_messages();
        ours.id = "ours".into();
        ours.origin = ThreadOrigin::Local;
        ours.anchor = None;
        ours.remote = None;
        for m in &mut ours.messages {
            m.thread_id = "ours".into();
            m.remote_id = None;
        }
        state.comment_threads.set(Arc::new(vec![ours.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = message_view(
            app,
            state,
            Rc::new(backend),
            ours.clone(),
            ours.messages[2].clone(),
            ThreadFace::Card,
            Lane::Flush,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        cards::more::pick(&mut harness, root_id, "Post to GitHub");
        let composer = state
            .composer
            .get()
            .expect("Post to GitHub opened the composer");
        assert_eq!(composer.thread_id.as_deref(), Some("ours"));
        assert_eq!(composer.destination, Destination::GitHub);
        assert_eq!(composer.anchor, None);
        assert_eq!(state.composer_draft.get(), "because");
        assert!(
            state.posts_issue_comment(&composer),
            "an issue comment, not a draft"
        );

        // An issue has no pull request to comment on.
        state.pull_request.set(None);
        harness.rebuild();
        harness.paint();
        assert_eq!(
            cards::more::rows(&mut harness, root_id),
            ["Quote Reply", "Copy", "Edit"],
            "nowhere at all; the rest stays"
        );
    }

    /// Post to GitHub in an existing thread waits for the pull request
    /// to load and remains available when it closes.
    #[test]
    fn post_to_github_follows_the_pull_request() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let thread = github_thread_with_private_messages();
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = message_view(
            app,
            state,
            Rc::new(backend),
            thread.clone(),
            thread.messages[2].clone(),
            ThreadFace::Card,
            Lane::Flush,
        );
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let offers_post = |harness: &mut HeadlessHarness| {
            let root = harness.root_id();
            cards::more::rows(harness, root).contains(&"Post to GitHub".to_string())
        };
        assert!(!offers_post(&mut harness), "no pull request yet");

        state.pull_request.set(Some(Arc::new(pull())));
        harness.rebuild();
        harness.paint();
        assert!(offers_post(&mut harness), "the pull request landed");

        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        harness.rebuild();
        harness.paint();
        assert!(offers_post(&mut harness), "a reply needs no review");
    }

    /// The draft the reader leaves in `thread`, bound for GitHub.
    fn draft_under(thread: &CommentThread) -> CommentMessage {
        let mut draft = thread.messages[0].clone();
        draft.id = "d1".into();
        draft.origin = ThreadOrigin::Remote;
        draft.author = Author::User;
        draft.remote_id = None;
        draft.body = "I will fix it".into();
        draft
    }

    /// Under rohan's comment the question and the answer are Perch only,
    /// the answer continuing the question's run; the draft after them is
    /// flush. A thread that is wholly Perch's marks nothing, and a draft
    /// between two private messages starts a second run.
    #[test]
    fn lanes_follow_runs_of_private_messages_in_a_thread_with_a_github_message() {
        let mut thread = github_thread_with_private_messages();
        thread.messages.push(draft_under(&thread));
        assert_eq!(
            Lane::of(&thread),
            [
                Lane::Flush,
                Lane::PrivateStart,
                Lane::PrivateContinue,
                Lane::Flush
            ]
        );

        let mut split = thread.clone();
        split.messages.swap(2, 3);
        assert_eq!(
            Lane::of(&split),
            [
                Lane::Flush,
                Lane::PrivateStart,
                Lane::Flush,
                Lane::PrivateStart
            ]
        );

        let mut private = thread.clone();
        private.messages.remove(3);
        private.messages.remove(0);
        assert!(!private.has_github_message());
        assert_eq!(Lane::of(&private), [Lane::Flush, Lane::Flush]);
    }

    #[test]
    fn only_agent_replies_reflow_soft_breaks_around_links() {
        use crate::review::linked_text;

        for face in [ThreadFace::Card, ThreadFace::Inline] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            let mut thread = github_thread_with_private_messages();
            thread.messages.push(draft_under(&thread));
            for message in &mut thread.messages {
                message.body =
                    "Defined in\n[sst_builder.rs](src/sst_builder.rs),\nused here.".into();
            }
            state.comment_threads.set(Arc::new(vec![thread.clone()]));
            let (backend, _commands) = Backend::recording();
            let view = messages_view(app, state, Rc::new(backend), thread.id, face)
                .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
            harness.rebuild();
            harness.paint();
            let rows = find(harness.root_id(), "thread-messages")
                .unwrap()
                .children();
            let bodies: Vec<_> = rows
                .iter()
                .map(|row| {
                    let text = find(*row, "LinkedText").unwrap();
                    linked_text::with_text(text, str::to_owned).unwrap()
                })
                .collect();
            let literal = "Defined in\nsst_builder.rs,\nused here.";
            assert_eq!(
                bodies,
                [
                    literal,
                    literal,
                    "Defined in sst_builder.rs, used here.",
                    literal
                ],
                "{face:?}: posted comment, question, answer, draft"
            );
        }
    }

    /// Under rohan's comment, the reader's question and the agent's answer
    /// each say Perch only in their bylines; rohan's comment and the
    /// draft say nothing of the kind. Every message is laid out as GitHub
    /// lays out a comment, its text under its byline: on Conversation
    /// each is indented past its avatar, with the line down the avatars
    /// between them, and in the code alike.
    #[test]
    fn private_messages_under_a_github_comment_are_labelled_perch_only_in_their_bylines() {
        for face in [ThreadFace::Card, ThreadFace::Inline] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            let mut thread = github_thread_with_private_messages();
            thread.messages.push(draft_under(&thread));
            state.comment_threads.set(Arc::new(vec![thread.clone()]));
            let (backend, _commands) = crate::backend::Backend::recording();
            let view = messages_view(app, state, Rc::new(backend), thread.id.clone(), face)
                .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
            harness.rebuild();
            harness.paint();
            let root_id = harness.root_id();

            assert_eq!(
                find_all(root_id, "comment-byline").len(),
                4,
                "{face:?}: a byline per message"
            );
            let stack = find(root_id, "thread-messages").expect("the messages");
            let rows = stack.children();
            assert_eq!(rows.len(), 4, "{face:?}: a row per message");
            let labelled: Vec<bool> = rows
                .iter()
                .map(|r| find(*r, "perch-only").is_some())
                .collect();
            assert_eq!(
                labelled,
                [false, true, true, false],
                "{face:?}: the question and the answer"
            );
            // The tint covers the entire width of each private row.
            assert_eq!(
                rows_with_private_background(&harness),
                [false, true, true, false],
                "{face:?}: only the question and answer have the private background"
            );
            let band = rows[1].get_visual_rect_no_clip();
            let messages = stack.get_visual_rect_no_clip();
            assert_eq!(
                (band.x0, band.x1),
                (messages.x0, messages.x1),
                "{face:?}: edge to edge"
            );
            let answer = rows[2];
            let connector = find(answer, "comment-rail").unwrap().children()[0];
            assert!(
                connector.get_visual_rect_no_clip().y0 <= answer.get_visual_rect_no_clip().y0,
                "{face:?}: the answer's background leaves no gap in the avatar line"
            );
            for label in find_all(root_id, "perch-only") {
                assert_eq!(
                    harness
                        .get_computed_style(label)
                        .get(floem::style::Background),
                    Some(theme::private_bg().into()),
                    "{face:?}: the badge matches the private row"
                );
                assert!(
                    harness.get_layout_rect(label).width() > 0.0,
                    "{face:?}: the label is drawn"
                );
            }
            assert!(
                find(rows[3], "draft-pill").is_some(),
                "{face:?}: the draft is last"
            );
            assert!(
                find(rows[0], "comment-more").is_some(),
                "{face:?}: rohan's comment"
            );

            // Every byline starts at one place, past the avatar, and the
            // text under it starts there too, the first message's in the
            // code as well.
            let left = stack.get_visual_rect_no_clip().x0;
            let inset = match face {
                ThreadFace::Card => theme::THREAD_INSET,
                ThreadFace::Inline => theme::INLINE_THREAD_INSET,
            };
            let avatar = match face {
                ThreadFace::Card => theme::THREAD_AVATAR,
                ThreadFace::Inline => theme::INLINE_THREAD_AVATAR,
            };
            let past_avatar = inset + avatar + theme::THREAD_AVATAR_GAP;
            for (i, row) in rows.iter().enumerate() {
                let byline = find(*row, "comment-byline")
                    .unwrap()
                    .get_visual_rect_no_clip();
                assert_eq!(byline.x0 - left, past_avatar, "{face:?}: row {i}'s byline");
                let text = find(*row, "LinkedText")
                    .or_else(|| find(*row, "RichText"))
                    .expect("the message's text")
                    .get_visual_rect_no_clip();
                assert_eq!(text.x0 - left, past_avatar, "{face:?}: row {i}'s text");
                // The line down the avatars runs beside every message.
                assert!(
                    find(*row, "comment-rail").is_some(),
                    "{face:?}: row {i}'s rail"
                );
            }
        }
    }

    /// In the code, as on Conversation, the reply bar is set off from the
    /// comments above it by a rule across the card and even room above and
    /// below, whether the last message is private or shared.
    #[test]
    fn the_inline_reply_bar_is_set_off_by_a_top_rule() {
        for ends_private in [true, false] {
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            let mut thread = github_thread_with_private_messages();
            if !ends_private {
                thread.messages.push(draft_under(&thread));
            }
            state.comment_threads.set(Arc::new(vec![thread.clone()]));
            let (backend, _commands) = crate::backend::Backend::recording();
            let view = follow_up(
                app,
                state,
                Rc::new(backend),
                thread.id.clone(),
                ThreadFace::Inline,
            )
            .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
            harness.rebuild();
            harness.paint();
            let bar = find(harness.root_id(), "reply-bar")
                .unwrap()
                .get_visual_rect_no_clip();
            let line = find(harness.root_id(), "Follow up")
                .unwrap()
                .get_visual_rect_no_clip();
            assert_eq!(
                line.y0 - bar.y0,
                1.0 + theme::THREAD_CONTROL_SPACE,
                "ends_private={ends_private}: 1px top rule and control space"
            );
            assert_eq!(
                bar.y1 - line.y1,
                theme::THREAD_CONTROL_SPACE,
                "ends_private={ends_private}: symmetric control space below"
            );
        }
    }

    /// Folded, a GitHub thread that holds the reader's asks says how many,
    /// so folding it does not hide them; one of the reader's own says
    /// nothing, since all of it is.
    #[test]
    fn a_folded_github_thread_counts_the_messages_only_perch_has() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let theirs = github_thread_with_private_messages();
        let mut ours = theirs.clone();
        ours.id = "t-ours".into();
        ours.origin = ThreadOrigin::Local;
        ours.remote = None;
        ours.messages.remove(0);
        for thread in [&theirs, &ours] {
            state.toggle_card(&CardId::Thread(thread.id.clone()));
        }
        state
            .comment_threads
            .set(Arc::new(vec![theirs.clone(), ours.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let view = floem::views::Stack::vertical((
            thread_card(app, state, backend.clone(), theirs).debug_name("theirs"),
            thread_card(app, state, backend, ours).debug_name("ours"),
        ))
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();

        let theirs = find(harness.root_id(), "theirs").unwrap();
        let count = find(theirs, "perch-only-count").expect("the asks are counted");
        assert_eq!(texts(count).join(" "), "2 Perch only");
        let ours = find(harness.root_id(), "ours").unwrap();
        assert!(find(ours, "perch-only-count").is_none(), "nothing to count");
    }

    /// A thread that is wholly Perch's, as every thread was before drafts,
    /// labels nothing Perch only: the label would say nothing there.
    #[test]
    fn a_wholly_private_thread_labels_nothing_perch_only() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut thread = github_thread_with_private_messages();
        thread.messages.remove(0);
        thread.origin = ThreadOrigin::Local;
        thread.remote = None;
        thread.id = "t1".into();
        for m in &mut thread.messages {
            m.thread_id = "t1".into();
        }
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "perch-only").is_none());
        assert_eq!(rows_with_private_background(&harness), [true, true]);
        assert_eq!(
            find_all(root_id, "comment-byline").len(),
            2,
            "the question and the answer have bylines"
        );
        assert!(
            find(root_id, "agent-avatar").is_some(),
            "the answer is under the agent's mark"
        );

        // A draft added under it labels what was there.
        let mut with_draft = thread.clone();
        let mut draft = draft_under(&with_draft);
        draft.thread_id = "t1".into();
        with_draft.messages.push(draft);
        state.comment_threads.set(Arc::new(vec![with_draft]));
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert_eq!(
            find_all(root_id, "perch-only").len(),
            2,
            "the question and the answer are labelled"
        );
        assert!(find(root_id, "draft-pill").is_some());
        assert_eq!(rows_with_private_background(&harness), [true, true, false]);
    }

    /// On an issue a new question offers Read only and a new branch, which
    /// is Start work: its button says so, and sending cuts the branch with
    /// the question for the agent instead of asking it here. The issue's
    /// next question is a question again.
    #[test]
    fn work_on_an_issue_starts_work_with_the_question() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let mut item = (*state.item.get_untracked().unwrap()).clone();
        item.subject = Some(perch_core::ItemSubject::Issue(issue()));
        state.item.set(Some(Arc::new(item)));
        state.open_composer(None, None, "Use a CAS.".into(), sonnet_medium());
        let composer = state.composer.get().unwrap();
        assert_eq!(composer.mode, perch_core::RunMode::Ask);
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "composer-access").is_some());
        assert!(find(harness.root_id(), "Label: \"Read only\"").is_some());
        assert!(find(harness.root_id(), "Label: \"Send\"").is_some());

        let at = find(harness.root_id(), "composer-access")
            .unwrap()
            .get_visual_rect_no_clip()
            .center();
        harness.pointer_down(at.x, at.y);
        harness.rebuild();
        harness.paint();
        assert!(
            find(harness.root_id(), "menu-row:Ask me").is_none(),
            "no levels on an issue"
        );
        click(&mut harness, "menu-row:New branch");
        assert!(find(harness.root_id(), "Label: \"Start work\"").is_some());
        // The click took the keyboard; the box has it back to send from.
        state.composer_box.get().unwrap().request_focus();
        harness.rebuild();
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        match commands.try_recv() {
            Ok(Command::StartWork {
                item_id,
                instructions,
                ..
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(instructions.as_deref(), Some("Use a CAS."));
            }
            other => panic!("Work did not start work: {other:?}"),
        }
        assert!(state.composer.get().is_none(), "the text went with it");

        state.open_composer(None, None, String::new(), sonnet_medium());
        assert_eq!(state.composer.get().unwrap().mode, perch_core::RunMode::Ask);
    }

    fn issue() -> perch_core::Issue {
        perch_core::Issue {
            viewer_can_update: false,
            remote_id: None,
            handle: None,
            reactions: Default::default(),
            number: 43,
            title: "Fence the manifest".into(),
            body: String::new(),
            state: "open".into(),
            state_reason: None,
            author_login: "octocat".into(),
            author_avatar_url: String::new(),
            labels: vec![],
            assignees: vec![],
            comments: 0,
            created_at: None,
            updated_at: "2026-09-16T11:40:00Z".parse().unwrap(),
            repo: "acme/repo".parse().unwrap(),
            html_url: None,
        }
    }

    fn pull() -> perch_core::PullRequest {
        perch_core::PullRequest {
            number: 42,
            title: "Review support".into(),
            html_url: "https://github.com/acme/repo/pull/42".into(),
            author_account: None,
            author_login: "octocat".into(),
            author_avatar_url: String::new(),
            head_sha: "head-42".into(),
            head_ref: "feature".into(),
            base_sha: "base".into(),
            base_ref: "main".into(),
            draft: false,
            merged: false,
            state: "open".into(),
            additions: 1,
            deletions: 0,
            changed_files: 1,
            repo: "acme/repo".parse().unwrap(),
            diff_refs: None,
            head_repo: Some("acme/repo".parse().unwrap()),
            updated_at: None,
            review_requested: true,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        }
    }

    /// The item as a pull request, whose conversation takes a comment.
    fn state_with_pull_request() -> ReviewState {
        let state = state_with_item();
        state.pull_request.set(Some(Arc::new(pull())));
        state
    }

    fn escape() -> floem::event::Event {
        key(
            Key::Named(NamedKey::Escape),
            Code::Escape,
            Modifiers::empty(),
        )
    }

    /// Whether a view is laid out at all: a hidden one has no size.
    fn shown(harness: &HeadlessHarness, text: &str) -> bool {
        find(harness.root_id(), text).is_some_and(|id| harness.get_layout_rect(id).height() > 0.0)
    }

    fn click(harness: &mut HeadlessHarness, name: &str) {
        let id = find(harness.root_id(), name).unwrap_or_else(|| panic!("no view {name}"));
        let center = id.get_visual_rect_no_clip().center();
        harness.click(center.x, center.y);
        harness.rebuild();
        harness.paint();
    }

    /// rohan's thread alone, `resolved` or not, which GitHub lets the
    /// reader resolve.
    fn resolvable_thread(resolved: bool) -> CommentThread {
        let mut thread = github_thread_with_private_messages();
        thread.messages.truncate(1);
        thread.resolved = resolved;
        if let Some(remote) = &mut thread.remote {
            remote.remote_state = Some(perch_core::ThreadRemoteState {
                resolve_handle: Some(perch_core::RemoteHandle::new("PRRT_31")),
                outdated: false,
                resolved,
                can_resolve: true,
            });
        }
        thread.can_resolve = true;
        thread
    }

    /// Resolve at the foot of the card in the code asks GitHub and shows
    /// the thread resolved before it answers: folded, as a thread
    /// resolved on GitHub arrives.
    #[test]
    fn resolve_at_the_foot_of_a_github_thread_asks_github_and_folds_the_card() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = resolvable_thread(false);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = thread_card(app, state, Rc::new(backend), thread).style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "thread-resolve"));
        assert!(find(harness.root_id(), "thread-unresolve").is_none());

        click(&mut harness, "thread-resolve");
        match commands.try_recv() {
            Ok(Command::ResolveThread {
                item_id,
                thread_id,
                resolve,
            }) => {
                assert_eq!(
                    (item_id.as_str(), thread_id.as_str(), resolve),
                    ("item-1", "gh-31", true)
                );
            }
            other => panic!("Resolve asked nothing: {other:?}"),
        }
        assert!(state.is_resolved("gh-31"));
        assert!(state.is_collapsed(&CardId::Thread("gh-31".into())));
        assert!(
            !shown(&harness, "thread-resolve"),
            "folded away with the card"
        );
    }

    /// A resolved thread offers Unresolve. The thread shows the click at
    /// once, and a second click waits for GitHub; a refusal puts the
    /// thread back as the threads have it.
    #[test]
    fn a_resolved_thread_offers_unresolve_and_takes_one_click_until_github_answers() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = resolvable_thread(true);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = follow_up(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "thread-unresolve"));

        click(&mut harness, "thread-unresolve");
        assert!(
            matches!(
                commands.try_recv(),
                Ok(Command::ResolveThread { resolve: false, .. })
            ),
            "Unresolve asks to unresolve"
        );
        assert!(
            shown(&harness, "thread-resolve"),
            "shown unresolved before GitHub answers"
        );
        assert!(!shown(&harness, "thread-unresolve"));
        click(&mut harness, "thread-resolve");
        assert!(commands.try_recv().is_err(), "the first ask is unanswered");

        state.settle_resolution("gh-31");
        harness.rebuild();
        harness.paint();
        assert!(
            shown(&harness, "thread-unresolve"),
            "refused, it is as GitHub has it"
        );
        assert!(!shown(&harness, "thread-resolve"));
    }

    /// Only where GitHub lets the reader, and not while the composer has
    /// the foot. On Conversation, Resolve conversation is in the foot
    /// under the grey reply bar, at the thread's left, where github.com
    /// puts it.
    #[test]
    fn resolve_is_absent_where_github_does_not_let_the_reader_and_while_composing() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = resolvable_thread(false);
        thread.can_resolve = false;
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = follow_up(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "thread-resolve"));
        assert!(
            shown(&harness, "Follow up"),
            "the line is there all the same"
        );

        thread.can_resolve = true;
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "thread-resolve"));
        assert!(
            find(harness.root_id(), "Label: \"Resolve conversation\"").is_some(),
            "GitHub's words"
        );
        let line = find(harness.root_id(), "Follow up")
            .unwrap()
            .get_visual_rect_no_clip();
        let button = find(harness.root_id(), "thread-resolve")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            button.y0 > line.y1,
            "under the Follow up box: {line:?} {button:?}"
        );
        assert_eq!(
            button.x0,
            theme::THREAD_INSET,
            "at the thread's left, in its inset: {button:?}"
        );
        // The box sits past the reader's face, in the bar's inset.
        let bar = find(harness.root_id(), "reply-bar")
            .unwrap()
            .get_visual_rect_no_clip();
        assert_eq!(bar.width(), 600.0, "the bar is the thread's width");
        assert_eq!(
            line.x0,
            theme::THREAD_INSET + theme::THREAD_AVATAR + theme::THREAD_AVATAR_GAP,
            "the box is past the face"
        );
        assert_eq!(
            line.x1,
            600.0 - theme::THREAD_INSET,
            "and reaches the bar's inset"
        );

        state.open_composer(
            Some(thread.id.clone()),
            thread.anchor.clone(),
            String::new(),
            sonnet_medium(),
        );
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "thread-resolve"));
        let composer =
            find(harness.root_id(), "composer-box").expect("the composer is under the thread");
        assert_eq!(
            harness.get_layout_rect(composer).width(),
            600.0 - 2.0 * theme::THREAD_INSET,
            "and has the bar to itself, the face gone"
        );
        let boxed = composer.get_visual_rect_no_clip();
        let first = composer.children()[0].get_visual_rect_no_clip();
        assert_eq!(first.y0, boxed.y0, "no outer container around the composer");
        assert_eq!(
            harness
                .get_computed_style(composer)
                .get(floem::style::Background),
            Some(floem::peniko::Color::TRANSPARENT.into()),
            "the card's surface shows through"
        );
        let words = find(composer, "editor-box").expect("the box the words go in");
        let words_style = harness.get_computed_style(words);
        assert_eq!(
            words_style.get(floem::style::BorderTop).width,
            1.0,
            "the input box itself is framed"
        );
        state.close_composer();
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "thread-resolve"));
    }

    /// A thread GitHub lets the reader resolve, kept without the handle to
    /// resolve it by, as an upgrade leaves one until the item is read
    /// again, still offers Resolve, and a click asks the engine, which
    /// reads the item again for the handle. One kept without GitHub's word
    /// on it at all offers none.
    #[test]
    fn resolve_is_offered_on_a_thread_kept_without_its_resolve_handle() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = resolvable_thread(false);
        if let Some(kept) = thread.remote.as_mut().and_then(|r| r.remote_state.as_mut()) {
            kept.resolve_handle = None;
        }
        assert!(!thread.resolvable() && thread.may_resolve());
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = follow_up(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "thread-resolve"));

        click(&mut harness, "thread-resolve");
        match commands.try_recv() {
            Ok(Command::ResolveThread {
                thread_id, resolve, ..
            }) => assert_eq!((thread_id.as_str(), resolve), ("gh-31", true)),
            other => panic!("Resolve asked nothing: {other:?}"),
        }

        state.settle_resolution("gh-31");
        if let Some(remote) = thread.remote.as_mut() {
            remote.remote_state = None;
        }
        state.comment_threads.set(Arc::new(vec![thread]));
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "thread-resolve"));
    }

    /// A thread of Perch's own, the reader's question and an agent's
    /// answer, resolves too, in Perch. A finding's has Dismiss and Reopen
    /// instead, and no Resolve, until it is published: then it is one of
    /// GitHub's and resolves there.
    #[test]
    fn a_thread_of_perchs_own_resolves_in_perch_and_a_findings_does_not() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = finding_thread("because");
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = follow_up(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(
            shown(&harness, "thread-resolve"),
            "the reader's own, whatever GitHub allows"
        );

        click(&mut harness, "thread-resolve");
        assert!(
            matches!(
                commands.try_recv(),
                Ok(Command::ResolveThread { thread_id, resolve: true, .. }) if thread_id == "finding-1"
            ),
            "Resolve asks the backend, which keeps it in Perch"
        );
        assert!(state.is_resolved("finding-1"));
        assert!(shown(&harness, "thread-unresolve"));
        state.settle_resolution("finding-1");

        // Once the thread is a finding's, the finding's controls say what
        // becomes of it.
        record_finding(app);
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "thread-resolve"));
        assert!(!shown(&harness, "thread-unresolve"));

        // Published, the finding's thread is GitHub's to resolve.
        let mut published = thread;
        published.remote = Some(perch_core::RemoteThread {
            id: perch_core::RemoteId::new("gh:rc:4077107818"),
            root_comment_id: perch_core::RemoteId::new("gh:rc:4077107818"),
            reply_handle: Some(perch_core::RemoteHandle::new("PRRT_1")),
            remote_state: Some(perch_core::ThreadRemoteState {
                resolve_handle: Some(perch_core::RemoteHandle::new("PRRT_1")),
                outdated: false,
                resolved: false,
                can_resolve: true,
            }),
        });
        published.can_resolve = true;
        state.comment_threads.set(Arc::new(vec![published]));
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "thread-resolve"), "GitHub lets the reader");
    }

    /// The words of every label under `id`, in tree order.
    fn texts(id: floem::ViewId) -> Vec<String> {
        let mut out = Vec::new();
        let name = id.debug_name();
        if let Some(start) = name.find("Label: \"") {
            let rest = &name[start + "Label: \"".len()..];
            if let Some(end) = rest.rfind('"') {
                out.push(rest[..end].to_string());
            }
        }
        for c in id.children() {
            out.extend(texts(c));
        }
        out
    }

    /// On Conversation a thread folds as github.com's does. Its chevron
    /// folds it to its header and opens it again; Resolve conversation
    /// folds it at once, before GitHub answers, with Show resolved at the
    /// header's end; Show resolved opens it, with Hide resolved there and
    /// Unresolve conversation in its foot; and none of it opens or
    /// collapses the thread's card in the code.
    #[test]
    fn resolve_folds_a_conversation_thread_to_its_header_and_show_resolved_opens_it() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = resolvable_thread(false);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = cards::thread_card(
            app,
            state,
            Rc::new(backend),
            Rc::new(|_| {}),
            thread.clone(),
        )
        .style(|s| s.width(700.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 800.0);
        harness.rebuild();
        harness.paint();
        let comment = "name label - Label: \"rohan\"";
        assert!(shown(&harness, comment), "open, the comment shows");
        assert!(shown(&harness, "thread-path"), "the header names the file");
        assert!(
            !shown(&harness, "resolved-toggle"),
            "nothing to show or hide on a thread not resolved"
        );

        // The chevron folds it to its header, and opens it again.
        click(&mut harness, "thread-chevron");
        assert!(state.is_folded("gh-31"));
        assert!(
            find(harness.root_id(), comment).is_none(),
            "folded to its header"
        );
        assert!(shown(&harness, "thread-path"));
        click(&mut harness, "thread-chevron");
        assert!(shown(&harness, comment));

        // Resolve conversation folds it before GitHub answers.
        assert!(shown(&harness, "Label: \"Resolve conversation\""));
        click(&mut harness, "thread-resolve");
        // The card asked for its file's lines as it was built; past that,
        // Resolve asked GitHub.
        let resolve = std::iter::from_fn(|| commands.try_recv().ok())
            .find(|c| matches!(c, Command::ResolveThread { .. }));
        match resolve {
            Some(Command::ResolveThread {
                thread_id,
                resolve: true,
                ..
            }) => assert_eq!(thread_id, "gh-31"),
            other => panic!("Resolve asked nothing: {other:?}"),
        }
        assert!(
            find(harness.root_id(), comment).is_none(),
            "resolved, folded to its header"
        );
        assert!(shown(&harness, "Label: \"Show resolved\""));

        // GitHub answers, and the thread stays folded.
        let mut resolved = thread.clone();
        resolved.resolved = true;
        state.comment_threads.set(Arc::new(vec![resolved]));
        state.settle_resolution("gh-31");
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), comment).is_none());

        // Show resolved opens it: Hide resolved in the header, Unresolve
        // conversation in the foot. The card in the code stays collapsed.
        click(&mut harness, "resolved-toggle");
        assert!(shown(&harness, comment));
        assert!(shown(&harness, "Label: \"Hide resolved\""));
        assert!(shown(&harness, "Label: \"Unresolve conversation\""));
        assert!(state.is_collapsed(&CardId::Thread("gh-31".into())));

        // Hide resolved folds it again.
        click(&mut harness, "resolved-toggle");
        assert!(find(harness.root_id(), comment).is_none());
        assert!(shown(&harness, "Label: \"Show resolved\""));
    }

    /// In the code a thread is headed as Files changed heads one: GitHub's
    /// "Comment on line R7", and one of the reader's own a question on its
    /// lines, marked Local. Resolved, a thread is its one row with Show
    /// resolved, which opens it with Hide resolved in its header and
    /// Unresolve comment in its foot, and leaves Conversation folded.
    #[test]
    fn a_card_in_the_code_is_headed_by_its_lines_and_a_resolved_one_offers_show_resolved() {
        use perch_core::{Anchor, Side};
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let theirs = resolvable_thread(true);
        let mut ours = theirs.clone();
        ours.id = "t1".into();
        ours.origin = ThreadOrigin::Local;
        ours.remote = None;
        ours.resolved = false;
        ours.anchor = Some(Anchor {
            path: "src/x.rs".into(),
            start_line: 5,
            line: 7,
            side: Side::Right,
            commit_sha: "h".into(),
        });
        ours.messages = vec![CommentMessage {
            id: "q1".into(),
            thread_id: "t1".into(),
            origin: ThreadOrigin::Local,
            author: Author::User,
            remote_id: None,
            body: "why?".into(),
            ..theirs.messages[0].clone()
        }];
        state
            .comment_threads
            .set(Arc::new(vec![theirs.clone(), ours.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let view = floem::views::Stack::vertical((
            thread_card(app, state, backend.clone(), theirs).debug_name("theirs"),
            thread_card(app, state, backend, ours).debug_name("ours"),
        ))
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();

        let ours = find(harness.root_id(), "ours").unwrap();
        let heading = find(ours, "lines-heading").expect("the reader's thread is open");
        assert_eq!(texts(heading).join(" "), "Question on lines R5 to R7");
        assert!(
            find(ours, "Label: \"Perch only\"").is_some(),
            "marked as the reader's own"
        );

        let theirs = find(harness.root_id(), "theirs").unwrap();
        let row = find(theirs, "resolved-row").expect("resolved, so collapsed to its row");
        assert_eq!(
            texts(find(row, "lines-heading").unwrap()).join(" "),
            "Comment on line R7",
            "the row says where the thread is, as GitHub's does"
        );
        assert!(
            find(row, "name label").is_none(),
            "and not who spoke or what they said"
        );
        let toggle = find(theirs, "resolved-toggle").expect("Show resolved on the row");
        assert!(harness.get_layout_rect(toggle).width() > 0.0);
        assert_eq!(texts(toggle), ["Show resolved"]);
        let c = toggle.get_visual_rect_no_clip().center();
        harness.click(c.x, c.y);
        harness.rebuild();
        harness.paint();
        assert!(!state.is_collapsed(&CardId::Thread("gh-31".into())));
        let theirs = find(harness.root_id(), "theirs").unwrap();
        let heading = find(theirs, "lines-heading").expect("open, with its header");
        assert_eq!(texts(heading).join(" "), "Comment on line R7");
        assert_eq!(
            texts(find(theirs, "resolved-toggle").unwrap()),
            ["Hide resolved"]
        );
        assert!(find(theirs, "Label: \"Unresolve comment\"").is_some());
        assert!(
            state.is_folded("gh-31"),
            "opening it in the code leaves Conversation folded"
        );
    }

    /// The whole header of a thread in the code collapses it, not the
    /// chevron alone, and the whole of its one row opens it again. The
    /// `...` menu is its own control: a click on it leaves the card open.
    #[test]
    fn a_click_anywhere_on_a_card_in_the_codes_header_toggles_it() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = resolvable_thread(false);
        thread.id = "t1".into();
        thread.origin = ThreadOrigin::Local;
        thread.remote = None;
        for message in &mut thread.messages {
            message.thread_id = "t1".into();
            message.origin = ThreadOrigin::Local;
            message.author = Author::User;
            message.remote_id = None;
        }
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = thread_card(app, state, Rc::new(backend), thread).style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();
        let card = CardId::Thread("t1".into());
        assert!(!state.is_collapsed(&card));

        // The words, well clear of the chevron.
        click(&mut harness, "lines-heading");
        assert!(state.is_collapsed(&card));
        assert!(find(harness.root_id(), "thread-header").is_none());

        click(&mut harness, "collapsed-row");
        assert!(!state.is_collapsed(&card));
        assert!(find(harness.root_id(), "thread-header").is_some());

        // Last, since the menu it opens takes the next click.
        click(&mut harness, "thread-menu");
        assert!(!state.is_collapsed(&card), "the menu is not the header");
    }

    /// A comment by whoever opened the pull request says Author in its
    /// byline, as GitHub marks them; anyone else's does not.
    #[test]
    fn a_comment_by_the_pull_requests_author_is_marked_author() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut thread = resolvable_thread(false);
        let mut reply = thread.messages[0].clone();
        reply.id = "gh-32".into();
        reply.author = Author::RemoteUser("octocat".into());
        reply.remote_id = Some(perch_core::RemoteId::new("gh:rc:32"));
        reply.body = "fixed".into();
        thread.messages.push(reply);
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = messages_view(
            app,
            state,
            Rc::new(backend),
            thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
        harness.rebuild();
        harness.paint();
        let rows = find(harness.root_id(), "thread-messages")
            .unwrap()
            .children();
        let marked: Vec<bool> = rows
            .iter()
            .map(|row| {
                find(*row, "author-label").is_some_and(|l| harness.get_layout_rect(l).width() > 0.0)
            })
            .collect();
        assert_eq!(
            marked,
            [false, true],
            "octocat opened the pull request; rohan did not"
        );
    }

    /// In the composer over a pull request's timeline GitHub is offered
    /// and posts an issue comment: under a thread that is on GitHub it is
    /// a reply that posts at once, under one of Perch's own with no lines
    /// it is an issue comment too, and on an issue it is not offered.
    #[test]
    fn github_is_offered_at_the_foot_of_a_pull_request_and_posts_at_once() {
        let state = state_with_pull_request();
        let mut theirs = github_thread_with_private_messages();
        theirs.id = "theirs".into();
        let mut ours = github_thread_with_private_messages();
        ours.id = "ours".into();
        ours.anchor = None;
        ours.remote = None;
        ours.origin = ThreadOrigin::Local;
        state.comment_threads.set(Arc::new(vec![theirs, ours]));

        state.open_composer(None, None, String::new(), sonnet_medium());
        let foot = state.composer.get().unwrap();
        assert_eq!(
            foot.destination,
            Destination::agent(sonnet_medium()),
            "an agent first"
        );
        assert!(state.github_offered(&foot));
        assert!(state.posts_issue_comment(&foot));

        state.open_composer(Some("theirs".into()), None, String::new(), sonnet_medium());
        let reply = state.composer.get().unwrap();
        assert!(state.github_offered(&reply));
        assert!(
            !state.posts_issue_comment(&reply),
            "a reply, not an issue comment"
        );
        assert!(
            state.posts_reply(&reply),
            "a reply on GitHub's thread posts at once"
        );
        assert!(!state.posts_reply(&foot));

        state.open_composer(Some("ours".into()), None, String::new(), sonnet_medium());
        let follow_up = state.composer.get().unwrap();
        assert!(state.github_offered(&follow_up));
        assert!(
            state.posts_issue_comment(&follow_up),
            "nowhere on GitHub to reply"
        );

        state.pull_request.set(None);
        state.open_composer(None, None, String::new(), sonnet_medium());
        let branch = state.composer.get().unwrap();
        assert!(!state.github_offered(&branch), "a branch takes no comment");

        state.issue.set(Some(Arc::new(issue())));
        state.open_composer(Some("ours".into()), None, String::new(), sonnet_medium());
        let on_issue = state.composer.get().unwrap();
        assert!(state.github_offered(&on_issue), "an issue takes a comment");
        assert!(state.posts_issue_comment(&on_issue));
    }

    /// With GitHub picked in Conversation's composer the button reads
    /// Comment. The first send asks, naming the pull request, and Escape
    /// takes the question back with the text intact; the next send, Enter
    /// alone, posts. The box is still while the comment goes, a refusal
    /// gives the text back with the reason under it, and a comment that
    /// posted closes the composer. The next composer there is an agent's again.
    #[test]
    fn an_issue_comment_asks_once_posts_on_enter_and_keeps_the_text_when_refused() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        state.open_composer(None, None, "Looks good".into(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Comment\"").is_some());
        assert!(
            find(root_id, "Label: \"Medium\"").is_none(),
            "no effort for GitHub"
        );
        let text_box = state.composer_box.get().expect("the box registered itself");
        assert!(harness.is_focused(text_box));

        // The first send asks.
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        harness.paint();
        assert!(
            commands.try_recv().is_err(),
            "nothing posted before the yes"
        );
        assert!(state.composer_confirming.get());
        let root_id = harness.root_id();
        assert!(find(root_id, "Post to github.com/acme/repo/pull/42?").is_some());
        assert!(find(root_id, "composer-post").is_some());
        assert!(
            find(root_id, "Label: \"Comment\"").is_none(),
            "the send gave way to the ask"
        );

        // Escape takes it back, text and all.
        harness.dispatch_event(escape());
        harness.rebuild();
        harness.paint();
        assert!(!state.composer_confirming.get());
        assert!(state.composer.get().is_some(), "the composer stays");
        assert_eq!(state.composer_draft.get(), "Looks good");
        assert!(find(harness.root_id(), "Label: \"Comment\"").is_some());

        // Enter alone is the yes.
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        assert!(state.composer_confirming.get());
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        harness.paint();
        let token = match commands.try_recv() {
            Ok(Command::PostIssueComment {
                item_id,
                token,
                body,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(body, "Looks good");
                token
            }
            other => panic!("Enter did not post: {other:?}"),
        };
        assert_eq!(
            state.composer_draft.get(),
            "Looks good",
            "Enter did not break the line"
        );
        assert!(!state.composer_confirming.get());
        let posting = state.posting.get().expect("the comment is in flight");
        assert_eq!(posting.token, token);
        assert_eq!(posting.body, "Looks good");
        assert!(
            state.composer.get().is_some(),
            "the composer stays open while posting"
        );
        let root_id = harness.root_id();
        assert!(find(root_id, "composer-posting").is_some());
        assert!(
            find(root_id, "Label: \"Comment\"").is_none(),
            "nothing to click while posting"
        );
        assert_eq!(
            state.last_destination[ThreadFace::Card.index()].get(),
            Some(Destination::GitHub)
        );

        // Nothing sends twice, and the keys do nothing to the text.
        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert!(commands.try_recv().is_err());
        assert_eq!(state.composer_draft.get(), "Looks good");
        // Nor can the box be put away from under the comment.
        assert!(
            !shown(&harness, "composer-close"),
            "no closing while posting"
        );

        // An answer to some other send is not this one's.
        state.settle_issue_comment(token + 100, Err("stale".into()));
        assert!(state.posting.get().is_some());
        assert!(state.composer_error.get().is_none());

        // Refused: the text is back with the reason under it.
        state.settle_issue_comment(token, Err("GitHub could not post the comment: 403".into()));
        harness.rebuild();
        harness.paint();
        assert!(state.posting.get().is_none());
        assert!(
            state.composer.get().is_some(),
            "the composer stays with its text"
        );
        assert_eq!(state.composer_draft.get(), "Looks good");
        let root_id = harness.root_id();
        assert!(find(root_id, "composer-error").is_some());
        assert!(find(root_id, "GitHub could not post the comment: 403").is_some());
        assert!(
            find(root_id, "Label: \"Comment\"").is_some(),
            "the send is back"
        );
        assert!(shown(&harness, "composer-close"), "and so is the close");

        // Clicking Comment asks, clicking Post posts, and this time it lands.
        click(&mut harness, "composer-send");
        assert!(state.composer_confirming.get());
        assert!(commands.try_recv().is_err());
        click(&mut harness, "composer-post");
        let token = match commands.try_recv() {
            Ok(Command::PostIssueComment { token, body, .. }) => {
                assert_eq!(body, "Looks good");
                token
            }
            other => panic!("Post did not post: {other:?}"),
        };
        assert!(
            state.composer_error.get().is_none(),
            "a new try clears the old reason"
        );
        state.settle_issue_comment(token, Ok(()));
        assert!(state.posting.get().is_none());
        assert!(
            state.composer.get().is_none(),
            "posted, the composer closes"
        );
        assert_eq!(state.composer_draft.get(), "");

        // Conversation's composer still opens on an agent; GitHub is a
        // click away.
        state.open_composer(None, None, String::new(), sonnet_medium());
        assert_eq!(
            state.composer.get().unwrap().destination,
            Destination::agent(sonnet_medium())
        );
    }

    /// Under a thread that is on GitHub the button reads Reply, and a send
    /// posts the reply at once, unasked, as github.com's Reply does: no
    /// draft waits for the review. The box is still while it goes, a
    /// refusal keeps the text, and a reply that posted closes the
    /// composer. A draft under the thread, edited, stays a draft.
    #[test]
    fn a_reply_under_githubs_thread_posts_at_once() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let thread = github_thread_with_private_messages();
        state.comment_threads.set(Arc::new(vec![thread.clone()]));
        state.open_composer(
            Some(thread.id.clone()),
            None,
            "Fixed in abc".into(),
            sonnet_medium(),
        );
        state.set_destination(Destination::GitHub);
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Reply\"").is_some());
        assert!(find(root_id, "Label: \"Add to review\"").is_none());

        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        harness.paint();
        assert!(
            !state.composer_confirming.get(),
            "a reply is not asked about"
        );
        let token = match commands.try_recv() {
            Ok(Command::ReplyToThread {
                item_id,
                token,
                thread_id,
                body,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(thread_id, thread.id);
                assert_eq!(body, "Fixed in abc");
                token
            }
            other => panic!("Cmd-Enter did not reply: {other:?}"),
        };
        assert!(commands.try_recv().is_err(), "no draft beside it");
        assert_eq!(state.posting.get().map(|p| p.token), Some(token));
        assert!(find(harness.root_id(), "composer-posting").is_some());

        state.settle_issue_comment(token, Err("GitHub could not post the reply: 422".into()));
        harness.rebuild();
        harness.paint();
        assert!(state.composer.get().is_some(), "refused, the text stays");
        assert_eq!(state.composer_draft.get(), "Fixed in abc");

        click(&mut harness, "composer-send");
        let token = match commands.try_recv() {
            Ok(Command::ReplyToThread { token, .. }) => token,
            other => panic!("Reply did not reply: {other:?}"),
        };
        state.settle_issue_comment(token, Ok(()));
        assert!(
            state.composer.get().is_none(),
            "posted, the composer closes"
        );

        state.open_composer(
            Some(thread.id.clone()),
            None,
            "draft".into(),
            sonnet_medium(),
        );
        state
            .composer
            .update(|c| c.as_mut().unwrap().editing = Some("draft-1".into()));
        let editing = state.composer.get().unwrap();
        assert!(!state.posts_reply(&editing), "an edited draft stays one");
        assert!(state.github_offered(&editing));
        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        assert!(!state.github_offered(&editing), "the draft needs a review");
    }

    /// Close with comment sits beside Comment for the pull request's
    /// author, asks first, and sends the text with the close; while it
    /// goes the footer says Closing. Emptied, the box offers the close
    /// alone. It is not offered to a reader who may not close the pull
    /// request, nor on one already closed.
    #[test]
    fn close_with_comment_asks_then_closes_with_the_text() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("octocat".into(), String::new())));
        let state = state_with_pull_request();
        state.open_composer(None, None, "Superseded by #43".into(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "subject-close"));
        assert!(find(harness.root_id(), "Label: \"Close with comment\"").is_some());

        click(&mut harness, "subject-close");
        assert!(
            commands.try_recv().is_err(),
            "nothing closed before the yes"
        );
        assert!(state.composer_confirming.get());
        assert!(find(
            harness.root_id(),
            "Comment on and close github.com/acme/repo/pull/42?"
        )
        .is_some());

        click(&mut harness, "composer-post");
        let token = match commands.try_recv() {
            Ok(Command::ClosePullRequest {
                item_id,
                token,
                body,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(body, "Superseded by #43");
                token
            }
            other => panic!("Close did not close: {other:?}"),
        };
        let posting = state.posting.get().expect("the close is in flight");
        assert!(posting.closing);
        assert_eq!(posting.token, token);
        assert!(find(harness.root_id(), "Closing").is_some());

        state.settle_issue_comment(token, Ok(()));
        assert!(state.composer.get().is_none(), "closed, the composer goes");

        // Someone else's pull request, with read access only: no close.
        state.open_composer(None, None, String::new(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        assert!(close_offered(app, state));
        app.viewer.set(Some(("reader".into(), String::new())));
        assert!(!close_offered(app, state));
        // Nor on a pull request that is closed already.
        app.viewer.set(Some(("octocat".into(), String::new())));
        let mut closed = pull();
        closed.state = "closed".into();
        state.pull_request.set(Some(Arc::new(closed)));
        assert!(!close_offered(app, state));
    }

    /// Conversation's composer, over the timeline, with the close menu over
    /// the window as the app draws it, in a window `width` wide.
    fn with_close_menu(
        root: TestRoot,
        app: AppState,
        state: ReviewState,
        backend: Rc<crate::backend::Backend>,
        width: f64,
    ) -> HeadlessHarness {
        app.window_width.set(width);
        app.window_height.set(600.0);
        let composer = state.composer.get().unwrap();
        let view = Stack::vertical((
            composer_view(app, state, backend.clone(), composer, ThreadFace::Card),
            crate::review::close_menu::popup(app, state, backend),
        ))
        .style(|s| s.size_full());
        let mut harness = HeadlessHarness::new_with_size(root, view, width, 600.0);
        harness.rebuild();
        harness.paint();
        harness
    }

    fn reference(number: u64, state: perch_core::SubjectState) -> perch_core::IssueReference {
        perch_core::IssueReference {
            number,
            title: format!("Issue {number}"),
            state,
        }
    }

    /// On an open issue the split button reads Close issue, and its menu
    /// offers completed, not planned and duplicate, as GitHub's does. A
    /// pick changes the face, which asks first and closes with the
    /// reason; the pick outlives a refusal. Duplicate searches the
    /// repository's other issues, and picking one goes straight to the
    /// ask. Until GitHub says who may close it only its author is offered
    /// the close, and nobody is once it is closed.
    #[test]
    fn an_issue_closes_as_completed_not_planned_or_a_duplicate() {
        use perch_core::SubjectState;

        let root = TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("octocat".into(), String::new())));
        let state = state_with_item();
        state.issue.set(Some(Arc::new(issue())));
        state.open_composer(None, None, String::new(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut harness = with_close_menu(root, app, state, Rc::new(backend), 800.0);
        assert!(find(harness.root_id(), "Label: \"Close issue\"").is_some());
        assert!(!shown(&harness, "close-ways"));

        click(&mut harness, "subject-close-menu");
        assert!(shown(&harness, "close-ways"));
        assert!(shown(&harness, "close-as-completed"));
        assert!(
            !shown(&harness, "close-as-issue-unfold"),
            "an issue is not closed as one"
        );
        // Under the button, its right edge on the button's.
        let button = find(harness.root_id(), "subject-close-menu")
            .unwrap()
            .get_visual_rect_no_clip();
        let menu = find(harness.root_id(), "close-ways")
            .unwrap()
            .get_visual_rect_no_clip();
        assert!(
            menu.y0 >= button.y1 && (menu.x1 - button.x1).abs() < 2.0,
            "{menu:?} {button:?}"
        );

        click(&mut harness, "close-as-not-planned");
        assert!(!shown(&harness, "close-ways"));
        assert!(commands.try_recv().is_err(), "a pick closes nothing");
        assert!(find(harness.root_id(), "Label: \"Close as not planned\"").is_some());
        click(&mut harness, "subject-close");
        assert!(find(
            harness.root_id(),
            "Close github.com/acme/repo/issues/43 as not planned?"
        )
        .is_some());
        click(&mut harness, "composer-post");
        let token = match commands.try_recv() {
            Ok(Command::CloseIssue {
                item_id,
                token,
                body,
                reason,
            }) => {
                assert_eq!(item_id, "item-1");
                assert_eq!(body, "");
                assert_eq!(reason, IssueCloseReason::NotPlanned);
                token
            }
            other => panic!("Not planned did not close: {other:?}"),
        };
        assert!(find(harness.root_id(), "Closing").is_some());
        state.settle_issue_comment(token, Err("GitHub could not close the issue: 403".into()));
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Close as not planned\"").is_some());

        // A duplicate: the search lists the other issues, not this one
        // and not a pull request.
        click(&mut harness, "subject-close-menu");
        click(&mut harness, "close-as-duplicate");
        assert!(shown(&harness, "close-duplicate"));
        state.mentions.install_references(
            false,
            String::new(),
            vec![
                reference(43, SubjectState::IssueOpen),
                reference(50, SubjectState::PrOpen),
                reference(12, SubjectState::IssueClosed),
            ],
        );
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "close-duplicate-row:12"));
        assert!(!shown(&harness, "close-duplicate-row:43"));
        assert!(!shown(&harness, "close-duplicate-row:50"));
        click(&mut harness, "close-duplicate-row:12");
        assert!(!shown(&harness, "close-ways"));
        assert!(find(
            harness.root_id(),
            "Close github.com/acme/repo/issues/43 as a duplicate of #12?"
        )
        .is_some());
        click(&mut harness, "composer-post");
        match commands.try_recv() {
            Ok(Command::CloseIssue { reason, .. }) => {
                assert_eq!(reason, IssueCloseReason::Duplicate(12))
            }
            other => panic!("Duplicate did not close: {other:?}"),
        }

        // Someone else's issue waits on GitHub's word.
        app.viewer.set(Some(("reader".into(), String::new())));
        assert!(!close_offered(app, state));
        state.issue_closable.set(Some(true));
        assert!(close_offered(app, state));
        state.issue_closable.set(Some(false));
        assert!(!close_offered(app, state));
        // Nor is a closed issue closed again.
        state.issue_closable.set(Some(true));
        let mut closed = issue();
        closed.state = "closed".into();
        state.issue.set(Some(Arc::new(closed)));
        assert!(!close_offered(app, state));
    }

    /// Escape steps back out of the duplicate search to the ways, then
    /// puts the menu away; a press outside it does too.
    #[test]
    fn escape_and_a_press_outside_put_the_menu_away() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("octocat".into(), String::new())));
        let state = state_with_item();
        state.issue.set(Some(Arc::new(issue())));
        state.open_composer(None, None, String::new(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let backend = Rc::new(crate::backend::Backend::detached());
        let mut harness = with_close_menu(root, app, state, backend, 800.0);
        click(&mut harness, "subject-close-menu");
        click(&mut harness, "close-as-duplicate");
        assert!(shown(&harness, "close-duplicate"));
        crate::review::close_menu::back(state);
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "close-as-completed"));
        crate::review::close_menu::back(state);
        assert!(state.close_menu.get().is_none());
        harness.rebuild();
        harness.paint();

        click(&mut harness, "subject-close-menu");
        assert!(shown(&harness, "close-ways"));
        harness.click(5.0, 590.0);
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "close-ways"));
        assert_eq!(
            state.composer_close_reason.get(),
            IssueCloseReason::Completed
        );
    }

    /// A pull request's menu has Close pull request and Close as issue…,
    /// which unfolds the form without sending anything; no reasons. The
    /// yes under the ask reads Close.
    #[test]
    fn a_pull_requests_menu_closes_it_or_closes_it_as_an_issue() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("octocat".into(), String::new())));
        let state = state_with_pull_request();
        state.open_composer(None, None, String::new(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let (backend, mut commands) = crate::backend::Backend::recording();
        let mut harness = with_close_menu(root, app, state, Rc::new(backend), 800.0);
        click(&mut harness, "subject-close-menu");
        assert!(shown(&harness, "close-pull-request"));
        assert!(shown(&harness, "close-as-issue-unfold"));
        assert!(!shown(&harness, "close-as-not-planned"));
        let item_id = state.item.get().unwrap().id.clone();
        assert!(!app
            .issue_drafts
            .with(|d| d.get(&item_id).is_some_and(|d| d.unfolded)));

        click(&mut harness, "close-as-issue-unfold");
        assert!(commands.try_recv().is_err(), "nothing goes from the menu");
        assert!(!shown(&harness, "close-ways"));
        assert!(app
            .issue_drafts
            .with(|d| d.get(&item_id).is_some_and(|d| d.unfolded)));

        click(&mut harness, "subject-close");
        assert!(find(harness.root_id(), "Label: \"Close\"").is_some());

        // Not for a reader who may not close the pull request.
        app.viewer.set(Some(("reader".into(), String::new())));
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "subject-close"));
    }

    /// With both closes offered, the footer keeps to the card in the
    /// narrowest column the window allows, putting what doesn't fit on a
    /// second line, and to one line where there is room.
    #[test]
    fn the_footer_with_both_closes_keeps_inside_a_narrow_card() {
        for width in [480.0, 800.0] {
            let root = TestRoot::new();
            let app = AppState::new();
            app.viewer.set(Some(("octocat".into(), String::new())));
            let state = state_with_pull_request();
            state.open_composer(None, None, "Superseded".into(), sonnet_medium());
            state.set_destination(Destination::GitHub);
            let composer = state.composer.get().unwrap();
            let backend = Rc::new(crate::backend::Backend::detached());
            let view = composer_view(app, state, backend, composer, ThreadFace::Card);
            let mut harness = HeadlessHarness::new_with_size(root, view, width, 400.0);
            harness.rebuild();
            harness.paint();
            let rects: Vec<_> = ["subject-close", "subject-close-menu", "composer-send"]
                .into_iter()
                .map(|name| {
                    find(harness.root_id(), name)
                        .unwrap()
                        .get_visual_rect_no_clip()
                })
                .collect();
            for rect in &rects {
                assert!(rect.x1 <= width, "past the card at {width}: {rect:?}");
            }
            if width == 800.0 {
                assert!(rects
                    .iter()
                    .all(|r| (r.center().y - rects[0].center().y).abs() < 2.0));
            }
        }
    }

    /// With nothing typed the button reads Close pull request, and the
    /// yes closes with no comment.
    #[test]
    fn an_empty_box_closes_the_pull_request_alone() {
        let root = TestRoot::new();
        let app = AppState::new();
        app.viewer.set(Some(("octocat".into(), String::new())));
        let state = state_with_pull_request();
        state.open_composer(None, None, String::new(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        assert!(find(harness.root_id(), "Label: \"Close pull request\"").is_some());

        click(&mut harness, "subject-close");
        assert!(find(harness.root_id(), "Close github.com/acme/repo/pull/42?").is_some());
        click(&mut harness, "composer-post");
        match commands.try_recv() {
            Ok(Command::ClosePullRequest { body, .. }) => assert_eq!(body, ""),
            other => panic!("Close did not close: {other:?}"),
        }
    }

    /// Cancel under the ask gives the footer back, and picking a
    /// destination while asking drops the ask, since it was about the
    /// old one.
    #[test]
    fn cancel_and_a_new_destination_take_the_ask_back() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        state.open_composer(None, None, "Looks good".into(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();

        click(&mut harness, "composer-send");
        assert!(state.composer_confirming.get());
        click(&mut harness, "composer-cancel-post");
        assert!(!state.composer_confirming.get());
        assert_eq!(state.composer_draft.get(), "Looks good");
        assert!(find(harness.root_id(), "Label: \"Comment\"").is_some());

        click(&mut harness, "composer-send");
        assert!(state.composer_confirming.get());
        state.set_destination(Destination::agent(sonnet_medium()));
        harness.rebuild();
        harness.paint();
        assert!(!state.composer_confirming.get());
        assert!(find(harness.root_id(), "Label: \"Send\"").is_some());
        assert!(commands.try_recv().is_err(), "nothing was posted");
    }

    /// A composer opened over another, as Ask about this and Reply do,
    /// starts without the ask or the refusal that were about the old
    /// one: an Enter in the new box is a line, not a yes.
    #[test]
    fn a_composer_opened_over_another_starts_without_its_ask_or_refusal() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        state.open_composer(None, None, "Looks good".into(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        state.composer_confirming.set(true);
        state
            .composer_error
            .set(Some("GitHub could not post the comment: 403".into()));

        state.open_composer_with(
            None,
            None,
            "> quoted".into(),
            Destination::agent(sonnet_medium()),
            None,
        );
        assert!(!state.composer_confirming.get());
        assert!(state.composer_error.get().is_none());

        let composer = state.composer.get().unwrap();
        let (backend, mut commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();
        let root_id = harness.root_id();
        assert!(find(root_id, "Label: \"Send\"").is_some());
        assert!(find(root_id, "composer-post").is_none());
        assert!(find(root_id, "composer-error").is_none());
        harness.dispatch_event(enter(Modifiers::empty()));
        harness.rebuild();
        assert!(commands.try_recv().is_err(), "Enter was a line");
        assert_eq!(state.composer_draft.get(), "> quoted\n");
    }

    /// An issue comment in flight belongs to the composer that sent it.
    /// One opened since is not still, and the answer, come late, does not
    /// close it or put a refusal under it; the flight is over either way.
    #[test]
    fn an_answer_to_a_composer_put_away_settles_nothing_but_the_flight() {
        let state = state_with_pull_request();
        state.open_composer(None, None, "Looks good".into(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let sent = state.composer.get().unwrap().opening;
        state.start_posting(3, "Looks good".into());
        assert!(state.posting_from(sent));

        state.open_composer(None, None, "Another".into(), sonnet_medium());
        let next = state.composer.get().unwrap().opening;
        assert!(
            !state.posting_from(next),
            "nothing of this composer's is in flight"
        );
        assert!(state.posting.get().is_some());

        state.settle_issue_comment(3, Err("GitHub could not post the comment: 403".into()));
        assert!(state.posting.get().is_none());
        assert!(
            state.composer_error.get().is_none(),
            "the refusal was not this composer's"
        );
        assert_eq!(state.composer_draft.get(), "Another");

        state.start_posting(4, "Another".into());
        state.open_composer(None, None, "A third".into(), sonnet_medium());
        state.settle_issue_comment(4, Ok(()));
        assert!(state.posting.get().is_none());
        assert!(
            state.composer.get().is_some(),
            "the third composer is not the one that posted"
        );
        assert_eq!(state.composer_draft.get(), "A third");
    }

    /// With the ask up, emptying the box takes the ask down: there is no
    /// comment left to post.
    #[test]
    fn emptying_the_box_takes_the_ask_back() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        state.open_composer(None, None, "x".into(), sonnet_medium());
        state.set_destination(Destination::GitHub);
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Card);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();

        harness.dispatch_event(enter(crate::ui::OS_MOD));
        harness.rebuild();
        assert!(state.composer_confirming.get());
        harness.dispatch_event(key(
            Key::Named(NamedKey::Backspace),
            Code::Backspace,
            Modifiers::empty(),
        ));
        harness.rebuild();
        harness.paint();
        assert_eq!(state.composer_draft.get(), "");
        assert!(!state.composer_confirming.get());
        assert!(find(harness.root_id(), "Label: \"Comment\"").is_some());
    }

    /// The lines wrap inside the box's padding, and the box's border takes
    /// the accent while the lines have the keyboard. floem lays the lines
    /// out in a layer the size of the editor's padding box, so padding on
    /// the editor itself, as the box once had, left the layer 10px into
    /// the padding on each side and the last word of a line over the
    /// border; and the keyboard is the inner editor view's, so a `focus`
    /// style on anything around it never applied.
    #[test]
    fn the_lines_wrap_inside_the_box_and_the_border_follows_the_keyboard() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = ReviewState::new();
        let mut item = perch_core::Item::new(
            &"acme/repo".parse().unwrap(),
            "2026-09-20T09:00:00Z".parse().unwrap(),
        );
        item.id = "item-1".into();
        state.item.set(Some(Arc::new(item)));
        state.open_composer(
            None,
            None,
            "why?".into(),
            (
                perch_agent::Backend::ClaudeCode,
                "sonnet".into(),
                perch_agent::Effort::Medium,
            ),
        );
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Inline);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 400.0);
        harness.rebuild();
        harness.paint();

        fn find(id: floem::ViewId, name: &str) -> Option<floem::ViewId> {
            if id.debug_name().starts_with(name) {
                return Some(id);
            }
            id.children().into_iter().find_map(|c| find(c, name))
        }
        let text_box = find(harness.root_id(), "editor-box").expect("the box");
        let lines = find(text_box, "Editor View").expect("the lines in it");
        let room = text_box.get_content_rect_local();
        let outer = text_box.get_visual_rect();
        assert!(room.x0 > 0.0, "the box has padding");
        assert_eq!(
            lines.get_visual_rect(),
            floem::kurbo::Rect::new(
                outer.x0 + room.x0,
                outer.y0 + room.y0,
                outer.x0 + room.x1,
                outer.y0 + room.y1,
            ),
            "the lines fill the room inside the padding, and no more"
        );

        assert!(harness.is_focused(lines), "the lines took the keyboard");
        harness.recompute_styles();
        assert_eq!(
            harness
                .get_computed_style(text_box)
                .get(floem::style::BorderLeftColor),
            Some(theme::accent().into()),
            "the border follows the keyboard into the box"
        );
    }

    /// The box opens five lines tall, and the grip along the inside of
    /// its bottom edge drags it taller and shorter, between the two
    /// limits. What the drag sets stays set.
    #[test]
    fn the_grip_drags_the_box_taller_and_shorter() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        state.open_composer(None, None, String::new(), sonnet_medium());
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Inline);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();

        let text_box = find(harness.root_id(), "editor-box").expect("the box");
        let height = move || text_box.get_size().expect("the box is laid out").height;
        assert_eq!(height(), theme::COMPOSER_HEIGHT);
        assert_eq!(state.composer_height.get(), None, "undragged");

        // Grab the grip and take it down sixty pixels: the box follows,
        // and keeps the height when the pointer lets go.
        let grip = find(harness.root_id(), "composer resize handle").expect("the grip");
        let (x, y) = {
            let rect = grip.get_visual_rect_no_clip();
            (rect.center().x, rect.center().y)
        };
        harness.pointer_down(x, y);
        harness.pointer_move(x, y + 60.0);
        assert!(state.composer_resizing.get());
        assert_eq!(
            state.composer_height.get(),
            Some(theme::COMPOSER_HEIGHT + 60.0)
        );
        harness.rebuild();
        harness.paint();
        assert_eq!(height(), theme::COMPOSER_HEIGHT + 60.0);

        // The height is the pointer's distance from the grab, not the
        // last move's, so a drag back up shortens it and cannot drift.
        harness.pointer_move(x, y - 20.0);
        harness.rebuild();
        harness.paint();
        assert_eq!(height(), theme::COMPOSER_HEIGHT - 20.0);

        // Neither limit is passed.
        harness.pointer_move(x, y - 400.0);
        assert_eq!(
            state.composer_height.get(),
            Some(theme::COMPOSER_MIN_HEIGHT)
        );
        harness.pointer_move(x, y + 900.0);
        assert_eq!(
            state.composer_height.get(),
            Some(theme::COMPOSER_MAX_HEIGHT)
        );

        harness.pointer_move(x, y + 100.0);
        harness.pointer_up(x, y + 100.0);
        assert!(!state.composer_resizing.get(), "the drag is over");
        assert_eq!(
            state.composer_height.get(),
            Some(theme::COMPOSER_HEIGHT + 100.0),
            "the box stays where it was left"
        );
    }

    /// How far a box's lines are scrolled, and how far they can be: the
    /// lines run past the box, and the part of them that shows is the box.
    fn scrolled(lines: floem::ViewId) -> (f64, f64) {
        let shown = lines.get_visual_rect();
        let whole = lines.get_visual_rect_no_clip();
        (shown.y0 - whole.y0, whole.height() - shown.height())
    }

    /// Types `text` into the focused box a key at a time, and hands back
    /// how far the box's lines were scrolled after each key.
    fn type_into(harness: &mut HeadlessHarness, lines: floem::ViewId, text: &str) -> Vec<f64> {
        text.chars()
            .map(|ch| {
                let code = if ch == ' ' { Code::Space } else { Code::KeyX };
                harness.dispatch_event(key(
                    Key::Character(ch.to_string()),
                    code,
                    Modifiers::empty(),
                ));
                harness.paint();
                scrolled(lines).0
            })
            .collect()
    }

    /// A question longer than its box opens scrolled to the caret at its
    /// end, and stays there as it is typed into, following the caret onto
    /// a new row. floem forgot the rows of the wrapped line with every key
    /// and put the caret on the line's first one, so the box jumped to the
    /// top and back on alternate keys.
    #[test]
    fn a_long_question_stays_scrolled_to_the_caret_as_it_is_typed() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let question = (1..=80)
            .map(|i| format!("word{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        state.open_composer(None, None, question, sonnet_medium());
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Inline);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();

        let text_box = find(harness.root_id(), "editor-box").expect("the box");
        let lines = find(text_box, "Editor View").expect("the lines in it");
        let (at, end) = scrolled(lines);
        assert!(end > 0.0, "the question is longer than its box");
        assert_eq!(at, end, "the box opens on the caret");

        // Where a row ends depends on the font's widths, so words go in
        // until one wraps.
        let mut offsets = Vec::new();
        for i in 1..=40 {
            offsets.extend(type_into(&mut harness, lines, &format!(" more{i}")));
            if scrolled(lines).1 > end {
                break;
            }
        }
        let (_, end_now) = scrolled(lines);
        assert!(end_now > end, "the words went onto a new row");
        assert!(
            offsets.iter().all(|&at| at >= end),
            "the box stayed down with the caret as it was typed into: {offsets:?}"
        );
        assert_eq!(
            scrolled(lines).0,
            end_now,
            "and followed it onto the new row"
        );
    }

    /// A question of several paragraphs opens scrolled to its end, and a
    /// word typed into its middle leaves the box where it is. The rows
    /// of the paragraphs above the view counted as one each until they
    /// were laid out again, so the box opened short of the caret, and
    /// every key moved it.
    #[test]
    fn a_question_of_paragraphs_opens_on_its_end_and_holds_still_mid_way() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let question = (1..=6)
            .map(|p| {
                (1..=25)
                    .map(|i| format!("w{p}x{i}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        state.open_composer(None, None, question, sonnet_medium());
        let composer = state.composer.get().unwrap();
        let (backend, _commands) = crate::backend::Backend::recording();
        let view = composer_view(app, state, Rc::new(backend), composer, ThreadFace::Inline);
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();

        let text_box = find(harness.root_id(), "editor-box").expect("the box");
        let lines = find(text_box, "Editor View").expect("the lines in it");
        let (at, end) = scrolled(lines);
        assert_eq!(at, end, "the box opens on the caret at the end");

        // Up into the middle of the question, well above where the box
        // opened.
        for _ in 0..14 {
            harness.dispatch_event(key(
                Key::Named(NamedKey::ArrowUp),
                Code::ArrowUp,
                Modifiers::empty(),
            ));
        }
        harness.paint();
        let (mid_way, _) = scrolled(lines);
        assert!(mid_way < end - 100.0, "the caret went up the question");

        let offsets = type_into(&mut harness, lines, "abc");
        assert_eq!(offsets, vec![mid_way; 3], "the box held still");
    }

    #[test]
    fn agent_avatars_show_the_providers_mark_across_messages_pending_runs_and_collapsed_cards() {
        for (backend, model, expected_logo) in [
            ("claude-code", "claude-opus-5-5", "agent-logo:claude-code"),
            ("codex", "gpt-5.5", "agent-logo:codex"),
            ("gemini", "gemini-4-neon", "agent-logo:gemini"),
            ("", "gemini-4-neon", "agent-logo:gemini"),
            ("", "gpt-5.5", "agent-logo:codex"),
            ("claude", "sonnet", "agent-logo:claude-code"),
            ("opencode", "provider/model", "agent-logo:generic"),
            ("", "unknown-model", "agent-logo:generic"),
        ] {
            // Completed answer in an expanded thread.
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            let mut thread = github_thread_with_private_messages();
            thread.messages[2].author = Author::Agent {
                backend: backend.into(),
                model: model.into(),
            };
            thread.messages[2].run = Some(Box::new(RunRecord {
                id: "run-done".into(),
                status: RunStatus::Completed,
                backend: backend.into(),
                model: model.into(),
                ..RunRecord::default()
            }));
            state.comment_threads.set(Arc::new(vec![thread.clone()]));
            let (cmd_backend, _) = crate::backend::Backend::recording();
            let view = messages_view(
                app,
                state,
                Rc::new(cmd_backend),
                thread.id.clone(),
                ThreadFace::Card,
            )
            .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
            harness.rebuild();
            harness.paint();
            assert!(
                find(harness.root_id(), expected_logo).is_some(),
                "completed message for {backend}/{model}: expected {expected_logo}"
            );

            // Pending answer while a run is in flight.
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            let mut pending_thread = github_thread_with_private_messages();
            pending_thread.messages.truncate(2);
            pending_thread.messages[1].run = Some(Box::new(RunRecord {
                id: "run-live".into(),
                status: RunStatus::Running,
                backend: backend.into(),
                requested_model: model.into(),
                ..RunRecord::default()
            }));
            state
                .comment_threads
                .set(Arc::new(vec![pending_thread.clone()]));
            let (cmd_backend, _) = crate::backend::Backend::recording();
            let view = messages_view(
                app,
                state,
                Rc::new(cmd_backend),
                pending_thread.id.clone(),
                ThreadFace::Card,
            )
            .style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 600.0);
            harness.rebuild();
            harness.paint();
            assert!(
                find(harness.root_id(), expected_logo).is_some(),
                "pending run for {backend}/{model}: expected {expected_logo}"
            );

            // Collapsed card whose first message is from an agent reviewer.
            let root = TestRoot::new();
            let app = AppState::new();
            let state = state_with_item();
            let mut review_thread = github_thread_with_private_messages();
            review_thread.messages.truncate(1);
            review_thread.messages[0].origin = ThreadOrigin::Local;
            review_thread.messages[0].author = Author::Agent {
                backend: backend.into(),
                model: model.into(),
            };
            review_thread.messages[0].run = None;
            state
                .comment_threads
                .set(Arc::new(vec![review_thread.clone()]));
            let view = collapsed_row(app, state, review_thread).style(|s| s.width(600.0));
            let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 120.0);
            harness.rebuild();
            harness.paint();
            assert!(
                find(harness.root_id(), expected_logo).is_some(),
                "collapsed card for {backend}/{model}: expected {expected_logo}"
            );
        }
    }

    #[test]
    fn other_reviews_start_collapsed_and_expand_with_use_as_draft_and_unlink() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let at: jiff::Timestamp = "2026-09-18T09:59:00Z".parse().unwrap();
        let draft_thread = CommentThread {
            id: "finding-1".into(),
            worktree_id: "item-1".into(),
            origin: ThreadOrigin::Remote,
            remote: None,
            anchor: Some(perch_core::Anchor {
                path: "src/lib.rs".into(),
                start_line: 42,
                line: 42,
                side: perch_core::Side::Right,
                commit_sha: "abc1234".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: vec![CommentMessage {
                id: "draft-1".into(),
                thread_id: "finding-1".into(),
                origin: ThreadOrigin::Remote,
                author: Author::User,
                body: "**High · Neon winning title**\n\nNeon winning body".into(),
                created_at: at,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        };
        state
            .comment_threads
            .set(Arc::new(vec![draft_thread.clone()]));
        app.update_review_finding(
            "item-1".into(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-neon".into(),
                    item_id: "item-1".into(),
                    stable_key: "lock".into(),
                    thread_id: "finding-1".into(),
                    created_group_id: Some("g-1".into()),
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Present,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: None,
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: at,
                    updated_at: at,
                },
                severity: perch_core::FindingSeverity::High,
                primary_attempt_id: None,
                attributions: vec![
                    ("gemini".into(), "gemini-4-neon".into(), "xhigh".into()),
                    ("claude-code".into(), "opus".into(), "high".into()),
                ],
                seen_in_reviews: vec![1],
                backend: Some("gemini".into()),
                model: Some("gemini-4-neon".into()),
                original_review_number: Some(1),
                title: "Neon winning title".into(),
                other_reviews: vec![crate::review::model::AlternateReview {
                    finding_id: "f-claude".into(),
                    observation_id: "obs-claude".into(),
                    backend: "claude-code".into(),
                    model: "opus".into(),
                    effort: "high".into(),
                    review_number: Some(1),
                    kind: crate::review::model::AlternateReviewKind::Report,
                    severity: perch_core::FindingSeverity::Medium,
                    title: "Claude alternate title".into(),
                    body: "Claude alternate explanation".into(),
                    anchor: Some(perch_core::ReviewAnchor {
                        snapshot_id: "s1".into(),
                        path: "src/lib.rs".into(),
                        side: perch_core::Side::Right,
                        start_line: 40,
                        end_line: 41,
                        commit_sha: "abc1234".into(),
                        blob_sha: "blob".into(),
                    }),
                    can_unlink: true,
                    created_at: at,
                }],
            },
        );

        let (backend, mut commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let view = Stack::vertical((
            cards::finding_controls(
                app,
                state,
                backend.clone(),
                draft_thread.id.clone(),
                theme::THREAD_INSET,
            ),
            cards::other_reviews(
                app,
                state,
                backend,
                draft_thread.id.clone(),
                ThreadFace::Card,
            ),
        ))
        .style(|s| s.flex_col().width(640.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 500.0);
        harness.rebuild();
        harness.paint();

        // Collapsed by default: toggle bar is shown, alternate review list is not.
        assert!(shown(&harness, "other-reviews-toggle"));
        assert!(!shown(&harness, "other-reviews-list"));
        assert!(shown(&harness, "Gemini Neon 4 (xhigh), Claude Opus (high)"));

        // Expanding reveals the alternate review row, severity chip, Use as draft, and Unlink.
        click(&mut harness, "other-reviews-toggle");
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "other-reviews-list"));
        assert!(shown(&harness, "other-review-row"));
        assert!(shown(&harness, "other-review-severity"));
        assert!(shown(&harness, "other-review-use-draft"));
        assert!(shown(&harness, "other-review-unlink"));

        click(&mut harness, "other-review-use-draft");
        match commands.try_recv() {
            Ok(Command::UseReviewAlternate {
                finding_id,
                observation_id,
            }) => {
                assert_eq!(finding_id, "f-neon");
                assert_eq!(observation_id, "obs-claude");
            }
            other => panic!("expected UseReviewAlternate command, got {other:?}"),
        }

        // When the swapped summary arrives, the header puts Claude first and the
        // still-expanded drawer shows Neon with Use as draft and Unlink.
        app.update_review_finding(
            "item-1".into(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-neon".into(),
                    item_id: "item-1".into(),
                    stable_key: "lock".into(),
                    thread_id: "finding-1".into(),
                    created_group_id: Some("g-1".into()),
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Present,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: Some("obs-claude".into()),
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: at,
                    updated_at: at,
                },
                severity: perch_core::FindingSeverity::Medium,
                primary_attempt_id: None,
                attributions: vec![
                    ("claude-code".into(), "opus".into(), "high".into()),
                    ("gemini".into(), "gemini-4-neon".into(), "xhigh".into()),
                ],
                seen_in_reviews: vec![1],
                backend: Some("claude-code".into()),
                model: Some("opus".into()),
                original_review_number: Some(1),
                title: "Claude alternate title".into(),
                other_reviews: vec![crate::review::model::AlternateReview {
                    finding_id: "f-neon".into(),
                    observation_id: "obs-neon".into(),
                    backend: "gemini".into(),
                    model: "gemini-4-neon".into(),
                    effort: "xhigh".into(),
                    review_number: Some(1),
                    kind: crate::review::model::AlternateReviewKind::Report,
                    severity: perch_core::FindingSeverity::High,
                    title: "Neon winning title".into(),
                    body: "Neon winning body".into(),
                    anchor: None,
                    can_unlink: true,
                    created_at: at,
                }],
            },
        );
        harness.rebuild();
        harness.paint();
        assert!(shown(&harness, "Claude Opus (high), Gemini Neon 4 (xhigh)"));
        assert!(shown(&harness, "1 other review · Gemini Neon 4"));
        assert!(shown(&harness, "other-reviews-list"));
        assert!(shown(&harness, "other-review-use-draft"));

        click(&mut harness, "other-review-unlink");
        match commands.try_recv() {
            Ok(Command::UnlinkReviewDuplicate { finding_id }) => {
                assert_eq!(finding_id, "f-neon");
            }
            other => panic!("expected UnlinkReviewDuplicate command, got {other:?}"),
        }

        // Clicking toggle again collapses the drawer.
        click(&mut harness, "other-reviews-toggle");
        harness.rebuild();
        harness.paint();
        assert!(!shown(&harness, "other-reviews-list"));
    }

    #[test]
    fn test_code_pill_appears_on_inline_open_collapsed_and_resolved_threads() {
        use std::collections::BTreeSet;

        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_pull_request();
        let mut test_open = resolvable_thread(false);
        test_open.id = "t-test-open".into();
        let mut test_resolved = resolvable_thread(true);
        test_resolved.id = "t-test-resolved".into();
        let mut prod_open = resolvable_thread(false);
        prod_open.id = "t-prod".into();

        state.comment_threads.set(Arc::new(vec![
            test_open.clone(),
            test_resolved.clone(),
            prod_open.clone(),
        ]));
        let (backend, _commands) = crate::backend::Backend::recording();
        let backend = Rc::new(backend);
        let view = floem::views::Stack::vertical((
            thread_card(app, state, backend.clone(), test_open).debug_name("test-open"),
            thread_card(app, state, backend.clone(), test_resolved).debug_name("test-resolved"),
            thread_card(app, state, backend, prod_open).debug_name("prod-open"),
        ))
        .style(|s| s.width(600.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 900.0);
        harness.rebuild();
        harness.paint();

        let has_pill = |harness: &HeadlessHarness, card: &str| {
            let root = find(harness.root_id(), card).unwrap();
            find(root, "test-code-pill").is_some_and(|id| harness.get_layout_rect(id).width() > 0.0)
        };
        assert!(!has_pill(&harness, "test-open"));
        assert!(!has_pill(&harness, "test-resolved"));
        assert!(!has_pill(&harness, "prod-open"));

        // Engine classification lands: only the test threads show the Test pill.
        state.set_test_threads(Arc::new(BTreeSet::from([
            "t-test-open".into(),
            "t-test-resolved".into(),
        ])));
        harness.rebuild();
        harness.paint();
        assert!(has_pill(&harness, "test-open"));
        assert!(has_pill(&harness, "test-resolved"));
        assert!(!has_pill(&harness, "prod-open"));

        // Collapsing an open test thread keeps the Test pill on the collapsed row.
        state.toggle_card(&CardId::Thread("t-test-open".into()));
        harness.rebuild();
        harness.paint();
        assert!(has_pill(&harness, "test-open"));
        assert!(
            crate::theme::dark_check::light_left(&mut harness).is_empty(),
            "test-code pills follow dark mode"
        );
    }

    #[test]
    fn other_reviews_shows_verification_rows_with_verified_badges_and_without_draft_or_unlink() {
        let root = TestRoot::new();
        let app = AppState::new();
        let state = state_with_item();
        let at: jiff::Timestamp = "2026-12-16T19:13:17Z".parse().unwrap();
        let draft_thread = CommentThread {
            id: "finding-v1".into(),
            worktree_id: "item-1".into(),
            origin: ThreadOrigin::Remote,
            remote: None,
            anchor: Some(perch_core::Anchor {
                path: "src/writer.rs".into(),
                start_line: 283,
                line: 286,
                side: perch_core::Side::Right,
                commit_sha: "558408a".into(),
            }),
            outdated: false,
            resolved: false,
            can_resolve: false,
            created_at: at,
            messages: vec![CommentMessage {
                id: "draft-v1".into(),
                thread_id: "finding-v1".into(),
                origin: ThreadOrigin::Remote,
                author: Author::User,
                body: "**High · Bound memtable flushes**\n\nCodex report".into(),
                created_at: at,
                run: None,
                remote_id: None,
                handle: None,
                html_url: None,
                diff_hunk: None,
                reactions: Default::default(),
            }],
        };
        state
            .comment_threads
            .set(Arc::new(vec![draft_thread.clone()]));
        app.update_review_finding(
            "item-1".into(),
            crate::review::model::ReviewFindingSummary {
                finding: perch_core::Finding {
                    id: "f-codex".into(),
                    item_id: "item-1".into(),
                    stable_key: "wal-flush".into(),
                    thread_id: "finding-v1".into(),
                    created_group_id: Some("g-1".into()),
                    disposition: perch_core::FindingDisposition::Open,
                    verification: perch_core::FindingVerification::Present,
                    dismissal_reason: None,
                    possible_duplicate_of: None,
                    duplicate_of: None,
                    primary_observation_id: None,
                    last_verified_snapshot_id: None,
                    last_verified_head_sha: None,
                    last_checked_snapshot_id: None,
                    last_checked_head_sha: None,
                    created_at: at,
                    updated_at: at,
                },
                severity: perch_core::FindingSeverity::High,
                primary_attempt_id: None,
                attributions: vec![
                    ("codex".into(), "gpt-6.3-astra".into(), "xhigh".into()),
                    ("gemini".into(), "gemini-4-neon".into(), "xhigh".into()),
                ],
                seen_in_reviews: vec![1, 2],
                backend: Some("codex".into()),
                model: Some("gpt-6.3-astra".into()),
                original_review_number: Some(1),
                title: "Bound memtable flushes".into(),
                other_reviews: vec![
                    crate::review::model::AlternateReview {
                        finding_id: "f-codex".into(),
                        observation_id: "obs-gemini-verif".into(),
                        backend: "gemini".into(),
                        model: "gemini-4-neon".into(),
                        effort: "xhigh".into(),
                        review_number: Some(1),
                        kind: crate::review::model::AlternateReviewKind::VerifiedPresent,
                        severity: perch_core::FindingSeverity::High,
                        title: "Bound memtable flushes".into(),
                        body: "Gemini verified the hang in writer.rs:283-286.".into(),
                        anchor: None,
                        can_unlink: false,
                        created_at: at,
                    },
                    crate::review::model::AlternateReview {
                        finding_id: "f-codex".into(),
                        observation_id: "obs-codex-fixed".into(),
                        backend: "codex".into(),
                        model: "gpt-6.3-astra".into(),
                        effort: "xhigh".into(),
                        review_number: Some(2),
                        kind: crate::review::model::AlternateReviewKind::VerifiedFixed,
                        severity: perch_core::FindingSeverity::High,
                        title: "Bound memtable flushes".into(),
                        body: "Fixed in commit abc1234.".into(),
                        anchor: None,
                        can_unlink: false,
                        created_at: at,
                    },
                ],
            },
        );

        let (backend, _commands) = crate::backend::Backend::recording();
        let view = cards::other_reviews(
            app,
            state,
            Rc::new(backend),
            draft_thread.id.clone(),
            ThreadFace::Card,
        )
        .style(|s| s.width(640.0));
        let mut harness = HeadlessHarness::new_with_size(root, view, 800.0, 500.0);
        harness.rebuild();
        harness.paint();

        assert!(shown(&harness, "other-reviews-toggle"));
        assert!(!shown(&harness, "other-reviews-list"));

        click(&mut harness, "other-reviews-toggle");
        harness.rebuild();
        harness.paint();

        assert!(shown(&harness, "other-reviews-list"));
        assert!(shown(&harness, "other-review-verified"));
        assert!(shown(&harness, "other-review-verified-fixed"));
        assert!(shown(&harness, "other-review-copy"));
        assert!(!shown(&harness, "other-review-severity"));
        assert!(!shown(&harness, "other-review-use-draft"));
        assert!(!shown(&harness, "other-review-unlink"));
    }
}

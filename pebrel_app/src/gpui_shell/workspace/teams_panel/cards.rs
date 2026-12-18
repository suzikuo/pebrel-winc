//! Native GPUI rendering and interaction state for versioned chat cards.
//!
//! The transcript cache renders cards from [`CardEntry`] snapshots while the
//! panel owns drafts, text inputs and the submit re-entry guard. Server state is
//! authoritative; local overrides only bridge the gap between a successful
//! submit response and the next snapshot poll.

use super::*;
use super::chat_feed::ChatFeed;
use crate::i18n::{Message as I18nMessage, UiLanguage};
use crate::teams::{
    CardDraft, CardQuestion, CardResponse, CardState, CardSubmitError, CardSubmitOutcome,
    CardValidationIssue, CardValidationKind, MessageCard, response_summary_pairs,
};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardFailure {
    pub(super) code: String,
    pub(super) status: u16,
    pub(super) detail: Option<String>,
    pub(super) card_state: Option<CardState>,
}

impl CardFailure {
    fn offline() -> Self {
        Self { code: "hub_unavailable".to_owned(), status: 0, detail: None, card_state: None }
    }

    fn from_submit(error: CardSubmitError) -> Self {
        Self {
            code: error.code,
            status: error.status,
            detail: error.detail,
            card_state: error.card_state,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CardEntry {
    pub(super) draft: CardDraft,
    pub(super) issues: Vec<CardValidationIssue>,
    pub(super) submitting: bool,
    pub(super) error: Option<CardFailure>,
    /// Last submitted response; kept so a failed quick-card click can retry.
    pub(super) retry_response: Option<CardResponse>,
    pub(super) override_state: Option<CardState>,
    pub(super) response: Option<CardResponse>,
}

/// Panel-owned interactive state for every rendered card. Grouped so the
/// panel struct only exposes one card capability field.
pub(super) struct CardUiStore {
    pub(super) submit_card_fn: TeamsSubmitCard,
    pub(super) entries: HashMap<String, CardEntry>,
    pub(super) inputs: HashMap<(String, String), Entity<InputState>>,
}

impl Default for CardUiStore {
    fn default() -> Self {
        Self {
            submit_card_fn: Arc::new(super::fetch::default_submit_card),
            entries: HashMap::new(),
            inputs: HashMap::new(),
        }
    }
}

impl CardEntry {
    fn clear_question_state(&mut self, question_id: &str) {
        self.issues.retain(|issue| issue.question_id != question_id);
        self.error = None;
        self.retry_response = None;
    }

    fn effective_state(&self, message: &TeamMessage) -> CardState {
        self.override_state
            .clone()
            .or_else(|| message.card_state.clone())
            .unwrap_or_default()
    }
}

impl TeamsPanel {
    pub(super) fn ensure_card_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut pending: Vec<(String, String, String)> = Vec::new();
        for message in self.data.thread_messages.iter().chain(self.data.recent_messages.iter()) {
            let Some(card) = &message.card else { continue };
            for question in card.questions.iter().filter(|question| question.is_text()) {
                let key = (message.id.clone(), question.id.clone());
                if self.card_ui.inputs.contains_key(&key)
                    || pending.iter().any(|(mid, qid, _)| mid == &key.0 && qid == &key.1)
                {
                    continue;
                }
                let placeholder = question
                    .placeholder
                    .clone()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| language.text(I18nMessage::WorkspaceTeamsCardFeedbackPlaceholder).to_owned());
                pending.push((message.id.clone(), question.id.clone(), placeholder));
            }
        }
        for (message_id, question_id, placeholder) in pending {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let subscribed_message = message_id.clone();
            let subscribed_question = question_id.clone();
            cx.subscribe_in(&input, window, move |panel, source, event: &InputEvent, _window, cx| {
                let key = (subscribed_message.clone(), subscribed_question.clone());
                if panel.card_ui.inputs.get(&key) != Some(source) {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let text = source.read(cx).value().to_string();
                    panel.card_set_text(
                        subscribed_message.clone(),
                        subscribed_question.clone(),
                        text,
                        cx,
                    );
                }
            })
            .detach();
            self.card_ui.inputs.insert((message_id, question_id), input);
        }
    }

    fn card_locked(&self, message_id: &str) -> bool {
        self.card_ui.entries.get(message_id).is_some_and(|entry| {
            entry.submitting
                || entry
                    .override_state
                    .as_ref()
                    .is_some_and(|state| !state.status.trim().is_empty() && !state.is_open())
        })
    }

    pub(super) fn card_toggle_option(
        &mut self,
        message_id: String,
        question: CardQuestion,
        option_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.card_locked(&message_id) {
            return;
        }
        let entry = self.card_ui.entries.entry(message_id.clone()).or_default();
        entry.draft.toggle_option(&question, &option_id);
        entry.clear_question_state(&question.id);
        self.sync_chat_feed(cx);
        cx.notify();
    }

    pub(super) fn card_set_text(
        &mut self,
        message_id: String,
        question_id: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.card_locked(&message_id) {
            return;
        }
        let entry = self.card_ui.entries.entry(message_id).or_default();
        entry.draft.set_text(&question_id, text);
        entry.clear_question_state(&question_id);
        self.sync_chat_feed(cx);
        cx.notify();
    }

    pub(super) fn card_quick_submit(
        &mut self,
        message_id: String,
        card: MessageCard,
        question: CardQuestion,
        option_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.card_locked(&message_id) {
            return;
        }
        let entry = self.card_ui.entries.entry(message_id.clone()).or_default();
        entry.draft.toggle_option(&question, &option_id);
        entry.clear_question_state(&question.id);
        match entry.draft.build_response(&card) {
            Ok(response) => self.submit_card_response(message_id, response, cx),
            Err(issues) => {
                entry.issues = issues;
                self.sync_chat_feed(cx);
                cx.notify();
            },
        }
    }

    pub(super) fn card_submit(
        &mut self,
        message_id: String,
        card: MessageCard,
        cx: &mut Context<Self>,
    ) {
        if self.card_locked(&message_id) {
            return;
        }
        let response = {
            let entry = self.card_ui.entries.entry(message_id.clone()).or_default();
            match entry.draft.build_response(&card) {
                Ok(response) => {
                    entry.issues.clear();
                    response
                },
                Err(issues) => {
                    entry.issues = issues;
                    entry.error = None;
                    self.sync_chat_feed(cx);
                    cx.notify();
                    return;
                },
            }
        };
        self.submit_card_response(message_id, response, cx);
    }

    pub(super) fn card_retry(&mut self, message_id: String, card: MessageCard, cx: &mut Context<Self>) {
        if self.card_locked(&message_id) {
            return;
        }
        let retry = self.card_ui.entries.get(&message_id).and_then(|entry| entry.retry_response.clone());
        if let Some(response) = retry {
            self.submit_card_response(message_id, response, cx);
        } else {
            self.card_submit(message_id, card, cx);
        }
    }

    fn submit_card_response(
        &mut self,
        message_id: String,
        response: CardResponse,
        cx: &mut Context<Self>,
    ) {
        let offline = !self.online
            || self.data.daemon_offline
            || self.data.approval_config.daemon_offline;
        let project_id = self.data.project.as_ref().map(|project| project.id.clone());
        if offline || project_id.is_none() {
            let entry = self.card_ui.entries.entry(message_id.clone()).or_default();
            entry.submitting = false;
            entry.error = Some(CardFailure::offline());
            entry.retry_response = Some(response);
            self.sync_chat_feed(cx);
            cx.notify();
            return;
        }
        let project_id = project_id.expect("checked above");
        let entry = self.card_ui.entries.entry(message_id.clone()).or_default();
        entry.submitting = true;
        entry.error = None;
        entry.issues.clear();
        entry.retry_response = Some(response.clone());
        self.sync_chat_feed(cx);
        cx.notify();

        let submit = self.card_ui.submit_card_fn.clone();
        let generation = self.generation;
        let submitted_message = message_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (submit)(&project_id, &message_id, &response) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                let state_update = {
                    let entry = panel.card_ui.entries.entry(submitted_message.clone()).or_default();
                    entry.submitting = false;
                    match result {
                        Ok(outcome) => {
                            entry.override_state = Some(outcome.card_state.clone());
                            entry.response = outcome
                                .response
                                .clone()
                                .or_else(|| outcome.card_state.response.clone());
                            entry.error = None;
                            entry.issues.clear();
                            entry.retry_response = None;
                            Some(outcome.card_state)
                        },
                        Err(error) => {
                            let state = error.card_state.clone();
                            if let Some(state) = state.clone() {
                                entry.override_state = Some(state);
                            }
                            entry.error = Some(CardFailure::from_submit(error));
                            state
                        },
                    }
                };
                if let Some(state) = state_update {
                    panel.update_message_card_state(&submitted_message, state);
                }
                panel.sync_chat_feed(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn update_message_card_state(&mut self, message_id: &str, state: CardState) {
        for message in self
            .data
            .thread_messages
            .iter_mut()
            .chain(self.data.recent_messages.iter_mut())
        {
            if message.id == message_id {
                message.card_state = Some(state.clone());
            }
        }
    }
}

pub(super) fn render_card_body(
    message: &TeamMessage,
    card: &MessageCard,
    entry: &CardEntry,
    inputs: &HashMap<(String, String), Entity<InputState>>,
    panel: &gpui::WeakEntity<TeamsPanel>,
    language: UiLanguage,
    window: &mut Window,
    cx: &mut Context<ChatFeed>,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let danger = theme.danger;
    let foreground = theme.foreground;
    let message_id = message.id.clone();
    let state = entry.effective_state(message);
    let status = if state.status.trim().is_empty() { "open" } else { state.status.as_str() };
    let interactive = status == "open";

    let mut column = v_flex()
        .id(SharedString::from(format!("teams-card-{message_id}")))
        .debug_selector({
            let id = message_id.clone();
            move || format!("teams-card-{id}")
        })
        .w_full()
        .min_w_0()
        .gap_2()
        .on_action(|_: &gpui_component::input::Enter, _, cx| cx.stop_propagation())
        .on_action(|_: &gpui_component::input::Escape, _, cx| cx.stop_propagation());

    // Title + description wrap inside the existing message bubble width.
    column = column.child(
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(foreground)
                    .debug_selector({
                        let id = message_id.clone();
                        move || format!("teams-card-title-{id}")
                    })
                    .child(card.title.clone()),
            )
            .when_some(card.description.clone(), |view, description| {
                view.child(div().w_full().min_w_0().text_xs().text_color(muted).child(description))
            }),
    );

    if interactive {
        if card.quick_submit {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .debug_selector({
                        let id = message_id.clone();
                        move || format!("teams-card-quick-hint-{id}")
                    })
                    .child(language.text(I18nMessage::WorkspaceTeamsCardQuickHint)),
            );
        }
        for question in &card.questions {
            column = column.child(render_question(
                message,
                card,
                question,
                entry,
                inputs,
                panel,
                language,
                interactive,
                window,
                cx,
            ));
        }
        if !card.quick_submit {
            let label = card
                .submit_label
                .clone()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| language.text(I18nMessage::WorkspaceTeamsCardSubmit).to_owned());
            let label = if entry.submitting {
                language.text(I18nMessage::WorkspaceTeamsCardSubmitting).to_owned()
            } else {
                label
            };
            let card_for_submit = card.clone();
            let mid = message_id.clone();
            column = column.child(h_flex().w_full().justify_end().child(card_action_button(
                format!("teams-card-submit-{message_id}"),
                label,
                true,
                entry.submitting,
                entry.submitting,
                panel,
                move |panel, _, cx| {
                    panel.card_submit(mid.clone(), card_for_submit.clone(), cx);
                },
                window,
                cx,
            )));
        } else if entry.submitting {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .debug_selector({
                        let id = message_id.clone();
                        move || format!("teams-card-submitting-{id}")
                    })
                    .child(language.text(I18nMessage::WorkspaceTeamsCardSubmitting)),
            );
        }
        if let Some(failure) = &entry.error {
            let detail = card_failure_text(language, failure);
            let card_for_retry = card.clone();
            let mid = message_id.clone();
            column = column.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .debug_selector({
                        let id = message_id.clone();
                        move || format!("teams-card-error-{id}")
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .min_w_0()
                            .text_xs()
                            .text_color(danger)
                            .child(detail),
                    )
                    .child(card_action_button(
                        format!("teams-card-retry-{message_id}"),
                        language.text(I18nMessage::WorkspaceTeamsCardRetry).to_owned(),
                        false,
                        entry.submitting,
                        false,
                        panel,
                        move |panel, _, cx| panel.card_retry(mid.clone(), card_for_retry.clone(), cx),
                        window,
                        cx,
                    )),
            );
        }
    } else {
        column = column.child(render_closed_state(message, card, entry, &state, language, cx));
    }

    column
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(muted)
                .child(if card.visibility == "shared" {
                    language.text(I18nMessage::WorkspaceTeamsCardResultsShared).to_owned()
                } else {
                    language.text(I18nMessage::WorkspaceTeamsCardResultsPrivate).to_owned()
                }),
        )
        .into_any_element()
}

fn render_question(
    message: &TeamMessage,
    card: &MessageCard,
    question: &CardQuestion,
    entry: &CardEntry,
    inputs: &HashMap<(String, String), Entity<InputState>>,
    panel: &gpui::WeakEntity<TeamsPanel>,
    language: UiLanguage,
    interactive: bool,
    window: &mut Window,
    cx: &mut Context<ChatFeed>,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let foreground = theme.foreground;
    let danger = theme.danger;
    let primary = theme.primary;
    let border = theme.border;
    let background = theme.background;
    let secondary = theme.secondary;
    let message_id = message.id.clone();
    let question_id = question.id.clone();
    let selector_base = format!("teams-card-question-{message_id}-{question_id}");
    let mut column = v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .debug_selector({
            let selector = selector_base.clone();
            move || selector.clone()
        });

    let mark = if question.required {
        language.text(I18nMessage::WorkspaceTeamsCardRequiredMark)
    } else {
        language.text(I18nMessage::WorkspaceTeamsCardOptionalMark)
    };
    column = column.child(
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .text_color(foreground)
                    .child(question.prompt.clone()),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(muted)
                    .child(div().child(mark))
                    .when(question.is_multi(), |row| {
                        let hint = multi_hint(question, language);
                        row.child(div().min_w_0().child(hint))
                    })
                    .when(question.is_text(), |row| {
                        let max = question.max_chars().to_string();
                        row.child(div().min_w_0().child(language.format(
                            I18nMessage::WorkspaceTeamsCardTooLong,
                            &[("max", &max)],
                        )))
                    }),
            ),
    );

    if interactive {
        if question.is_text() {
            let input_selector = format!("teams-card-input-{message_id}-{question_id}");
            let input = inputs.get(&(message_id.clone(), question_id.clone())).cloned();
            column = column.child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector({
                        let selector = input_selector.clone();
                        move || selector.clone()
                    })
                    .when_some(input, |view, input| {
                        view.child(
                            Input::new(&input)
                                .w_full()
                                .disabled(entry.submitting)
                                .accessibility_id(SharedString::from(format!(
                                    "teams-card-feedback-{message_id}-{question_id}"
                                ))),
                        )
                    }),
            );
        } else {
            let mut options = v_flex().w_full().min_w_0().gap_1();
            for option in &question.options {
                let option_id = option.id.clone();
                let selected = entry.draft.is_selected(&question_id, &option_id);
                let focus_key = format!("teams-card-option-focus-{message_id}-{question_id}-{option_id}");
                let focus_entity = window.use_keyed_state(
                    SharedString::from(focus_key),
                    cx,
                    |_, cx| cx.focus_handle(),
                );
                let focus = focus_entity.read(cx).clone();
                let focused = focus.is_focused(window);
                let selector = format!("teams-card-option-{message_id}-{question_id}-{option_id}");
                let selected_mark = if selected {
                    language.text(I18nMessage::WorkspaceTeamsCardSelectedMark).to_owned()
                } else if question.is_multi() {
                    language.text(I18nMessage::WorkspaceTeamsCardUnselectedMulti).to_owned()
                } else {
                    language.text(I18nMessage::WorkspaceTeamsCardUnselectedSingle).to_owned()
                };
                let question_for_click = question.clone();
                let mid_for_click = message_id.clone();
                let card_for_click = card.clone();
                let option_for_click = option_id.clone();
                let question_for_key = question.clone();
                let mid_for_key = message_id.clone();
                let card_for_key = card.clone();
                let option_for_key = option_id.clone();
                let quick = card.quick_submit;
                let option_label = option.label.clone();
                let option_description = option.description.clone();
                let role = if question.is_multi() {
                    gpui::accesskit::Role::CheckBox
                } else {
                    gpui::accesskit::Role::RadioButton
                };
                let row = div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .role(role)
                    .aria_label(option_label.clone())
                    .aria_toggled(if selected {
                        gpui::accesskit::Toggled::True
                    } else {
                        gpui::accesskit::Toggled::False
                    })
                    .track_focus(&focus.clone().tab_stop(true))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if focused {
                        foreground
                    } else if selected {
                        primary
                    } else {
                        border
                    })
                    .when(selected, |row| row.bg(primary.opacity(0.12)))
                    .when(focused, |row| row.bg(secondary))
                    .when(!selected && !focused, |row| row.bg(background))
                    .when(entry.submitting, |row| row.opacity(0.55))
                    .hover(move |style| style.bg(secondary))
                    .active(move |style| style.bg(primary.opacity(0.18)))
                    .cursor_pointer()
                    .on_click(chat_listener(panel, move |panel, _, _, cx| {
                        cx.stop_propagation();
                        if quick {
                            panel.card_quick_submit(
                                mid_for_click.clone(),
                                card_for_click.clone(),
                                question_for_click.clone(),
                                option_for_click.clone(),
                                cx,
                            );
                        } else {
                            panel.card_toggle_option(
                                mid_for_click.clone(),
                                question_for_click.clone(),
                                option_for_click.clone(),
                                cx,
                            );
                        }
                    }))
                    .on_key_down(chat_listener(panel, move |panel, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            if quick {
                                panel.card_quick_submit(
                                    mid_for_key.clone(),
                                    card_for_key.clone(),
                                    question_for_key.clone(),
                                    option_for_key.clone(),
                                    cx,
                                );
                            } else {
                                panel.card_toggle_option(
                                    mid_for_key.clone(),
                                    question_for_key.clone(),
                                    option_for_key.clone(),
                                    cx,
                                );
                            }
                        }
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(primary)
                            .child(selected_mark),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().w_full().min_w_0().child(option_label))
                            .when_some(option_description, |view, description| {
                                view.child(div().w_full().min_w_0().text_xs().text_color(muted).child(description))
                            }),
                    );
                options = options.child(row);
            }
            column = column.child(options);
        }
    }

    if let Some(issue) = entry.issues.iter().find(|issue| issue.question_id == question_id) {
        let text = validation_issue_text_for(language, issue, question);
        column = column.child(
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(danger)
                .debug_selector({
                    let id = message_id.clone();
                    let qid = question_id.clone();
                    move || format!("teams-card-issue-{id}-{qid}")
                })
                .child(text),
        );
    }
    column.into_any_element()
}

fn multi_hint(question: &CardQuestion, language: UiLanguage) -> String {
    let min = question.min_selected();
    let max = question.max_selected();
    if min > 0 && min == max {
        return language.format(I18nMessage::WorkspaceTeamsCardChooseAtLeast, &[("min", &min.to_string())]);
    }
    if min > 0 {
        let min_text = min.to_string();
        let max_text = max.to_string();
        return language.format(
            I18nMessage::WorkspaceTeamsCardMultiRange,
            &[("min", &min_text), ("max", &max_text)],
        );
    }
    language.format(I18nMessage::WorkspaceTeamsCardMultiAtMost, &[("max", &max.to_string())])
}

fn render_closed_state(
    message: &TeamMessage,
    card: &MessageCard,
    entry: &CardEntry,
    state: &CardState,
    language: UiLanguage,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let status_color = if state.is_answered() {
        theme.success
    } else if state.is_expired() || state.is_closed() {
        theme.muted_foreground
    } else {
        theme.primary
    };
    let message_id = message.id.clone();
    let answered_by = state.answered_by.clone().unwrap_or_default();
    let status_label = if state.is_answered() {
        if answered_by == "human" || answered_by.is_empty() {
            language.text(I18nMessage::WorkspaceTeamsCardSubmitted).to_owned()
        } else {
            let who = participant_label(language, &[], &answered_by);
            language.format(I18nMessage::WorkspaceTeamsCardAnsweredBy, &[("who", &who)])
        }
    } else if state.is_expired() {
        language.text(I18nMessage::WorkspaceTeamsCardExpired).to_owned()
    } else if state.is_closed() {
        language.text(I18nMessage::WorkspaceTeamsCardClosed).to_owned()
    } else {
        language.text(I18nMessage::WorkspaceTeamsCardAnswered).to_owned()
    };
    let detail = if state.is_expired() {
        language.text(I18nMessage::WorkspaceTeamsCardExpiredDetail).to_owned()
    } else if state.is_closed() {
        let reason = state.reason.as_deref().unwrap_or("closed");
        if reason == "closed" || reason.is_empty() {
            language.text(I18nMessage::WorkspaceTeamsCardClosedDefault).to_owned()
        } else {
            language.format(I18nMessage::WorkspaceTeamsCardClosedDetail, &[("reason", reason)])
        }
    } else if state.is_answered() && answered_by != "human" && state.response.is_none() {
        language.text(I18nMessage::WorkspaceTeamsCardAnsweredOther).to_owned()
    } else {
        String::new()
    };

    let mut column = v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .debug_selector({
            let id = message_id.clone();
            move || format!("teams-card-status-{id}")
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .px_1()
                        .rounded_md()
                        .border_1()
                        .border_color(status_color)
                        .text_xs()
                        .text_color(status_color)
                        .when(state.is_answered(), |badge| badge.child("✓ "))
                        .child(status_label.clone()),
                )
                .when(!detail.is_empty(), |row| {
                    row.child(div().flex_1().min_w_0().text_xs().text_color(muted).child(detail))
                }),
        );
    let response = state.response.clone().or_else(|| entry.response.clone());
    if let Some(response) = response {
        for (question, (prompt, value)) in card
            .questions
            .iter()
            .zip(response_summary_pairs(card, &response))
        {
            let qid = question.id.clone();
            let id = message_id.clone();
            column = column.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .debug_selector(move || format!("teams-card-answer-{id}-{qid}"))
                    .child(div().w_full().min_w_0().text_xs().text_color(muted).child(prompt))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_sm()
                            .child(if value.trim().is_empty() { "—".to_owned() } else { value }),
                    ),
            );
        }
    } else if state.is_answered() && state.answered_by.as_deref() == Some("human") {
        // Local response fallback when a response body was not echoed back.
        if let Some(response) = &entry.response {
            for (question, (prompt, value)) in
                card.questions.iter().zip(response_summary_pairs(card, response))
            {
                let qid = question.id.clone();
                let id = message_id.clone();
                column = column.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(move || format!("teams-card-answer-{id}-{qid}"))
                        .child(div().text_xs().text_color(muted).child(prompt))
                        .child(div().text_sm().child(value)),
                );
            }
        }
    }
    column.into_any_element()
}

fn card_action_button(
    selector: String,
    label: String,
    primary: bool,
    disabled: bool,
    loading: bool,
    panel: &gpui::WeakEntity<TeamsPanel>,
    on_activate: impl Fn(&mut TeamsPanel, &mut Window, &mut Context<'_, TeamsPanel>) + 'static,
    window: &mut Window,
    cx: &mut Context<ChatFeed>,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let foreground = theme.foreground;
    let primary_color = theme.primary;
    let primary_foreground = theme.primary_foreground;
    let border_theme = theme.border;
    let background = theme.background;
    let secondary = theme.secondary;
    let focus_entity = window.use_keyed_state(
        SharedString::from(selector.clone()),
        cx,
        |_, cx| cx.focus_handle(),
    );
    let focus = focus_entity.read(cx).clone();
    let focused = focus.is_focused(window);
    let on_activate = Rc::new(on_activate);
    let border_color = if focused {
        foreground
    } else if primary {
        primary_color
    } else {
        border_theme
    };
    let bg = if primary { primary_color } else { background };
    let fg = if primary { primary_foreground } else { foreground };
    let mut button = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector({
            let selector = selector.clone();
            move || selector.clone()
        })
        .role(gpui::accesskit::Role::Button)
        .aria_label(label.clone())
        .track_focus(&focus.clone().tab_stop(!disabled))
        .px_2()
        .py_1()
        .min_h(px(30.))
        .rounded_md()
        .border_1()
        .border_color(border_color)
        .bg(bg)
        .text_color(fg)
        .flex()
        .items_center()
        .justify_center()
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .when(loading, |row| row.child(div().text_xs().child("…")))
                .when(focused, |row| row.child(div().text_xs().child("▸")))
                .child(div().min_w_0().child(label)),
        )
        .when(disabled, |button| button.opacity(0.55))
        .when(!disabled, |button| {
            let hover_bg = if primary { primary_color.opacity(0.88) } else { secondary };
            let active_bg = if primary { primary_color.opacity(0.78) } else { primary_color.opacity(0.16) };
            button
                .cursor_pointer()
                .hover(move |style| style.bg(hover_bg))
                .active(move |style| style.bg(active_bg))
        });
    if !disabled {
        let click_handler = on_activate.clone();
        let key_handler = on_activate;
        button = button
            .on_click(chat_listener(panel, move |panel, _, window, cx| {
                cx.stop_propagation();
                click_handler(panel, window, cx);
            }))
            .on_key_down(chat_listener(panel, move |panel, event: &gpui::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    key_handler(panel, window, cx);
                }
            }));
    }
    button.into_any_element()
}

pub(super) fn card_failure_text(language: UiLanguage, failure: &CardFailure) -> String {
    let code = failure.code.trim();
    let lower = code.to_ascii_lowercase();
    if failure.status == 0
        || failure.status == 502
        || failure.status == 503
        || lower.contains("hub_unavailable")
        || lower.contains("daemon_offline")
        || lower.contains("daemon_unreachable")
        || lower.contains("timeout")
        || lower.contains("http_5")
    {
        return language.text(I18nMessage::WorkspaceTeamsCardOffline).to_owned();
    }
    match lower.as_str() {
        "card_expired" => language.text(I18nMessage::WorkspaceTeamsCardExpiredDetail).to_owned(),
        "card_closed" => {
            let reason = failure
                .card_state
                .as_ref()
                .and_then(|state| state.reason.as_deref())
                .unwrap_or("closed");
            if reason.is_empty() || reason == "closed" {
                language.text(I18nMessage::WorkspaceTeamsCardClosedDefault).to_owned()
            } else {
                language.format(I18nMessage::WorkspaceTeamsCardClosedDetail, &[("reason", reason)])
            }
        },
        "card_already_answered" => {
            language.text(I18nMessage::WorkspaceTeamsCardAlreadyAnswered).to_owned()
        },
        "responder_not_allowed" => {
            language.text(I18nMessage::WorkspaceTeamsCardResponderNotAllowed).to_owned()
        },
        "card_not_found" => language.text(I18nMessage::WorkspaceTeamsCardNotFound).to_owned(),
        "invalid_option" | "invalid_card_response" | "missing_answer" | "selection_limit"
        | "text_too_long" | "unknown_question" => {
            language.text(I18nMessage::WorkspaceTeamsCardInvalidResponse).to_owned()
        },
        _ => {
            let reason = failure
                .detail
                .clone()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| code.to_owned());
            language.format(I18nMessage::WorkspaceTeamsCardFailed, &[("reason", &reason)])
        },
    }
}

pub(super) fn validation_issue_text_for(
    language: UiLanguage,
    issue: &CardValidationIssue,
    question: &CardQuestion,
) -> String {
    match &issue.kind {
        CardValidationKind::Required if !question.is_text() => {
            language.text(I18nMessage::WorkspaceTeamsCardChooseOne).to_owned()
        },
        _ => validation_issue_text(language, issue),
    }
}

pub(super) fn validation_issue_text(language: UiLanguage, issue: &CardValidationIssue) -> String {
    match issue.kind {
        CardValidationKind::Required => {
            language.text(I18nMessage::WorkspaceTeamsCardRequired).to_owned()
        },
        CardValidationKind::ChooseAtLeast(min) => {
            if min <= 1 {
                language.text(I18nMessage::WorkspaceTeamsCardChooseOne).to_owned()
            } else {
                let min_text = min.to_string();
                language.format(I18nMessage::WorkspaceTeamsCardChooseAtLeast, &[("min", &min_text)])
            }
        },
        CardValidationKind::ChooseAtMost(max) => {
            let max_text = max.to_string();
            language.format(I18nMessage::WorkspaceTeamsCardChooseAtMost, &[("max", &max_text)])
        },
        CardValidationKind::TooLong(max) => {
            let max_text = max.to_string();
            language.format(I18nMessage::WorkspaceTeamsCardTooLong, &[("max", &max_text)])
        },
        CardValidationKind::UnknownOption => {
            language.text(I18nMessage::WorkspaceTeamsCardInvalidOption).to_owned()
        },
    }
}

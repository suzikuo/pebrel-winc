//! Interactive chat-card domain model shared by the transcript UI.
//!
//! The Hub owns card state and submissions. This module only parses the
//! versioned card payload, holds the local draft, validates it in place and
//! exposes the dedicated submit call.

use std::collections::BTreeMap;

use super::{HubClient, Message, encode_path_segment};
use serde::{Deserialize, Serialize};

fn card_version() -> u32 {
    1
}

fn card_visibility() -> String {
    "author".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageCard {
    #[serde(default = "card_version")]
    pub version: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub questions: Vec<CardQuestion>,
    #[serde(default)]
    pub quick_submit: bool,
    #[serde(default)]
    pub submit_label: Option<String>,
    #[serde(default = "card_visibility")]
    pub visibility: String,
    #[serde(default)]
    pub responders: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

impl Default for MessageCard {
    fn default() -> Self {
        Self {
            version: 1,
            title: String::new(),
            description: None,
            questions: Vec::new(),
            quick_submit: false,
            submit_label: None,
            visibility: "author".to_owned(),
            responders: vec!["human".to_owned()],
            expires_at: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardQuestion {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub options: Vec<CardOption>,
    #[serde(default)]
    pub min: Option<usize>,
    #[serde(default)]
    pub max: Option<usize>,
    #[serde(default)]
    pub max_length: Option<usize>,
    #[serde(default)]
    pub placeholder: Option<String>,
}

impl CardQuestion {
    pub fn is_single(&self) -> bool {
        self.kind == "single"
    }

    pub fn is_multi(&self) -> bool {
        self.kind == "multi"
    }

    pub fn is_text(&self) -> bool {
        self.kind == "text"
    }

    pub fn min_selected(&self) -> usize {
        self.min.unwrap_or(if self.required { 1 } else { 0 })
    }

    pub fn max_selected(&self) -> usize {
        self.max.unwrap_or(self.options.len().max(1))
    }

    pub fn max_chars(&self) -> usize {
        self.max_length.unwrap_or(280)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardOption {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardResponse {
    #[serde(default)]
    pub answers: Vec<CardAnswer>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAnswer {
    #[serde(default)]
    pub question_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub option_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardState {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub answered_at: Option<String>,
    #[serde(default)]
    pub answered_by: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
    #[serde(default)]
    pub closed_by: Option<String>,
    #[serde(default)]
    pub response: Option<CardResponse>,
}

impl CardState {
    pub fn is_open(&self) -> bool {
        self.status == "open"
    }

    pub fn is_answered(&self) -> bool {
        self.status == "answered"
    }

    pub fn is_expired(&self) -> bool {
        self.status == "expired"
    }

    pub fn is_closed(&self) -> bool {
        self.status == "closed"
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardResult {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub card_id: String,
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub responder: String,
    #[serde(default)]
    pub submitted_at: Option<String>,
    #[serde(default)]
    pub answers: Vec<CardResultAnswer>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardResultAnswer {
    #[serde(default)]
    pub question_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub option_ids: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub text: Option<String>,
}

/// Local unsent selections for one rendered card. Kept across polls, focus
/// changes and transient submit failures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardDraft {
    pub option_selections: BTreeMap<String, Vec<String>>,
    pub text_values: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardValidationKind {
    Required,
    ChooseAtLeast(usize),
    ChooseAtMost(usize),
    TooLong(usize),
    UnknownOption,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardValidationIssue {
    pub question_id: String,
    pub kind: CardValidationKind,
}

impl CardDraft {
    pub fn toggle_option(&mut self, question: &CardQuestion, option_id: &str) {
        if question.is_single() {
            self.option_selections.insert(question.id.clone(), vec![option_id.to_owned()]);
            return;
        }
        if !question.is_multi() {
            return;
        }
        let selected = self.option_selections.entry(question.id.clone()).or_default();
        if let Some(position) = selected.iter().position(|id| id == option_id) {
            selected.remove(position);
        } else {
            selected.push(option_id.to_owned());
        }
        if selected.is_empty() {
            self.option_selections.remove(&question.id);
        }
    }

    pub fn is_selected(&self, question_id: &str, option_id: &str) -> bool {
        self.option_selections
            .get(question_id)
            .is_some_and(|selected| selected.iter().any(|id| id == option_id))
    }

    pub fn set_text(&mut self, question_id: &str, text: String) {
        if text.is_empty() {
            self.text_values.remove(question_id);
        } else {
            self.text_values.insert(question_id.to_owned(), text);
        }
    }

    pub fn text(&self, question_id: &str) -> &str {
        self.text_values.get(question_id).map(String::as_str).unwrap_or_default()
    }

    pub fn validate(&self, card: &MessageCard) -> Vec<CardValidationIssue> {
        let mut issues = Vec::new();
        for question in &card.questions {
            let issue = |kind| CardValidationIssue { question_id: question.id.clone(), kind };
            if question.is_text() {
                let text = self.text(&question.id);
                if text.chars().count() > question.max_chars() {
                    issues.push(issue(CardValidationKind::TooLong(question.max_chars())));
                } else if question.required && text.trim().is_empty() {
                    issues.push(issue(CardValidationKind::Required));
                }
                continue;
            }
            let selected = self.option_selections.get(&question.id).cloned().unwrap_or_default();
            let known: Vec<&str> =
                question.options.iter().map(|option| option.id.as_str()).collect();
            if selected.iter().any(|id| !known.contains(&id.as_str())) {
                issues.push(issue(CardValidationKind::UnknownOption));
                continue;
            }
            let count = selected.len();
            if question.is_single() {
                if count == 0 && question.required {
                    issues.push(issue(CardValidationKind::Required));
                } else if count > 1 {
                    issues.push(issue(CardValidationKind::ChooseAtMost(1)));
                }
                continue;
            }
            let min = question.min_selected();
            let max = question.max_selected();
            if question.required && count < min.max(1) {
                issues.push(issue(CardValidationKind::ChooseAtLeast(min.max(1))));
            } else if count < min {
                issues.push(issue(CardValidationKind::ChooseAtLeast(min)));
            } else if count > max {
                issues.push(issue(CardValidationKind::ChooseAtMost(max)));
            }
        }
        issues
    }

    pub fn build_response(
        &self,
        card: &MessageCard,
    ) -> Result<CardResponse, Vec<CardValidationIssue>> {
        let issues = self.validate(card);
        if !issues.is_empty() {
            return Err(issues);
        }
        let answers = card
            .questions
            .iter()
            .map(|question| {
                if question.is_text() {
                    let text = self.text(&question.id);
                    CardAnswer {
                        question_id: question.id.clone(),
                        option_ids: Vec::new(),
                        text: (!text.is_empty()).then(|| text.to_owned()),
                    }
                } else {
                    CardAnswer {
                        question_id: question.id.clone(),
                        option_ids: self
                            .option_selections
                            .get(&question.id)
                            .cloned()
                            .unwrap_or_default(),
                        text: None,
                    }
                }
            })
            .collect();
        Ok(CardResponse { answers })
    }

    /// Human-readable answer pairs for the submitted/closed read-only state.
    pub fn summary_pairs(&self, card: &MessageCard) -> Vec<(String, String)> {
        card.questions
            .iter()
            .map(|question| {
                let value = if question.is_text() {
                    self.text(&question.id).trim().to_owned()
                } else {
                    let selected =
                        self.option_selections.get(&question.id).cloned().unwrap_or_default();
                    question
                        .options
                        .iter()
                        .filter(|option| selected.iter().any(|id| id == &option.id))
                        .map(|option| option.label.clone())
                        .collect::<Vec<_>>()
                        .join("、")
                };
                (question.prompt.clone(), value)
            })
            .collect()
    }
}

/// Same summary from a server-persisted response so re-opened chats match.
pub fn response_summary_pairs(
    card: &MessageCard,
    response: &CardResponse,
) -> Vec<(String, String)> {
    let mut draft = CardDraft::default();
    for answer in &response.answers {
        if answer.text.is_some() || answer.option_ids.is_empty() {
            draft.set_text(&answer.question_id, answer.text.clone().unwrap_or_default());
        }
        if !answer.option_ids.is_empty() {
            draft.option_selections.insert(answer.question_id.clone(), answer.option_ids.clone());
        }
    }
    draft.summary_pairs(card)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CardSubmitOutcome {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub card_state: CardState,
    #[serde(default)]
    pub response: Option<CardResponse>,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub result_message: Option<Message>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardSubmitError {
    pub status: u16,
    pub code: String,
    pub field: Option<String>,
    pub detail: Option<String>,
    pub card_state: Option<CardState>,
}

impl CardSubmitError {
    fn decode(status: u16, code: &str, detail: impl ToString) -> Self {
        Self {
            status,
            code: code.to_owned(),
            field: None,
            detail: Some(detail.to_string()),
            card_state: None,
        }
    }
}

impl HubClient {
    /// Submit one card response (`POST /api/projects/:id/messages/:mid/card/submit`).
    /// The responder identity is derived by the Hub from the signed-in session;
    /// callers never supply it.
    pub fn submit_card(
        &self,
        project_id: &str,
        message_id: &str,
        response: &CardResponse,
    ) -> Result<CardSubmitOutcome, CardSubmitError> {
        if project_id.trim().is_empty() || message_id.trim().is_empty() {
            return Err(CardSubmitError::decode(
                400,
                "invalid_request",
                "project and message are required",
            ));
        }
        let payload = serde_json::json!({ "answers": response.answers });
        let body = serde_json::to_vec(&payload)
            .map_err(|error| CardSubmitError::decode(400, "decode", error))?;
        let url = self.url(&format!(
            "/api/projects/{}/messages/{}/card/submit",
            encode_path_segment(project_id),
            encode_path_segment(message_id)
        ));
        let reply = self
            .transport
            .execute("POST", &url, Some(&body))
            .map_err(|error| CardSubmitError::decode(0, "hub_unavailable", error))?;
        if !(200..300).contains(&reply.status) {
            #[derive(Deserialize)]
            struct Failure {
                error: Option<String>,
                message: Option<String>,
                field: Option<String>,
                detail: Option<String>,
                card_state: Option<CardState>,
            }
            let failure = serde_json::from_slice::<Failure>(&reply.body).unwrap_or(Failure {
                error: None,
                message: None,
                field: None,
                detail: None,
                card_state: None,
            });
            let code = failure
                .error
                .or(failure.message)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| format!("http_{}", reply.status));
            return Err(CardSubmitError {
                status: reply.status,
                code,
                field: failure.field,
                detail: failure.detail,
                card_state: failure.card_state,
            });
        }
        serde_json::from_slice::<CardSubmitOutcome>(&reply.body)
            .map_err(|error| CardSubmitError::decode(reply.status, "decode_failed", error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card_fixture() -> MessageCard {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "title": "先做哪项？",
            "questions": [
                { "id": "priority", "type": "single", "prompt": "优先级", "required": true,
                  "options": [{ "id": "high", "label": "高" }, { "id": "low", "label": "低" }] },
                { "id": "areas", "type": "multi", "prompt": "范围", "required": true, "min": 1, "max": 2,
                  "options": [{ "id": "ui", "label": "界面" }, { "id": "hub", "label": "服务端" }, { "id": "docs", "label": "文档" }] },
                { "id": "note", "type": "text", "prompt": "反馈", "required": false, "max_length": 5 }
            ],
            "visibility": "author",
            "responders": ["human"]
        }))
        .unwrap()
    }

    #[test]
    fn draft_validates_required_limits_and_builds_one_response() {
        let card = card_fixture();
        let mut draft = CardDraft::default();
        let first = draft.validate(&card);
        assert_eq!(first.len(), 2);
        assert!(first.iter().any(|issue| issue.kind == CardValidationKind::Required));

        let priority = &card.questions[0];
        draft.toggle_option(priority, "high");
        draft.toggle_option(priority, "low");
        assert_eq!(
            draft.option_selections["priority"],
            vec!["low"],
            "single replaces the selection"
        );
        let areas = &card.questions[1];
        draft.toggle_option(areas, "ui");
        draft.toggle_option(areas, "hub");
        draft.toggle_option(areas, "docs");
        let issues = draft.validate(&card);
        assert!(issues.iter().any(|issue| issue.kind == CardValidationKind::ChooseAtMost(2)));
        draft.toggle_option(areas, "docs");
        draft.set_text("note", "一二三四五六".to_owned());
        assert!(draft
            .validate(&card)
            .iter()
            .any(|issue| issue.kind == CardValidationKind::TooLong(5)));
        draft.set_text("note", "很好".to_owned());
        let response = draft.build_response(&card).unwrap();
        assert_eq!(response.answers.len(), 3);
        assert_eq!(response.answers[0].option_ids, vec!["low"]);
        assert_eq!(response.answers[1].option_ids, vec!["ui", "hub"]);
        assert_eq!(response.answers[2].text.as_deref(), Some("很好"));

        let copy = MessageCard { quick_submit: true, ..card.clone() };
        let mut quick = CardDraft::default();
        quick.toggle_option(&copy.questions[0], "high");
        let response = quick
            .build_response(&MessageCard { questions: vec![copy.questions[0].clone()], ..copy })
            .unwrap();
        assert_eq!(response.answers[0].option_ids, vec!["high"]);
        assert_eq!(quick.summary_pairs(&card)[0], ("优先级".to_owned(), "高".to_owned()));
    }

    #[test]
    fn response_summary_matches_persisted_answers() {
        let card = card_fixture();
        let response = CardResponse {
            answers: vec![
                CardAnswer {
                    question_id: "priority".into(),
                    option_ids: vec!["high".into()],
                    text: None,
                },
                CardAnswer {
                    question_id: "areas".into(),
                    option_ids: vec!["ui".into(), "docs".into()],
                    text: None,
                },
                CardAnswer {
                    question_id: "note".into(),
                    option_ids: vec![],
                    text: Some("备注".into()),
                },
            ],
        };
        let pairs = response_summary_pairs(&card, &response);
        assert_eq!(pairs[0].1, "高");
        assert_eq!(pairs[1].1, "界面、文档");
        assert_eq!(pairs[2].1, "备注");
    }
}

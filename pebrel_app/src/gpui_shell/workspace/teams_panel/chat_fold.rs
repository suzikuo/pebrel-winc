//! Unified folding state machine and preview builder for chat feed messages.
//!
//! Historical long plain messages (> 14 lines or > 800 Unicode characters) and
//! `msg_card_result_*` receipt messages share the same override table and toggle
//! control. Interactive cards are never folded.

use super::chat_mentions;
use crate::teams::Message as TeamMessage;
use std::collections::HashMap;
use unicode_width::UnicodeWidthChar;

pub(super) const FOLD_LINE_THRESHOLD: usize = 14;
pub(super) const FOLD_CHAR_THRESHOLD: usize = 800;
pub(super) const PREVIEW_MAX_LINES: usize = 9;
pub(super) const PREVIEW_MAX_CHARS: usize = 540;
/// Approximate display columns per wrapped bubble line used to estimate hidden
/// lines when a preview truncates a super-long single line or dense paragraph.
pub(super) const WRAP_COLS: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FoldKey {
    project_id: String,
    thread_id: String,
    message_id: String,
}

impl FoldKey {
    fn new(project_id: &str, thread_id: &str, message_id: &str) -> Self {
        let normalized_thread = if thread_id.trim().is_empty() {
            "general"
        } else {
            thread_id.trim()
        };
        Self {
            project_id: project_id.to_owned(),
            thread_id: normalized_thread.to_owned(),
            message_id: message_id.to_owned(),
        }
    }
}

/// Panel-owned in-memory manual fold overrides that survive polling refreshes
/// and channel switches (even when the `ChatFeed` view entity is recreated).
#[derive(Default)]
pub(super) struct ChatFoldState {
    overrides: HashMap<FoldKey, bool>,
    pending_anchor: Option<String>,
}

impl ChatFoldState {
    pub(super) fn set_override(
        &mut self,
        project_id: &str,
        thread_id: &str,
        message_id: &str,
        expanded: bool,
    ) {
        if message_id.trim().is_empty() {
            return;
        }
        let key = FoldKey::new(project_id, thread_id, message_id);
        self.overrides.insert(key, expanded);
        if !expanded {
            self.pending_anchor = Some(message_id.to_owned());
        }
    }

    pub(super) fn channel_overrides(
        &self,
        project_id: &str,
        thread_id: &str,
    ) -> HashMap<String, bool> {
        let normalized = if thread_id.trim().is_empty() {
            "general"
        } else {
            thread_id.trim()
        };
        self.overrides
            .iter()
            .filter(|(key, _)| key.project_id == project_id && key.thread_id == normalized)
            .map(|(key, expanded)| (key.message_id.clone(), *expanded))
            .collect()
    }

    pub(super) fn take_pending_anchor(&mut self) -> Option<String> {
        self.pending_anchor.take()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FoldPlan {
    None,
    CardResult {
        expanded: bool,
    },
    LongText {
        expanded: bool,
        /// Byte offset in sanitized `body` up to which original text and
        /// `@member` mention spans remain intact.
        cut_end: usize,
        /// Suffix appended right after the intact markdown prefix (e.g. closing
        /// an open code fence and adding an ellipsis).
        suffix: String,
        remaining_lines: usize,
    },
}

impl FoldPlan {
    pub(super) fn is_foldable(&self) -> bool {
        !matches!(self, Self::None)
    }
}

pub(super) fn is_card_result(message: &TeamMessage) -> bool {
    message.card.is_none()
        && (message.id.starts_with("msg_card_result_") || message.card_result.is_some())
}

pub(super) fn should_fold_text(body: &str) -> bool {
    body.lines().count() > FOLD_LINE_THRESHOLD || body.chars().count() > FOLD_CHAR_THRESHOLD
}

pub(super) fn plan_message_fold(
    message: &TeamMessage,
    sanitized_body: &str,
    display_mentions: &[chat_mentions::Mention<'_>],
    is_latest: bool,
    override_expanded: Option<bool>,
) -> FoldPlan {
    if message.card.is_some() {
        return FoldPlan::None;
    }
    if is_card_result(message) {
        return FoldPlan::CardResult { expanded: override_expanded.unwrap_or(false) };
    }
    if !should_fold_text(sanitized_body) {
        return FoldPlan::None;
    }
    let expanded = override_expanded.unwrap_or(is_latest);
    if expanded {
        return FoldPlan::LongText {
            expanded: true,
            cut_end: sanitized_body.len(),
            suffix: String::new(),
            remaining_lines: 0,
        };
    }
    let (cut_end, suffix, remaining_lines) = truncate_preview(sanitized_body, display_mentions);
    FoldPlan::LongText { expanded: false, cut_end, suffix, remaining_lines }
}

fn display_width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

fn wrapped_lines(display_cols: usize) -> usize {
    if display_cols == 0 {
        1
    } else {
        display_cols.div_ceil(WRAP_COLS)
    }
}

fn update_fence_state(line: &str, open_fence: &mut Option<(char, usize)>) {
    let trimmed = line.trim_start_matches(' ');
    let leading_spaces = line.len() - trimmed.len();
    if leading_spaces > 3 {
        return;
    }
    let Some(first) = trimmed.chars().next() else {
        return;
    };
    if first != '`' && first != '~' {
        return;
    }
    let marker_len = trimmed.chars().take_while(|&ch| ch == first).count();
    if marker_len < 3 {
        return;
    }
    let rest = &trimmed[marker_len..];
    match *open_fence {
        Some((fence_char, fence_len)) if first == fence_char && marker_len >= fence_len => {
            if rest.trim().is_empty() {
                *open_fence = None;
            }
        },
        None => {
            // Backtick info strings cannot contain backticks per CommonMark.
            if first != '`' || !rest.contains('`') {
                *open_fence = Some((first, marker_len));
            }
        },
        _ => {},
    }
}

/// Build a safe preview prefix for `body` capped at `PREVIEW_MAX_LINES` logical
/// lines and `PREVIEW_MAX_CHARS` Unicode scalar values.
///
/// Remaining lines calculation:
/// - Every complete hidden logical line contributes `max(1, ceil(display_width / WRAP_COLS))`
///   lines (so normal short lines <= 60 display cols count as exactly 1 line each).
/// - When truncation cuts inside a line (super-long single line or dense paragraph),
///   the hidden suffix of that line contributes `ceil(hidden_display_width / WRAP_COLS)` lines.
/// - Result is clamped to at least `1` so a folded message never reads "余 0 行".
pub(super) fn truncate_preview(
    body: &str,
    mentions: &[chat_mentions::Mention<'_>],
) -> (usize, String, usize) {
    let lines: Vec<&str> = body.lines().collect();
    let mut open_fence: Option<(char, usize)> = None;
    let mut chars_used = 0usize;
    let mut cut_end = 0usize;
    let mut cut_mid_line = false;
    let mut stopped_at_line = lines.len();
    let mut remaining_partial_cols = 0usize;

    for (index, line) in lines.iter().enumerate() {
        let line_start = line.as_ptr() as usize - body.as_ptr() as usize;
        let sep_chars = if index > 0 { 1 } else { 0 };
        let line_chars = line.chars().count();

        if index >= PREVIEW_MAX_LINES {
            stopped_at_line = index;
            break;
        }
        if chars_used + sep_chars + line_chars > PREVIEW_MAX_CHARS {
            let budget = PREVIEW_MAX_CHARS.saturating_sub(chars_used + sep_chars);
            if budget == 0 && index > 0 {
                stopped_at_line = index;
                break;
            }
            let mut local_end = line_start;
            let mut taken = 0usize;
            for (byte_offset, ch) in line.char_indices() {
                if taken >= budget {
                    break;
                }
                local_end = line_start + byte_offset + ch.len_utf8();
                taken += 1;
            }
            // Pull back if a mid-line char cut landed inside an `@member` span.
            for mention in mentions {
                if mention.span.start < local_end && local_end < mention.span.end {
                    local_end = mention.span.start;
                    break;
                }
            }
            if local_end > line_start {
                let kept_slice = &body[line_start..local_end];
                update_fence_state(kept_slice, &mut open_fence);
                cut_end = local_end;
                let hidden_slice = &line[(local_end - line_start)..];
                remaining_partial_cols = display_width(hidden_slice);
                cut_mid_line = true;
                stopped_at_line = index + 1;
            } else if index > 0 {
                stopped_at_line = index;
            } else {
                // Single mention wider than budget: keep at least the first line start.
                cut_end = line_start;
                remaining_partial_cols = display_width(line);
                cut_mid_line = true;
                stopped_at_line = index + 1;
            }
            break;
        }

        update_fence_state(line, &mut open_fence);
        cut_end = line_start + line.len();
        chars_used += sep_chars + line_chars;
    }

    let mut remaining_lines = if remaining_partial_cols > 0 {
        remaining_partial_cols.div_ceil(WRAP_COLS)
    } else {
        0
    };
    for line in lines.iter().skip(stopped_at_line) {
        remaining_lines += wrapped_lines(display_width(line));
    }
    remaining_lines = remaining_lines.max(1);

    let suffix = if let Some((fence_char, fence_len)) = open_fence {
        let closer: String = std::iter::repeat_n(fence_char, fence_len).collect();
        format!("\n{closer}\n…")
    } else if cut_mid_line {
        "…".to_owned()
    } else {
        "\n…".to_owned()
    };

    (cut_end, suffix, remaining_lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::teams::Member;

    fn plain_message(id: &str, body: &str) -> TeamMessage {
        TeamMessage {
            id: id.to_owned(),
            thread_id: "general".to_owned(),
            from_id: "dev".to_owned(),
            body: body.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn exact_line_and_char_thresholds() {
        let fourteen = (1..=14).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let fifteen = (1..=15).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let chars_800 = "a".repeat(800);
        let chars_801 = "a".repeat(801);

        assert!(!should_fold_text(&fourteen));
        assert!(should_fold_text(&fifteen));
        assert!(!should_fold_text(&chars_800));
        assert!(should_fold_text(&chars_801));

        let m14 = plain_message("m14", &fourteen);
        assert_eq!(plan_message_fold(&m14, &fourteen, &[], false, None), FoldPlan::None);

        let m15 = plain_message("m15", &fifteen);
        match plan_message_fold(&m15, &fifteen, &[], false, None) {
            FoldPlan::LongText { expanded, cut_end, remaining_lines, .. } => {
                assert!(!expanded);
                assert_eq!(fifteen[..cut_end].lines().count(), PREVIEW_MAX_LINES);
                assert_eq!(remaining_lines, 6);
            },
            other => panic!("expected folded LongText, got {other:?}"),
        }

        let m800 = plain_message("m800", &chars_800);
        assert_eq!(plan_message_fold(&m800, &chars_800, &[], false, None), FoldPlan::None);

        let m801 = plain_message("m801", &chars_801);
        match plan_message_fold(&m801, &chars_801, &[], false, None) {
            FoldPlan::LongText { expanded, cut_end, suffix, remaining_lines } => {
                assert!(!expanded);
                assert_eq!(chars_801[..cut_end].chars().count(), PREVIEW_MAX_CHARS);
                assert_eq!(suffix, "…");
                // 801 - 540 = 261 ASCII cols -> ceil(261 / 60) = 5.
                assert_eq!(remaining_lines, 5);
            },
            other => panic!("expected folded LongText, got {other:?}"),
        }
    }

    #[test]
    fn unicode_single_line_truncates_on_char_boundary() {
        let cjk = "汉".repeat(1000);
        let msg = plain_message("cjk", &cjk);
        match plan_message_fold(&msg, &cjk, &[], false, None) {
            FoldPlan::LongText { expanded, cut_end, suffix, remaining_lines } => {
                assert!(!expanded);
                assert!(cjk.is_char_boundary(cut_end));
                assert_eq!(cjk[..cut_end].chars().count(), PREVIEW_MAX_CHARS);
                assert_eq!(suffix, "…");
                // 460 CJK chars = 920 display cols -> ceil(920 / 60) = 16.
                assert_eq!(remaining_lines, 16);
            },
            other => panic!("expected folded LongText, got {other:?}"),
        }

        let emoji = "😀".repeat(820);
        let emoji_msg = plain_message("emoji", &emoji);
        match plan_message_fold(&emoji_msg, &emoji, &[], false, None) {
            FoldPlan::LongText { expanded, cut_end, remaining_lines, .. } => {
                assert!(!expanded);
                assert!(emoji.is_char_boundary(cut_end));
                assert_eq!(emoji[..cut_end].chars().count(), PREVIEW_MAX_CHARS);
                assert!(remaining_lines >= 1);
            },
            other => panic!("expected folded LongText, got {other:?}"),
        }
    }

    #[test]
    fn markdown_code_fence_is_closed_in_preview() {
        let mut lines = vec!["说明：".to_owned(), "```rust".to_owned()];
        for i in 1..=20 {
            lines.push(format!("let x{i} = {i};"));
        }
        lines.push("```".to_owned());
        let body = lines.join("\n");
        let msg = plain_message("md", &body);
        match plan_message_fold(&msg, &body, &[], false, None) {
            FoldPlan::LongText { expanded, suffix, remaining_lines, .. } => {
                assert!(!expanded);
                assert_eq!(suffix, "\n```\n…");
                assert_eq!(remaining_lines, 23 - PREVIEW_MAX_LINES);
            },
            other => panic!("expected folded LongText, got {other:?}"),
        }

        let mut tilde = vec!["~~~~md".to_owned()];
        for i in 1..=16 {
            tilde.push(format!("row {i}"));
        }
        tilde.push("~~~~".to_owned());
        let tilde_body = tilde.join("\n");
        let (_, suffix, _) = truncate_preview(&tilde_body, &[]);
        assert_eq!(suffix, "\n~~~~\n…");
    }

    #[test]
    fn mid_line_truncation_keeps_mentions_intact() {
        let prefix = format!("{} ", "x".repeat(PREVIEW_MAX_CHARS - 3));
        let body = format!("{prefix}@developer {}", "y".repeat(400));
        let members = vec![Member { id: "developer".to_owned(), role: "dev".to_owned(), ..Default::default() }];
        let mentions = chat_mentions::scan_mentions(&body, &members);
        assert_eq!(mentions.len(), 1);
        let (cut_end, suffix, remaining) = truncate_preview(&body, &mentions);
        assert_eq!(cut_end, prefix.len());
        assert_eq!(suffix, "…");
        assert!(remaining >= 1);
    }

    #[test]
    fn latest_plain_expands_but_card_result_defaults_collapsed() {
        let long_body = (1..=20).map(|i| format!("row {i}")).collect::<Vec<_>>().join("\n");
        let plain = plain_message("m1", &long_body);
        assert!(matches!(
            plan_message_fold(&plain, &long_body, &[], true, None),
            FoldPlan::LongText { expanded: true, .. }
        ));
        assert!(matches!(
            plan_message_fold(&plain, &long_body, &[], false, None),
            FoldPlan::LongText { expanded: false, .. }
        ));
        // Manual expand stays expanded even as history.
        assert!(matches!(
            plan_message_fold(&plain, &long_body, &[], false, Some(true)),
            FoldPlan::LongText { expanded: true, .. }
        ));
        // Manual collapse stays collapsed even when latest.
        assert!(matches!(
            plan_message_fold(&plain, &long_body, &[], true, Some(false)),
            FoldPlan::LongText { expanded: false, .. }
        ));

        let receipt = TeamMessage {
            id: "msg_card_result_abc123".to_owned(),
            thread_id: "general".to_owned(),
            from_id: "human".to_owned(),
            body: "【卡片答复】选择方案\n方案：方案 A".to_owned(),
            ..Default::default()
        };
        assert!(matches!(
            plan_message_fold(&receipt, &receipt.body, &[], true, None),
            FoldPlan::CardResult { expanded: false }
        ));
        assert!(matches!(
            plan_message_fold(&receipt, &receipt.body, &[], true, Some(true)),
            FoldPlan::CardResult { expanded: true }
        ));

        let interactive = TeamMessage {
            id: "msg-card-1".to_owned(),
            card: Some(crate::teams::MessageCard::default()),
            body: long_body.clone(),
            ..Default::default()
        };
        assert_eq!(plan_message_fold(&interactive, &long_body, &[], false, Some(false)), FoldPlan::None);
    }

    #[test]
    fn fold_state_scopes_by_project_and_thread() {
        let mut state = ChatFoldState::default();
        state.set_override("p1", "", "msg-1", true);
        state.set_override("p1", "review", "msg-1", false);
        state.set_override("p2", "general", "msg-2", true);

        assert_eq!(state.channel_overrides("p1", "general").get("msg-1"), Some(&true));
        assert_eq!(state.channel_overrides("p1", "review").get("msg-1"), Some(&false));
        assert!(state.channel_overrides("p1", "general").get("msg-2").is_none());
        // Last collapse requested an anchor.
        assert_eq!(state.take_pending_anchor().as_deref(), Some("msg-1"));
        assert_eq!(state.take_pending_anchor(), None);
    }
}

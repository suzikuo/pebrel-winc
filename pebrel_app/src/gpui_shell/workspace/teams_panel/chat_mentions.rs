//! `@`-mention picker model for the group chat composer.
//!
//! Owns query extraction, candidate ordering/filtering and the insertion text
//! so the panel only renders rows and routes keys. Kept free of GPUI state so
//! the keyboard/IME priority rules can be unit tested directly.

use super::format;
use crate::teams::Member;

/// The `@term` token under the caret, as byte offsets into the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MentionQuery {
    /// Byte offset of the leading `@`.
    pub(super) start: usize,
    /// Byte offset of the caret (exclusive end of the token).
    pub(super) end: usize,
    /// Text typed after `@`; empty right after typing `@`.
    pub(super) term: String,
}

impl MentionQuery {
    /// Identity used to remember an explicitly dismissed picker. Typing more
    /// characters changes the term and reopens the list; moving away and back
    /// keeps it closed.
    pub(super) fn dismiss_key(&self) -> (usize, String) {
        (self.start, self.term.clone())
    }
}

/// One picker row: the broadcast row or a thread member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MentionCandidate {
    /// Member id, or `all` for the broadcast row.
    pub(super) id: String,
    /// Role/description shown as the row's secondary text.
    pub(super) role: String,
    pub(super) all: bool,
}

impl MentionCandidate {
    pub(super) fn insert_text(&self) -> String {
        format!("@{} ", self.id)
    }
}

/// Display label for a picker row. Same-role members keep the canonical
/// `format::member_name` used by chat cards and rosters so `dev` and
/// `temp-dev-workbuddy` stay distinguishable in the grouped list too.
pub(super) fn candidate_label(candidate: &MentionCandidate, members: &[Member]) -> String {
    if candidate.all {
        return "所有人".to_owned();
    }
    members
        .iter()
        .find(|member| member.id == candidate.id)
        .map(format::member_name)
        .unwrap_or_else(|| candidate.id.clone())
}

/// Finds the mention token the caret is currently editing. `None` once the
/// caret left the token (whitespace) or the `@` belongs to a word (e-mail).
pub(super) fn mention_query(text: &str, cursor: usize) -> Option<MentionQuery> {
    let (before, prefix) = text.get(..cursor)?.rsplit_once('@')?;
    if before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        || prefix.contains(char::is_whitespace)
    {
        return None;
    }
    Some(MentionQuery {
        start: cursor - prefix.len() - 1,
        end: cursor,
        term: prefix.to_owned(),
    })
}

/// Candidates for `term`: the broadcast row first (only when the current
/// conversation allows notifying everyone), then thread members in roster
/// order. An empty term opens the full list; typing filters by member id,
/// role or broadcast alias, case-insensitively.
pub(super) fn mention_candidates(
    targets: &[Member],
    allow_all: bool,
    term: &str,
) -> Vec<MentionCandidate> {
    let needle = term.trim().to_lowercase();
    let mut rows = Vec::new();
    if allow_all
        && (needle.is_empty()
            || ["all", "所有人", "全员"].iter().any(|alias| alias.contains(&needle)))
    {
        rows.push(MentionCandidate {
            id: "all".to_owned(),
            role: "通知当前会话的全部成员".to_owned(),
            all: true,
        });
    }
    for member in targets {
        if member.id.trim().is_empty() {
            continue;
        }
        let matched = needle.is_empty()
            || member.id.to_lowercase().contains(&needle)
            || member.role.to_lowercase().contains(&needle);
        if matched {
            rows.push(MentionCandidate {
                id: member.id.clone(),
                role: member.role.clone(),
                all: false,
            });
        }
    }
    rows
}

/// Member ids (and `all`) that the draft currently mentions. Repeated
/// mentions collapse to one entry while keeping the first-seen order.
pub(super) fn mention_tokens(text: &str, targets: &[Member], allow_all: bool) -> Vec<String> {
    let mut mentioned = Vec::new();
    for word in text.split_whitespace() {
        let Some(id) = word.strip_prefix('@') else { continue };
        let id = id.trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'));
        if id.is_empty() || mentioned.iter().any(|seen| seen == id) {
            continue;
        }
        let known = targets.iter().any(|member| member.id == id) || (allow_all && id == "all");
        if known {
            mentioned.push(id.to_owned());
        }
    }
    mentioned
}

/// Replaces the active `@term` token with `@id ` and leaves surrounding text
/// untouched, so repeated mentions keep earlier recipients and the body.
pub(super) fn apply_mention(text: &str, query: &MentionQuery, id: &str) -> String {
    let mut next = String::with_capacity(text.len() + id.len() + 2);
    next.push_str(&text[..query.start]);
    next.push_str(&format!("@{id} "));
    next.push_str(&text[query.end..]);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, role: &str) -> Member {
        Member { id: id.to_owned(), role: role.to_owned(), ..Member::default() }
    }

    #[test]
    fn query_tracks_caret_token_boundaries() {
        assert_eq!(
            mention_query("@", 1),
            Some(MentionQuery { start: 0, end: 1, term: String::new() })
        );
        assert_eq!(
            mention_query("请 @dev 处理", "请 @de".len()),
            Some(MentionQuery { start: "请 ".len(), end: "请 @de".len(), term: "de".into() })
        );
        assert_eq!(
            mention_query("请 @dev 处理", "请 @dev".len()),
            Some(MentionQuery { start: 4, end: 8, term: "dev".into() })
        );
        assert_eq!(mention_query("请 @dev 处理", "请 @dev ".len()), None);
        assert_eq!(mention_query("a@b", 3), None);
        assert_eq!(mention_query("@dev", 0), None);
        assert_eq!(mention_query("没有提及", 4), None);
        // UTF-8: byte offsets stay on char boundaries.
        assert_eq!(
            mention_query("看 @团", "看 @团".len()),
            Some(MentionQuery { start: "看 ".len(), end: "看 @团".len(), term: "团".into() })
        );
    }

    #[test]
    fn empty_query_opens_all_row_and_full_roster() {
        let targets = [member("pm", "产研主管"), member("dev", "研发")];
        let rows = mention_candidates(&targets, true, "");
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["all", "pm", "dev"]);
        assert!(rows[0].all && rows[0].role.contains("全部成员"));
        // Without broadcast permission only the roster is offered.
        let rows = mention_candidates(&targets, false, "");
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["pm", "dev"]);
    }

    #[test]
    fn filter_matches_id_role_and_broadcast_aliases() {
        let targets = [member("pm", "产研主管"), member("dev", "研发")];
        let ids = |term: &str| {
            mention_candidates(&targets, true, term).into_iter().map(|row| row.id).collect::<Vec<_>>()
        };
        assert_eq!(ids("p"), ["pm"]);
        assert_eq!(ids("研发"), ["dev"]);
        assert_eq!(ids("DEV"), ["dev"]);
        assert_eq!(ids("全"), ["all"]);
        assert!(ids("zzz").is_empty());
    }

    #[test]
    fn same_role_candidates_keep_canonical_names_next_to_broadcast_row() {
        let targets = [member("dev", "研发"), member("temp-dev-workbuddy", "研发")];
        let rows = mention_candidates(&targets, true, "");
        assert_eq!(rows[0].id, "all");
        let labels: Vec<String> =
            rows.iter().map(|row| candidate_label(row, &targets)).collect();
        assert_eq!(
            labels,
            ["所有人", "研发 · dev", "研发 · temp-dev-workbuddy"]
        );
        assert_ne!(labels[1], labels[2]);
        // Recipients still insert by immutable member id.
        assert_eq!(rows[1].insert_text(), "@dev ");
        assert_eq!(rows[2].insert_text(), "@temp-dev-workbuddy ");
    }

    #[test]
    fn insertion_keeps_previous_mentions_and_surrounding_body() {
        let text = "@dev 请 @p 处理";
        let query = mention_query(text, "@dev 请 @p".len()).unwrap();
        let next = apply_mention(text, &query, "pm");
        assert_eq!(next, "@dev 请 @pm  处理");
        let query = mention_query(&next, "@dev".len()).unwrap();
        assert_eq!(apply_mention(&next, &query, "all"), "@all  请 @pm  处理");
    }

    #[test]
    fn tokens_deduplicate_and_only_keep_known_recipients() {
        let targets = [member("pm", "产研主管"), member("dev", "研发")];
        assert_eq!(
            mention_tokens("@dev 请看 @pm 和 @dev @all @ghost", &targets, true),
            ["dev", "pm", "all"]
        );
        assert_eq!(mention_tokens("@all 通知", &targets, false), Vec::<String>::new());
        assert!(mention_tokens("a@b", &targets, true).is_empty());
    }
}

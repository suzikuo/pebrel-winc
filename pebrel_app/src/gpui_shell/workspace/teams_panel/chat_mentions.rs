//! `@`-mention picker model for the group chat composer.
//!
//! Owns query extraction, candidate ordering/filtering and the insertion text
//! so the panel only renders rows and routes keys. Kept free of GPUI state so
//! the keyboard/IME priority rules can be unit tested directly.

use super::format;
use crate::i18n::UiLanguage;
use crate::teams::{Member, Message as TeamMessage};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use markdown::mdast::Node;
use std::{borrow::Cow, ops::Range};

mod protected;

const BROADCAST_ALIASES: [&str; 3] = ["all", "全员", "所有人"];
const MEMBER_LINK_PREFIX: &str = "pebrel-member://";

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
            || BROADCAST_ALIASES.iter().any(|alias| alias.contains(&needle)))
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

pub(super) struct Mention<'a> {
    pub(super) span: Range<usize>,
    pub(super) id: &'a str,
    pub(super) broadcast: bool,
}

fn protect_markdown(node: &Node, protected: &mut [bool]) {
    match node {
        Node::Code(_) | Node::InlineCode(_) | Node::Link(_) | Node::LinkReference(_)
        | Node::Image(_) | Node::ImageReference(_) | Node::Definition(_) | Node::Html(_) => {
            if let Some(position) = node.position() {
                protected[position.start.offset..position.end.offset].fill(true);
            }
        }
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    protect_markdown(child, protected);
                }
            }
        }
    }
}

fn ascii_id_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// Resolve whole known IDs in source order, keeping byte offsets into the
/// original Markdown. The ASCII suffix rule matches runtime routing while
/// allowing adjacent CJK prose. The routing mask follows the runtime.
pub(super) fn scan_mentions<'a>(text: &str, targets: &'a [Member]) -> Vec<Mention<'a>> {
    if !text.contains('@') {
        return Vec::new();
    }

    let mut candidates: Vec<(&str, bool)> = targets
        .iter()
        .map(|member| member.id.as_str())
        .filter(|id| !id.is_empty() && !BROADCAST_ALIASES.contains(id))
        .map(|id| (id, false))
        .chain(BROADCAST_ALIASES.into_iter().map(|alias| (alias, true)))
        .collect();
    candidates.sort_unstable_by_key(|(id, _)| std::cmp::Reverse(id.len()));

    let protected = protected::routing_mask(text);

    let mut mentions = Vec::new();
    let mut next = 0;
    for (start, _) in text.match_indices('@') {
        if start < next || protected[start] {
            continue;
        }
        let tail = &text[start + 1..];
        for &(id, broadcast) in &candidates {
            let Some(rest) = tail.strip_prefix(id) else { continue };
            if id.bytes().last().is_some_and(ascii_id_byte)
                && rest.bytes().next().is_some_and(ascii_id_byte)
            {
                continue;
            }
            let end = start + 1 + id.len();
            if protected[start..end].iter().any(|&byte| byte) {
                continue;
            }
            mentions.push(Mention { span: start..end, id, broadcast });
            next = end;
            break;
        }
    }
    mentions
}

/// Member IDs in first-seen order, with all broadcast spellings normalized
/// for the composer's existing routing and review controls.
pub(super) fn mention_tokens(text: &str, targets: &[Member], allow_all: bool) -> Vec<String> {
    let mut mentioned = Vec::new();
    for mention in scan_mentions(text, targets) {
        if mention.broadcast {
            if allow_all {
                return vec!["all".to_owned()];
            }
            continue;
        }
        let id = mention.id;
        if !mentioned.iter().any(|seen| seen == id) {
            mentioned.push(id.to_owned());
        }
    }
    mentioned
}

fn display_protection(body: &str) -> Vec<bool> {
    // Routing accepts known handles in ordinary Markdown labels or paths.
    // Keep existing markup and file navigation when rendering those handles.
    let mut protected = vec![false; body.len()];
    if let Ok(root) = markdown::to_mdast(body, &markdown::ParseOptions::gfm()) {
        protect_markdown(&root, &mut protected);
    }
    for path in super::chat_files::bare_path_tokens(body) {
        let start = path.as_ptr() as usize - body.as_ptr() as usize;
        protected[start..start + path.len()].fill(true);
    }
    protected
}

pub(super) fn sanitize_body<'a>(
    source: &str,
    language: UiLanguage,
    mut mentions: Vec<Mention<'a>>,
) -> (String, Vec<Mention<'a>>) {
    let mut ranges: Vec<_> = mentions.iter().map(|mention| mention.span.clone()).collect();
    let body = format::sanitize_message_body_with_ranges(source, language, &mut ranges);
    if body != source && !mentions.is_empty() {
        // Cleanup can remove syntax or indentation that protected text in
        // the source. Carry only original, intact mentions to the renderer.
        let protected = display_protection(source);
        let mut mapped = ranges.into_iter();
        mentions.retain_mut(|mention| {
            let range = mapped.next().unwrap();
            if range.is_empty() || protected[mention.span.clone()].iter().any(|&byte| byte) {
                return false;
            }
            mention.span = range;
            true
        });
    }
    (body, mentions)
}

pub(super) fn mentioned_markdown<'a>(body: &'a str, mentions: &[Mention<'_>]) -> Cow<'a, str> {
    if mentions.is_empty() {
        return Cow::Borrowed(body);
    }
    let protected = display_protection(body);
    let mut output = String::with_capacity(body.len());
    let mut copied = 0;
    for mention in mentions {
        if protected[mention.span.clone()].iter().any(|&byte| byte) {
            continue;
        }
        let prefix = &body[copied..mention.span.start];
        let label = &body[mention.span.clone()];
        // A literal ! immediately before a link would create an image.
        // An already escaped ! is safe to copy as-is.
        if !mention.broadcast
            && let Some(before_bang) = prefix.strip_suffix('!')
            && before_bang.bytes().rev().take_while(|&byte| byte == b'\\').count() % 2 == 0
        {
            output.push_str(before_bang);
            output.push_str(r"\!");
        } else {
            output.push_str(prefix);
        }
        if mention.broadcast {
            output.push_str("**");
            output.push_str(label);
            output.push_str("**");
        } else {
            output.push('[');
            for ch in label.chars() {
                if ch.is_ascii_punctuation() && ch != '@' {
                    output.push('\\');
                }
                output.push(ch);
            }
            output.push_str("](");
            output.push_str(MEMBER_LINK_PREFIX);
            URL_SAFE_NO_PAD.encode_string(mention.id, &mut output);
            output.push(')');
        }
        copied = mention.span.end;
    }
    if copied == 0 {
        return Cow::Borrowed(body);
    }
    output.push_str(&body[copied..]);
    Cow::Owned(output)
}

pub(super) fn member_link_id(url: &str) -> Option<String> {
    let encoded = url.strip_prefix(MEMBER_LINK_PREFIX)?;
    String::from_utf8(URL_SAFE_NO_PAD.decode(encoded).ok()?).ok()
}

/// Resolve group targets from explicit body mentions and their delivery
/// records. Missing records are common on historical messages.
pub(super) fn group_target_ids<'a>(
    message: &TeamMessage,
    mentions: &[Mention<'a>],
) -> Vec<&'a str> {
    if mentions.iter().any(|mention| mention.broadcast)
        || message.card.is_some()
        || !matches!(message.kind.trim(), "" | "chat" | "reply")
    {
        return Vec::new();
    }
    let receipts = match message.receipts_json.as_deref() {
        None | Some("" | "null") => None,
        Some(raw) => match serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw) {
            Ok(receipts) => Some(receipts),
            Err(_) => return Vec::new(),
        },
    };
    let mut targets: Vec<_> = mentions
        .iter()
        .map(|mention| mention.id)
        .filter(|id| {
            !matches!(*id, "human" | "user" | "approver")
                && receipts.as_ref().is_none_or(|receipts| {
                    receipts.get(*id).and_then(serde_json::Value::as_str)
                        .is_some_and(|status| !status.is_empty())
                })
        })
        .collect();
    targets.sort_unstable();
    targets.dedup();
    targets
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
            mention_tokens("@dev 请看 @pm 和 @dev @ghost", &targets, true),
            ["dev", "pm"]
        );
        assert_eq!(mention_tokens("@all 通知", &targets, false), Vec::<String>::new());
        assert!(mention_tokens("pm@dev.example", &targets, true).is_empty());
        assert_eq!(mention_tokens("@dev @所有人在吗 @pm", &targets, true), ["all"]);
        assert_eq!(mention_tokens("@dev @全员 @pm", &targets, false), ["dev", "pm"]);
    }

    #[test]
    fn scan_matches_runtime_vectors_with_original_utf8_offsets() {
        let targets = ["pm", "dev", "qa", "dev-long", "pm2", "张三", "张三丰"]
            .map(|id| member(id, ""));
        for (body, expected) in [
            ("请@pm在吗 @qa", &["pm", "qa"][..]),
            ("@pm@qa 同行相邻", &["pm", "qa"]),
            ("@pm2 hi @dev-long hi", &["pm2", "dev-long"]),
            ("🧪@张三在吗 @张三丰在吗", &["张三", "张三丰"]),
            ("> @pm", &["pm"]),
            ("> \t@pm", &["pm"]),
            ("- \t@pm", &["pm"]),
            ("- note\n\n\t@pm", &["pm"]),
            ("@所有人在吗 @全员 同步 @all 同步", &["所有人", "全员", "all"]),
            ("@pm-long @dev-longx @pm2x @unknown @all2", &[]),
            ("@PM @All @qa", &["qa"]),
            ("`@pm` @qa", &["qa"]),
            ("```\n@pm @全员\n```", &[]),
            ("~~~\n@pm @全员\n~~~", &[]),
            ("    @pm @全员", &[]),
            ("   \t@全员\n\n@qa", &["qa"]),
            (" \t@pm\n\n@qa", &["qa"]),
            (">   \t@pm\n\n@qa", &["qa"]),
            ("- note\n\n\t  @全员\n\n@qa", &["qa"]),
            ("- note\n\n      @全员\n\n@qa", &["qa"]),
            ("> ~~~js\n> @pm\n> ~~~", &[]),
            (">     @pm", &[]),
            ("> ~~~\n> @pm\n\n@qa", &["qa"]),
            ("- ~~~\n  @pm\n  ~~~\n\n@qa", &["qa"]),
            (r"\@pm @qa", &["qa"]),
            ("https://x.test/@pm @qa", &["qa"]),
            ("pm@example.com @qa", &["qa"]),
        ] {
            let mentions = scan_mentions(body, &targets);
            assert_eq!(mentions.iter().map(|m| m.id).collect::<Vec<_>>(), expected, "{body:?}");
            for mention in mentions {
                assert_eq!(&body[mention.span], format!("@{}", mention.id), "{body:?}");
                assert_eq!(mention.broadcast, BROADCAST_ALIASES.contains(&mention.id));
            }
        }
    }

    #[test]
    fn shared_mention_fixtures_match_composer_routing_and_joint_mode() {
        #[derive(serde::Deserialize)]
        struct Case {
            body: String,
            ids: Vec<String>,
            #[serde(default)]
            broadcast: bool,
            joint: bool,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/teams-mention-routing.json"
        ))).unwrap();
        let members = ["pm", "qa", "dev"].map(|id| member(id, ""));
        for Case { body, ids, broadcast, joint } in cases {
            let mentioned = mention_tokens(&body, &members, true);
            let expected = if broadcast { vec!["all".to_owned()] } else { ids };
            assert_eq!(mentioned, expected, "{body:?}");
            assert_eq!(
                super::super::chat_joint::sends_joint(
                    pebrel_settings::MultiMentionDefault::Joint,
                    None,
                    &mentioned,
                ),
                joint,
                "{body:?}",
            );
        }
    }

    #[test]
    fn mention_rendering_preserves_source_eligibility_after_protocol_cleanup() {
        let members = [member("pm", ""), member("qa", "")];
        for (source, expected_body) in [
            (
                "    @pm revision=1\n\n@qa",
                "@pm\n\n@qa",
            ),
            (
                "    @pm revision=1\r\n\r\nrevision=@qa 🧪  !@qa",
                "@pm\n\n🧪 !@qa",
            ),
            (
                "[@pm](revision=1) @qa",
                "[@pm] @qa",
            ),
        ] {
            let source_mentions = scan_mentions(source, &members);
            let (body, mentions) = sanitize_body(source, UiLanguage::ZhCn, source_mentions);
            assert_eq!(body, expected_body);
            assert_eq!(mentions.len(), 1);
            assert_eq!(&body[mentions[0].span.clone()], "@qa");
            let rendered = mentioned_markdown(&body, &mentions);
            let ast = markdown::to_mdast(&rendered, &markdown::ParseOptions::gfm()).unwrap();
            let links: Vec<_> = ast.children().unwrap().iter()
                .flat_map(|node| node.children().into_iter().flatten())
                .filter_map(|node| {
                    let Node::Link(link) = node else { return None };
                    member_link_id(&link.url)
                })
                .collect();
            assert_eq!(links, ["qa"], "{rendered}");
            assert!(!rendered.contains("revision"), "{rendered}");
        }
    }

    #[test]
    fn exclamation_before_a_mention_stays_text_and_keeps_the_member_link() {
        let targets = [member("pm", "")];
        for body in ["!@pm", r"\!@pm", r"\\!@pm", "请!@pm在吗"] {
            let rendered = mentioned_markdown(body, &scan_mentions(body, &targets));
            let root = markdown::to_mdast(&rendered, &markdown::ParseOptions::gfm()).unwrap();
            let children = root.children().unwrap()[0].children().unwrap();
            assert!(children[0].to_string().ends_with('!'), "{rendered}");
            let Node::Link(link) = &children[1] else { panic!("{rendered}") };
            assert_eq!(member_link_id(&link.url).as_deref(), Some("pm"));
        }
    }

    #[test]
    fn rendered_mentions_preserve_links_paths_and_markdown_structure() {
        let targets = [member("pm", "Role [a](b)"), member("张三", "QA"), member("a_b", "Dev")];
        let body = "请@pm在吗 @张三 @a_b @所有人在吗 @ghost `@pm` [@pm](file:///tmp/x.md) pebrel_app/@pm/file.rs";
        let mentions = scan_mentions(body, &targets);
        let rendered = mentioned_markdown(body, &mentions);
        assert!(rendered.ends_with("@ghost `@pm` [@pm](file:///tmp/x.md) pebrel_app/@pm/file.rs"));
        let root = markdown::to_mdast(&rendered, &markdown::ParseOptions::gfm()).unwrap();
        let children = root.children().unwrap()[0].children().unwrap();
        let links: Vec<_> = children.iter().filter_map(|node| {
            let Node::Link(link) = node else { return None };
            Some((link.children[0].to_string(), member_link_id(&link.url)))
        }).collect();
        assert_eq!(links, [
            ("@pm".into(), Some("pm".into())),
            ("@张三".into(), Some("张三".into())),
            ("@a_b".into(), Some("a_b".into())),
            ("@pm".into(), None),
        ]);
        assert!(children.iter().any(|node| matches!(node, Node::Strong(_)) && node.to_string() == "@所有人"));
    }

    #[test]
    fn group_chips_require_explicit_mentions_and_respect_available_receipts() {
        let members = [member("pm", ""), member("dev", ""), member("qa", "")];
        let mut message = TeamMessage {
            kind: "chat".into(),
            to_id: "all".into(),
            ..Default::default()
        };
        let targets = |message: &TeamMessage, body: &str| {
            group_target_ids(message, &scan_mentions(body, &members))
        };
        let body = "@pm @dev @pm @removed";
        assert_eq!(targets(&message, body), ["dev", "pm"]);
        message.receipts_json = Some(r#"{"pm":"seen","dev":null,"qa":"delivered","removed":"queued"}"#.into());
        assert_eq!(targets(&message, body), ["pm"]);
        assert!(targets(&message, "@所有人在吗 @pm").is_empty());
        assert!(targets(&message, "No mention").is_empty());
        message.receipts_json = Some("{}".into());
        assert!(targets(&message, body).is_empty());
        message.receipts_json = Some("malformed".into());
        assert!(targets(&message, body).is_empty());
        message.receipts_json = Some("null".into());
        assert_eq!(targets(&message, body), ["dev", "pm"]);
        message.kind = "decision".into();
        assert!(targets(&message, body).is_empty());
    }
}

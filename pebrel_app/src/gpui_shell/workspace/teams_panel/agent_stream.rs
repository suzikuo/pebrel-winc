//! One transcript for the sidebar and the existing wide conversation tab.
use super::*;
use crate::teams::{HubClient, RpcEvent, RpcSession, StreamPage};
use gpui_component::text::TextView;
use std::collections::{HashSet, VecDeque};

#[derive(Default)]
struct Transcript {
    seq: u64,
    state: String,
    tokens: Option<u64>,
    limit: Option<u64>,
    can_compact: Option<bool>,
    blocks: VecDeque<Block>,
}

struct Block {
    seq: u64,
    turn: Option<String>,
    kind: String,
    key: String,
    text: String,
    detail: String,
    status: String,
    usage_fields: Vec<(&'static str, String)>,
    usage_tooltip: String,
}

const USAGE_PREFIX: &str = "回合累计";

fn format_token_compact(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    let text = format!("{:.1}", tokens as f64 / 1000.0);
    let trimmed = text.strip_suffix(".0").unwrap_or(&text);
    format!("{trimmed}K")
}

fn token_count(usage: &serde_json::Value, key: &str) -> u64 {
    usage.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0)
}

/// `cache_read / (input + cache_read + cache_write)` as a percentage.
fn cache_hit_rate(usage: &serde_json::Value) -> Option<f64> {
    let input = token_count(usage, "input_tokens");
    let read = token_count(usage, "cache_read_tokens");
    let write = token_count(usage, "cache_write_tokens");
    let denominator = input.saturating_add(read).saturating_add(write);
    if denominator == 0 {
        return None;
    }
    Some(read as f64 / denominator as f64 * 100.0)
}

fn usage_fields(usage: &serde_json::Value) -> Vec<(&'static str, String)> {
    [
        ("input_tokens", "输入"),
        ("output_tokens", "输出"),
        ("cache_read_tokens", "缓存读"),
        ("cache_write_tokens", "缓存写"),
        ("cost_usd", "费用"),
    ]
    .into_iter()
    .filter_map(|(key, name)| {
        usage.get(key).filter(|value| value.is_number()).map(|value| {
            let compact = if key == "cost_usd" {
                value.to_string()
            } else {
                value
                    .as_u64()
                    .map(format_token_compact)
                    .unwrap_or_else(|| value.to_string())
            };
            (name, compact)
        })
    })
    .collect()
}

fn usage_line(usage: &serde_json::Value) -> String {
    let fields = usage_fields(usage);
    if fields.is_empty() {
        return String::new();
    }
    let body = fields
        .into_iter()
        .map(|(name, value)| format!("{name} {value}"))
        .collect::<Vec<_>>()
        .join(" · ");
    format!("{USAGE_PREFIX} {body}")
}

fn usage_tooltip(usage: &serde_json::Value) -> String {
    let raw = [
        ("input_tokens", "输入"),
        ("output_tokens", "输出"),
        ("cache_read_tokens", "缓存读取"),
        ("cache_write_tokens", "缓存写入"),
        ("cost_usd", "美元"),
    ]
    .into_iter()
    .filter_map(|(key, name)| {
        usage
            .get(key)
            .filter(|value| value.is_number())
            .map(|value| format!("{name} {}", value))
    })
    .collect::<Vec<_>>();
    let mut lines = Vec::new();
    if !raw.is_empty() {
        lines.push(raw.join(" · "));
    }
    if let Some(hit_rate) = cache_hit_rate(usage) {
        lines.push(format!("缓存命中率 {hit_rate:.1}%"));
    }
    lines.join("\n")
}

pub(super) fn context_badge(tokens: u64, limit: Option<u64>, theme: &gpui_component::Theme) -> (String, gpui::Hsla) {
    let used = tokens.saturating_add(500) / 1000;
    let Some(limit) = limit.filter(|n| *n > 0) else {
        return (format!("CTX {used}K"), theme.muted_foreground);
    };
    let color = if tokens >= limit {
        theme.danger
    } else if tokens >= limit - limit / 5 {
        theme.warning
    } else {
        theme.muted_foreground
    };
    (format!("CTX {used}K/{}K", limit.saturating_add(500) / 1000), color)
}

impl Transcript {
    fn apply(&mut self, page: StreamPage) {
        if page.seq < self.seq {
            *self = Self::default();
        }
        self.limit = page.context_limit_tokens.or(self.limit);
        self.tokens = page.last_input_tokens.or(self.tokens);
        self.can_compact = page.can_compact.or(self.can_compact);
        for event in page.events {
            if event.seq > self.seq {
                self.seq = event.seq;
                self.push(event);
            }
        }
        // Advance only through received events. The page watermark can be ahead of a partial batch.
        if let Some(first) =
            self.blocks.iter().rev().filter(|b| b.kind == "turn").nth(49).map(|b| b.seq)
        {
            while self.blocks.front().is_some_and(|b| b.seq < first) {
                self.blocks.pop_front();
            }
        }
    }

    fn push(&mut self, event: RpcEvent) {
        let data = &event.data;
        let field = |key: &str| data[key].as_str().unwrap_or_default();
        let mut key = String::new();
        let mut detail = String::new();
        let mut kind = event.kind;
        let mut block_usage = Vec::new();
        let mut block_status = String::new();
        let mut block_tooltip = String::new();
        let text = match kind.as_str() {
            "session_state" => {
                if field("state") == "context_changed" {
                    self.tokens = Some(0);
                    self.state = "idle".into();
                } else {
                    self.state = field("state").to_owned();
                }
                return;
            },
            "turn" if field("phase") == "start" => {
                self.state = "running".into();
                String::new()
            },
            "turn" | "turn_end" => {
                if self.state == "running" {
                    self.state = "idle".into();
                }
                kind = "end".into();
                self.tokens = ["input_tokens", "cache_read_tokens", "cache_write_tokens"]
                    .into_iter()
                    .filter_map(|key| data["usage"][key].as_u64())
                    .reduce(u64::saturating_add)
                    .or(self.tokens);
                block_usage = usage_fields(&data["usage"]);
                block_tooltip = usage_tooltip(&data["usage"]);
                let usage = usage_line(&data["usage"]);
                let status =
                    if event.truncated == Some(true) { "输出已截断" } else { field("status") };
                block_status = status.to_owned();
                [status, &usage]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
            },
            "text_delta" | "thinking_delta" => {
                let text = event.text.as_deref().unwrap_or_else(|| field("text"));
                if let Some(last) =
                    self.blocks.back_mut().filter(|b| b.kind == kind && b.turn == event.turn_id)
                {
                    last.text.push_str(text);
                    return;
                }
                text.to_owned()
            },
            "tool_call" | "tool_execution_start" | "tool_execution_end" => {
                key = field("call_id").to_owned();
                let name = event.tool_name.as_deref().unwrap_or_else(|| field("name"));
                let icon = match (field("status"), field("phase")) {
                    ("failed" | "error" | "cancelled", _) => "✗",
                    ("completed" | "success", _) | (_, "end") => "✓",
                    _ if kind == "tool_execution_end" => "✓",
                    _ => "◐",
                };
                kind = "tool_call".into();
                let previous = self.blocks.iter().rev().find(|b| {
                    !key.is_empty() && b.key == key && b.turn == event.turn_id && b.kind == kind
                });
                let summary = ["summary", "arguments", "args", "input"]
                    .iter()
                    .filter_map(|k| data.get(*k))
                    .find(|v| !v.is_null() && v.as_str() != Some(""))
                    .map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))
                    .unwrap_or_default();
                detail = if summary.is_empty()
                    && let Some(old) = previous
                {
                    old.detail.clone()
                } else {
                    format!("{name}  {summary}").trim().to_owned()
                };
                format!("├ {icon} {}", detail.lines().next().unwrap_or_default())
            },
            "permission" => {
                key = field("approval_id").to_owned();
                format!("权限 · {} {} {}", field("title"), field("command"), field("status"))
            },
            _ => return,
        };
        if !key.is_empty()
            && let Some(block) = self.blocks.iter_mut().rev().find(|b| {
                b.kind == kind && b.key == key && (kind == "permission" || b.turn == event.turn_id)
            })
        {
            block.text = text;
            block.detail = detail;
            return;
        }
        self.blocks.push_back(Block {
            seq: event.seq,
            turn: event.turn_id,
            kind,
            key,
            text,
            detail,
            status: block_status,
            usage_fields: block_usage,
            usage_tooltip: block_tooltip,
        });
    }
}

#[test]
fn stream_replays_six_events_once_and_accepts_legacy_text() {
    let page: StreamPage = serde_json::from_value(serde_json::json!({"seq": 9, "member_id":"dev", "events":[
        {"seq":1,"type":"session_state","data":{"state":"running","pane_id":null}},
        {"seq":2,"type":"turn","turn_id":"t","data":{"phase":"start"}},
        {"seq":3,"type":"thinking_delta","data":{"text":"想"}},
        {"seq":4,"type":"text_delta","data":{"text":"你"}},
        {"seq":5,"kind":"text_delta","text":"好"},
        {"seq":6,"type":"tool_call","data":{"name":"read","call_id":"c","phase":"start","summary":"lib.rs"}},
        {"seq":7,"type":"tool_call","data":{"name":"read","call_id":"c","phase":"end"}},
        {"seq":8,"type":"permission","data":{"approval_id":"a","status":"pending"}},
        {"seq":9,"type":"turn","data":{"phase":"end","usage":{"input_tokens":10,"output_tokens":3}}}
    ]})).unwrap();
    let mut transcript = Transcript::default();
    transcript.apply(page.clone());
    transcript.apply(page);
    assert_eq!(transcript.tokens, Some(10));
    assert_eq!(transcript.state, "idle");
    assert_eq!(transcript.blocks.len(), 6);
    assert_eq!(transcript.blocks[1].text, "想");
    assert_eq!(transcript.blocks[2].text, "你好");
    assert!(transcript.blocks[0].text.is_empty());
    assert_eq!(transcript.blocks[3].text, "├ ✓ read  lib.rs");
    assert_eq!(transcript.blocks[4].key, "a");
    assert_eq!(transcript.blocks[5].text, "回合累计 输入 10 · 输出 3");
    assert_eq!(transcript.blocks[5].status, "");
    assert!(transcript.blocks[5].usage_tooltip.starts_with("输入 10 · 输出 3"));
    assert!(transcript.blocks[5].usage_tooltip.contains("缓存命中率 0.0%"));
}

#[test]
fn turn_usage_formats_compact_k_values_and_keeps_exact_tooltip() {
    assert_eq!(format_token_compact(0), "0");
    assert_eq!(format_token_compact(937), "937");
    assert_eq!(format_token_compact(999), "999");
    assert_eq!(format_token_compact(1_000), "1K");
    assert_eq!(format_token_compact(1_500), "1.5K");
    assert_eq!(format_token_compact(10_387), "10.4K");
    assert_eq!(format_token_compact(389_922), "389.9K");

    let usage = serde_json::json!({
        "input_tokens": 10387,
        "output_tokens": 937,
        "cache_read_tokens": 389922,
        "cache_write_tokens": 1024,
        "cost_usd": 0.04
    });
    let fields = usage_fields(&usage);
    assert_eq!(
        fields,
        vec![
            ("输入", "10.4K".to_owned()),
            ("输出", "937".to_owned()),
            ("缓存读", "389.9K".to_owned()),
            ("缓存写", "1K".to_owned()),
            ("费用", "0.04".to_owned()),
        ]
    );
    let line = usage_line(&usage);
    assert!(line.starts_with("回合累计 "), "line={line}");
    assert!(line.contains("输入 10.4K · 输出 937"), "line={line}");
    let tooltip = usage_tooltip(&usage);
    assert!(tooltip.contains("输入 10387 · 输出 937 · 缓存读取 389922 · 缓存写入 1024 · 美元 0.04"), "{tooltip}");
    assert!(tooltip.contains("缓存命中率 97.2%"), "{tooltip}");
}

#[test]
fn cache_hit_rate_handles_zero_and_missing_fields() {
    let empty = serde_json::json!({});
    assert_eq!(cache_hit_rate(&empty), None);
    assert_eq!(usage_fields(&empty), Vec::new());
    assert_eq!(usage_line(&empty), "");
    assert_eq!(usage_tooltip(&empty), "");

    let zeros = serde_json::json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "cache_read_tokens": 0,
        "cache_write_tokens": 0
    });
    assert_eq!(cache_hit_rate(&zeros), None);
    let tooltip = usage_tooltip(&zeros);
    assert!(!tooltip.contains("缓存命中率"), "{tooltip}");
    assert!(tooltip.contains("输入 0"), "{tooltip}");

    let no_cache = serde_json::json!({"input_tokens": 100});
    assert_eq!(cache_hit_rate(&no_cache), Some(0.0));
    assert!(usage_tooltip(&no_cache).contains("缓存命中率 0.0%"));

    let cached = serde_json::json!({
        "input_tokens": 100,
        "cache_read_tokens": 300,
        "cache_write_tokens": 100
    });
    let rate = cache_hit_rate(&cached).expect("denominator > 0");
    assert!((rate - 60.0).abs() < 1e-6, "rate={rate}");

    // Output tokens are not part of the cache hit denominator.
    let with_output = serde_json::json!({
        "input_tokens": 100,
        "output_tokens": 900,
        "cache_read_tokens": 300,
        "cache_write_tokens": 100
    });
    let rate = cache_hit_rate(&with_output).expect("denominator > 0");
    assert!((rate - 60.0).abs() < 1e-6, "rate={rate}");
}

#[test]
fn context_counts_cache_reads_and_writes_once_per_turn() {
    let mut transcript = Transcript::default();
    for (seq, usage, expected) in [
        (1, serde_json::json!({"input_tokens":3023,"cache_read_tokens":172352,"cache_write_tokens":0,"output_tokens":42}), 175375),
        (2, serde_json::json!({"cache_read_tokens":511999,"cache_write_tokens":2}), 512001),
        (3, serde_json::json!({"output_tokens":4}), 512001),
    ] {
        let event: RpcEvent = serde_json::from_value(serde_json::json!({
            "seq":seq,"type":"turn","data":{"phase":"end","usage":usage}
        })).unwrap();
        transcript.apply(StreamPage { seq, events: vec![event], ..Default::default() });
        assert_eq!(transcript.tokens, Some(expected));
    }
}

#[test]
fn context_follows_turn_and_reset_even_when_history_is_replayed() {
    let mut transcript = Transcript::default();
    for (seq, event, expected, state) in [
        (1, serde_json::json!({"type":"turn","data":{"phase":"start"}}), None, "running"),
        (2, serde_json::json!({"type":"turn_end","data":{"usage":{"input_tokens":28000}}}), Some(28000), "idle"),
        (3, serde_json::json!({"type":"session_state","data":{"state":"context_changed"}}), Some(0), "idle"),
    ] {
        let mut event: RpcEvent = serde_json::from_value(event).unwrap();
        event.seq = seq;
        let page = StreamPage { seq, events: vec![event], ..Default::default() };
        transcript.apply(page.clone());
        transcript.apply(page);
        assert_eq!((transcript.tokens, transcript.state.as_str()), (expected, state));
    }
}

enum Update {
    Session(RpcSession),
    Events(StreamPage),
}

impl Update {
    // Measure against the previous layout. An empty poll must not consume first-load follow.
    fn apply_to(
        self,
        transcript: &mut Transcript,
        session: &mut Option<RpcSession>,
        gap: gpui::Pixels,
    ) -> bool {
        let follow = transcript.blocks.is_empty() || gap <= px(8.);
        match self {
            Self::Session(mut snapshot) => {
                *transcript = Transcript::default();
                for (index, mut event) in snapshot.events.drain(..).enumerate() {
                    event.seq = index as u64 + 1;
                    transcript.push(event);
                }
                *session = Some(snapshot);
            },
            Self::Events(page) => {
                transcript.apply(page);
                session.get_or_insert_default();
            },
        }
        follow && !transcript.blocks.is_empty()
    }
}

#[test]
fn stream_follows_first_content_then_respects_scroll_for_both_sources() {
    for legacy in [false, true] {
        let mut transcript = Transcript::default();
        let mut session = None;
        let cases = [(0, 40., false), (240, 40., true), (241, 9., false), (242, 8., true)];
        for (seq, gap, follows) in cases {
            let events = if seq == 0 {
                vec![]
            } else {
                vec![RpcEvent {
                    seq,
                    kind: "text_delta".into(),
                    text: Some("x".into()),
                    ..Default::default()
                }]
            };
            let update = if legacy {
                Update::Session(RpcSession { events, ..Default::default() })
            } else {
                Update::Events(StreamPage { seq: seq + 10, events, ..Default::default() })
            };
            assert_eq!(update.apply_to(&mut transcript, &mut session, px(gap)), follows);
            if !legacy {
                assert_eq!(transcript.seq, seq);
            }
        }
        assert_eq!(transcript.blocks[0].text, if legacy { "x" } else { "xxx" });
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct StreamDraftKey {
    project: String,
    member: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StreamSeat {
    channel: &'static str,
    pane: Option<i64>,
    window: Option<i64>,
}

impl StreamSeat {
    fn from_member(member: &Member) -> Option<Self> {
        // The approver is a daemon-owned rules/HTTP engine, not a session seat:
        // its detail page must never poll `/stream`, `/pending` or reset and
        // surface a 409 agent_session_unavailable banner.
        if format::is_approver(member) || member.id == "approver" {
            return None;
        }
        let channel = format::member_channel(member);
        if !matches!(channel, "acp" | "rpc")
            || member.on_leave
            || matches!(member.state.as_str(), "offline" | "stopped" | "exited")
        {
            return None;
        }
        Some(Self { channel, pane: member.pane_id, window: member.window_id })
    }

    fn legacy_rpc_pane(self) -> Option<i64> {
        self.pane.filter(|_| self.channel == "rpc")
    }
}

pub(super) struct AgentStream {
    seat: StreamSeat,
    project: String,
    member: String,
    pane: Option<i64>,
    input: Entity<InputState>,
    focus: gpui::FocusHandle,
    session: Option<RpcSession>,
    transcript: Transcript,
    expanded: HashSet<u64>,
    scroll: gpui::ScrollHandle,
    error: Option<String>,
    send_error: Option<String>,
    busy_action: Option<&'static str>,
    compact_done: bool,
    resets: u64,
    _poll: Task<()>,
    write: Option<Task<()>>,
}

impl AgentStream {
    fn running(&self, members: &[Member]) -> bool {
        self.transcript.state == "running"
            || members.iter().any(|m| m.id == self.member && m.state == "running")
    }

    pub(super) fn busy_action(&self) -> Option<&'static str> {
        self.busy_action
    }

    pub(super) fn compact_done(&self) -> bool {
        self.compact_done
    }

    pub(super) fn tokens(&self) -> Option<u64> {
        self.transcript.tokens
    }

    pub(super) fn resets(&self) -> u64 {
        self.resets
    }

    pub(super) fn send_error(&self) -> Option<&str> {
        self.send_error.as_deref()
    }

    pub(super) fn can_compact(&self) -> Option<bool> {
        self.transcript.can_compact
    }
}

impl TeamsPanel {
    pub(super) fn release_agent_stream(&mut self, cx: &App) {
        if let Some(stream) = self.agent_stream.take() {
            let draft = StreamDraftKey { project: stream.project, member: stream.member };
            let text = stream.input.read(cx).value();
            if !text.is_empty() {
                self.agent_stream_drafts.insert(draft, text);
            }
        }
    }

    pub(super) fn start_member_stream(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.release_agent_stream(cx);
        if self.online && let Some(seat) = self.member_stream_seat(id) {
            self.open_agent_stream(id.to_owned(), seat, window, cx);
        }
    }

    fn member_stream_seat(&self, id: &str) -> Option<StreamSeat> {
        self.data.members.iter().find(|member| member.id == id).and_then(StreamSeat::from_member)
    }

    fn agent_stream_is_current(&self, stream: &AgentStream) -> bool {
        self.online
            && self.data.project.as_ref().is_some_and(|project| project.id == stream.project)
            && self.member_stream_seat(&stream.member) == Some(stream.seat)
    }

    pub(super) fn current_agent_stream(&self) -> Option<&AgentStream> {
        self.agent_stream.as_ref().filter(|stream| self.agent_stream_is_current(stream))
    }

    pub(super) fn reconcile_agent_stream(&mut self, cx: &App) -> bool {
        let Some(stream) = self.agent_stream.as_ref().filter(|stream| !self.agent_stream_is_current(stream)) else {
            return false;
        };
        // Keep the input focus alive until the member page can take it back.
        self.invalidated_stream_focus = Some((stream.focus.clone(), stream.input.read(cx).focus_handle(cx)));
        self.release_agent_stream(cx);
        true
    }

    pub(super) fn restore_invalidated_stream_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((stream_focus, input_focus)) = self.invalidated_stream_focus.take() else { return };
        if input_focus.is_focused(window)
            || stream_focus.is_focused(window)
            || stream_focus.contains_focused(window, cx)
        {
            if self.conversation_visible() && self.chat_detail.is_open() {
                self.detail_focus.focus(window, cx);
            } else if !self.wide_chat && self.sidebar_member_detail.is_some() {
                self.sidebar_detail_focus.focus(window, cx);
            }
        }
    }

    fn close_agent_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.chat_detail.top(), Some(chat_details::ChatDetailView::Member(_))) {
            self.navigate_chat_detail_back(window, cx);
        } else {
            self.navigate_sidebar_member_back(window, cx);
        }
    }

    fn open_agent_stream(
        &mut self,
        member: String,
        seat: StreamSeat,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(project) = &self.data.project else { return };
        if self.endpoint.is_none() {
            return;
        }
        let project = project.id.clone();
        let pane = seat.legacy_rpc_pane();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let draft = self.agent_stream_drafts.remove(&StreamDraftKey {
            project: project.clone(), member: member.clone(),
        }).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(draft));
        let poll_input = input.clone();
        cx.subscribe_in(&input, window, |panel, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && let Some(stream) = &panel.agent_stream
                && &stream.input == input
            {
                let action = if stream.pane.is_none() { "send" } else { "inject" };
                panel.control_agent_stream(action, window, cx);
            }
        })
        .detach();
        let key = (project.clone(), member.clone());
        let thread = self.active_thread_id();
        let executor = cx.background_executor().clone();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some((endpoint, since, resets, active))) = this.update(cx, |panel, _| {
                    let stream = panel.current_agent_stream().filter(|stream| stream.input == poll_input)?;
                    Some((
                        panel.endpoint.clone()?,
                        stream.transcript.seq,
                        stream.resets,
                        panel.member_stream_visible(),
                    ))
                }) else {
                    break;
                };
                if !active {
                    executor.timer(Duration::from_millis(450)).await;
                    continue;
                }
                let (project, member) = key.clone();
                let outcome = executor
                    .spawn(async move {
                        let client = HubClient::new(endpoint);
                        // Only legacy RPC seats have a pane and the pause/inject session API.
                        if pane.is_some() {
                            client.rpc_session(&project, &member, None).map(Update::Session)
                        } else {
                            client.member_stream(&project, &member, since).map(Update::Events)
                        }
                    })
                    .await;
                #[cfg(all(test, feature = "gpui-test-support"))]
                if let Ok(Some(gate)) = this.update(cx, |panel, _| panel.agent_stream_response_gate.take()) {
                    let _ = gate.await;
                }
                let keep = this
                    .update(cx, |panel, cx| {
                        if panel.data.project.as_ref().is_none_or(|project| project.id != key.0)
                            || panel.active_thread_id() != thread
                        {
                            return false;
                        }
                        let visible = panel.member_stream_visible();
                        if !panel.current_agent_stream().is_some_and(|stream| stream.input == poll_input) {
                            return false;
                        }
                        let Some(stream) = panel.agent_stream.as_mut() else {
                            return false;
                        };
                        if !visible {
                            return true;
                        }
                        if stream.busy_action.is_none() && stream.resets == resets {
                            stream.error = match outcome {
                                Ok(Update::Session(ref session))
                                    if session.pane.pane_id != pane
                                        || stream.session.as_ref().is_some_and(|prior| prior.id != session.id) =>
                                {
                                    Some(crate::gpui_shell::config::ui_language(cx)
                                        .text(Message::WorkspaceTeamsAgentReplaced).into())
                                },
                                Ok(Update::Events(ref page)) if !page.member_id.is_empty() && page.member_id != key.1 => {
                                    Some(crate::gpui_shell::config::ui_language(cx)
                                        .text(Message::WorkspaceTeamsAgentReplaced).into())
                                },
                                Ok(update) => {
                                    if let Update::Events(page) = &update {
                                        if page.events.is_empty()
                                            && since == page.seq
                                            && page.last_input_tokens.is_none_or(|n| Some(n) == stream.transcript.tokens)
                                            && page.context_limit_tokens.is_none_or(|n| Some(n) == stream.transcript.limit)
                                            && page.can_compact.is_none_or(|c| Some(c) == stream.transcript.can_compact)
                                            && stream.error.is_none()
                                            && stream.session.is_some()
                                        {
                                            return true;
                                        }
                                        if page.seq < since {
                                            stream.expanded.clear();
                                        }
                                    }
                                    let gap = stream.scroll.max_offset().y + stream.scroll.offset().y;
                                    if update.apply_to(
                                        &mut stream.transcript,
                                        &mut stream.session,
                                        gap,
                                    ) {
                                        // GPUI consumes this flag after measuring the new content.
                                        stream.scroll.scroll_to_bottom();
                                    }
                                    stream.expanded.retain(|seq| {
                                        stream.transcript.blocks.iter().any(|b| b.seq == *seq)
                                    });
                                    None
                                },
                                Err(error) => Some(error.to_string()),
                            };
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
                executor.timer(Duration::from_millis(450)).await;
            }
        });
        self.agent_stream = Some(AgentStream {
            seat,
            project,
            member,
            pane,
            input,
            focus,
            session: None,
            scroll: gpui::ScrollHandle::new(),
            transcript: Transcript::default(),
            expanded: HashSet::new(),
            error: None,
            send_error: None,
            busy_action: None,
            compact_done: false,
            resets: 0,
            _poll: poll,
            write: None,
        });
        cx.notify();
    }

    fn member_stream_visible(&self) -> bool {
        self.active && self.online
            && !self.workspace_team_list_open
            && self.command_center.is_none()
            && self.report_preview.is_none()
            && self.create_team.is_none()
            && (self.sidebar_member_detail.is_some()
                || (matches!(self.chat_detail.top(), Some(chat_details::ChatDetailView::Member(_)))
                    && self.conversation_visible()))
    }

    pub(super) fn control_agent_stream(
        &mut self,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(endpoint) = self.endpoint.clone() else { return };
        if self.current_agent_stream().is_none() {
            return;
        }
        let Some(stream) = self.agent_stream.as_mut() else { return };
        let running = stream.running(&self.data.members);
        let can_compact = stream.transcript.can_compact.unwrap_or_else(|| {
            self.data.members.iter().find(|m| m.id == stream.member).is_some_and(|m| m.can_compact)
        });
        if stream.busy_action.is_some() || stream.error.is_some() || !self.online {
            return;
        }
        if action == "compact" {
            if stream.pane.is_some() || !can_compact || running {
                return;
            }
        } else {
            let Some(session) = &stream.session else { return };
            if (action == "reset" && (stream.pane.is_some() || running))
                || (action == "inject" && !session.paused)
            {
                return;
            }
        }
        let text = stream.input.read(cx).value().trim().to_owned();
        if matches!(action, "inject" | "send") && text.is_empty() {
            return;
        }
        stream.busy_action = Some(action);
        stream.compact_done = false;
        stream.send_error = None;
        let (project, member, id) = (
            stream.project.clone(),
            stream.member.clone(),
            stream.session.as_ref().map(|session| session.id.clone()).unwrap_or_default(),
        );
        let input = stream.input.clone();
        let client = HubClient::new(endpoint);
        let submitted = text.clone();
        let call = cx.background_executor().spawn(async move {
            if action == "compact" {
                return client.compact_session(&project, &member).map(|_| None);
            }
            if action == "reset" {
                return client.reset_session(&project, &member).map(|_| None);
            }
            if action == "send" {
                return client.send_chat_message(&project, &member, &text).map(|_| None);
            }
            let body = serde_json::json!({ "action": action, "id": id, "text": text });
            client.rpc_session(&project, &member, Some(body)).map(Some)
        });
        stream.write = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = call.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                if !panel.current_agent_stream().is_some_and(|stream| stream.input == input) {
                    return;
                }
                let Some(stream) = panel.agent_stream.as_mut() else { return };
                stream.busy_action = None;
                match outcome {
                    Ok(None) if action == "reset" => {
                        stream.resets += 1;
                        stream.transcript.tokens = Some(0);
                    },
                    Ok(None) if action == "compact" => {
                        // Compaction keeps the live context and reset counter.
                        stream.compact_done = true;
                    },
                    Ok(next) => {
                        if let (Some(next), Some(session)) = (next, stream.session.as_mut()) {
                            session.paused = next.paused;
                            session.queued = next.queued;
                        }
                        if matches!(action, "inject" | "send")
                            && input.read(cx).value().trim() == submitted
                        {
                            input.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                    },
                    Err(error) if action == "reset" => {
                        use crate::teams::HubError;
                        stream.send_error = Some(match error {
                            HubError::Rejected { message, .. } if message == "member_busy" =>
                                "成员忙碌，请稍后重置".into(),
                            HubError::Rejected { message, .. } if message == "agent_session_unavailable" =>
                                "会话不可用，请检查成员是否在线".into(),
                            HubError::Unavailable(_) => "重置失败，无法连接团队服务".into(),
                            HubError::Decode(_) => "重置失败，无法确认会话状态".into(),
                            HubError::Rejected { status, .. } | HubError::Http(status) =>
                                format!("重置失败，服务返回 HTTP {status}"),
                        });
                    },
                    Err(error) if action == "compact" => {
                        use crate::teams::HubError;
                        stream.send_error = Some(match error {
                            HubError::Rejected { message, .. } if message == "member_busy" =>
                                "成员忙碌，请稍后压缩".into(),
                            HubError::Rejected { message, .. } if message == "compact_unavailable" =>
                                "当前会话不支持压缩".into(),
                            HubError::Rejected { message, .. } if message == "agent_session_unavailable" =>
                                "会话不可用，请检查成员是否在线".into(),
                            HubError::Unavailable(_) => "压缩失败，无法连接团队服务".into(),
                            HubError::Decode(_) => "压缩失败，无法确认会话状态".into(),
                            HubError::Rejected { status, .. } | HubError::Http(status) =>
                                format!("压缩失败，服务返回 HTTP {status}"),
                        });
                    },
                    Err(error) => stream.send_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_agent_stream(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let Some(view) = self.current_agent_stream() else {
            return div().into_any_element();
        };
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let session = view.session.as_ref();
        let paused = session.is_some_and(|s| s.paused);
        let state = session.map(|s| {
            if view.pane.is_some() {
                s.pane.task_state.as_str()
            } else {
                &view.transcript.state[..]
            }
        });
        let enabled = view.busy_action.is_none()
            && view.error.is_none()
            && self.online
            && !matches!(state, None | Some("exited" | "offline" | "stopped"));
        let status = match state {
            None => "连接中…".into(),
            Some("exited") => session
                .and_then(|s| s.pane.exit_code)
                .map_or_else(|| "已退出".into(), |code| format!("已退出 · {code}")),
            _ if paused => format!("已暂停 · 排队 {}", session.unwrap().queued),
            Some("running") => language.text(Message::WorkspaceTeamsAgentRunning).into(),
            Some("idle" | "ready" | "") => language.text(Message::WorkspaceTeamsAgentReady).into(),
            Some(state) => state.to_owned(),
        };
        let mut feed = v_flex().gap(px(2.)).w_full().min_w_0();
        for block in &view.transcript.blocks {
            let seq = block.seq;
            let id = SharedString::from(format!("agent-block-{seq}"));
            match block.kind.as_str() {
                "text_delta" => {
                    feed = feed
                        .child(TextView::markdown(id, block.text.clone()).selectable(true).w_full())
                },
                "turn" => feed = feed.child(div().w_full().h(px(1.)).my_1().bg(theme.border)),
                "end" if !block.text.is_empty() => {
                    let mut stats = h_flex()
                        .id(SharedString::from(format!("agent-turn-usage-{seq}")))
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .justify_start()
                        .gap_x_2()
                        .gap_y_0p5()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .debug_selector(move || format!("agent-turn-usage-{seq}"));
                    if !block.usage_fields.is_empty() {
                        if !block.status.is_empty() {
                            stats = stats.child(
                                div().flex_shrink_0().child(block.status.clone()),
                            );
                        }
                        stats = stats.child(
                            div()
                                .flex_shrink_0()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(USAGE_PREFIX),
                        );
                        for (name, value) in &block.usage_fields {
                            stats = stats.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .child(div().child(*name))
                                    .child(div().text_color(theme.popover_foreground).child(value.clone())),
                            );
                        }
                        if !block.usage_tooltip.is_empty() {
                            let tip = block.usage_tooltip.clone();
                            stats = stats.tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tip.clone())
                                    .build(window, cx)
                            });
                        }
                    } else {
                        stats = stats.child(div().min_w_0().whitespace_normal().child(block.text.clone()));
                    }
                    feed = feed.child(stats);
                },
                "thinking_delta" | "tool_call" => {
                    let open = view.expanded.contains(&seq);
                    let thinking = block.kind == "thinking_delta";
                    let label = if thinking {
                        let active = view.transcript.blocks.back().is_some_and(|b| b.seq == seq)
                            && state == Some("running");
                        format!(
                            "{} {}",
                            if open { "▾" } else { "▸" },
                            if active { "思考中…" } else { "思考过程" }
                        )
                    } else {
                        block.text.clone()
                    };
                    let mut line = v_flex()
                        .id(id)
                        .w_full()
                        .min_w_0()
                        .cursor_pointer()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .when(thinking, |row| row.border_l_1().border_color(theme.border).pl_2())
                        .child(div().truncate().child(label))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            if let Some(stream) = &mut panel.agent_stream {
                                if !stream.expanded.remove(&seq) {
                                    stream.expanded.insert(seq);
                                }
                                cx.notify();
                            }
                        }));
                    if open {
                        let text = if thinking {
                            block.text.clone()
                        } else if block.key.is_empty() {
                            block.detail.clone()
                        } else {
                            format!("{}\n调用 {}", block.detail, block.key)
                        };
                        line = line.child(div().pl_3().child(text));
                    }
                    feed = feed.child(line);
                },
                "permission"
                    if let Some(a) = self
                        .data
                        .approvals
                        .iter()
                        .find(|a| a.project_id == view.project && a.id == block.key) =>
                {
                    feed = feed.child(self.approval_banner(a, cx));
                },
                _ if !block.text.is_empty() => {
                    feed = feed.child(div().text_xs().child(block.text.clone()))
                },
                _ => {},
            }
        }
        let member = self.data.members.iter().find(|m| m.id == view.member);
        let tokens = view.transcript.tokens.or_else(|| member.and_then(|m| m.last_input_tokens));
        let limit = view.transcript.limit.or_else(|| member.and_then(|m| m.context_limit_tokens));
        let running = view.running(&self.data.members);
        let info = member
            .map(|m| {
                let model = if m.model.is_empty() { &m.cli } else { &m.model };
                format!(
                    "{model} · {} · {status}",
                    member_channel_label(crate::gpui_shell::config::ui_language(cx), m)
                )
            })
            .unwrap_or(status);
        let send = if view.pane.is_none() { "send" } else { "inject" };
        v_flex()
            .id("teams-agent-stream")
            .track_focus(&view.focus)
            .key_context(chat_details::DETAIL_KEY_CONTEXT)
            .capture_action(cx.listener(|panel, _: &gpui_component::input::Escape, window, cx| {
                chat_workspace::consume_composition_escape(
                    panel.agent_stream.as_ref().map(|stream| &stream.input), window, cx,
                );
            }))
            .on_action(cx.listener(|panel, _: &gpui_component::input::Escape, window, cx| {
                cx.stop_propagation();
                panel.close_agent_stream(window, cx);
            }))
            .on_action(cx.listener(|panel, _: &BackChatDetail, window, cx| {
                cx.stop_propagation();
                panel.close_agent_stream(window, cx);
            }))
            .gap_2()
            .px_2()
            .flex_1()
            .min_h_0()
            .when_some(view.error.as_ref().or(view.send_error.as_ref()), |column, error| {
                column.child(
                    div()
                        .debug_selector(|| "teams-agent-error".to_owned())
                        .text_xs()
                        .text_color(theme.danger)
                        .child(error.clone()),
                )
            })
            .child(
                div()
                    .id("teams-agent-transcript")
                    .when(session.is_some(), |body| {
                        body.debug_selector(|| "teams-agent-transcript".to_owned())
                    })
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .min_w_0()
                    .overflow_y_scroll()
                    .track_scroll(&view.scroll)
                    .text_sm()
                    .child(feed),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(120.0))
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(if enabled {
                                        theme.success
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(if state == Some("running") { "◐" } else { "●" }),
                            )
                            .child(div().flex_1().min_w_0().whitespace_normal().child(info)),
                    )
                    .when(view.pane.is_none(), |row| {
                        let (label, color) = tokens.map(|n| context_badge(n, limit, theme))
                            .unwrap_or_else(|| ("CTX —".into(), theme.muted_foreground));
                        let reset = view.resets > 0 && tokens == Some(0);
                        let can_compact = view.transcript.can_compact
                            .unwrap_or_else(|| member.is_some_and(|m| m.can_compact));
                        let compact_done = view.compact_done && !running;
                        let compact_label = if view.busy_action == Some("compact") {
                            "压缩中…"
                        } else if compact_done {
                            "已压缩"
                        } else {
                            "压缩"
                        };
                        let compact_tip = if view.busy_action == Some("compact") {
                            "正在压缩上下文…"
                        } else if running {
                            "成员运行中，请稍后压缩"
                        } else {
                            "压缩上下文 /compact，保留摘要"
                        };
                        row.child(
                            h_flex()
                                .flex_wrap()
                                .max_w_full()
                                .items_center()
                                .gap_1()
                                .child(div().flex_shrink_0().text_color(color).child(label)
                                    .when(reset, |badge| badge.debug_selector(|| "teams-agent-reset-done".to_owned()))
                                    .when(compact_done, |badge| badge.debug_selector(|| "teams-agent-compact-done".to_owned())))
                                .when(view.pane.is_none() && can_compact, |group| {
                                    group.child(Button::new("teams-agent-compact")
                                        .debug_selector(|| "teams-agent-compact".to_owned())
                                        .small().ghost()
                                        .flex_shrink_0()
                                        .label(compact_label)
                                        .tooltip(compact_tip)
                                        .disabled(!enabled || running)
                                        .on_click(cx.listener(|panel, _, window, cx| {
                                            panel.control_agent_stream("compact", window, cx)
                                        })))
                                })
                                .child(Button::new("teams-agent-reset")
                                    .debug_selector(|| "teams-agent-reset".to_owned())
                                    .small().ghost()
                                    .flex_shrink_0()
                                    .label(if reset { "已重置" } else { "重置" })
                                    .tooltip(if running { "成员运行中，请稍后重置" } else { "清空上下文，新建干净会话" })
                                    .disabled(!enabled || running)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.control_agent_stream("reset", window, cx)
                                    }))),
                        )
                    })
                    .when(view.pane.is_some(), |column| {
                        column.child(
                            Button::new("teams-agent-pause")
                                .debug_selector(|| "teams-agent-pause".to_owned())
                                .small()
                                .flex_shrink_0()
                                .label(if paused { "恢复" } else { "暂停" })
                                .disabled(!enabled)
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    panel.control_agent_stream(
                                        if paused { "resume" } else { "pause" },
                                        window,
                                        cx,
                                    )
                                })),
                        )
                    }),
            )
            .when(paused || view.pane.is_none(), |column| {
                column.child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .child("❯")
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "teams-agent-injection".to_owned())
                                .child(
                                    Input::new(&view.input)
                                        .small()
                                        .w_full()
                                        .disabled(!enabled)
                                        .accessibility_id("teams-agent-injection"),
                                ),
                        )
                        .child(
                            Button::new("teams-agent-inject")
                                .debug_selector(|| "teams-agent-inject".to_owned())
                                .small()
                                .ghost()
                                .label("↵")
                                .disabled(!enabled)
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    panel.control_agent_stream(send, window, cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }
}

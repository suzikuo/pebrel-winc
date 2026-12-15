//! One transcript for the sidebar and the existing wide conversation tab.
use super::*;
use crate::teams::{HubClient, RpcEvent, RpcSession, StreamPage};
use gpui_component::text::TextView;
use std::collections::{HashSet, VecDeque};

#[derive(Default)]
struct Transcript {
    seq: u64,
    state: String,
    blocks: VecDeque<Block>,
}

struct Block {
    seq: u64,
    turn: Option<String>,
    kind: String,
    key: String,
    text: String,
}

fn usage_line(usage: &serde_json::Value) -> String {
    [
        ("input_tokens", "输入"),
        ("output_tokens", "输出"),
        ("cache_read_tokens", "缓存读取"),
        ("cache_write_tokens", "缓存写入"),
        ("cost_usd", "美元"),
    ]
    .into_iter()
    .filter_map(|(key, name)| {
        usage.get(key).filter(|v| v.is_number()).map(|v| format!("{name} {v}"))
    })
    .collect::<Vec<_>>()
    .join(" · ")
}

impl Transcript {
    fn apply(&mut self, page: StreamPage) {
        if page.seq < self.seq {
            *self = Self::default();
        }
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
        let mut kind = event.kind;
        let text = match kind.as_str() {
            "session_state" => {
                self.state = field("state").to_owned();
                return;
            },
            "turn" if field("phase") == "start" => "新一轮".into(),
            "turn" | "turn_end" => {
                kind = "end".into();
                let usage = usage_line(&data["usage"]);
                let status =
                    if event.truncated == Some(true) { "输出已截断" } else { field("status") };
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
                let status = match (field("status"), field("phase")) {
                    ("", "end") => "已结束",
                    ("", _) if kind == "tool_execution_end" => "已结束",
                    ("", _) => "执行中",
                    (s, _) => s,
                };
                format!("工具 · {name} · {status} {}", field("summary"))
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
            return;
        }
        self.blocks.push_back(Block { seq: event.seq, turn: event.turn_id, kind, key, text });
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
        {"seq":6,"type":"tool_call","data":{"name":"read","call_id":"c","phase":"start"}},
        {"seq":7,"type":"tool_call","data":{"name":"read","call_id":"c","phase":"end"}},
        {"seq":8,"type":"permission","data":{"approval_id":"a","status":"pending"}},
        {"seq":9,"type":"turn","data":{"phase":"end","usage":{"input_tokens":10,"output_tokens":3}}}
    ]})).unwrap();
    let mut transcript = Transcript::default();
    transcript.apply(page.clone());
    transcript.apply(page);
    assert_eq!(transcript.state, "running");
    assert_eq!(transcript.blocks.len(), 6);
    assert_eq!(transcript.blocks[1].text, "想");
    assert_eq!(transcript.blocks[2].text, "你好");
    assert!(transcript.blocks[3].text.contains("已结束"));
    assert_eq!(transcript.blocks[4].key, "a");
    assert_eq!(transcript.blocks[5].text, "输入 10 · 输出 3");
}

enum Update {
    Session(RpcSession),
    Events(StreamPage),
}

pub(super) struct AgentStream {
    project: String,
    member: String,
    pane: Option<i64>,
    input: Entity<InputState>,
    session: Option<RpcSession>,
    transcript: Transcript,
    expanded: HashSet<u64>,
    scroll: gpui::ScrollHandle,
    error: Option<String>,
    send_error: Option<String>,
    busy: bool,
    _poll: Task<()>,
    write: Option<Task<()>>,
}

impl TeamsPanel {
    pub(super) fn open_agent_stream(
        &mut self,
        member: String,
        pane: Option<i64>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(project) = &self.data.project else { return };
        if self.endpoint.is_none() {
            return;
        }
        let project = project.id.clone();
        let input = cx.new(|cx| InputState::new(window, cx));
        let key = (project.clone(), member.clone());
        let executor = cx.background_executor().clone();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some((endpoint, since, active))) = this.update(cx, |panel, _| {
                    Some((
                        panel.endpoint.clone()?,
                        panel.agent_stream.as_ref()?.transcript.seq,
                        panel.active,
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
                let keep = this
                    .update(cx, |panel, cx| {
                        let Some(stream) = panel.agent_stream.as_mut() else { return false };
                        if (&stream.project, &stream.member, stream.pane) != (&key.0, &key.1, pane)
                        {
                            return false;
                        }
                        if !stream.busy {
                            stream.error = match outcome {
                                Ok(Update::Session(mut session))
                                    if session.pane.pane_id == pane
                                        && stream
                                            .session
                                            .as_ref()
                                            .is_none_or(|prior| prior.id == session.id) =>
                                {
                                    stream.transcript = Transcript::default();
                                    for (index, mut event) in session.events.drain(..).enumerate() {
                                        event.seq = index as u64 + 1;
                                        stream.transcript.push(event);
                                    }
                                    stream.session = Some(session);
                                    None
                                },
                                Ok(Update::Session(_)) => Some("会话已更换，请重新打开".into()),
                                Ok(Update::Events(page)) => {
                                    if page.events.is_empty()
                                        && since == page.seq
                                        && stream.error.is_none()
                                        && stream.session.is_some()
                                    {
                                        return true;
                                    }
                                    if page.seq < since {
                                        stream.expanded.clear();
                                    }
                                    if stream.scroll.max_offset().y + stream.scroll.offset().y
                                        <= px(8.)
                                    {
                                        stream.scroll.scroll_to_bottom();
                                    }
                                    stream.transcript.apply(page);
                                    stream.expanded.retain(|seq| {
                                        stream.transcript.blocks.iter().any(|b| b.seq == *seq)
                                    });
                                    stream.session.get_or_insert_default();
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
            project,
            member,
            pane,
            input,
            session: None,
            scroll: gpui::ScrollHandle::new(),
            transcript: Transcript::default(),
            expanded: HashSet::new(),
            error: None,
            send_error: None,
            busy: false,
            _poll: poll,
            write: None,
        });
        cx.notify();
    }

    fn control_agent_stream(
        &mut self,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(endpoint) = self.endpoint.clone() else { return };
        let Some(stream) = self.agent_stream.as_mut() else { return };
        let Some(session) = &stream.session else { return };
        if stream.busy || stream.error.is_some() {
            return;
        }
        let text = stream.input.read(cx).value().trim().to_owned();
        if matches!(action, "inject" | "send") && text.is_empty() {
            return;
        }
        stream.busy = true;
        stream.send_error = None;
        let (project, member, id) =
            (stream.project.clone(), stream.member.clone(), session.id.clone());
        let input = stream.input.clone();
        let client = HubClient::new(endpoint);
        let submitted = text.clone();
        let call = cx.background_executor().spawn(async move {
            if action == "send" {
                return client.send_chat_message(&project, &member, &text).map(|_| None);
            }
            let body = serde_json::json!({ "action": action, "id": id, "text": text });
            client.rpc_session(&project, &member, Some(body)).map(Some)
        });
        stream.write = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = call.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                let Some(stream) = panel.agent_stream.as_mut().filter(|s| s.input == input) else {
                    return;
                };
                let Some(session) = &mut stream.session else { return };
                stream.busy = false;
                match outcome {
                    Ok(next) => {
                        if let Some(next) = next {
                            session.paused = next.paused;
                            session.queued = next.queued;
                        }
                        if matches!(action, "inject" | "send")
                            && input.read(cx).value().trim() == submitted
                        {
                            input.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                    },
                    Err(error) => stream.send_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_agent_stream(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let Some(view) = &self.agent_stream else { return div().into_any_element() };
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
        let enabled = !view.busy
            && view.error.is_none()
            && self.online
            && !matches!(state, None | Some("exited" | "offline" | "stopped"));
        let status = match state {
            None => "连接中…".into(),
            Some("exited") => session
                .and_then(|s| s.pane.exit_code)
                .map_or_else(|| "已退出".into(), |code| format!("已退出 · {code}")),
            _ if paused => format!("已暂停 · 排队 {}", session.unwrap().queued),
            Some("running") => "运行中".into(),
            Some("idle" | "ready" | "") => "就绪".into(),
            Some(state) => state.to_owned(),
        };
        let mut feed = v_flex().gap_2().w_full();
        for block in &view.transcript.blocks {
            let seq = block.seq;
            let id = SharedString::from(format!("agent-block-{seq}"));
            match block.kind.as_str() {
                "text_delta" => {
                    feed = feed
                        .child(TextView::markdown(id, block.text.clone()).selectable(true).w_full())
                },
                "thinking_delta" => {
                    let open = view.expanded.contains(&seq);
                    feed = feed.child(
                        Button::new(id)
                            .small()
                            .ghost()
                            .label(if open { "▾ 收起思考" } else { "▸ 展开思考" })
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                if let Some(stream) = &mut panel.agent_stream {
                                    if !stream.expanded.remove(&seq) {
                                        stream.expanded.insert(seq);
                                    }
                                    cx.notify();
                                }
                            })),
                    );
                    if open {
                        feed = feed.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(block.text.clone()),
                        );
                    }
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
                    feed = feed.child(
                        div()
                            .rounded_md()
                            .bg(theme.secondary)
                            .p_1()
                            .text_xs()
                            .child(block.text.clone()),
                    )
                },
                _ => {},
            }
        }
        let send = if view.pane.is_none() { "send" } else { "inject" };
        v_flex()
            .gap_2()
            .px_2()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("teams-agent-back").small().label("返回").on_click(
                        cx.listener(|panel, _, _, cx| {
                            panel.agent_stream = None;
                            cx.notify();
                        }),
                    ))
                    .child(div().flex_1().truncate().text_sm().child(view.member.clone()))
                    .when(!self.wide_chat, |row| {
                        row.child(
                            Button::new("teams-agent-wide")
                                .small()
                                .ghost()
                                .label("↗ 主区打开")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenChatTabRequested))),
                        )
                    }),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(status))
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
                    .overflow_y_scroll()
                    .track_scroll(&view.scroll)
                    .text_sm()
                    .child(feed),
            )
            .when(view.pane.is_some(), |column| {
                column.child(
                    Button::new("teams-agent-pause")
                        .debug_selector(|| "teams-agent-pause".to_owned())
                        .small()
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
            })
            .when(paused || view.pane.is_none(), |column| {
                column
                    .child(
                        div().debug_selector(|| "teams-agent-injection".to_owned()).child(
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
                            .label(if paused { "插入消息" } else { "发送" })
                            .disabled(!enabled)
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.control_agent_stream(send, window, cx)
                            })),
                    )
            })
            .into_any_element()
    }
}

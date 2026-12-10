use super::*;
use crate::teams::{HubClient, RpcSession};
use gpui::Entity;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::Sizable;

pub(super) struct AgentStream {
    project: String,
    member: String,
    pane: i64,
    input: Entity<InputState>,
    session: Option<RpcSession>,
    error: Option<String>,
    busy: bool,
    _poll: Task<()>,
    write: Option<Task<()>>,
}

impl TeamsPanel {
    pub(super) fn open_agent_stream(&mut self, member: String, pane: i64, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(project) = &self.data.project else { return };
        if self.endpoint.is_none() { return; }
        let project = project.id.clone();
        let input = cx.new(|cx| InputState::new(window, cx));
        let key = (project.clone(), member.clone(), pane);
        let executor = cx.background_executor().clone();
        let poll = cx.spawn(async move |this, cx| loop {
            let (project, member, pane) = key.clone();
            let Ok(endpoint) = this.update(cx, |panel, _| panel.endpoint.clone()) else { break };
            let Some(endpoint) = endpoint else { break };
            let outcome = executor.spawn(async move { HubClient::new(endpoint).rpc_session(&project, &member, None) }).await;
            let keep = this.update(cx, |panel, cx| {
                let Some(stream) = panel.agent_stream.as_mut() else { return false };
                if (&stream.project, &stream.member, stream.pane) != (&key.0, &key.1, pane) { return false; }
                if !stream.busy {
                    match outcome {
                        Ok(session) if session.pane.pane_id == pane
                            && stream.session.as_ref().is_none_or(|prior| prior.id == session.id) => {
                            stream.session = Some(session);
                            stream.error = None;
                        }
                        Ok(_) => { stream.error = Some(String::new()); }
                        Err(error) => { stream.error = Some(error.to_string()); }
                    }
                    cx.notify();
                }
                true
            }).unwrap_or(false);
            if !keep { break; }
            executor.timer(Duration::from_millis(450)).await;
        });
        self.agent_stream = Some(AgentStream { project, member, pane, input, session: None,
            error: None, busy: false, _poll: poll, write: None });
        cx.notify();
    }

    fn control_agent_stream(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let Some(endpoint) = self.endpoint.clone() else { return };
        let Some(stream) = self.agent_stream.as_mut() else { return };
        let Some(session) = &stream.session else { return };
        if stream.busy || stream.error.is_some() { return; }
        let text = stream.input.read(cx).value().trim().to_owned();
        if action == "inject" && text.is_empty() { return; }
        stream.busy = true;
        let (project, member, id) = (stream.project.clone(), stream.member.clone(), session.id.clone());
        let client = HubClient::new(endpoint);
        let body = serde_json::json!({ "action": action, "id": id, "text": text });
        let key = (project.clone(), member.clone(), id);
        let call = cx.background_executor().spawn(async move { client.rpc_session(&project, &member, Some(body)) });
        stream.write = Some(cx.spawn(async move |this, cx| {
            let outcome = call.await;
            let _ = this.update(cx, |panel, cx| {
                let Some(stream) = panel.agent_stream.as_mut() else { return };
                let Some(session) = &mut stream.session else { return };
                if (&stream.project, &stream.member, &session.id) != (&key.0, &key.1, &key.2) { return; }
                stream.busy = false;
                match outcome {
                    Ok(next) => { session.paused = next.paused; session.queued = next.queued; }
                    Err(error) => { stream.error = Some(error.to_string()); }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_agent_stream(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(view) = &self.agent_stream else { return div().into_any_element() };
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let session = view.session.as_ref();
        let paused = session.is_some_and(|session| session.paused);
        let enabled = !view.busy && view.error.is_none() && session.is_some_and(|session| session.pane.task_state != "exited");
        let pause_action = if paused { "resume" } else { "pause" };
        let pause_text = if paused { Message::WorkspaceTeamsAgentResume } else { Message::WorkspaceTeamsAgentPause };
        let mut transcript = String::new();
        if let Some(session) = session {
            for event in &session.events {
                if let Some(text) = &event.text { transcript.push_str(text); }
                if let ("tool_execution_start", Some(tool)) = (event.kind.as_str(), &event.tool_name) {
                    transcript.push_str(&format!("\n[{tool}]\n"));
                }
                if event.kind == "turn_end" {
                    if event.truncated == Some(true) { transcript.push_str(language.text(Message::WorkspaceTeamsAgentTruncated)); }
                    transcript.push_str("\n\n");
                }
            }
        }
        let status = session.map(|session| {
            if session.pane.task_state == "exited" {
                language.format(Message::WorkspaceTeamsAgentExited, &[("code", &session.pane.exit_code.map_or_else(|| "?".to_owned(), |code| code.to_string()))])
            } else if session.paused {
                language.format(Message::WorkspaceTeamsAgentPaused, &[("count", &session.queued.to_string())])
            } else if session.pane.task_state == "running" {
                language.text(Message::WorkspaceTeamsAgentRunning).to_owned()
            } else { language.text(Message::WorkspaceTeamsAgentReady).to_owned() }
        }).unwrap_or_else(|| language.text(Message::WorkspaceTeamsAgentConnecting).to_owned());
        v_flex().gap_2().px_2().flex_1().min_h_0()
            .child(h_flex().gap_2()
                .child(Button::new("teams-agent-back").small().label(language.text(Message::WorkspaceTeamsAgentBack))
                    .on_click(cx.listener(|panel, _, _, cx| { panel.agent_stream = None; cx.notify(); })))
                .child(div().text_sm().child(view.member.clone())))
            .child(div().text_xs().text_color(muted).child(status))
            .when_some(view.error.as_ref(), |column, error| {
                column.child(div().debug_selector(|| "teams-agent-error".to_owned()).text_xs().text_color(danger).child(if error.is_empty() {
                    language.text(Message::WorkspaceTeamsAgentReplaced).to_owned()
                } else { format!("{} {error}", language.text(Message::WorkspaceTeamsAgentDisconnected)) }))
            })
            .child(div().id("teams-agent-transcript")
                .when(session.is_some(), |body| body.debug_selector(|| "teams-agent-transcript".to_owned()))
                .flex_1().min_h_0().overflow_y_scroll().text_sm().child(transcript))
            .child(Button::new("teams-agent-pause").debug_selector(|| "teams-agent-pause".to_owned())
                .small().label(language.text(pause_text)).disabled(!enabled)
                .on_click(cx.listener(move |panel, _, _, cx| panel.control_agent_stream(pause_action, cx))))
            .when(paused, |column| column
                .child(div().debug_selector(|| "teams-agent-injection".to_owned()).child(
                    Input::new(&view.input).small().w_full().disabled(!enabled)
                        .accessibility_id("teams-agent-injection")))
                .child(Button::new("teams-agent-inject").debug_selector(|| "teams-agent-inject".to_owned())
                    .small().label(language.text(Message::WorkspaceTeamsAgentInject))
                    .disabled(!enabled).on_click(cx.listener(|panel, _, _, cx| panel.control_agent_stream("inject", cx)))))
            .into_any_element()
    }
}

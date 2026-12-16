//! Temporary teams borrow live panes. Only the Hub owns the temporary bus.
use super::*;
use crate::teams::EphemeralPaneInput;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(super) enum Request {
    Create(Vec<EphemeralPaneInput>),
    Add(String, EphemeralPaneInput),
    Disband(String),
}

pub(super) enum Response {
    Created(ProjectSummary),
    Added,
    Disbanded(String),
}

type SendRequest = Arc<dyn Fn(HubEndpoint, Request) -> Result<Response, String> + Send + Sync>;

fn send(endpoint: HubEndpoint, request: Request) -> Result<Response, String> {
    let client = HubClient::new(endpoint);
    match request {
        Request::Create(panes) => {
            client.create_ephemeral_team(None, &panes, None).map(Response::Created)
        },
        Request::Add(id, pane) => client.add_ephemeral_pane(&id, &pane).map(|()| Response::Added),
        Request::Disband(id) => {
            client.disband_ephemeral_team(&id).map(|()| Response::Disbanded(id))
        },
    }
    .map_err(|error| match error {
        crate::teams::HubError::Rejected { message, .. } if message == "invalid_agent_pane" => {
            "请选择当前窗口中已启动 Agent 的终端窗格".into()
        },
        crate::teams::HubError::Rejected { message, .. } if message == "pane_already_bound" => {
            "该窗格已加入临时团队".into()
        },
        other => other.to_string(),
    })
}

pub(super) struct Ephemeral {
    pub(super) bounds: Rc<Cell<Option<gpui::Bounds<Pixels>>>>,
    window_id: Option<i64>,
    pub(super) pending: Option<(Vec<i64>, Task<()>)>,
    task: Option<Task<()>>,
    pub(super) send: SendRequest,
}

impl Default for Ephemeral {
    fn default() -> Self {
        Self {
            bounds: Default::default(),
            window_id: None,
            pending: None,
            task: None,
            send: Arc::new(send),
        }
    }
}

impl TeamsPanel {
    pub(in crate::gpui_shell::workspace) fn set_ephemeral_window(&mut self, id: u64) {
        self.ephemeral.window_id = i64::try_from(id).ok();
    }

    pub(in crate::gpui_shell::workspace) fn ephemeral_hit(&self, position: Point<Pixels>) -> bool {
        self.active && self.ephemeral.bounds.get().is_some_and(|bounds| bounds.contains(&position))
    }

    fn ephemeral_busy(&self) -> bool {
        self.ephemeral.pending.is_some()
            || self.ephemeral.task.is_some()
            || self.disbanding.is_some()
            || self.controlling.is_some()
    }

    pub(super) fn temporary_project(&self) -> Option<&ProjectSummary> {
        self.data.project.as_ref().filter(|p| p.ephemeral && !self.project_picker_open)
    }

    pub(super) fn ephemeral_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let bounds = self.ephemeral.bounds.clone();
        let busy = self.ephemeral_busy();
        let current = self.temporary_project();
        let label = if self.ephemeral.pending.is_some() {
            "正在连接团队服务…"
        } else if self.ephemeral.task.is_some() {
            "处理中…"
        } else {
            "⚡ 临时组团"
        };
        h_flex()
            .relative()
            .flex_shrink_0()
            .w_full()
            .items_center()
            .gap_2()
            .px_2()
            .debug_selector(|| "teams-ephemeral-drop".into())
            .child(
                gpui::canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(
                Button::new("teams-ephemeral")
                    .small()
                    .outline()
                    .label(label)
                    .debug_selector(|| "teams-ephemeral".into())
                    .disabled(busy)
                    .on_click(cx.listener(|panel, _, window, cx| panel.pick_panes(window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if current.is_some() {
                        "拖入窗格加入本群"
                    } else {
                        "拖入终端标签或窗格"
                    }),
            )
            .when_some(current, |row, project| {
                let id = project.id.clone();
                row.child(
                    Button::new("teams-ephemeral-disband")
                        .small()
                        .danger()
                        .label("解散")
                        .tooltip("解散临时团队，保留所有终端窗格")
                        .debug_selector(|| "teams-ephemeral-disband".into())
                        .disabled(busy || !self.online)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            if panel.temporary_project().is_some_and(|p| p.id == id) {
                                panel.run_ephemeral(Request::Disband(id.clone()), cx);
                            }
                        })),
                )
            })
            .into_any_element()
    }

    fn available_panes(&self, cx: &App) -> Vec<(i64, String)> {
        self.pane_choices
            .as_ref()
            .map(|list| list(cx))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(id, title)| Some((parse_pane_id(&id)?, title)))
            .collect()
    }

    fn pick_panes(&self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let selected = Rc::new(RefCell::new(Vec::<i64>::new()));
        let scroll = gpui::ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let panes = owner
                .upgrade()
                .map(|entity| entity.read(cx).available_panes(cx))
                .unwrap_or_default();
            selected.borrow_mut().retain(|id| panes.iter().any(|(pane, _)| pane == id));
            let mut list = v_flex().gap_1().child(if panes.is_empty() {
                "请先在当前窗口打开终端窗格"
            } else {
                "选择已启动 Agent 的窗格。解散后保留原窗格。"
            });
            for (id, title) in panes {
                let checked = selected.borrow().contains(&id);
                let selected = selected.clone();
                let key = format!("teams-ephemeral-pane-{id}");
                list = list.child(
                    Button::new(SharedString::from(key.clone()))
                        .w_full()
                        .ghost()
                        .selected(checked)
                        .debug_selector(move || key)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} {title}", if checked { "☑" } else { "☐" })),
                        )
                        .on_click(move |_, window, _| {
                            let mut ids = selected.borrow_mut();
                            if let Some(index) = ids.iter().position(|pane| *pane == id) {
                                ids.remove(index);
                            } else {
                                ids.push(id);
                            }
                            window.refresh();
                        }),
                );
            }
            let owner = owner.clone();
            let selected = selected.clone();
            let empty = selected.borrow().is_empty();
            teams_dialog(dialog, window, 400., &scroll, list)
                .title("⚡ 临时组团")
                .footer(
                    DialogFooter::new().child(div().flex_1()).child(
                        Button::new("teams-ephemeral-start")
                            .label("开始临时讨论")
                            .primary()
                            .debug_selector(|| "teams-ephemeral-start".into())
                            .disabled(empty)
                            .on_click(move |_, window, cx| {
                                let ids = selected.borrow().clone();
                                let _ = owner
                                    .update(cx, |panel, cx| panel.start_ephemeral(ids, false, cx));
                                window.close_dialog(cx);
                            }),
                    ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    pub(in crate::gpui_shell::workspace) fn drop_ephemeral_pane(
        &mut self,
        id: i64,
        cx: &mut Context<Self>,
    ) {
        self.start_ephemeral(vec![id], true, cx);
    }

    fn start_ephemeral(&mut self, ids: Vec<i64>, dropped: bool, cx: &mut Context<Self>) {
        if ids.is_empty() || self.ephemeral_busy() {
            return;
        }
        let available = self.available_panes(cx);
        if ids.iter().any(|id| !available.iter().any(|(pane, _)| pane == id)) {
            self.feedback_warn("窗格已关闭或移出当前窗口，请重新选择".into(), cx);
            return;
        }
        if !self.online {
            self.start_hub(cx);
            let timeout = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(20)).await;
                let _ = this.update(cx, |panel, cx| {
                    panel.ephemeral.pending = None;
                    panel.feedback_warn("团队服务连接超时，请重试临时组团".into(), cx);
                });
            });
            self.ephemeral.pending = Some((ids, timeout));
            cx.notify();
            return;
        }
        let mut panes: Vec<_> = ids
            .into_iter()
            .map(|pane_id| EphemeralPaneInput {
                pane_id,
                window_id: self.ephemeral.window_id,
                ..Default::default()
            })
            .collect();
        let request = if dropped && let Some(project) = self.temporary_project() {
            Request::Add(project.id.clone(), panes.remove(0))
        } else {
            Request::Create(panes)
        };
        self.run_ephemeral(request, cx);
    }

    pub(super) fn resume_ephemeral(&mut self, cx: &mut Context<Self>) {
        if self.online
            && let Some((ids, _timeout)) = self.ephemeral.pending.take()
        {
            self.start_ephemeral(ids, false, cx);
        }
    }

    fn run_ephemeral(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.ephemeral_busy() {
            return;
        }
        let Some(endpoint) = self.endpoint.clone().filter(|_| self.online) else {
            self.feedback_warn("团队服务未连接，请刷新后重试".into(), cx);
            return;
        };
        let generation = self.generation;
        let selected = self.selected_project.clone();
        let picker_open = self.project_picker_open;
        let send = self.ephemeral.send.clone();
        self.feedback = None;
        let task = cx.background_executor().spawn(async move { send(endpoint, request) });
        self.ephemeral.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.ephemeral.task = None;
                cx.notify();
                if generation != panel.generation
                    || (panel.project_pinned && selected != panel.selected_project)
                    || picker_open != panel.project_picker_open
                    || panel.command_center.is_some()
                    || panel.create_team.is_some()
                {
                    return;
                }
                match result {
                    Ok(Response::Created(project)) => {
                        let id = project.id.clone();
                        panel.data.all_projects.retain(|p| p.id != id);
                        panel.data.all_projects.push(project);
                        panel.show_project(id, cx);
                        panel.enter_team_chat();
                    },
                    Ok(Response::Added) => {
                        panel.start_fetch(cx);
                        panel.feedback_success_detail("窗格已加入临时团队".into(), cx);
                    },
                    Ok(Response::Disbanded(id)) => {
                        if !panel.data.project.as_ref().is_some_and(|p| p.id == id) {
                            panel.start_fetch(cx);
                            return;
                        }
                        let mut projects = std::mem::take(&mut panel.data.all_projects);
                        projects.retain(|p| p.id != id);
                        panel.after_disband(&id);
                        panel.data.all_projects = projects;
                        panel.project_picker_open = true;
                        panel.in_conversation = false;
                        panel.chat_input = None;
                        panel.reply = None;
                        panel.chat_files.clear();
                        panel.selected_thread_id = "general".into();
                        panel.start_fetch(cx);
                        panel.feedback_success_detail("临时团队已解散，窗格已保留".into(), cx);
                    },
                    Err(error) => panel.feedback_warn(format!("临时团队操作失败 · {error}"), cx),
                }
            });
        }));
        cx.notify();
    }
}

//! Clear the human view of general through the tail captured for confirmation.
use super::*;
use crate::teams::ClearThread;
use fetch::spawn_polish_request;
use gpui_component::menu::PopupMenuItem;
use std::{cell::RefCell, rc::Rc};

const GENERAL: &str = "general";
const CLEAR_LABEL: &str = "清空聊天记录";

impl TeamsPanel {
    pub(super) fn general_title_button(
        &self,
        title: String,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let owner = cx.entity().downgrade();
        let enabled = self.can_clear_general();
        Button::new("teams-chat-channel-title")
            .debug_selector(|| "teams-chat-channel-title".into())
            .small()
            .ghost()
            .min_w_0()
            .max_w_full()
            .child({
                let (size, line, weight) = TeamsPanel::channel_title_style(cx.theme());
                div().min_w_0().truncate()
                    .text_size(size)
                    .line_height(line)
                    .font_weight(weight)
                    .child(format!("# {title}"))
            })
            .dropdown_menu(move |menu, _, _| {
                let owner = owner.clone();
                if !enabled {
                    return menu.item(PopupMenuItem::element(|_, _| {
                        div().child("清空聊天记录当前不可用")
                    }));
                }
                menu.item(
                    PopupMenuItem::element(|_, _| {
                        div().debug_selector(|| "teams-general-clear".into()).child(CLEAR_LABEL)
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| panel.open_general_clear(window, cx));
                        }
                    }),
                )
            })
            .into_any_element()
    }

    fn can_clear_general(&self) -> bool {
        self.online
            && !self.data.daemon_offline
            && self.clear_history_task.is_none()
            && self.data.project.as_ref().is_some_and(|project| !project.ephemeral)
    }

    pub(super) fn open_general_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_clear_general() {
            return;
        }
        let Some(project) = self.data.project.clone() else { return };
        let generation = self.generation;
        let channel = self.active_thread_id();
        let lookup = project.id.clone();
        let endpoint = self.endpoint.clone();
        let request = spawn_polish_request(cx, move || {
            let client = endpoint
                .map(crate::teams::HubClient::new)
                .unwrap_or_else(fetch::default_hub_client);
            client
                .list_thread_messages(&lookup, GENERAL)
                .map(|messages| messages.iter().map(|message| message.seq).max().unwrap_or(0))
        });
        self.clear_history_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.clear_history_task = None;
                if !panel.clear_project_is_current(&project.id, generation)
                    || panel.active_thread_id() != channel
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(tail) => panel.confirm_clear_general(project, generation, tail, window, cx),
                    Err(error) => panel.feedback_error(
                        FeedbackSource::Chat,
                        format!("读取全员群尾部失败。{error}"),
                    ),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn clear_project_is_current(&self, project: &str, generation: u64) -> bool {
        self.generation == generation
            && self.data.project.as_ref().is_some_and(|current| current.id == project)
    }

    fn confirm_clear_general(
        &mut self,
        project: ProjectSummary,
        generation: u64,
        tail: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let name = if project.name.is_empty() { project.id.clone() } else { project.name };
        let error = Rc::new(RefCell::new(None::<String>));
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let mut content = v_flex()
                .gap_2()
                .child(format!("清空「{name}」全员群中截至打开此确认框时的聊天记录？"))
                .child("待投递消息与任务会继续处理。确认期间到达的新消息会保留。");
            let Some(entity) = owner.upgrade() else {
                return center_modal_dialog(dialog, window, 260.).title(CLEAR_LABEL);
            };
            let panel = entity.read(cx);
            let busy = panel.clear_history_task.is_some();
            let current = panel.clear_project_is_current(&project.id, generation);
            if busy {
                content = content.child("正在清空…");
            } else if !current {
                content = content.child("当前团队已切换。");
            } else if let Some(detail) = error.borrow().as_ref() {
                content = content.child(div().text_color(cx.theme().danger).child(detail.clone()));
            }
            let owner = owner.clone();
            let id = project.id.clone();
            let error = error.clone();
            teams_dialog(dialog, window, cx, 260., &scroll, content)
                .title(CLEAR_LABEL)
                .overlay_closable(false)
                .keyboard(!busy)
                .on_ok(|_, _, _| false)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("teams-general-clear-cancel")
                                .label("取消")
                                .disabled(busy)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("teams-general-clear-confirm")
                                .danger()
                                .label("清空")
                                .debug_selector(|| "teams-general-clear-confirm".into())
                                .disabled(!current || !panel.can_clear_general())
                                .on_click(move |_, window, cx| {
                                    if let Some(panel) = owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.submit_general_clear(
                                                id.clone(),
                                                generation,
                                                tail,
                                                error.clone(),
                                                window,
                                                cx,
                                            )
                                        });
                                    }
                                }),
                        ),
                )
        });
    }

    fn submit_general_clear(
        &mut self,
        project: String,
        generation: u64,
        tail: u64,
        error: Rc<RefCell<Option<String>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.clear_project_is_current(&project, generation) || !self.can_clear_general() {
            return;
        }
        error.borrow_mut().take();
        let lookup = project.clone();
        let endpoint = self.endpoint.clone();
        let request = spawn_polish_request(cx, move || {
            let client = endpoint
                .map(crate::teams::HubClient::new)
                .unwrap_or_else(fetch::default_hub_client);
            client.clear_thread(&lookup, GENERAL, tail)
        });
        self.clear_history_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.clear_history_task = None;
                if panel.clear_project_is_current(&project, generation) {
                    match result {
                        Ok(watermark) if watermark.thread_id == GENERAL => {
                            panel.apply_general_clear(&project, watermark, cx);
                            window.close_dialog(cx);
                            panel.feedback_success_detail("已清空全员群聊天记录".into(), cx);
                        },
                        Ok(_) => {
                            *error.borrow_mut() = Some("清空响应中的频道与全员群不一致".into())
                        },
                        Err(detail) => *error.borrow_mut() = Some(format!("清空失败。{detail}")),
                    }
                }
                window.refresh();
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_general_clear(
        &mut self,
        project: &str,
        watermark: ClearThread,
        cx: &mut Context<Self>,
    ) {
        let cleared = watermark.cleared_rowid;
        self.channel_views.remove(&(project.to_owned(), GENERAL.into()));
        let is_visible = |message: &TeamMessage| {
            (message.thread_id != GENERAL && !message.thread_id.is_empty()) || message.seq > cleared
        };
        self.data.recent_messages.retain(is_visible);
        self.data.thread_messages.retain(is_visible);
        let preview = self
            .messages(GENERAL)
            .next_back()
            .map(|message| message.body.chars().take(80).collect());
        if let Some(thread) = self.data.threads.iter_mut().find(|thread| thread.id == GENERAL) {
            thread.cleared_rowid = thread.cleared_rowid.max(cleared);
            thread.unread_count = watermark.unread_count;
            thread.last_message_preview = preview;
            if thread.first_unread_rowid.is_some_and(|id| id <= watermark.read_cursor_rowid) {
                thread.first_unread_rowid = None;
                thread.first_unread_id = None;
            }
        }
        if self.active_thread_id() == GENERAL {
            self.chat_anchor_rowid = None;
            self.data.thread_anchor_rowid = None;
            self.data.thread_live_messages = None;
            self.chat_anchor_scroll_pending = false;
            self.chat_anchor_live = None;
            self.pending_chat_bottom = true;
            self.chat_read_tail = None;
            self.chat_read_inflight = None;
        }
        self.sync_chat_feed(cx);
        self.start_fetch(cx);
    }
}

#[cfg(all(test, feature = "gpui-test-support"))]
mod tests {
    use super::*;

    #[gpui::test]
    fn clear_watermark_discards_the_old_page_and_preserves_newer_messages(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let panel = cx.new(TeamsPanel::new);
            panel.update(cx, |panel, cx| {
                panel.fetch = Arc::new(|_| TeamsFetchResult::default());
                panel.data.project = Some(ProjectSummary { id: "p".into(), ..Default::default() });
                panel.wide_chat = true;
                panel.data.active_thread_id = Some(GENERAL.into());
                panel.data.threads = vec![crate::teams::ThreadInfo {
                    id: GENERAL.into(), unread_count: 4, first_unread_rowid: Some(40),
                    ..Default::default()
                }];
                let message = |seq: u64, thread: &str| TeamMessage {
                    id: seq.to_string(), seq, thread_id: thread.into(), body: format!("消息 {seq}"),
                    ..Default::default()
                };
                panel.data.thread_messages = vec![message(41, GENERAL), message(42, GENERAL)];
                panel.data.recent_messages = vec![message(39, "other"), message(41, GENERAL), message(42, GENERAL)];
                panel.chat_anchor_rowid = Some(40);
                panel.stash_channel_view(cx);
                panel.chat_anchor_rowid = Some(40);
                panel.apply_general_clear("p", ClearThread {
                    thread_id: GENERAL.into(), cleared_rowid: 41, read_cursor_rowid: 41, unread_count: 1,
                }, cx);
                assert_eq!(panel.data.recent_messages.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![39, 42]);
                assert_eq!(panel.data.thread_messages.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![42]);
                assert!(panel.chat_anchor_rowid.is_none());
                assert!(panel.channel_views.is_empty());
                let thread = &panel.data.threads[0];
                assert_eq!(thread.unread_count, 1);
                assert_eq!(thread.last_message_preview.as_deref(), Some("消息 42"));
            });
        });
    }
}

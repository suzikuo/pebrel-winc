//! Group cards and the shared roster/configuration and archive dialog.
use super::*;
use crate::teams::{ThreadPreset, ThreadProtocol, build_protocol_participants};
use std::cell::{Cell, RefCell};

impl TeamsPanel {
    pub(super) fn open_group_menu(
        &mut self,
        id: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let owner = cx.entity().downgrade();
        let language = crate::gpui_shell::config::ui_language(cx);
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            for (action, label) in [
                ("manage", Message::WorkspaceTeamsChatManage),
                ("config", Message::WorkspaceTeamsChatConfig),
                ("open", Message::WorkspaceTeamsChatOpenTab),
                ("dissolve", Message::WorkspaceTeamsChatDissolve),
            ] {
                if action == "dissolve" && id == "general" {
                    continue;
                }
                let owner = owner.clone();
                let id = id.clone();
                let label = language.text(label);
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        div()
                            .debug_selector(move || format!("teams-group-menu-{action}"))
                            .child(label)
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                panel.member_menu = None;
                                if action == "open" {
                                    panel.select_thread(id.clone(), cx);
                                    cx.emit(OpenChatTabRequested);
                                } else {
                                    panel.open_group_dialog(
                                        id.clone(),
                                        action == "dissolve",
                                        window,
                                        cx,
                                    );
                                }
                                cx.notify();
                            });
                        }
                    }),
                );
            }
            menu
        });
        self.show_context_menu(menu, position, window, cx);
    }

    pub(super) fn open_group_dialog(
        &mut self,
        id: String,
        dissolve: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let general = id == "general";
        if self.overriding_thread || (general && dissolve) {
            return;
        }
        let Some(thread) = self.data.threads.iter().find(|t| t.id == id) else { return };
        let language = crate::gpui_shell::config::ui_language(cx);
        let proto = self.protocol_for_thread(&id);
        let name = chat::thread_display_title(language, thread, proto);
        let status = format::protocol_progress_line(language, proto, &self.data.members);
        let protocol = proto.cloned().unwrap_or_else(|| ThreadProtocol {
            thread_id: id.clone(),
            protocol: "chat".into(),
            ..Default::default()
        });
        let preset = match protocol.protocol.as_str() {
            "pair-chat" => Some(ThreadPreset::PairChat),
            "review-pair" => Some(ThreadPreset::ReviewPair),
            "brainstorm" => Some(ThreadPreset::Brainstorm),
            _ => None,
        };
        let roster: Vec<_> = self
            .data
            .members
            .iter()
            .filter(|m| !m.is_approver && m.id != "approver" && !m.id.is_empty())
            .cloned()
            .collect();
        let mut initial: Vec<_> = protocol.participants.keys().cloned().collect();
        initial.sort_by_key(|id| protocol.participants[id] != "first");
        let selected = Rc::new(RefCell::new(initial));
        let stop_removed = Rc::new(Cell::new(false));
        let confirming = Rc::new(Cell::new(dissolve));
        let owner = cx.entity().downgrade();
        let project = self.data.project.as_ref().map(|p| p.id.clone());
        self.decide_dialog_error = None;
        let scroll = gpui::ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let confirm = confirming.get();
            let mut body = v_flex().gap_2().debug_selector(|| "teams-group-dialog".into());
            let mut footer = DialogFooter::new();
            let panel = owner.upgrade();
            let panel = panel.as_ref().map(|p| p.read(cx));
            let busy = panel.is_some_and(|p| p.overriding_thread);
            let disabled = busy
                || panel.is_none_or(|p| {
                    !p.online
                        || p.data.daemon_offline
                        || p.data.project.as_ref().map(|p| &p.id) != project.as_ref()
                });
            let editable = !general && (preset.is_some() || protocol.protocol == "chat");
            let ids = selected.borrow().clone();
            let min = preset.map_or(1, ThreadPreset::min_participants);
            if confirm {
                body = body.child(
                    language.format(Message::WorkspaceTeamsChatDissolveConfirm, &[("name", &name)]),
                );
            } else {
                body = body
                    .child(name.clone())
                    .child(status.clone());
                for member in &roster {
                    let mid = member.id.clone();
                    let checked = general || ids.contains(&mid);
                    let label = if checked && protocol.participants.contains_key(&mid) { format::member_name(member) } else { format::invite_label(member) };
                    let selector = format!("teams-group-member-{mid}");
                    let selection = selected.clone();
                    body = body.child(
                        selectors::selectable_row(label, checked, cx)
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .when(editable && !disabled, |row| {
                                let stop = stop_removed.clone();
                                row.cursor_pointer().on_click(move |_, window, _| {
                                    stop.set(false);
                                    let mut ids = selection.borrow_mut();
                                    if ids.contains(&mid) {
                                        ids.retain(|id| id != &mid);
                                    } else {
                                        ids.push(mid.clone());
                                    }
                                    window.refresh();
                                })
                            }),
                    );
                }
                if editable && ids.len() < min {
                    body = body.child(language.text(if min > 1 {
                        Message::WorkspaceTeamsChatThreadNeedTwo
                    } else {
                        Message::WorkspaceTeamsChatThreadNeedOne
                    }));
                }
                if !general {
                    let reset = stop_removed.clone();
                    let confirming = confirming.clone();
                    footer = footer.child(
                        Button::new("group-dissolve")
                            .ghost()
                            .disabled(disabled)
                            .debug_selector(|| "teams-group-dissolve".into())
                            .label(language.text(Message::WorkspaceTeamsChatDissolve))
                            .on_click(move |_, window, _| {
                                reset.set(false);
                                confirming.set(true);
                                window.refresh();
                            }),
                    );
                }
            }
            let removed: Vec<_> = protocol.participants.keys().filter(|mid| confirm || !ids.contains(mid)).cloned().collect();
            if !removed.is_empty() {
                let stop = stop_removed.clone();
                body = body.child(selectors::selectable_chip("teams-group-stop-removed", stop.get())
                    .label(format!("同时下线 {}", removed.join("、"))).disabled(disabled)
                    .on_click(move |_, window, _| { stop.set(!stop.get()); window.refresh(); }));
            }
            if let Some(error) = panel.and_then(|p| p.decide_dialog_error.clone()) {
                body = body.child(div().text_color(cx.theme().danger).child(error));
            }
            footer = footer.child(div().flex_1()).child(
                Button::new("group-cancel")
                    .disabled(busy)
                    .debug_selector(|| "teams-group-cancel".into())
                    .label(language.text(Message::CommonCancel))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(CancelDialog), cx)),
            );
            if confirm || editable {
                let owner = owner.clone();
                let id = id.clone();
                let revision = protocol.revision;
                let unchanged = ids.len() == protocol.participants.len()
                    && ids.iter().all(|mid| protocol.participants.contains_key(mid));
                let button = Button::new("group-confirm")
                    .disabled(disabled || (!confirm && (unchanged || ids.len() < min)));
                let button = if confirm {
                    button
                        .danger()
                        .debug_selector(|| "teams-group-confirm-dissolve".into())
                        .label(language.text(Message::WorkspaceTeamsChatDissolve))
                } else {
                    button
                        .primary()
                        .debug_selector(|| "teams-group-save".into())
                        .label(language.text(Message::CommonSave))
                };
                let roster = roster.clone();
                let added: Vec<_> = ids.iter().filter(|id| !protocol.participants.contains_key(*id)).cloned().collect();
                let moderator = protocol.moderator.clone();
                let stop = stop_removed.clone();
                footer = footer.child(button.on_click(move |_, window, cx| {
                    let change = if confirm {
                        ThreadChange::Decision { state: "aborted".into(), note: None }
                    } else if let Some(preset) = preset {
                        let Ok((participants, fallback)) =
                            build_protocol_participants(preset, &ids, &roster)
                        else {
                            return;
                        };
                        let moderator = moderator.clone().filter(|m| ids.contains(m)).or(fallback);
                        ThreadChange::Members { participants, moderator }
                    } else if !added.is_empty() {
                        ThreadChange::Invite { members: added.clone(), remove: removed.clone() }
                    } else {
                        ThreadChange::Members {
                            participants: ids.iter().map(|id| (id.clone(), "member".into())).collect(),
                            moderator: moderator.clone().filter(|id| ids.contains(id)),
                        }
                    };
                    if let Some(panel) = owner.upgrade() {
                        panel.update(cx, |panel, cx| {
                            panel.submit_thread_change(id.clone(), revision, change, if stop.get() { removed.clone() } else { vec![] }, window, cx)
                        });
                    }
                }));
            }
            teams_dialog(dialog, window, if confirm { 220. } else { 420. }, &scroll, body)
                .overlay_closable(!busy)
                .title(language.text(if confirm {
                    Message::WorkspaceTeamsChatDissolve
                } else {
                    Message::WorkspaceTeamsChatManage
                }))
                .footer(footer)
                .on_ok(|_, _, _| false)
        });
    }
}

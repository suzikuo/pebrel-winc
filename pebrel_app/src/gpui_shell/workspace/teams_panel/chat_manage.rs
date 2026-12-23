//! Group cards and the shared roster/configuration and archive dialog.
use super::*;
use crate::teams::{ThreadPreset, ThreadProtocol, build_protocol_participants};
use std::cell::{Cell, RefCell};

fn roster_button(id: &str, label: impl Into<SharedString>, disabled: bool) -> Button {
    let key = format!("teams-group-member-{id}");
    Button::new(SharedString::from(key.clone()))
        .xsmall()
        .disabled(disabled)
        .debug_selector(move || key.clone())
        .label(label)
}

fn member_row(
    member: &Member,
    panel: &TeamsPanel,
    owner: gpui::WeakEntity<TeamsPanel>,
    disabled: bool,
    extra_action: Option<gpui::AnyElement>,
    cx: &App,
) -> gpui::Div {
    let language = crate::gpui_shell::config::ui_language(cx);
    let theme = cx.theme();
    let state = station_state(member, &panel.data.approval_config);
    let offline = matches!(state, StationState::OfflineOrLeave);
    let status = format::member_status_label(language, member, &panel.data.approval_config);
    let (usage, color) = member
        .last_input_tokens
        .map(|n| agent_stream::context_badge(n, member.context_limit_tokens, theme))
        .unwrap_or_else(|| ("CTX —".into(), theme.muted_foreground));
    let name = format::member_name(member);
    let avatar = member_identity::avatar(&member.id, 28.0).debug_selector({
        let id = member.id.clone();
        move || format!("teams-group-avatar-{id}")
    });
    let stream_id = member.id.clone();
    let stream_member = member.clone();
    let stream_owner = owner.clone();
    let stream_key = format!("teams-group-stream-{stream_id}");
    let id = member.id.clone();
    let busy = panel.restarting.contains(&id) || panel.stopping.contains(&id);
    let key = format!("teams-group-toggle-{id}");
    let hover_bg = theme.secondary;
    let ring = theme.ring;
    let actions = h_flex()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(TeamsPanel::member_agent_button(
            member,
            panel.data.approval_config.approver_model.as_ref(),
            owner.clone(),
            cx,
        ))
        .child(
            Button::new(SharedString::from(key.clone()))
                .small()
                .ghost()
                .debug_selector(move || key.clone())
                .label(if busy {
                    "处理中"
                } else if offline {
                    "上线"
                } else {
                    "下线"
                })
                .disabled(disabled || busy)
                .on_click(move |_, _, cx| {
                    if let Some(panel) = owner.upgrade() {
                        panel.update(cx, |panel, cx| {
                            let Some(project) = panel.data.project.as_ref().map(|p| p.id.clone())
                            else {
                                return;
                            };
                            if offline {
                                panel.restart_member(project, id.clone(), cx);
                            } else {
                                panel.stop_member(project, id.clone(), cx);
                            }
                        });
                    }
                }),
        )
        .children(extra_action);
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded_md()
        .hover(move |style| style.bg(hover_bg))
        .child(
            h_flex()
                .id(SharedString::from(stream_key.clone()))
                .gap_2()
                .flex_1()
                .min_w(px(160.0))
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(gpui::transparent_black())
                .focus(move |style| style.border_color(ring))
                .debug_selector(move || stream_key.clone())
                .child(avatar)
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .min_w_0()
                                .child(div().min_w_0().truncate().child(name))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(status),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(color)
                                .child(usage),
                        ),
                )
                .child(div().flex_shrink_0().text_color(theme.muted_foreground).child("›"))
                .when(!disabled, |card| {
                    let key_owner = stream_owner.clone();
                    let key_member = stream_member.clone();
                    card.role(gpui::Role::Button)
                        .tab_index(0)
                        .cursor_pointer()
                        .active(|s| s.bg(theme.border))
                        .on_key_down(move |event, window, cx| {
                            if selectors::is_activate_key(event, false) {
                                cx.stop_propagation();
                                if let Some(panel) = key_owner.upgrade() {
                                    window.close_dialog(cx);
                                    panel.update(cx, |p, cx| {
                                        p.open_member_output(&key_member, window, cx)
                                    });
                                }
                            }
                        })
                        .on_click(move |_, window, cx| {
                            if let Some(panel) = stream_owner.upgrade() {
                                window.close_dialog(cx);
                                panel.update(cx, |p, cx| {
                                    p.open_member_output(&stream_member, window, cx)
                                });
                            }
                        })
                }),
        )
        .child(actions)
}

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
                ("config", language.text(Message::WorkspaceTeamsChatConfig)),
                if id == "general" {
                    ("clear", "清空聊天记录")
                } else {
                    ("dissolve", language.text(Message::WorkspaceTeamsChatDissolve))
                },
            ] {
                let owner = owner.clone();
                let id = id.clone();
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
                                if action == "clear" {
                                    panel.open_general_clear(window, cx);
                                } else {
                                    panel.open_group_dialog(
                                        id.clone(), action == "dissolve", window, cx,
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
        let original_pin = thread.pinned_target_id.clone();
        let pin = Rc::new(RefCell::new(original_pin.clone()));
        let title = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
        cx.observe(&title, |_, _, cx| cx.notify()).detach();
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
        let mut initial: Vec<_> = protocol.participants.keys().cloned().collect();
        if proto.is_none() {
            initial.clone_from(&thread.members);
        }
        initial.sort_by_key(|id| protocol.participants.get(id).is_none_or(|role| role != "first"));
        let original_ids = initial.clone();
        let selected = Rc::new(RefCell::new(initial));
        let stop_removed = Rc::new(Cell::new(false));
        let confirming = Rc::new(Cell::new(dissolve));
        let owner = cx.entity().downgrade();
        let project = self.data.project.as_ref().map(|p| p.id.clone());
        self.decide_dialog_error = None;
        let scroll = gpui::ScrollHandle::new();
        let picker = selectors::DialogPickerState::with_ime_inputs(cx, &[&title]);
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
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
            let roster: Vec<_> = panel
                .into_iter()
                .flat_map(|p| &p.data.members)
                .filter(|m| !format::is_approver(m) && !m.id.is_empty())
                .cloned()
                .collect();
            let draft = title.read(cx).value().trim().to_owned();
            let new_title = (!general && draft != name).then_some(draft);
            let new_pin = (*pin.borrow() != original_pin).then(|| pin.borrow().clone());
            let invalid = new_title.as_ref().is_some_and(String::is_empty);
            let settings_changed = new_title.is_some() || new_pin.is_some();
            let min = preset.map_or(1, ThreadPreset::min_participants);
            if confirm {
                body = body.child(
                    language.format(Message::WorkspaceTeamsChatDissolveConfirm, &[("name", &name)]),
                );
            } else {
                if general {
                    body = body.child(format!("{name} · 群名只读"));
                } else {
                    body = body.child(
                        h_flex().gap_2().child("群名称").child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "teams-group-title".into())
                                .child(Input::new(&title).disabled(disabled)),
                        ),
                    );
                }
                let members = || roster.iter().filter(|m| general || ids.contains(&m.id));
                let auto_label = "自动（跟随最近发言）".to_owned();
                let mut pin_choices = vec![(String::new(), auto_label.clone())];
                for member in members() {
                    pin_choices.push((member.id.clone(), format::member_name(member)));
                }
                let current_pin = pin.borrow().clone().unwrap_or_default();
                let pin_label = pin_choices
                    .iter()
                    .find(|(value, _)| value == &current_pin)
                    .map(|(_, label)| label.clone())
                    .unwrap_or(auto_label);
                let pin_for_select = pin.clone();
                let on_pin_select: selectors::SelectFn = Rc::new(move |value, window, _| {
                    *pin_for_select.borrow_mut() = (!value.is_empty()).then_some(value);
                    window.refresh();
                });
                let pin_option_sel: selectors::OptionSelectorFn = Rc::new(|value| {
                    if value.is_empty() {
                        "teams-group-pin-auto".to_owned()
                    } else {
                        format!("teams-group-pin-member-{value}")
                    }
                });
                body = body
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(div().text_xs().text_color(cx.theme().muted_foreground).child("默认对接人"))
                            .child(selectors::field_picker(
                                "teams-group-pin-select".into(),
                                &picker,
                                current_pin,
                                pin_label,
                                pin_choices,
                                disabled,
                                on_pin_select,
                                pin_option_sel,
                                None,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("群成员（{}）  {status}", members().count())),
                    );
                for member in members() {
                    let remove_btn = editable.then(|| {
                        let mid = member.id.clone();
                        let selection = selected.clone();
                        let stop = stop_removed.clone();
                        let pin = pin.clone();
                        roster_button(&mid, "移出", disabled)
                            .on_click(move |_, window, _| {
                                stop.set(false);
                                selection.borrow_mut().retain(|id| id != &mid);
                                if pin.borrow().as_ref() == Some(&mid) {
                                    *pin.borrow_mut() = None;
                                }
                                window.refresh();
                            })
                            .into_any_element()
                    });
                    let row = member_row(member, panel.unwrap(), owner.clone(), disabled, remove_btn, cx);
                    body = body.child(row);
                }
                if editable && roster.iter().any(|m| !ids.contains(&m.id)) {
                    let mut invites = h_flex().gap_1().flex_wrap().child("＋ 拉入成员");
                    for member in roster.iter().filter(|m| !ids.contains(&m.id)) {
                        let mid = member.id.clone();
                        let selection = selected.clone();
                        let stop = stop_removed.clone();
                        invites = invites.child(
                            roster_button(&mid, format::invite_label(member), disabled).on_click(
                                move |_, window, _| {
                                    stop.set(false);
                                    selection.borrow_mut().push(mid.clone());
                                    window.refresh();
                                },
                            ),
                        );
                    }
                    body = body.child(invites);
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
            let removed: Vec<_> =
                original_ids.iter().filter(|mid| confirm || !ids.contains(mid)).cloned().collect();
            if !removed.is_empty() {
                let stop = stop_removed.clone();
                body = body.child(
                    selectors::selectable_chip("teams-group-stop-removed", stop.get())
                        .label(format!("同时下线 {}", removed.join("、")))
                        .disabled(disabled)
                        .on_click(move |_, window, _| {
                            stop.set(!stop.get());
                            window.refresh();
                        }),
                );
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
            {
                let owner = owner.clone();
                let id = id.clone();
                let revision = protocol.revision;
                let unchanged = ids.len() == original_ids.len() && removed.is_empty();
                let button = Button::new("group-confirm").disabled(
                    disabled
                        || (!confirm
                            && (invalid
                                || (unchanged && !settings_changed)
                                || (editable && ids.len() < min))),
                );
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
                let added: Vec<_> =
                    ids.iter().filter(|id| !original_ids.contains(id)).cloned().collect();
                let moderator = protocol.moderator.clone();
                let stop = stop_removed.clone();
                footer = footer.child(button.on_click(move |_, window, cx| {
                    let patch = (!confirm && settings_changed).then(|| crate::teams::ThreadPatch {
                        title: new_title.clone(),
                        pinned_target_id: new_pin.clone(),
                    });
                    let change = if !confirm && unchanged {
                        None
                    } else {
                        Some(if confirm {
                            ThreadChange::Decision { state: "aborted".into(), note: None }
                        } else if let Some(preset) = preset {
                            let Ok((participants, fallback)) =
                                build_protocol_participants(preset, &ids, &roster)
                            else {
                                return;
                            };
                            let moderator =
                                moderator.clone().filter(|m| ids.contains(m)).or(fallback);
                            ThreadChange::Members { participants, moderator }
                        } else if !added.is_empty() {
                            ThreadChange::Invite { members: added.clone(), remove: removed.clone() }
                        } else {
                            ThreadChange::Members {
                                participants: ids
                                    .iter()
                                    .map(|id| (id.clone(), "member".into()))
                                    .collect(),
                                moderator: moderator.clone().filter(|id| ids.contains(id)),
                            }
                        })
                    };
                    if let Some(panel) = owner.upgrade() {
                        panel.update(cx, |panel, cx| {
                            panel.submit_thread_change(
                                id.clone(),
                                revision,
                                change,
                                patch,
                                if stop.get() { removed.clone() } else { vec![] },
                                window,
                                cx,
                            )
                        });
                    }
                }));
            }
            dialog::teams_dialog_with_picker(
                dialog,
                window,
                cx,
                if confirm { 220. } else { 580. },
                &scroll,
                (!confirm).then_some(&picker),
                body,
            )
                .overlay_closable(!busy)
                .title(language.text(if confirm {
                    Message::WorkspaceTeamsChatDissolve
                } else {
                    Message::WorkspaceTeamsChatManage
                }))
                .footer(footer)
                .when(confirm, |dialog| dialog.on_ok(|_, _, _| false))
        });
    }
}

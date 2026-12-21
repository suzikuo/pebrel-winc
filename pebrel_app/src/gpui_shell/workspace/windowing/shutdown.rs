//! Application shutdown: capture durable state, then stop PTYs.
use super::*;
use crate::i18n::Message;

pub(crate) fn quit_all(cx: &mut App) {
    request_quit(None, cx);
}

pub(crate) fn quit_for_update(asset: crate::update_check::UpdateAsset, cx: &mut App) {
    request_quit(Some(asset), cx);
}

pub(crate) fn schedule_update(
    asset: &crate::update_check::UpdateAsset,
    cx: &mut App,
) -> Result<(), String> {
    save_combined_session(cx, false).map_err(|error| error.to_string())?;
    let windows = cx
        .global::<WindowRegistry>()
        .session_persistence
        .update_windows()
        .map_err(|error| error.to_string())?;
    crate::update_download::handoff::schedule(asset, &windows)
}

fn request_quit(update: Option<crate::update_check::UpdateAsset>, cx: &mut App) {
    if cx.global::<WindowRegistry>().quit_pending {
        return;
    }
    cx.global_mut::<WindowRegistry>().quit_pending = true;
    cx.spawn(async move |cx| {
        let panes = cx.update(|cx| {
            cx.global::<WindowRegistry>()
                .entries
                .clone()
                .iter()
                .filter(|entry| entry.role == WindowRole::Regular)
                .filter_map(|entry| {
                    entry
                        .workspace
                        .update(cx, |workspace, cx| workspace.prepare_session_save(cx))
                        .ok()
                })
                .flatten()
                .collect::<Vec<_>>()
        });
        let ready = super::super::closing::wait_for_session_ids(&panes, cx).await;
        let incomplete_approved = if ready {
            false
        } else {
            let handle = cx.update(|cx| {
                cx.global::<WindowRegistry>().entries.first().map(|entry| entry.handle)
            });
            let approved = if let Some(handle) = handle {
                super::super::closing::confirm_incomplete_session(handle, cx).await
            } else {
                false
            };
            if !approved {
                cx.update(|cx| cx.global_mut::<WindowRegistry>().quit_pending = false);
                return;
            }
            true
        };
        let mut prepared = if let Some(asset) = update {
            let result = cx
                .background_executor()
                .spawn(async move { crate::update_download::handoff::prepare(&asset) })
                .await;
            match result {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    log::warn!("Could not prepare update: {error}");
                    cx.update(|cx| abort_update(&error, cx));
                    return;
                },
            }
        } else {
            None
        };
        cx.update(|cx| {
            // Recheck the current pane set after asynchronous preparation. A
            // window/pane opened during the handshake also needs a native target.
            let identities_ready = cx
                .global::<WindowRegistry>()
                .entries
                .iter()
                .filter_map(|entry| entry.workspace.upgrade())
                .all(|workspace| {
                    workspace.read(cx).tabs.iter().all(|tab| match tab {
                        WorkspaceTab::Terminal { panes, .. } => {
                            panes.iter().all(|pane| !pane.view.read(cx).ai_session_save_pending())
                        },
                        _ => true,
                    })
                });
            if !identities_ready && !incomplete_approved {
                abort_quit(Message::SessionIdentityPending, cx);
                return;
            }
            if let Err(error) = save_combined_session(cx, true) {
                log::warn!("Shutdown cancelled because session save failed: {error}");
                abort_quit(Message::SessionSaveFailed, cx);
                return;
            }
            if let Some(prepared) = prepared.as_mut() {
                // 提交持久保存包括活跃窗口顺序的快照；管理员不经过普通共享会话文件。
                let result = cx
                    .global::<WindowRegistry>()
                    .session_persistence
                    .update_windows()
                    .map_err(|error| error.to_string())
                    .and_then(|snapshots| prepared.commit(&snapshots));
                if let Err(error) = result {
                    log::warn!("Update commit failed: {error}");
                    cx.global_mut::<WindowRegistry>().session_persistence.cancel_quit();
                    abort_update(&error, cx);
                    return;
                }
            }
            finish_quit_all(cx);
        });
    })
    .detach();
}

fn abort_update(error: &str, cx: &mut App) {
    cx.global_mut::<WindowRegistry>().quit_pending = false;
    for entry in cx.global::<WindowRegistry>().entries.clone() {
        let _ = entry.handle.update(cx, |_, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let text = language.format(Message::UpdatePrepareFailed, &[("error", error)]);
            crate::gpui_shell::toast::banner(window, cx, crate::display::ToastKind::Warning, text);
        });
    }
}

fn abort_quit(message: Message, cx: &mut App) {
    cx.global_mut::<WindowRegistry>().quit_pending = false;
    for entry in cx.global::<WindowRegistry>().entries.clone() {
        let _ = entry.handle.update(cx, |_, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            crate::gpui_shell::toast::banner(
                window,
                cx,
                crate::display::ToastKind::Warning,
                language.text(message),
            );
        });
    }
}

fn finish_quit_all(cx: &mut App) {
    prune_entries(cx);
    for entry in cx.global::<WindowRegistry>().entries.clone() {
        let workspace = entry.workspace.clone();
        let _ = entry.handle.update(cx, move |_, _, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.shutdown_terminal_panes(cx));
        });
    }
    crate::tray::shutdown();
    cx.quit();
}

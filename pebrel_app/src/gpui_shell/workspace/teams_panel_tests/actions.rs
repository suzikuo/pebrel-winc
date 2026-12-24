//! Direct chat, common approval settings, roster additions/adoptions and the
//! one-click approval decision guard.

use super::*;
use crate::teams::{
    ApprovalConfig, ApprovalConfigUpdate, ApprovalDecisionOutcome, ApprovalDelivery,
    ApprovalEscalation, ApprovalRecoveryAction, ApprovalRecoveryOutcome, NewTeamMember,
    PermissionIssue,
};
use super::super::actions::{parse_member_pane, parse_timeout_sec, suggest_member_id};

type UpdateCall = (String, ApprovalConfigUpdate);
type MemberCall = (String, NewTeamMember);

fn config_snapshot(mode: &str, timeout_sec: u64, unattended: bool) -> TeamsSnapshot {
    let mut data = snapshot();
    data.approval_config = ApprovalConfig {
        mode: mode.to_owned(),
        approval_mode: mode.to_owned(),
        escalation: ApprovalEscalation {
            timeout_sec,
            unattended_mode: unattended,
            effective_sec: timeout_sec,
            timeout_action: "deny".to_owned(),
        },
        ..ApprovalConfig::default()
    };
    data
}

fn approval_seam(
    base: ApprovalConfig,
    calls: Arc<std::sync::Mutex<Vec<UpdateCall>>>,
) -> crate::gpui_shell::workspace::teams_panel::TeamsUpdateApproval {
    Arc::new(move |project_id, update| {
        calls.lock().unwrap().push((project_id.to_owned(), update.clone()));
        let mut config = base.clone();
        if let Some(mode) = &update.mode {
            config.mode = mode.clone();
            config.approval_mode = mode.clone();
        }
        if let Some(seconds) = update.timeout_sec {
            config.escalation.timeout_sec = seconds;
            config.escalation.effective_sec = seconds;
        }
        if let Some(unattended) = update.unattended_mode {
            config.escalation.unattended_mode = unattended;
        }
        Ok(config)
    })
}

fn member_seam(
    calls: Arc<std::sync::Mutex<Vec<MemberCall>>>,
) -> crate::gpui_shell::workspace::teams_panel::TeamsAddMember {
    Arc::new(move |project_id, member| {
        calls.lock().unwrap().push((project_id.to_owned(), member));
        Ok(())
    })
}

#[test]
fn member_choices_scope_models_to_the_selected_cli_and_keep_offline_defaults() {
    use crate::i18n::UiLanguage;
    use crate::teams::TeamCli;
    let zh = UiLanguage::ZhCn;
    let roles = selectors::roles(zh);
    assert_eq!(roles.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>(),
        ["研发", "测试", "产研主管", "UI设计师", "架构专家"]);
    let fallback = selectors::clis(&[]);
    for id in ["agy", "pi", "codex", "claude", "qodercli"] {
        assert!(fallback.iter().any(|(key, _)| key == id));
    }
    let catalog = [
        TeamCli { id: "pi".into(), supported_channels: vec![], models: vec!["one".into(), "default".into()] },
        TeamCli { id: "custom".into(), supported_channels: vec![], models: (1..=6).map(|i| format!("model-{i}")).collect() },
    ];
    assert_eq!(selectors::clis(&catalog).len(), 2);
    let pi = selectors::models(&catalog, "PI", zh);
    assert_eq!(pi.len(), 2);
    assert_eq!(pi[1].0, "one");
    let custom = selectors::models(&catalog, "custom", zh);
    assert_eq!(custom.len(), 7);
    assert_eq!(custom[6].0, "model-6");
    assert_eq!(selectors::models(&[], "pi", zh)[0].0, "default");
}

#[test]
fn action_input_parsers_and_member_id_suggestions_cover_boundaries() {
    assert_eq!(parse_timeout_sec("0"), Some(0));
    assert_eq!(parse_timeout_sec(" 86400 "), Some(86_400));
    assert_eq!(parse_timeout_sec("86401"), None);
    assert_eq!(parse_timeout_sec("-1"), None);
    assert_eq!(parse_timeout_sec("12.5"), None);
    assert_eq!(parse_timeout_sec("abc"), None);
    assert_eq!(parse_timeout_sec(""), None);

    assert_eq!(parse_member_pane(""), Ok(None));
    assert_eq!(parse_member_pane("   "), Ok(None));
    assert_eq!(parse_member_pane("9"), Ok(Some(9)));
    assert_eq!(parse_member_pane("0"), Err(()));
    assert_eq!(parse_member_pane("-1"), Err(()));
    assert_eq!(parse_member_pane("pane"), Err(()));

    let members = vec![Member { id: "m1".to_owned(), ..Member::default() }];
    assert_eq!(suggest_member_id(&members, Some(9)), "seat-9");
    let taken = vec![
        Member { id: "seat-9".to_owned(), ..Member::default() },
        Member { id: "seat-9-2".to_owned(), ..Member::default() },
    ];
    assert_eq!(suggest_member_id(&taken, Some(9)), "seat-9-3");
    assert_eq!(suggest_member_id(&members, None), "member");
    assert_eq!(suggest_member_id(&members, Some(0)), "member");
}

#[gpui::test]
fn chat_composer_sends_interjection_clears_draft_and_refetches(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot(), calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.send_thread_message_fn = Arc::new(move |project_id, thread_id, body, reply, files, _joint| {
            assert!(files.is_empty());
            assert!(reply.is_none());
            sink.lock().unwrap().push((
                project_id.to_owned(),
                thread_id.to_owned(),
                body.to_owned(),
            ));
            Ok(None)
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let messages = window.debug_bounds("teams-segment-messages").expect("messages segment");
    window.simulate_click(messages.center(), Modifiers::default());
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    assert!(window.debug_bounds("teams-chat-composer").is_some());
    assert!(window.debug_bounds("teams-chat-input").is_some());
    let send = window.debug_bounds("teams-chat-send").expect("send button");
    window.simulate_click(send.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "an empty draft must not send");

    let input = window.debug_bounds("teams-chat-input").expect("chat input");
    window.simulate_click(input.center(), Modifiers::default());
    let notifications = Arc::new(AtomicUsize::new(0));
    let count = notifications.clone();
    let _watch = window.update(|_, cx| cx.observe(&panel, move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    window.simulate_input("请");
    window.run_until_parked();
    assert!(notifications.swap(0, Ordering::SeqCst) > 0);
    for text in ["继续", "推进", " "] {
        window.simulate_input(text);
        window.run_until_parked();
    }
    assert_eq!(notifications.load(Ordering::SeqCst), 0);
    window.simulate_input("@");
    draw(window);
    let target_m1 = window.debug_bounds("teams-mention-m1").expect("mention candidate");
    window.simulate_click(target_m1.center(), Modifiers::default());
    draw(window);
    panel.update(window, |panel, cx| {
        panel.chat_sending = true;
        cx.notify();
    });
    draw(window);
    let send = window.debug_bounds("teams-chat-send").expect("send button");
    window.simulate_click(send.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "the in-flight guard blocks double send");
    panel.update(window, |panel, cx| {
        panel.chat_sending = false;
        cx.notify();
    });
    draw(window);

    assert!(window.debug_bounds("teams-mention-m1").is_none());
    click_control(window, "teams-chat-input");
    window.simulate_keystrokes("enter");
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![("proj".to_owned(), "general".to_owned(), "请继续推进 @m1".to_owned())]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a sent chat refetches the snapshot");
    let draft = panel.read_with(window, |panel, cx| {
        panel.chat_input.as_ref().map(|input| input.read(cx).value().to_string())
    });
    assert_eq!(draft.as_deref(), Some(""));
    assert!(window.debug_bounds("teams-control-notice").is_none());
    assert!(window.debug_bounds("teams-chat-toast").is_some());
    assert_eq!(
        panel.read_with(window, |panel, _| panel.feedback.as_ref().map(|feedback| feedback.kind)),
        Some(FeedbackKind::Success)
    );
}

#[gpui::test]
fn chat_failure_keeps_draft_and_shows_chat_banner(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.send_thread_message_fn = Arc::new(|_, _, _, _, _, _| Err("hub rejected chat".to_owned()));
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let messages = window.debug_bounds("teams-segment-messages").expect("messages segment");
    window.simulate_click(messages.center(), Modifiers::default());
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    let input = window.debug_bounds("teams-chat-input").expect("chat input");
    window.simulate_click(input.center(), Modifiers::default());
    window.simulate_input("稍等");
    draw(window);
    let send = window.debug_bounds("teams-chat-send").expect("send button");
    window.simulate_click(send.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-chat-error").is_some());
    let draft = panel.read_with(window, |panel, cx| {
        panel.chat_input.as_ref().map(|input| input.read(cx).value().to_string())
    });
    assert_eq!(draft.as_deref(), Some("稍等"), "a failed send keeps the draft");
    assert_eq!(
        panel.read_with(window, |panel, _| {
            panel.feedback.as_ref().map(|feedback| feedback.source)
        }),
        Some(FeedbackSource::Chat)
    );
}

#[gpui::test]
fn approval_mode_auto_all_requires_confirmation_and_modes_save_immediately(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let snapshot_data = config_snapshot("manual", 120, false);
    let base_config = snapshot_data.approval_config.clone();
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot_data, calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.update_approval_fn = approval_seam(base_config, recorded.clone());
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let settings = window.debug_bounds("teams-settings-button").expect("settings button");
    window.simulate_click(settings.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-settings-dialog").is_some());

    let smart = window.debug_bounds("teams-approval-mode-smart").expect("smart mode button");
    window.simulate_click(smart.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "proj");
        assert_eq!(recorded[0].1.mode.as_deref(), Some("smart"));
    }
    assert!(window.debug_bounds("teams-settings-feedback").is_some());
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let auto_all =
        window.debug_bounds("teams-approval-mode-auto-all").expect("auto-all mode button");
    window.simulate_click(auto_all.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-auto-all-dialog").is_some());
    assert_eq!(recorded.lock().unwrap().len(), 1, "auto-all must ask before saving");
    let cancel = window.debug_bounds("teams-auto-all-cancel").expect("cancel button");
    window.simulate_click(cancel.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-auto-all-dialog").is_none());
    assert_eq!(recorded.lock().unwrap().len(), 1, "cancel must not submit auto-all");

    let auto_all =
        window.debug_bounds("teams-approval-mode-auto-all").expect("auto-all mode button");
    window.simulate_click(auto_all.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-auto-all-dialog").is_some());
    let confirm = window.debug_bounds("teams-auto-all-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1].1.mode.as_deref(), Some("auto-all"));
    }
    assert!(window.debug_bounds("teams-auto-all-dialog").is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    panel.update(window, |panel, cx| {
        panel.approval_saving = true;
        cx.notify();
    });
    draw(window);
    let smart = window.debug_bounds("teams-approval-mode-smart").expect("smart mode button");
    window.simulate_click(smart.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(recorded.lock().unwrap().len(), 2, "an in-flight save blocks re-entry");
}

#[gpui::test]
fn approval_mode_works_when_daemon_offline_and_surfaces_404_error(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let mut data = config_snapshot("manual", 120, false);
    data.daemon_offline = true;
    data.approval_config.daemon_offline = true;
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(data);
        panel.update_approval_fn = Arc::new(|_, update| {
            let mode = update.mode.unwrap_or_else(|| "auto-safe".to_owned());
            Ok(ApprovalConfig {
                mode: mode.clone(),
                approval_mode: mode,
                daemon_offline: true,
                applied: Some("next_start".to_owned()),
                ..ApprovalConfig::default()
            })
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let settings = window.debug_bounds("teams-settings-button").expect("settings button");
    window.simulate_click(settings.center(), Modifiers::default());
    draw(window);
    let safe = window.debug_bounds("teams-approval-mode-auto-safe").expect("auto-safe button");
    window.simulate_click(safe.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    let feedback = panel.read_with(window, |panel, _| panel.settings_feedback.clone());
    assert_eq!(feedback.as_ref().map(|f| f.0), Some(true));
    assert!(
        feedback.as_ref().is_some_and(|f| f.1.contains("下次启动生效") || f.1.contains("next start")),
        "offline save must report next_start: {feedback:?}"
    );

    panel.update(window, |panel, _| {
        panel.update_approval_fn =
            Arc::new(|_, _| Err("hub returned HTTP 404".to_owned()));
    });
    let smart = window.debug_bounds("teams-approval-mode-smart").expect("smart button");
    window.simulate_click(smart.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    let err_feedback = panel.read_with(window, |panel, _| panel.settings_feedback.clone());
    assert_eq!(err_feedback.as_ref().map(|f| f.0), Some(false));
    assert!(
        err_feedback.as_ref().is_some_and(|f| f.1.contains("404")),
        "404 error must surface clearly inside settings dialog: {err_feedback:?}"
    );
}

#[gpui::test]
fn timeout_dialog_validates_and_unattended_toggle_saves(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let snapshot_data = config_snapshot("manual", 120, false);
    let base_config = snapshot_data.approval_config.clone();
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot_data, calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.update_approval_fn = approval_seam(base_config, recorded.clone());
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let settings = window.debug_bounds("teams-settings-button").expect("settings button");
    window.simulate_click(settings.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-settings-dialog").is_some());
    assert!(window.debug_bounds("teams-timeout-input").is_some());
    let timeout_input = window.debug_bounds("teams-timeout-input").expect("timeout input");
    window.simulate_click(timeout_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("86401");
    draw(window);
    assert!(window.debug_bounds("teams-timeout-invalid").is_some());
    let save = window.debug_bounds("teams-timeout-save").expect("timeout save");
    window.simulate_click(save.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "out-of-range timeout must not save");

    let timeout_input = window.debug_bounds("teams-timeout-input").expect("timeout input");
    window.simulate_click(timeout_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("300");
    draw(window);
    assert!(window.debug_bounds("teams-timeout-invalid").is_none());
    let save = window.debug_bounds("teams-timeout-save").expect("timeout save");
    window.simulate_click(save.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].1.timeout_sec, Some(300));
        assert_eq!(recorded[0].1.mode, None);
    }
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let toggle =
        window.debug_bounds("teams-params-unattended-toggle").expect("unattended toggle");
    window.simulate_click(toggle.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1].1.unattended_mode, Some(true));
        assert_eq!(recorded[1].1.mode, None);
        assert_eq!(recorded[1].1.timeout_sec, None);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    assert!(window.debug_bounds("teams-model-toggle").is_none());
}

#[gpui::test]
fn editor_switches_cli_without_a_model_edit(cx: &mut TestAppContext) {
    check_member_editor_cli_switch(cx, true);
}

#[gpui::test]
fn editor_saves_offline_cli_with_new_model(cx: &mut TestAppContext) {
    check_member_editor_cli_switch(cx, false);
}

fn check_member_editor_cli_switch(cx: &mut TestAppContext, live: bool) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1050.), px(1080.)));
    let mut data = config_snapshot("manual", 120, false);
    data.members[0].cli = "agy".into();
    data.members[0].channel = Some("acp".into());
    data.members[0].model = if live { "default" } else { "old-model" }.into();
    data.members[0].state = if live { "idle" } else { "offline" }.into();
    data.members[0].current_job_id = None;
    let calls = Arc::new(AtomicUsize::new(0));
    let switches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = switches.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = counting_fetch(data, calls.clone());
        panel.update_member_fn = Arc::new(move |_, project, member, update| {
            assert_eq!(update.cache_ttl_ms, Some(Some(0)));
            assert_eq!(update.keepalive_enabled, Some(Some(true)));
            let agent = update.agent.as_ref().unwrap();
            let (cli, model) = (&agent.cli, &agent.model);
            sink.lock().unwrap().push(format!("{project}/{member}/{cli}/{model}/{}/{live}", agent.channel.as_deref().unwrap()));
            Ok(crate::teams::MemberSettingsResult {
                member: Member { cli: cli.clone(), model: model.clone(), channel: agent.channel.clone(), ..Default::default() },
                restarted: live,
            })
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("m1", window, cx));
    draw(window);
    for selector in ["teams-member-agent-cli", "teams-member-agent-cli-option-pi"] {
        click_control(window, selector);
        draw(window);
    }
    assert!(window.debug_bounds("teams-member-agent-channel-rpc-checked").is_some());
    assert!(window.debug_bounds("teams-member-agent-channel-acp").is_none());
    if !live {
        click_control(window, "teams-member-agent-channel-pty");
        draw(window);
        assert!(window.debug_bounds("teams-member-agent-channel-pty-checked").is_some());
        click_control(window, "teams-member-agent-model-input");
        window.simulate_keystrokes("ctrl-a");
        window.simulate_input("new-model");
        draw(window);
    }
    for selector in ["teams-member-agent-cache-ttl", "teams-member-agent-cache-ttl-option-6",
        "teams-member-agent-keepalive", "teams-member-agent-keepalive-option-1"] {
        click_control(window, selector);
        draw(window);
    }
    click_control(window, "teams-member-agent-apply");
    draw(window);
    let expected = if live { "proj/m1/pi/default/rpc/true" } else { "proj/m1/pi/new-model/pty/false" };
    assert_eq!(*switches.lock().unwrap(), [expected]);
    panel.update(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(feedback.success && feedback.message.contains("pi"));
        assert_eq!(feedback.message.contains("下次上线生效"), !live);
    });
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(window.debug_bounds("teams-member-agent-feedback").is_some());
}

#[gpui::test]
fn adopt_pane_dialog_binds_active_pane_through_add_member_seam(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot(), calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.add_member_fn = member_seam(recorded.clone());
    });
    panel.update(window, |panel, cx| {
        panel.pane_choices = Some(Box::new(|_| vec![
            ("4".into(), "Pane #4 · first".into()),
            ("9".into(), "Pane #9 · active".into()),
        ]));
        panel.set_context(Some(9), None, None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    assert!(window.debug_bounds("teams-add-member").is_some());
    let adopt = window.debug_bounds("teams-adopt-pane").expect("adopt pane button");
    window.simulate_click(adopt.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-member-dialog").is_some());
    for selector in [
        "teams-member-id-input",
        "teams-member-role-input",
        "teams-member-cli-input",
        "teams-member-model-input",
        "teams-member-pane-input",
        "teams-member-role-picker",
        "teams-member-cli-picker",
        "teams-member-model-picker",
        "teams-member-pane-picker",
    ] {
        assert!(window.debug_bounds(selector).is_some(), "{selector} must render");
    }
    // Collapsed triggers never carry a checkmark; the selected check lives in
    // the expanded option list and follows the current pane value.
    for checked in [
        "teams-member-role-picker-checked",
        "teams-member-cli-picker-checked",
        "teams-member-model-picker-checked",
        "teams-member-pane-picker-checked",
    ] {
        assert!(window.debug_bounds(checked).is_none(), "{checked} must not render");
    }
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option-9-check").is_some());
    assert!(window.debug_bounds("teams-member-pane-picker-option-4-check").is_none());
    click_control(window, "teams-member-pane-picker-option-4");
    draw(window);
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option-4-check").is_some());
    assert!(window.debug_bounds("teams-member-pane-picker-option-9-check").is_none());
    click_control(window, "teams-member-pane-picker-option-9");
    draw(window);
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option-9-check").is_some());
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-popup").is_none());
    assert!(window.debug_bounds("teams-member-dialog").is_some());
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "proj");
        let member = &recorded[0].1;
        assert_eq!(member.id, "seat-9");
        assert!(!member.role.trim().is_empty());
        assert_eq!(member.cli, "qodercli");
        assert_eq!(member.model, "default");
        assert_eq!(member.pane_id, Some(9));
        assert_eq!(member.window_id, None);
    }
    assert!(window.debug_bounds("teams-member-dialog").is_none());
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        panel.read_with(window, |panel, _| panel.feedback.as_ref().map(|feedback| feedback.kind)),
        Some(FeedbackKind::Success)
    );
}

#[gpui::test]
fn add_member_dialog_adds_roster_only_and_guards_reentry(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot(), calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.add_member_fn = member_seam(recorded.clone());
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let add = window.debug_bounds("teams-add-member").expect("add member button");
    window.simulate_click(add.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-member-dialog").is_some());
    let id_input = window.debug_bounds("teams-member-id-input").expect("member id input");
    window.simulate_click(id_input.center(), Modifiers::default());
    window.simulate_input("dev2");
    draw(window);
    assert!(window.debug_bounds("teams-member-form-error").is_none());
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    {
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let member = &recorded[0].1;
        assert_eq!(member.id, "dev2");
        assert_eq!(member.pane_id, None, "blank pane adds to the roster only");
        assert_eq!(member.window_id, None);
        assert_eq!(member.model, "default");
        assert_eq!(member.cli, "qodercli");
        assert!(!member.role.trim().is_empty());
    }
    assert!(window.debug_bounds("teams-member-dialog").is_none());
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    panel.update(window, |panel, cx| {
        let member = NewTeamMember {
            id: "dev3".to_owned(),
            role: "builder".to_owned(),
            cli: "qodercli".to_owned(),
            model: "default".to_owned(),
            pane_id: None,
            window_id: None,
        };
        panel.add_team_member(member.clone(), cx);
        panel.add_team_member(member, cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(recorded.lock().unwrap().len(), 2, "the second call is blocked while in flight");
}

#[gpui::test]
fn member_dialog_blocks_invalid_duplicate_or_bad_pane_input(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.add_member_fn = member_seam(recorded.clone());
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let add = window.debug_bounds("teams-add-member").expect("add member button");
    window.simulate_click(add.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);

    let id_input = window.debug_bounds("teams-member-id-input").expect("member id input");
    window.simulate_click(id_input.center(), Modifiers::default());
    window.simulate_input("bad id");
    draw(window);
    assert!(window.debug_bounds("teams-member-form-error").is_some());
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "invalid id must not submit");
    assert!(window.debug_bounds("teams-member-dialog").is_some());

    let id_input = window.debug_bounds("teams-member-id-input").expect("member id input");
    window.simulate_click(id_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("m1");
    draw(window);
    assert!(window.debug_bounds("teams-member-form-error").is_some());
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "duplicate id must not submit");

    let id_input = window.debug_bounds("teams-member-id-input").expect("member id input");
    window.simulate_click(id_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("dev2");
    draw(window);
    assert!(window.debug_bounds("teams-member-form-error").is_none());
    let pane_input = window.debug_bounds("teams-member-pane-input").expect("pane input");
    window.simulate_click(pane_input.center(), Modifiers::default());
    window.simulate_input("0");
    draw(window);
    assert!(window.debug_bounds("teams-member-form-error").is_some());
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "zero pane id must not submit");

    let pane_input = window.debug_bounds("teams-member-pane-input").expect("pane input");
    window.simulate_click(pane_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("abc");
    draw(window);
    assert!(window.debug_bounds("teams-member-form-error").is_some());
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(recorded.lock().unwrap().is_empty(), "non-numeric pane id must not submit");
    assert!(window.debug_bounds("teams-member-dialog").is_some());
}

#[gpui::test]
fn approval_decision_reentry_guard_sends_one_wire_decision(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.decide_fn = Arc::new(move |_, project, approval, decision| {
            sink.lock().unwrap().push((project.to_owned(), approval.to_owned(), decision));
            Ok(ApprovalDecisionOutcome::default())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    window.run_until_parked();
    draw(window);
    panel.update(window, |panel, cx| {
        panel.decide("proj".to_owned(), "ap1".to_owned(), ApprovalDecision::Allow, cx);
        panel.decide("proj".to_owned(), "ap1".to_owned(), ApprovalDecision::Allow, cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![("proj".to_owned(), "ap1".to_owned(), ApprovalDecision::Allow)]
    );
    assert!(panel.read_with(window, |panel, _| panel.deciding.is_empty()));
}

#[gpui::test]
fn settings_scrolls_on_short_windows_and_keeps_close_visible(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(config_snapshot("manual", 60, false));
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-settings-button");
    draw(window);
    assert!(window.debug_bounds("teams-approval-mode-manual-checked").is_some());
    window.simulate_resize(size(px(540.), px(340.)));
    draw(window);
    let scroll = window.debug_bounds("teams-dialog-scroll").unwrap();
    let close = window.debug_bounds("teams-settings-close").unwrap();
    assert!(close.bottom() <= px(340.) && scroll.bottom() <= close.top(), "{scroll:?} {close:?}");
    let before = window.debug_bounds("teams-params-unattended-toggle").unwrap();
    window.simulate_event(gpui::ScrollWheelEvent {
        position: scroll.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-600.))),
        touch_phase: gpui::TouchPhase::Moved,
        modifiers: Default::default(),
    });
    draw(window);
    assert!(window.debug_bounds("teams-params-unattended-toggle").unwrap().top() < before.top());
    // The opening animation may still move by a pixel. The same hit target must work.
    window.simulate_click(close.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-settings-dialog").is_none());
}

fn recovery_action_fixture() -> ApprovalRecoveryAction {
    ApprovalRecoveryAction {
        action: "recover_approval".to_owned(),
        method: "POST".to_owned(),
        path: "/api/approvals/proj/ap1/recover".to_owned(),
        label_zh: "重投决定".to_owned(),
    }
}

fn delivery_failure(state: &str, error: &str, reason_zh: Option<&str>) -> ApprovalDelivery {
    ApprovalDelivery {
        state: state.to_owned(),
        bound: true,
        delivered: false,
        error: Some(error.to_owned()),
        reason_zh: reason_zh.map(str::to_owned),
        attempts: 1,
        bind_attempts: 1,
        recovery_actions: vec![recovery_action_fixture()],
        ..Default::default()
    }
}

fn failed_delivery_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    let delivery = delivery_failure("delivery_failed", "ACP state missing", Some("权限交付失败"));
    let issue = PermissionIssue {
        member_id: Some("m1".to_owned()),
        permission_id: Some("perm1".to_owned()),
        approval_id: Some("ap1".to_owned()),
        approval_status: Some("allowed".to_owned()),
        waiting_permission: true,
        blocked: true,
        state: "delivery_failed".to_owned(),
        error: Some("ACP state missing".to_owned()),
        reason_zh: Some("权限交付失败".to_owned()),
        delivery: Some(delivery.clone()),
        recovery_actions: vec![recovery_action_fixture()],
        command: "git push".to_owned(),
        ..PermissionIssue::default()
    };
    let mut approval = data.approvals[0].clone();
    approval.status = "allowed".to_owned();
    approval.delivered = false;
    approval.delivery = Some(delivery);
    approval.delivery_error = Some("ACP state missing".to_owned());
    approval.recovery_actions = vec![recovery_action_fixture()];
    approval.permission_issue = Some(issue.clone());
    data.approvals = vec![approval];
    data.members[0].waiting_permission = true;
    data.members[0].permission_issues = vec![issue];
    data.members[0].recovery_actions = vec![recovery_action_fixture()];
    data
}

fn failed_delivery_outcome() -> ApprovalDecisionOutcome {
    let delivery = delivery_failure("delivery_failed", "ACP state missing", Some("权限交付失败"));
    ApprovalDecisionOutcome {
        ok: true,
        approval: Some(Approval {
            id: "ap1".to_owned(),
            project_id: "proj".to_owned(),
            member_id: Some("m1".to_owned()),
            status: "allowed".to_owned(),
            delivered: false,
            delivery: Some(delivery.clone()),
            delivery_error: Some("ACP state missing".to_owned()),
            recovery_actions: vec![recovery_action_fixture()],
            ..Approval::default()
        }),
        delivered: false,
        delivery: Some(delivery),
        delivery_error: Some("ACP state missing".to_owned()),
        recovery_actions: vec![recovery_action_fixture()],
        retried: false,
    }
}

fn live_fetch(
    state: Arc<std::sync::Mutex<TeamsSnapshot>>,
    calls: Arc<AtomicUsize>,
) -> TeamsFetch {
    Arc::new(move |_query: TeamsFetchQuery| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(state.lock().unwrap().clone()),
            matches: Vec::new(),
        }
    })
}

fn recovered_worker_snapshot() -> TeamsSnapshot {
    let mut data = failed_delivery_snapshot();
    data.approvals.clear();
    data.members[0].waiting_permission = false;
    data.members[0].permission_issues.clear();
    data.members[0].recovery_actions.clear();
    data
}

#[gpui::test]
fn approval_delivery_failure_survives_refresh_and_retry_syncs_worker(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let server = Arc::new(std::sync::Mutex::new(snapshot()));
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = live_fetch(server.clone(), calls.clone()));
    let decisions = Arc::new(std::sync::Mutex::new(Vec::new()));
    let decision_sink = decisions.clone();
    panel.update(window, |panel, _| {
        panel.decide_fn = Arc::new(move |_, project, approval, decision| {
            decision_sink
                .lock()
                .unwrap()
                .push((project.to_owned(), approval.to_owned(), decision));
            Ok(failed_delivery_outcome())
        });
    });
    let recovered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recover_sink = recovered.clone();
    let recover_server = server.clone();
    panel.update(window, |panel, _| {
        panel.recover_fn = Arc::new(move |_, project, approval| {
            recover_sink.lock().unwrap().push((project.to_owned(), approval.clone()));
            *recover_server.lock().unwrap() = recovered_worker_snapshot();
            Ok(ApprovalRecoveryOutcome {
                ok: true,
                recovered: true,
                outcome: Some("delivered".to_owned()),
                delivery: Some(ApprovalDelivery {
                    state: "delivered".to_owned(),
                    delivered: true,
                    ..ApprovalDelivery::default()
                }),
                workspace_preserved: true,
                member_id: Some("m1".to_owned()),
                current_job_id: Some("job1".to_owned()),
                member_state: Some("running".to_owned()),
                ..ApprovalRecoveryOutcome::default()
            })
        });
    });
    let stop_member_calls = Arc::new(AtomicUsize::new(0));
    let restart_calls = Arc::new(AtomicUsize::new(0));
    let stop_sink = stop_member_calls.clone();
    let restart_sink = restart_calls.clone();
    panel.update(window, |panel, _| {
        panel.stop_member_fn = Arc::new(move |_, _| {
            stop_sink.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        panel.restart_member_fn = Arc::new(move |_, _| {
            restart_sink.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-approve-ap1").is_some());
    assert!(window.debug_bounds("teams-member-waiting-permission-m1").is_none());

    let before_decide = calls.load(Ordering::SeqCst);
    click_control(window, "teams-approve-ap1");
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *decisions.lock().unwrap(),
        vec![("proj".to_owned(), "ap1".to_owned(), ApprovalDecision::Allow)]
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before_decide,
        "failed delivery must keep the card instead of refetching it away"
    );
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(window.debug_bounds("teams-approve-ap1").is_none());
    assert!(window.debug_bounds("teams-deny-ap1").is_none());
    assert!(window.debug_bounds("teams-approval-state-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-reason-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-retry-ap1").is_some());
    assert!(panel.read_with(window, |panel, _| panel.deciding.is_empty()));
    let stored = panel.read_with(window, |panel, _| panel.data.approvals.clone());
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].status, "allowed");
    assert_eq!(stored[0].member_id.as_deref(), Some("m1"));
    assert_eq!(stored[0].pane_id, Some(7));
    assert_eq!(stored[0].command.as_deref(), Some("git push"));
    assert_eq!(stored[0].delivery.as_ref().map(|delivery| delivery.state.as_str()), Some("delivery_failed"));
    assert_eq!(stored[0].delivery_error.as_deref(), Some("ACP state missing"));
    assert_eq!(stored[0].recovery_actions, vec![recovery_action_fixture()]);
    let waiting_member = panel.read_with(window, |panel, _| panel.data.members[0].clone());
    assert_eq!(
        format::station_state(&waiting_member, &panel.read_with(window, |panel, _| panel.data.approval_config.clone())),
        format::StationState::Working,
        "the failed decision has not touched the member yet"
    );

    *server.lock().unwrap() = failed_delivery_snapshot();
    panel.update(window, |panel, cx| {
        panel.set_active(false, None, cx);
        panel.set_active(true, None, cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), before_decide + 1);
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-state-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-reason-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-retry-ap1").is_some());
    assert!(window.debug_bounds("teams-approve-ap1").is_none());
    assert!(window.debug_bounds("teams-member-waiting-permission-m1").is_some());
    let waiting_member = panel.read_with(window, |panel, _| panel.data.members[0].clone());
    assert_eq!(
        format::station_state(&waiting_member, &panel.read_with(window, |panel, _| panel.data.approval_config.clone())),
        format::StationState::Pending
    );

    let before_retry = calls.load(Ordering::SeqCst);
    click_control(window, "teams-approval-retry-ap1");
    window.run_until_parked();
    draw(window);
    {
        let recovered = recovered.lock().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].0, "proj");
        assert_eq!(recovered[0].1.id, "ap1");
        assert_eq!(recovered[0].1.status, "allowed");
        assert_eq!(recovered[0].1.command.as_deref(), Some("git push"));
        assert_eq!(recovered[0].1.member_id.as_deref(), Some("m1"));
    }
    assert_eq!(stop_member_calls.load(Ordering::SeqCst), 0);
    assert_eq!(restart_calls.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), before_retry + 1);
    assert!(window.debug_bounds("teams-approval-ap1").is_none());
    assert!(window.debug_bounds("teams-member-waiting-permission-m1").is_none());
    let after = panel.read_with(window, |panel, _| {
        (
            panel.data.members[0].clone(),
            panel.data.jobs.clone(),
            panel.feedback.as_ref().map(|feedback| (feedback.kind, feedback.source, feedback.notice)),
            panel.recovering.is_empty(),
        )
    });
    assert_eq!(after.0.current_job_id.as_deref(), Some("job1"));
    assert_eq!(after.0.state, "running");
    assert!(!after.0.waiting_permission);
    assert!(after.1.iter().any(|job| job.id == "job1" && job.state == "running"));
    assert_eq!(after.2, Some((FeedbackKind::Success, FeedbackSource::Notice, Some(Message::WorkspaceTeamsApprovalRecovered))));
    assert!(after.3);
    let config = panel.read_with(window, |panel, _| panel.data.approval_config.clone());
    assert_eq!(format::station_state(&after.0, &config), format::StationState::Working);
}

#[gpui::test]
fn blocked_recovery_keeps_card_with_reason_and_guards_reentry(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let server = Arc::new(std::sync::Mutex::new(failed_delivery_snapshot()));
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = live_fetch(server.clone(), calls.clone()));
    let recovered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recover_sink = recovered.clone();
    panel.update(window, |panel, _| {
        panel.recover_fn = Arc::new(move |_, project, approval| {
            recover_sink.lock().unwrap().push((project.to_owned(), approval.id.clone()));
            Ok(ApprovalRecoveryOutcome {
                ok: true,
                outcome: Some("blocked".to_owned()),
                delivery: Some(ApprovalDelivery {
                    state: "bind_failed".to_owned(),
                    bound: false,
                    delivered: false,
                    error: Some("session state unavailable".to_owned()),
                    recovery_actions: vec![recovery_action_fixture()],
                    ..ApprovalDelivery::default()
                }),
                recovery_actions: vec![recovery_action_fixture()],
                workspace_preserved: true,
                member_id: Some("m1".to_owned()),
                current_job_id: Some("job1".to_owned()),
                member_state: Some("running".to_owned()),
                ..ApprovalRecoveryOutcome::default()
            })
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-approval-retry-ap1").is_some());
    panel.update(window, |panel, cx| {
        panel.recover_approval("proj".to_owned(), "ap1".to_owned(), cx);
        assert!(panel.recovering.contains(&("proj".to_owned(), "ap1".to_owned())));
        panel.recover_approval("proj".to_owned(), "ap1".to_owned(), cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(*recovered.lock().unwrap(), vec![("proj".to_owned(), "ap1".to_owned())]);
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-reason-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-retry-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-recover-error").is_some());
    let state = panel.read_with(window, |panel, _| {
        (
            panel.data.approvals[0].clone(),
            panel.feedback.as_ref().map(|feedback| (feedback.source, feedback.detail.clone())),
            panel.recovering.is_empty(),
        )
    });
    assert_eq!(state.0.delivery.as_ref().map(|delivery| delivery.state.as_str()), Some("bind_failed"));
    assert_eq!(state.0.delivery_error.as_deref(), Some("session state unavailable"));
    assert_eq!(state.0.recovery_actions, vec![recovery_action_fixture()]);
    assert_eq!(state.0.command.as_deref(), Some("git push"));
    assert_eq!(state.0.status, "allowed");
    assert_eq!(state.1, Some((FeedbackSource::ApprovalRecovery, "session state unavailable".to_owned())));
    assert!(state.2);
    assert_eq!(
        panel.read_with(window, |panel, _| panel.data.members[0].current_job_id.clone()),
        Some("job1".to_owned())
    );
}

#[gpui::test]
fn synthetic_permission_issue_recovers_member_permission_and_converges(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let mut initial = snapshot();
    initial.approvals.clear();
    let delivery = delivery_failure("delivery_failed", "permission state lost", None);
    let issue = PermissionIssue {
        member_id: Some("m1".to_owned()),
        permission_id: Some("perm1".to_owned()),
        waiting_permission: true,
        blocked: true,
        state: "delivery_failed".to_owned(),
        error: Some("permission state lost".to_owned()),
        delivery: Some(delivery.clone()),
        recovery_actions: vec![recovery_action_fixture()],
        command: "git push".to_owned(),
        title: "git push".to_owned(),
        ..PermissionIssue::default()
    };
    initial.members[0].waiting_permission = true;
    initial.members[0].permission_issues = vec![issue.clone()];
    initial.members[0].recovery_actions = vec![recovery_action_fixture()];
    initial.approvals.push(Approval {
        id: "issue:m1:perm1".to_owned(),
        project_id: "proj".to_owned(),
        project_name: "proj".to_owned(),
        member_id: Some("m1".to_owned()),
        pane_id: Some(7),
        command: Some("git push".to_owned()),
        summary_zh: Some("permission state lost".to_owned()),
        risk: "high".to_owned(),
        status: "blocked".to_owned(),
        source: Some("acp".to_owned()),
        delivered: false,
        delivery_error: Some("permission state lost".to_owned()),
        delivery: Some(delivery),
        recovery_actions: vec![recovery_action_fixture()],
        permission_issue: Some(issue),
        ..Approval::default()
    });
    let server = Arc::new(std::sync::Mutex::new(initial));
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = live_fetch(server.clone(), calls.clone()));
    let recovered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recover_sink = recovered.clone();
    let recover_server = server.clone();
    panel.update(window, |panel, _| {
        panel.recover_fn = Arc::new(move |_, project, approval| {
            recover_sink.lock().unwrap().push((project.to_owned(), approval.clone()));
            *recover_server.lock().unwrap() = recovered_worker_snapshot();
            Ok(ApprovalRecoveryOutcome {
                ok: true,
                outcome: Some("converged".to_owned()),
                delivery: Some(ApprovalDelivery {
                    state: "converged".to_owned(),
                    delivered: false,
                    ..ApprovalDelivery::default()
                }),
                permissions: vec![PermissionIssue {
                    member_id: Some("m1".to_owned()),
                    permission_id: Some("perm1".to_owned()),
                    state: "converged".to_owned(),
                    delivery: Some(ApprovalDelivery {
                        state: "converged".to_owned(),
                        ..ApprovalDelivery::default()
                    }),
                    ..PermissionIssue::default()
                }],
                workspace_preserved: true,
                member_id: Some("m1".to_owned()),
                current_job_id: Some("job1".to_owned()),
                member_state: Some("running".to_owned()),
                ..ApprovalRecoveryOutcome::default()
            })
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-approval-issue:m1:perm1").is_some());
    assert!(window.debug_bounds("teams-approval-state-issue:m1:perm1").is_none());
    assert!(window.debug_bounds("teams-approval-reason-issue:m1:perm1").is_some());
    assert!(window.debug_bounds("teams-approval-retry-issue:m1:perm1").is_some());
    assert!(window.debug_bounds("teams-member-waiting-permission-m1").is_some());
    let before_retry = calls.load(Ordering::SeqCst);
    click_control(window, "teams-approval-retry-issue:m1:perm1");
    window.run_until_parked();
    draw(window);
    {
        let recovered = recovered.lock().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].0, "proj");
        assert_eq!(recovered[0].1.id, "issue:m1:perm1");
        assert_eq!(recovered[0].1.member_id.as_deref(), Some("m1"));
        assert_eq!(
            recovered[0].1.permission_issue.as_ref().and_then(|issue| issue.permission_id.as_deref()),
            Some("perm1")
        );
        assert_eq!(recovered[0].1.permission_issue.as_ref().and_then(|issue| issue.approval_id.as_deref()), None);
    }
    assert_eq!(calls.load(Ordering::SeqCst), before_retry + 1);
    assert!(window.debug_bounds("teams-approval-issue:m1:perm1").is_none());
    assert!(window.debug_bounds("teams-member-waiting-permission-m1").is_none());
    let after = panel.read_with(window, |panel, _| {
        (
            panel.data.members[0].clone(),
            panel.data.jobs.clone(),
            panel.feedback.as_ref().map(|feedback| (feedback.kind, feedback.source, feedback.notice)),
        )
    });
    assert_eq!(after.0.current_job_id.as_deref(), Some("job1"));
    assert_eq!(after.0.state, "running");
    assert!(!after.0.waiting_permission);
    assert!(after.1.iter().any(|job| job.id == "job1" && job.state == "running"));
    assert_eq!(after.2, Some((FeedbackKind::Success, FeedbackSource::Notice, Some(Message::WorkspaceTeamsApprovalConverged))));
}

#[gpui::test]
fn permission_issues_enrich_or_synthesize_recoverable_cards(cx: &mut TestAppContext) {
    let mut approvals = vec![Approval {
        id: "ap1".to_owned(),
        project_id: "proj".to_owned(),
        status: "allowed".to_owned(),
        ..Approval::default()
    }];
    let project = project("proj", "/work/orch");
    let members = vec![Member {
        id: "m1".to_owned(),
        pane_id: Some(9),
        ..Member::default()
    }];
    let issues = vec![
        PermissionIssue {
            member_id: Some("m1".to_owned()),
            permission_id: Some("perm1".to_owned()),
            approval_id: Some("ap1".to_owned()),
            blocked: true,
            state: "delivery_failed".to_owned(),
            command: "git push".to_owned(),
            delivery: Some(delivery_failure("delivery_failed", "send failed", None)),
            recovery_actions: vec![recovery_action_fixture()],
            ..PermissionIssue::default()
        },
        PermissionIssue {
            member_id: Some("m1".to_owned()),
            key: Some("perm-key".to_owned()),
            permission_id: Some("perm2".to_owned()),
            blocked: true,
            state: "unmanaged".to_owned(),
            error: Some("no approval card".to_owned()),
            command: String::new(),
            title: "Bash tool".to_owned(),
            ..PermissionIssue::default()
        },
        PermissionIssue {
            member_id: Some("m1".to_owned()),
            permission_id: Some("perm3".to_owned()),
            blocked: false,
            state: "awaiting_decision".to_owned(),
            ..PermissionIssue::default()
        },
    ];
    fetch::merge_permission_issues(&mut approvals, &issues, &project, &members);
    assert_eq!(approvals.len(), 2);
    let enriched = &approvals[0];
    assert_eq!(enriched.member_id.as_deref(), Some("m1"));
    assert_eq!(enriched.command.as_deref(), Some("git push"));
    assert!(enriched.delivery.is_some());
    assert_eq!(enriched.delivery_error.as_deref(), Some("send failed"));
    assert_eq!(enriched.recovery_actions, vec![recovery_action_fixture()]);
    assert_eq!(
        enriched.permission_issue.as_ref().and_then(|issue| issue.permission_id.as_deref()),
        Some("perm1")
    );
    let synthetic = &approvals[1];
    assert_eq!(synthetic.id, "issue:perm-key");
    assert_eq!(synthetic.status, "blocked");
    assert_eq!(synthetic.project_id, "proj");
    assert_eq!(synthetic.member_id.as_deref(), Some("m1"));
    assert_eq!(synthetic.pane_id, Some(9));
    assert_eq!(synthetic.command.as_deref(), Some("Bash tool"));
    assert_eq!(synthetic.risk, "high");
    assert_eq!(synthetic.source.as_deref(), Some("acp"));
    assert!(synthetic.is_recoverable());
    assert!(synthetic.needs_retry());
    assert_eq!(synthetic.delivery_reason().as_deref(), Some("no approval card"));
    assert_eq!(synthetic.delivery.as_ref().map(|delivery| delivery.state.as_str()), Some("unmanaged"));
    assert!(synthetic.permission_issue.is_some());
}

#[test]
fn default_recover_routes_synthetic_issue_and_decided_approval_to_their_endpoints() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn serve_one() -> (HubEndpoint, mpsc::Receiver<(String, serde_json::Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let route = line.split_whitespace().nth(1).unwrap().to_owned();
            let mut len = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            tx.send((route, serde_json::from_slice(&body).unwrap())).unwrap();
            let reply = r#"{"ok":true,"recovered":true,"outcome":"delivered","workspace_preserved":true}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
        });
        (endpoint, rx)
    }

    let (endpoint, requests) = serve_one();
    let synthetic = Approval {
        id: "issue:m1:perm1".to_owned(),
        project_id: "proj".to_owned(),
        member_id: Some("m1".to_owned()),
        permission_issue: Some(PermissionIssue {
            member_id: Some("m1".to_owned()),
            permission_id: Some("perm1".to_owned()),
            ..PermissionIssue::default()
        }),
        ..Approval::default()
    };
    let outcome = fetch::default_recover(&endpoint, "proj", &synthetic).unwrap();
    assert_eq!(outcome.resolution(), ApprovalRecoveryResolution::Delivered);
    let (route, body) = requests.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert_eq!(route, "/api/projects/proj/members/m1/permissions/recover");
    assert_eq!(
        body,
        serde_json::json!({"decided_by":"pebrel-app:recovery","permission_id":"perm1"})
    );

    let (endpoint, requests) = serve_one();
    let decided = Approval {
        id: "ap1".to_owned(),
        project_id: "proj".to_owned(),
        member_id: Some("m1".to_owned()),
        permission_issue: Some(PermissionIssue {
            member_id: Some("m1".to_owned()),
            permission_id: Some("perm1".to_owned()),
            approval_id: Some("ap1".to_owned()),
            ..PermissionIssue::default()
        }),
        ..Approval::default()
    };
    fetch::default_recover(&endpoint, "proj", &decided).unwrap();
    let (route, body) = requests.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert_eq!(route, "/api/approvals/proj/ap1/recover");
    assert_eq!(body, serde_json::json!({"decided_by":"pebrel-app:recovery"}));

    let missing_member = Approval {
        id: "issue:perm".to_owned(),
        ..Approval::default()
    };
    assert!(fetch::default_recover(&endpoint, "proj", &missing_member).is_err());
}

//! Direct chat, common approval settings, roster additions/adoptions and the
//! one-click approval decision guard.

use super::*;
use crate::teams::{ApprovalConfig, ApprovalConfigUpdate, ApprovalEscalation, NewTeamMember};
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
        TeamCli { id: "pi".into(), models: vec!["one".into(), "default".into()] },
        TeamCli { id: "custom".into(), models: (1..=6).map(|i| format!("model-{i}")).collect() },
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
        panel.send_thread_message_fn = Arc::new(move |project_id, thread_id, body, reply, files| {
            assert!(files.is_empty());
            assert!(reply.is_none());
            sink.lock().unwrap().push((
                project_id.to_owned(),
                thread_id.to_owned(),
                body.to_owned(),
            ));
            Ok(())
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
        panel.send_thread_message_fn = Arc::new(|_, _, _, _, _| Err("hub rejected chat".to_owned()));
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
    let mut snapshot_data = config_snapshot("manual", 120, false);
    snapshot_data.members.push(Member {
        id: "lead".to_owned(),
        role: "CEO".to_owned(),
        cli: "claude".to_owned(),
        model: "default".to_owned(),
        is_coordinator: true,
        state: "running".to_owned(),
        ..Member::default()
    });
    let base_config = snapshot_data.approval_config.clone();
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot_data, calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model_switches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model_sink = model_switches.clone();
    panel.update(window, |panel, _| {
        panel.update_approval_fn = approval_seam(base_config, recorded.clone());
        panel.switch_member_model_fn = Arc::new(move |project, member, cli, model, live| {
            model_sink.lock().unwrap().push((
                project.to_owned(),
                member.to_owned(),
                cli.to_owned(),
                model.to_owned(),
                live,
            ));
            Ok(crate::teams::MemberModelUpdateOutcome::HotSwitched)
        });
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

    assert!(window.debug_bounds("teams-settings-model-picker-m1").is_none());
    click_control(window, "teams-model-toggle");
    draw(window);
    assert!(window.debug_bounds("teams-dialog-scroll").unwrap().size.height <= px(560.));
    assert!(window.debug_bounds("teams-settings-model-locked-lead").is_none());
    assert!(window.debug_bounds("teams-settings-cli-picker-lead").is_none());
    assert!(window.debug_bounds("teams-settings-cli-picker-m1").is_none());
    assert!(window.debug_bounds("teams-channel-lead-pty").is_some());
    assert!(window.debug_bounds("teams-settings-model-picker-m1").is_some());
    let model_input = window.debug_bounds("teams-settings-model-input-m1").expect("m1 model input");
    window.simulate_click(model_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("gpt-5.4");
    draw(window);
    let apply = window.debug_bounds("teams-settings-model-apply-m1").expect("m1 apply");
    window.simulate_click(apply.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *model_switches.lock().unwrap(),
        vec![("proj".to_owned(), "m1".to_owned(), "".to_owned(), "gpt-5.4".to_owned(), true)]
    );
}

#[gpui::test]
fn settings_switches_cli_without_a_model_edit(cx: &mut TestAppContext) {
    check_settings_cli_switch(cx, true);
}

#[gpui::test]
fn settings_saves_offline_cli_with_new_model(cx: &mut TestAppContext) {
    check_settings_cli_switch(cx, false);
}

fn check_settings_cli_switch(cx: &mut TestAppContext, live: bool) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let mut data = config_snapshot("manual", 120, false);
    data.members[0].cli = "qodercli".into();
    data.members[0].model = if live { "default" } else { "old-model" }.into();
    data.members[0].state = if live { "idle" } else { "offline" }.into();
    let calls = Arc::new(AtomicUsize::new(0));
    let switches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = switches.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = counting_fetch(data, calls.clone());
        panel.switch_member_model_fn = Arc::new(move |project, member, cli, model, live| {
            sink.lock().unwrap().push(format!("{project}/{member}/{cli}/{model}/{live}"));
            Ok(if live {
                crate::teams::MemberModelUpdateOutcome::HotSwitched
            } else {
                crate::teams::MemberModelUpdateOutcome::SavedNextStart
            })
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    for selector in [
        "teams-settings-button",
        "teams-model-toggle",
        "teams-settings-model-apply-m1",
        "teams-settings-cli-picker-m1",
        "teams-settings-cli-picker-m1-option-pi",
    ] {
        click_control(window, selector);
        draw(window);
    }
    if !live {
        click_control(window, "teams-settings-model-input-m1");
        window.simulate_keystrokes("ctrl-a");
        window.simulate_input("new-model");
        draw(window);
    }
    click_control(window, "teams-settings-model-apply-m1");
    draw(window);
    let expected = if live { "proj/m1/pi/default/true" } else { "proj/m1/pi/new-model/false" };
    assert_eq!(*switches.lock().unwrap(), [expected]);
    panel.update(window, |panel, _| {
        let (ok, detail) = panel.settings_feedback.as_ref().unwrap();
        assert!(*ok && detail.contains("pi"));
        assert_eq!(detail.contains("下次上线生效"), !live);
    });
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(window.debug_bounds("teams-settings-feedback").is_some());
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
        panel.set_context(Some(9), None);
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
    for pane in ["teams-member-pane-picker-option-4", "teams-member-pane-picker-option-9"] {
        click_control(window, "teams-member-pane-picker");
        draw(window);
        click_control(window, pane);
        draw(window);
        assert!(window.debug_bounds("teams-member-pane-picker-checked").is_some());
    }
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
            Ok(())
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
    let before = window.debug_bounds("teams-model-toggle").unwrap();
    window.simulate_event(gpui::ScrollWheelEvent {
        position: scroll.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-600.))),
        touch_phase: gpui::TouchPhase::Moved,
        modifiers: Default::default(),
    });
    draw(window);
    assert!(window.debug_bounds("teams-model-toggle").unwrap().top() < before.top());
    // The opening animation may still move by a pixel. The same hit target must work.
    window.simulate_click(close.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-settings-dialog").is_none());
}

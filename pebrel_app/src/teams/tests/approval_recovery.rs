use super::*;
use super::super::{
    Approval, ApprovalDecisionOutcome, ApprovalDelivery, ApprovalRecoveryAction,
    ApprovalRecoveryOutcome, ApprovalRecoveryResolution, Member, PermissionIssue, TeamSnapshot,
};

fn recovery_action() -> ApprovalRecoveryAction {
    ApprovalRecoveryAction {
        action: "recover_approval".to_owned(),
        method: "POST".to_owned(),
        path: "/api/approvals/p/ap1/recover".to_owned(),
        label_zh: "重投决定".to_owned(),
    }
}

#[test]
fn decide_decodes_delivery_failure_and_legacy_success() {
    let (client, _) = client_with(ok_json(
        r#"{"ok":true,"approval":{"id":"ap1","project_id":"p","status":"allowed","member_id":"m1"},
        "delivered":false,
        "delivery":{"state":"delivery_failed","bound":true,"delivered":false,"attempts":2,
            "bind_attempts":1,"error":"ACP state missing","reason_zh":"权限交付失败",
            "recovery_actions":[{"action":"recover_approval","method":"POST",
                "path":"/api/approvals/p/ap1/recover","label_zh":"重投决定","body":{"x":1}}]},
        "delivery_error":"ACP state missing",
        "recovery_actions":[{"action":"recover_approval","method":"POST",
            "path":"/api/approvals/p/ap1/recover","label_zh":"重投决定"}]}"#,
    ));
    let outcome: ApprovalDecisionOutcome =
        client.decide("p", "ap1", ApprovalDecision::Allow, "ok").unwrap();
    assert!(outcome.requires_recovery());
    assert!(!outcome.delivered);
    let delivery = outcome.delivery.as_ref().expect("delivery");
    assert_eq!(delivery.state, "delivery_failed");
    assert_eq!(delivery.failure_reason().as_deref(), Some("权限交付失败"));
    assert_eq!(delivery.resolution(), Some(ApprovalRecoveryResolution::Blocked));
    assert_eq!(delivery.recovery_actions, vec![recovery_action()]);
    let fallback = Approval {
        id: "ap1".to_owned(),
        project_id: "p".to_owned(),
        project_name: "Project".to_owned(),
        member_id: Some("m1".to_owned()),
        pane_id: Some(7),
        command: Some("git push".to_owned()),
        risk: "high".to_owned(),
        status: "pending".to_owned(),
        ..Approval::default()
    };
    let merged =
        outcome.merged_approval(Some(&fallback), "p", "ap1", ApprovalDecision::Allow);
    assert_eq!(merged.status, "allowed");
    assert_eq!(merged.command.as_deref(), Some("git push"));
    assert_eq!(merged.member_id.as_deref(), Some("m1"));
    assert_eq!(merged.pane_id, Some(7));
    assert_eq!(merged.delivery.as_ref().map(|d| d.state.as_str()), Some("delivery_failed"));
    assert_eq!(merged.delivery_error.as_deref(), Some("ACP state missing"));
    assert_eq!(merged.recovery_actions, vec![recovery_action()]);
    assert!(merged.is_actionable());
    assert!(merged.needs_retry());
    assert_eq!(merged.delivery_reason().as_deref(), Some("权限交付失败"));

    let (client, _) = client_with(ok_json(r#"{"ok":true,"approval":{}}"#));
    let legacy: ApprovalDecisionOutcome =
        client.decide("p", "a", ApprovalDecision::Allow, "").unwrap();
    assert!(!legacy.requires_recovery());
    assert!(!legacy.has_delivery_info());

    let (client, _) = client_with(ok_json(
        r#"{"ok":true,"delivered":false,"delivery":{"state":"not_applicable"}}"#,
    ));
    let plain: ApprovalDecisionOutcome =
        client.decide("p", "a", ApprovalDecision::Deny, "").unwrap();
    assert!(plain.has_delivery_info());
    assert!(!plain.requires_recovery());
    assert_eq!(
        plain.delivery.and_then(|delivery| delivery.resolution()),
        Some(ApprovalRecoveryResolution::Converged)
    );

    let (client, _) = client_with(Ok(HttpResponse {
        status: 409,
        body: br#"{"error":"approval already decided differently"}"#.to_vec(),
    }));
    match client.decide("p", "a", ApprovalDecision::Allow, "") {
        Err(HubError::Rejected { status, message }) => {
            assert_eq!(status, 409);
            assert_eq!(message, "approval already decided differently");
        },
        other => panic!("unexpected decision result: {other:?}"),
    }
}

#[test]
fn actionable_approvals_merge_pending_and_recoverable_rows_once() {
    let (client, recorded) = scripted_client(vec![
        ok_json(
            r#"{"approvals":[
                {"id":"pending1","project_id":"p","status":"pending"},
                {"id":"pending2","project_id":"p","status":"pending"}
            ]}"#,
        ),
        ok_json(
            r#"{"approvals":[
                {"id":"pending1","project_id":"p","status":"pending"},
                {"id":"done","project_id":"p","status":"allowed","delivered":true,
                    "delivery":{"state":"delivered","delivered":true}},
                {"id":"na","project_id":"p","status":"allowed",
                    "delivery":{"state":"not_applicable"}},
                {"id":"blocked","project_id":"p","status":"allowed","delivered":false,
                    "delivery_error":"send failed",
                    "delivery":{"state":"delivery_failed","error":"send failed"}},
                {"id":"legacy","project_id":"p","status":"allowed"},
                {"id":"issue","project_id":"p","status":"allowed",
                    "permission_issue":{"blocked":true,"state":"delivery_failed",
                        "member_id":"m1","permission_id":"perm1"}},
                {"id":"pending2","project_id":"p","status":"allowed","delivery_error":"x"}
            ]}"#,
        ),
    ]);
    let approvals = client.list_actionable_approvals().unwrap();
    let ids: Vec<&str> = approvals.iter().map(|approval| approval.id.as_str()).collect();
    assert_eq!(ids, vec!["pending1", "pending2", "blocked", "issue"]);
    let requests = recorded.requests();
    assert_eq!(
        requests[0].1,
        "http://127.0.0.1:4318/api/approvals?status=pending"
    );
    assert_eq!(requests[1].1, "http://127.0.0.1:4318/api/approvals?status=all");

    let (client, _) = scripted_client(vec![
        ok_json(r#"{"approvals":[{"id":"pending1","project_id":"p","status":"pending"}]}"#),
        Err("recovery list unavailable".to_owned()),
    ]);
    let approvals = client.list_actionable_approvals().unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, "pending1");

    let (client, _) = client_with(ok_json(
        r#"{"approvals":[
            {"id":"done","project_id":"p","status":"allowed",
                "delivery":{"state":"delivered","delivered":true}},
            {"id":"blocked","project_id":"p","status":"allowed",
                "delivery":{"state":"bind_failed"}},
            {"id":"issue","project_id":"p","status":"allowed",
                "permission_issue":{"blocked":true}}
        ]}"#,
    ));
    let recoverable = client.list_recoverable_approvals().unwrap();
    let ids: Vec<&str> = recoverable.iter().map(|approval| approval.id.as_str()).collect();
    assert_eq!(ids, vec!["blocked", "issue"]);
}

#[test]
fn recover_approval_and_member_permission_post_recovery_contracts() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"approval":{"id":"ap/1","project_id":"p 1","status":"allowed"},
            "recovered":true,"outcome":"delivered","delivery":{"state":"delivered","delivered":true},
            "recovery_actions":[],"workspace_preserved":true,"member_id":"m1",
            "current_job_id":"job1","member_state":"running"}"#,
    ));
    let outcome: ApprovalRecoveryOutcome =
        client.recover_approval("p 1", "ap/1").unwrap();
    assert_eq!(outcome.resolution(), ApprovalRecoveryResolution::Delivered);
    assert!(outcome.workspace_preserved);
    assert_eq!(outcome.current_job_id.as_deref(), Some("job1"));
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/approvals/p%201/ap%2F1/recover"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body.expect("body")).unwrap(),
        serde_json::json!({"decided_by":"pebrel-app:recovery"})
    );

    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"member_id":"m1","session_id":"s2",
            "permissions":[
                {"member_id":"m1","permission_id":"perm1","state":"delivered",
                    "delivery":{"state":"delivered","delivered":true}}
            ],
            "issues":[],"recovery_actions":[],"workspace_preserved":true,
            "current_job_id":"job1","member_state":"running"}"#,
    ));
    let outcome: ApprovalRecoveryOutcome = client
        .recover_member_permission("p 1", "m/1", Some("perm1"), Some("ap1"))
        .unwrap();
    assert_eq!(outcome.resolution(), ApprovalRecoveryResolution::Delivered);
    assert!(outcome.issue_for(Some("perm1")).is_some());
    assert!(outcome.issue_for(Some("other")).is_none());
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/projects/p%201/members/m%2F1/permissions/recover"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body.expect("body")).unwrap(),
        serde_json::json!({
            "decided_by":"pebrel-app:recovery",
            "permission_id":"perm1",
            "approval_id":"ap1"
        })
    );

    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"member_id":"m1"}"#));
    let converged = client.recover_member_permission("p", "m1", None, None).unwrap();
    assert_eq!(converged.resolution(), ApprovalRecoveryResolution::Converged);
    let (_, _, body) = recorded.requests().remove(0);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body.expect("body")).unwrap(),
        serde_json::json!({"decided_by":"pebrel-app:recovery"})
    );

    let (client, _) = client_with(ok_json(
        r#"{"ok":true,"permissions":[{"member_id":"m1","permission_id":"perm1",
            "state":"delivery_failed","blocked":true,"error":"sid missing",
            "delivery":{"state":"delivery_failed","error":"sid missing"}}]}"#,
    ));
    let blocked = client.recover_member_permission("p", "m1", Some("perm1"), None).unwrap();
    assert_eq!(blocked.resolution(), ApprovalRecoveryResolution::Blocked);
    assert_eq!(blocked.error_message().as_deref(), Some("sid missing"));

    let (client, _) = client_with(Ok(HttpResponse {
        status: 404,
        body: br#"{"message":"session replaced"}"#.to_vec(),
    }));
    match client.recover_approval("p", "a") {
        Err(HubError::Rejected { status, message }) => {
            assert_eq!(status, 404);
            assert_eq!(message, "session replaced");
        },
        other => panic!("unexpected recovery result: {other:?}"),
    }
}

#[test]
fn snapshot_decodes_permission_issues_and_delivery_fields() {
    let snapshot: TeamSnapshot = serde_json::from_str(
        r#"{
            "members":[{"id":"m1","state":"running","waiting_permission":true,
                "permission_issues":[{"member_id":"m1","permission_id":"perm1",
                    "approval_id":"ap1","blocked":true,"state":"delivery_failed",
                    "reason_zh":"会话状态丢失","recovery_actions":[
                        {"action":"recover_member_permission","method":"POST",
                         "path":"/api/projects/p/members/m1/permissions/recover",
                         "label_zh":"重试恢复"}]}],
                "recovery_actions":[{"action":"recover_member_permission",
                    "method":"POST","path":"/r","label_zh":"重试恢复"}]}],
            "permission_issues":[{"member_id":"m1","key":"perm-key","permission_id":"perm1",
                "approval_id":"ap1","approval_status":"allowed","waiting_permission":true,
                "blocked":true,"state":"delivery_failed","tool_name":"Bash",
                "title":"git push","command":"git push","thread":"run1",
                "delivery":{"state":"delivery_failed","bound":false,"delivered":false,
                    "attempts":3,"bind_attempts":2,"last_error":"send failed",
                    "recovery_actions":[]}}],
            "waiting_permissions":[{"member_id":"m1","permission_id":"perm1"}]
        }"#,
    )
    .unwrap();
    let member: &Member = &snapshot.members[0];
    assert!(member.waiting_permission);
    assert_eq!(member.permission_issues[0].failure_reason().as_deref(), Some("会话状态丢失"));
    assert_eq!(member.recovery_actions.len(), 1);
    assert_eq!(snapshot.permission_issues.len(), 1);
    assert_eq!(snapshot.waiting_permissions.len(), 1);
    let issue = &snapshot.permission_issues[0];
    assert_eq!(issue.identifier(), "issue:perm-key");
    assert_eq!(issue.failure_reason().as_deref(), Some("send failed"));
    let unkeyed = PermissionIssue {
        member_id: Some("m1".to_owned()),
        permission_id: Some("perm2".to_owned()),
        ..PermissionIssue::default()
    };
    assert_eq!(unkeyed.identifier(), "issue:m1:perm2");
    let approval: Approval = serde_json::from_str(
        r#"{"id":"ap1","project_id":"p","status":"allowed","delivered":false,
            "delivery_error":"send failed",
            "delivery":{"state":"delivery_failed","bound":true,"delivered":false,
                "decision":"allowed","status":"allowed","attempts":2,"bind_attempts":1,
                "error":"send failed","reason_zh":"权限交付失败",
                "updated_at":"2026-12-18T10:00:00.000Z",
                "recovery_actions":[{"action":"recover_approval","method":"POST",
                    "path":"/api/approvals/p/ap1/recover","label_zh":"重投决定"}]},
            "recovery_actions":[{"action":"recover_approval","method":"POST",
                "path":"/api/approvals/p/ap1/recover","label_zh":"重投决定"}],
            "permission_issue":{"blocked":true,"permission_id":"perm1"}}"#,
    )
    .unwrap();
    assert!(approval.is_recoverable());
    assert!(approval.is_actionable());
    assert_eq!(approval.delivery_reason().as_deref(), Some("权限交付失败"));
    let delivery = approval.delivery.as_ref().unwrap();
    assert_eq!(delivery.attempts, 2);
    assert_eq!(delivery.updated_at.as_deref(), Some("2026-12-18T10:00:00.000Z"));
    assert_eq!(delivery.recovery_actions, vec![recovery_action()]);
}

#[test]
fn apply_recovery_updates_blocked_card_and_clears_on_convergence() {
    let mut approval = Approval {
        id: "ap1".to_owned(),
        project_id: "p".to_owned(),
        project_name: "Project".to_owned(),
        member_id: Some("m1".to_owned()),
        pane_id: Some(7),
        command: Some("git push".to_owned()),
        risk: "high".to_owned(),
        status: "allowed".to_owned(),
        permission_issue: Some(PermissionIssue {
            member_id: Some("m1".to_owned()),
            permission_id: Some("perm1".to_owned()),
            blocked: true,
            ..PermissionIssue::default()
        }),
        delivery: Some(ApprovalDelivery {
            state: "delivery_failed".to_owned(),
            error: Some("old error".to_owned()),
            ..ApprovalDelivery::default()
        }),
        ..Approval::default()
    };
    let blocked = ApprovalRecoveryOutcome {
        ok: true,
        workspace_preserved: true,
        permissions: vec![PermissionIssue {
            member_id: Some("m1".to_owned()),
            permission_id: Some("perm1".to_owned()),
            blocked: true,
            state: "bind_failed".to_owned(),
            error: Some("still broken".to_owned()),
            command: "git push".to_owned(),
            recovery_actions: vec![recovery_action()],
            delivery: Some(ApprovalDelivery {
                state: "bind_failed".to_owned(),
                error: Some("still broken".to_owned()),
                ..ApprovalDelivery::default()
            }),
            ..PermissionIssue::default()
        }],
        ..ApprovalRecoveryOutcome::default()
    };
    approval.apply_recovery(&blocked);
    assert_eq!(approval.delivery_error.as_deref(), Some("still broken"));
    assert_eq!(approval.delivery.as_ref().map(|d| d.state.as_str()), Some("bind_failed"));
    assert_eq!(approval.command.as_deref(), Some("git push"));
    assert_eq!(approval.member_id.as_deref(), Some("m1"));
    assert_eq!(approval.recovery_actions, vec![recovery_action()]);
    assert_eq!(approval.permission_issue.as_ref().map(|i| i.state.as_str()), Some("bind_failed"));

    let converged = ApprovalRecoveryOutcome {
        ok: true,
        outcome: Some("converged".to_owned()),
        ..ApprovalRecoveryOutcome::default()
    };
    approval.apply_recovery(&converged);
    assert!(approval.recovery_actions.is_empty());
    assert_eq!(approval.command.as_deref(), Some("git push"));
}

#[test]
fn recovery_outcome_resolution_handles_unavailable_and_awaiting_decision() {
    let unavailable = ApprovalRecoveryOutcome {
        ok: true,
        outcome: Some("unavailable".to_owned()),
        reason_zh: Some("成员未启动".to_owned()),
        ..ApprovalRecoveryOutcome::default()
    };
    assert_eq!(unavailable.resolution(), ApprovalRecoveryResolution::Blocked);
    assert_eq!(unavailable.error_message().as_deref(), Some("成员未启动"));

    let awaiting = ApprovalRecoveryOutcome {
        ok: true,
        delivery: Some(ApprovalDelivery {
            state: "awaiting_decision".to_owned(),
            ..ApprovalDelivery::default()
        }),
        ..ApprovalRecoveryOutcome::default()
    };
    assert_eq!(awaiting.resolution(), ApprovalRecoveryResolution::AwaitingDecision);

    let failed = ApprovalRecoveryOutcome::default();
    assert_eq!(failed.resolution(), ApprovalRecoveryResolution::Blocked);
}

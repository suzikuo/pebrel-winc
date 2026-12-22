//! WSL Teams panel tests: hub-side path matching (`wslPathKey` mirror), the
//! 9P-unreachable report fallback and the runtime badge. Split out of
//! `../mod.rs` by responsibility so each file stays inside the line budget.

use super::*;
use super::super::{OpenDocumentRequested, fetch};
use super::super::route::{
    PaneOwnerSnapshot, RootHealth, RootHealthMap, RouteInput, RouteOutcome, RouteSource,
    select_terminal_project,
};
use crate::teams::{ProjectSummary, ReportFile, ReportRun};
use gpui::{Modifiers, TestAppContext};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

/// A WSL project as the hub reports it: canonical `\\wsl.localhost\<distro>\…`
/// roots, `runtime == "wsl"`, and the distro name.
fn wsl_project(id: &str, roots: &[&str]) -> ProjectSummary {
    let mut project = ProjectSummary::default();
    project.id = id.to_owned();
    project.name = id.to_owned();
    project.root = roots[0].to_owned();
    project.roots = roots.iter().map(|root| (*root).to_owned()).collect();
    project.runtime = Some("wsl".to_owned());
    project.wsl_distro = Some("Ubuntu".to_owned());
    project
}

#[test]
fn pane_binding_beats_another_projects_worktree_group_and_root() {
    let projects = serde_json::from_str::<Vec<ProjectSummary>>(r#"[
        {"id":"other","group":"other","root":"/repo","state":"running","member_bindings":[{"worktree":"/repo/wt"}]},
        {"id":"owner","state":"running","member_bindings":[{"pane_id":42}]}
    ]"#).unwrap();
    let route = RouteInput {
        cwd: Some(Path::new("/repo/wt/src")),
        pane_id: Some(42),
        pane_instance: None,
        group: Some("other"),
        explicit_project_id: None,
        pane_snapshot: None,
        projects: &projects,
        hub_matches: &[],
        health: &RootHealthMap::default(),
        now: Instant::now(),
    };
    assert_eq!(
        select_terminal_project(&route),
        RouteOutcome::Selected {
            project_id: "owner".to_owned(),
            source: RouteSource::PaneBinding,
        }
    );
}

#[test]
fn worktree_matches_whole_components_then_falls_back_to_roots_and_group() {
    let projects = serde_json::from_str::<Vec<ProjectSummary>>(r#"[
        {"id":"repo","root":"/repo","state":"idle"},
        {"id":"group","group":"dev","root":"/group","state":"running"},
        {"id":"owner","member_bindings":[{"worktree":"/repo/wt"}]}
    ]"#).unwrap();
    let mut health = RootHealthMap::default();
    health.insert("/group", RootHealth::Valid);
    let mut route = RouteInput {
        cwd: Some(Path::new("/repo/wt/src")),
        pane_id: None,
        pane_instance: None,
        group: Some("dev"),
        explicit_project_id: None,
        pane_snapshot: None,
        projects: &projects,
        hub_matches: &[],
        health: &health,
        now: Instant::now(),
    };
    assert_eq!(
        select_terminal_project(&route),
        RouteOutcome::Selected {
            project_id: "owner".to_owned(),
            source: RouteSource::MemberWorktree,
        }
    );
    // A sibling directory is outside the worktree but still inside `/repo`.
    route.cwd = Some(Path::new("/repo/wt2"));
    assert_eq!(
        select_terminal_project(&route),
        RouteOutcome::Selected {
            project_id: "repo".to_owned(),
            source: RouteSource::ProjectRoot,
        }
    );
    // No path candidate: the unique running valid group team is used.
    route.cwd = Some(Path::new("/elsewhere"));
    assert_eq!(
        select_terminal_project(&route),
        RouteOutcome::Selected {
            project_id: "group".to_owned(),
            source: RouteSource::GroupFallback,
        }
    );
    route.group = None;
    assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
}

#[test]
fn previous_pane_owner_is_only_used_for_legacy_summaries() {
    let mut projects = [wsl_project("owner", &["/repo"])];
    let now = Instant::now();
    let instance = gpui::EntityId::from(1);
    let snapshot = PaneOwnerSnapshot {
        project_id: "owner".to_owned(),
        pane_id: 42,
        pane_instance: instance,
        captured_at: now,
    };
    let route = RouteInput {
        cwd: Some(Path::new("/elsewhere")),
        pane_id: Some(42),
        pane_instance: Some(instance),
        group: None,
        explicit_project_id: None,
        pane_snapshot: Some(&snapshot),
        projects: &projects,
        hub_matches: &[],
        health: &RootHealthMap::default(),
        now,
    };
    assert_eq!(
        select_terminal_project(&route),
        RouteOutcome::Selected {
            project_id: "owner".to_owned(),
            source: RouteSource::PaneSnapshot,
        }
    );
    drop(route);
    projects[0].member_bindings = Some(Vec::new());
    let route = RouteInput {
        cwd: Some(Path::new("/elsewhere")),
        pane_id: Some(42),
        pane_instance: Some(instance),
        group: None,
        explicit_project_id: None,
        pane_snapshot: Some(&snapshot),
        projects: &projects,
        hub_matches: &[],
        health: &RootHealthMap::default(),
        now,
    };
    assert_eq!(select_terminal_project(&route), RouteOutcome::Unresolved);
}

fn root_hit(cwd: &str, project: &ProjectSummary) -> bool {
    fetch::match_project_roots(Path::new(cwd), project).is_some()
}

#[test]
fn wsl_roots_match_like_the_hub_path_key() {
    let app = wsl_project("app", &["\\\\wsl.localhost\\Ubuntu\\home\\a\\app"]);

    // distro is case-insensitive, guest path is not.
    assert!(root_hit("\\\\wsl.localhost\\ubuntu\\home\\a\\app\\src", &app));
    assert!(root_hit("\\\\wsl.localhost\\UBUNTU\\home\\a\\app", &app));
    assert!(!root_hit("\\\\wsl.localhost\\Ubuntu\\home\\a\\App", &app));

    // both UNC spellings reach the same project.
    assert!(root_hit("\\\\wsl$\\Ubuntu\\home\\a\\app\\docs", &app));

    // another distro must never borrow the team.
    let other = wsl_project("other", &["\\\\wsl.localhost\\Ubuntu-24.04\\home\\a\\app"]);
    assert!(!root_hit("\\\\wsl.localhost\\Ubuntu-22.04\\home\\a\\app", &other));
    assert!(root_hit("\\\\wsl.localhost\\Ubuntu-24.04\\home\\a\\app", &other));

    // Windows drive paths never match a WSL root, and vice versa.
    assert!(!root_hit("F:\\MyProjects\\app", &app));
    assert!(!root_hit("\\\\wsl.localhost\\Ubuntu\\home\\a\\app", &project("win", "F:\\app")));

    // sibling names are not prefixes; only whole segments count.
    assert!(!root_hit("\\\\wsl.localhost\\Ubuntu\\home\\a\\app2", &app));
}

#[test]
fn worktree_tabs_keep_matching_the_main_project() {
    let app = wsl_project("app", &["\\\\wsl.localhost\\Ubuntu\\home\\a\\app"]);
    for cwd in [
        "\\\\wsl.localhost\\Ubuntu\\home\\a\\app-worktrees\\dev",
        "\\\\wsl.localhost\\Ubuntu\\home\\a\\app-worktrees\\dev\\src\\main.rs",
        "\\\\wsl.localhost\\Ubuntu\\home\\a\\app-wt\\qa",
        "\\\\wsl.localhost\\Ubuntu\\home\\a\\app-wt\\qa\\tests",
    ] {
        assert!(root_hit(cwd, &app), "{cwd} must stay bound to the main repo");
    }
    // A worktree of a different repo still misses.
    assert!(!root_hit("\\\\wsl.localhost\\Ubuntu\\home\\a\\other-worktrees\\dev", &app));

    // The matched root reported back is the main repo, not the worktree.
    assert_eq!(
        fetch::match_project_roots(
            Path::new("\\\\wsl.localhost\\Ubuntu\\home\\a\\app-worktrees\\dev"),
            &app
        )
        .map(|(root, _)| root),
        Some("\\\\wsl.localhost\\Ubuntu\\home\\a\\app".to_owned())
    );
}

#[test]
fn windows_local_matching_is_unchanged_and_mnt_maps_to_the_host_drive() {
    let windows = project("win", "F:\\MyProjects\\Orch");
    assert!(root_hit("F:\\MyProjects\\Orch\\src\\main.rs", &windows));
    assert!(root_hit("f:/myprojects/orch", &windows));
    assert!(!root_hit("F:\\MyProjects\\Other", &windows));
    // A WSL tab sitting in `/mnt/f/...` is really the Windows drive.
    assert!(root_hit("/mnt/f/MyProjects/Orch/src", &windows));
    // POSIX roots keep working for hub payloads without a runtime.
    let posix = project("posix", "/srv/app");
    assert!(root_hit("/srv/app/logs", &posix));
    assert!(!root_hit("/srv/application", &posix));
}

#[test]
fn unreachable_wsl_roots_match_without_any_filesystem_probe() {
    // 9P is down on this machine class: the path exists in no sense at all.
    let root = "\\\\wsl.localhost\\Ubuntu\\home\\relay\\app";
    assert!(!Path::new(root).exists(), "fixture must stay unreachable");
    let app = wsl_project("app", &[root]);
    let cwd = "\\\\wsl.localhost\\Ubuntu\\home\\relay\\app\\crates\\core";
    assert!(root_hit(cwd, &app), "matching is pure string work, never a stat");
}

#[test]
fn multi_root_projects_pick_the_specific_second_root() {
    let multi = wsl_project(
        "app",
        &[
            "\\\\wsl.localhost\\Ubuntu\\home\\a\\app",
            "\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\libs\\shared",
        ],
    );
    let matched = fetch::match_project_roots(
        Path::new("\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\libs\\shared\\src"),
        &multi,
    )
    .map(|(root, _)| root);
    assert_eq!(
        matched,
        Some("\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\libs\\shared".to_owned())
    );
    // Older hubs send no `roots` at all: `root` alone still binds.
    let mut legacy = project("legacy", "\\\\wsl.localhost\\Ubuntu\\home\\a\\app");
    legacy.runtime = Some("wsl".to_owned());
    assert!(root_hit("\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\src", &legacy));
}

/// A WSL report whose `host_path` sits behind an unreachable 9P redirect is
/// read through the hub and shown as a read-only preview instead of failing.
#[gpui::test]
fn wsl_report_falls_back_to_the_hub_read_only_preview(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let calls = Arc::new(AtomicUsize::new(0));
    let runs = vec![ReportRun {
        run_id: "run1".to_owned(),
        reports: vec![ReportFile {
            name: "report-final.md".to_owned(),
            size: 10,
            mtime: None,
            path: "/home/a/app/.agent-bus/v2/runs/run1/report-final.md".to_owned(),
            host_path: Some(
                "\\\\wsl.localhost\\Ubuntu\\home\\a\\app-worktrees\\dev\\.agent-bus\\report-final.md"
                    .to_owned(),
            ),
        }],
    }];
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(runs, calls.clone());
        let asked = asked.clone();
        panel.report_content_fn = Arc::new(move |project, run, name| {
            asked.lock().unwrap().push((
                project.to_owned(),
                run.to_owned(),
                name.to_owned(),
            ));
            Ok("# Dev report\nbody".to_owned())
        });
    });
    let opened = Rc::new(RefCell::new(Vec::new()));
    let sink = opened.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &OpenDocumentRequested, _| {
            sink.borrow_mut().push(event.path.clone());
        })
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let reports = window.debug_bounds("teams-segment-reports").unwrap();
    window.simulate_click(reports.center(), Modifiers::default());
    draw(window);
    let row = window.debug_bounds("teams-report-0-0").expect("report row");
    window.simulate_click(row.center(), Modifiers::default());
    draw(window);

    assert!(opened.borrow().is_empty(), "an unreachable 9P path must not open a native tab");
    assert!(window.debug_bounds("teams-report-preview").is_some(), "preview must render");
    assert!(window.debug_bounds("teams-report-preview-proxy").is_some(), "badge must name the hub");
    assert_eq!(
        *asked.lock().unwrap(),
        vec![("proj".to_owned(), "run1".to_owned(), "report-final.md".to_owned())]
    );
    let preview = panel
        .read_with(window, |panel, _| {
            panel.report_preview.as_ref().map(|preview| {
                (preview.title.clone(), preview.body.clone(), preview.error.clone())
            })
        })
        .expect("preview state");
    assert_eq!(preview.0, "report-final.md");
    assert!(preview.1.contains("Dev report"));
    assert_eq!(preview.2, None);

    // Closing returns to the normal panel body.
    let close = window.debug_bounds("teams-report-preview-close").unwrap();
    window.simulate_click(close.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-report-preview").is_none());
}

/// The hub read itself failing still shows a preview with an explicit error
/// instead of an empty panel.
#[gpui::test]
fn wsl_report_preview_reports_hub_failures(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let runs = vec![ReportRun {
        run_id: "run1".to_owned(),
        reports: vec![ReportFile {
            name: "qa.md".to_owned(),
            size: 1,
            mtime: None,
            path: "/home/a/app/qa.md".to_owned(),
            host_path: Some("\\\\wsl.localhost\\Ubuntu\\home\\a\\none\\qa.md".to_owned()),
        }],
    }];
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(runs, Arc::new(AtomicUsize::new(0)));
        panel.report_content_fn = Arc::new(|_, _, _| Err("hub returned HTTP 503".to_owned()));
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let reports = window.debug_bounds("teams-segment-reports").unwrap();
    window.simulate_click(reports.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-report-0-0").is_none());
    let internal = window.debug_bounds("teams-internal-0").expect("internal documents");
    window.simulate_click(internal.center(), Modifiers::default());
    draw(window);
    let row = window.debug_bounds("teams-report-0-0").unwrap();
    window.simulate_click(row.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-report-preview-error").is_some());
    let error = panel
        .read_with(window, |panel, _| {
            panel.report_preview.as_ref().and_then(|preview| preview.error.clone())
        })
        .expect("preview error");
    assert!(error.contains("503"), "unexpected error text: {error}");
}

/// WSL teams are labelled in the hero card so a side-by-side window pair reads
/// at a glance; a hub without `runtime` renders no badge at all.
#[gpui::test]
fn hero_card_labels_wsl_teams_with_the_distro(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut value = snapshot();
    if let Some(project) = value.project.as_mut() {
        project.runtime = Some("wsl".to_owned());
        project.wsl_distro = Some("Ubuntu-24.04".to_owned());
        project.roots = vec!["\\\\wsl.localhost\\Ubuntu-24.04\\home\\a\\app".to_owned()];
    }
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(value));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-runtime-badge").is_some());

    // Local (or pre-routing hub) project: no runtime, no badge.
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-runtime-badge").is_none());
}

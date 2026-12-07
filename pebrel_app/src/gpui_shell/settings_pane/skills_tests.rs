//! Skills page: injected scan/sync roots, official ordering and row actions.

use super::skills::{feedback_for_sync, sort_skills, sync_key, ScannedSkills, SyncFeedback};
use super::*;
use crate::skills::{SkillCli, SkillSource, SkillSummary, SyncOutcome};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

fn skill(id: &str, name: &str, path: std::path::PathBuf, official: bool) -> SkillSummary {
    SkillSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        description: format!("{name} description"),
        path,
        modified: None,
        official,
        source: SkillSource::Agents,
    }
}

fn scan(
    skills: Vec<SkillSummary>,
    targets: Vec<(SkillCli, std::path::PathBuf)>,
) -> ScannedSkills {
    ScannedSkills { skills, warnings: Vec::new(), targets }
}

fn open(
    cx: &mut TestAppContext,
    report: ScannedSkills,
    calls: Arc<AtomicUsize>,
    targets: Vec<(SkillCli, std::path::PathBuf)>,
) -> (Entity<SettingsPane>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(crate::gpui_shell::config::Settings::load(ThemeName::Nord));
    });
    let mut pane = None;
    let (_, window) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| SettingsPane::new(window, cx));
        view.update(cx, |pane, _| {
            pane.active_section = SKILLS_SECTION;
            pane.skills.scan = Arc::new(move || report.clone());
            pane.skills.sync = Arc::new(move |_source, _root| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(SyncOutcome::Copied)
            });
            pane.skills.targets = targets;
            // Never let the page probe the real hub during tests.
            pane.skills.hub_checked = true;
            pane.skills.hub_url = Some("http://127.0.0.1:4318".to_owned());
        });
        pane = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    window.simulate_resize(size(px(1200.0), px(1200.0)));
    window.run_until_parked();
    (pane.unwrap(), window)
}

fn redraw(window: &mut VisualTestContext) {
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

#[test]
fn official_skills_sort_first_and_sync_feedback_maps_outcomes() {
    let root = tempfile::tempdir().unwrap();
    let mut skills = vec![
        skill("alpha", "Alpha", root.path().join("alpha").join("SKILL.md"), false),
        skill("zeta", "Zeta", root.path().join("zeta").join("SKILL.md"), true),
    ];
    sort_skills(&mut skills);
    assert_eq!(skills[0].id, "zeta");
    assert_eq!(skills[1].id, "alpha");

    let target = std::path::PathBuf::from("/tmp/target");
    assert_eq!(
        feedback_for_sync(Ok(SyncOutcome::Copied), &target),
        SyncFeedback::Copied { target: target.display().to_string() }
    );
    let backup = target.join(".pebrel-backups/zeta-1");
    assert_eq!(
        feedback_for_sync(Ok(SyncOutcome::BackedUp { backup: backup.clone() }), &target),
        SyncFeedback::BackedUp {
            target: target.display().to_string(),
            backup: backup.display().to_string(),
        }
    );
    assert_eq!(
        feedback_for_sync(Err("boom".to_owned()), &target),
        SyncFeedback::Failed("boom".to_owned())
    );
    assert_eq!(sync_key("zeta", SkillCli::Claude), "zeta:Claude");
}

#[gpui::test]
fn skills_page_lists_official_first_and_syncs_parent_dir_into_cli_root(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let claude = root.path().join("claude-skills");
    std::fs::create_dir_all(&claude).unwrap();
    // Real scan shape: `path` points at `<skill-dir>/SKILL.md`, not the dir.
    let official_dir = root.path().join("zeta");
    std::fs::create_dir_all(&official_dir).unwrap();
    std::fs::write(official_dir.join("SKILL.md"), "---\nname: Zeta\n---\n").unwrap();
    let alpha_dir = root.path().join("alpha");
    std::fs::create_dir_all(&alpha_dir).unwrap();
    std::fs::write(alpha_dir.join("SKILL.md"), "---\nname: Alpha\n---\n").unwrap();
    let alph = skill("alpha", "Alpha", alpha_dir.join("SKILL.md"), false);
    let zet = skill("zeta", "Zeta", official_dir.join("SKILL.md"), true);
    let calls = Arc::new(AtomicUsize::new(0));
    let (pane, window) = open(
        cx,
        scan(vec![alph, zet], vec![(SkillCli::Claude, claude.clone())]),
        calls.clone(),
        vec![(SkillCli::Claude, claude.clone())],
    );
    redraw(window);
    assert!(window.debug_bounds("skills-page").is_some());
    assert!(window.debug_bounds("skill-row-alpha").is_some());
    assert!(window.debug_bounds("skill-row-zeta").is_some());
    assert!(window.debug_bounds("skill-open-md-zeta").is_some());
    assert!(window.debug_bounds("skill-sync-alpha-Claude").is_some());
    pane.read_with(window, |pane, _| {
        assert_eq!(pane.skills.skills[0].id, "zeta", "official skills stay on top");
    });

    // Replace the fake sync with the real one, recording the source it receives.
    let sources: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    pane.update(window, |pane, _| {
        let sources = sources.clone();
        pane.skills.sync = Arc::new(move |source, target_root| {
            sources.lock().unwrap().push(source.to_path_buf());
            crate::skills::sync_skill(source, target_root).map_err(|error| format!("{error:?}"))
        });
    });

    let bounds = window.debug_bounds("skill-sync-zeta-Claude").unwrap();
    window.simulate_click(bounds.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(sources.lock().unwrap().as_slice(), &[official_dir.clone()]);
    assert!(
        claude.join("zeta").join("SKILL.md").is_file(),
        "sync copies the skill directory into the CLI root"
    );
    pane.read_with(window, |pane, _| {
        assert!(matches!(
            pane.skills.feedback_for("zeta:Claude"),
            Some(SyncFeedback::Copied { .. })
        ));
    });
    redraw(window);
    assert!(window.debug_bounds("skill-sync-feedback").is_some());
}

#[gpui::test]
fn skills_page_hides_sync_without_cli_roots_and_shows_empty_state(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let alpha_dir = root.path().join("alpha");
    std::fs::create_dir_all(&alpha_dir).unwrap();
    std::fs::write(alpha_dir.join("SKILL.md"), "---\nname: Alpha\n---\n").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (pane, window) = open(
        cx,
        scan(
            vec![skill("alpha", "Alpha", alpha_dir.join("SKILL.md"), false)],
            Vec::new(),
        ),
        calls,
        Vec::new(),
    );
    redraw(window);
    assert!(window.debug_bounds("skill-sync-alpha-Claude").is_none());
    assert!(window.debug_bounds("skill-sync-alpha-Codex").is_none());
    assert!(pane.read_with(window, |pane, _| pane.skills.skills.len()) == 1);

    pane.update(window, |pane, cx| {
        pane.skills.loaded = false;
        pane.skills.scan = Arc::new(|| ScannedSkills {
            skills: Vec::new(),
            warnings: Vec::new(),
            targets: Vec::new(),
        });
        pane.refresh_skills(cx);
    });
    window.run_until_parked();
    redraw(window);
    assert!(window.debug_bounds("skills-empty").is_some());
}

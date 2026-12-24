use super::*;
use crate::gpui_shell::terminal::view::TerminalLaunch;
use crate::gpui_shell::workspace::teams_panel::TeamContext;
use std::collections::HashMap;

fn team(id: &str, root: &str, runtime: Option<&str>, distro: Option<&str>) -> TeamContext {
    TeamContext {
        id: id.into(),
        root: root.into(),
        runtime: runtime.map(str::to_owned),
        wsl_distro: distro.map(str::to_owned),
    }
}

fn local_launch(launch: TerminalLaunch) -> (Option<std::path::PathBuf>, Option<(String, Vec<String>)>) {
    let TerminalLaunch::Local { cwd, shell, .. } = launch else {
        panic!("team scratch terminal must launch a local shell");
    };
    (cwd, shell.map(|shell| (shell.program().to_owned(), shell.args().to_vec())))
}

#[test]
fn wsl_team_scratch_terminal_uses_the_team_distro_and_guest_directory() {
    let wsl = team("team-wsl", r"\\wsl.localhost\Ubuntu\home\me\repo\", Some("wsl"), Some("Ubuntu"));
    let (cwd, shell) = local_launch(scratch_team_launch(&wsl, true));
    assert!(cwd.is_none());
    let (program, args) = shell.unwrap();
    assert_eq!(program, "wsl.exe");
    assert_eq!(args, ["--distribution", "Ubuntu", "--cd", "/home/me/repo"]);

    let (_, shell) = local_launch(scratch_team_launch(&wsl, false));
    let (_, args) = shell.unwrap();
    assert_eq!(args, ["--distribution", "Ubuntu", "--cd", "~"]);
}

#[cfg(windows)]
#[test]
fn local_team_scratch_terminal_uses_the_default_shell_and_team_root() {
    let local = team("team-local", r"C:\work\repo", None, None);
    let (cwd, shell) = local_launch(scratch_team_launch(&local, true));
    assert_eq!(cwd, Some(std::path::PathBuf::from(r"C:\work\repo")));
    let expected = crate::shell_detect::resolve_id(&crate::platform::shell::default_shell_id())
        .map(|shell| shell.shell().program().to_owned());
    assert_eq!(shell.map(|(program, _)| program), expected);

    let (cwd, _) = local_launch(scratch_team_launch(&local, false));
    assert!(cwd.is_none());

    let invalid = team("team-invalid", "relative/repo", None, None);
    let (cwd, _) = local_launch(scratch_team_launch(&invalid, true));
    assert!(cwd.is_none());
}

#[test]
fn team_scratch_owners_are_isolated_from_each_other_and_from_terminal_tabs() {
    let a = ScratchOwner::Team("team-a".into());
    let b = ScratchOwner::Team("team-b".into());
    let tab = ScratchOwner::Tab(TabId("team-a".into()));
    let mut panels = HashMap::new();
    for owner in [&a, &b, &tab] {
        panels.insert(owner.clone(), 1u8);
    }
    assert_eq!(panels.len(), 3);
    assert!(panels.contains_key(&a));
    assert!(panels.contains_key(&b));
    assert!(panels.contains_key(&tab));
    assert_eq!(a, ScratchOwner::Team("team-a".into()));
    assert_ne!(a, tab);
}

#[test]
fn scratch_cleanup_keeps_every_known_team_and_only_live_terminal_tabs() {
    let scope: HashSet<String> = ["team-a", "team-b"].into_iter().map(str::to_owned).collect();
    let tabs = vec![TabId("tab-live".into())];
    let alive = |owner: &ScratchOwner, team_scope: Option<&HashSet<String>>| {
        scratch_owner_alive(owner, |id| tabs.contains(id), team_scope)
    };

    assert!(alive(&ScratchOwner::Team("team-a".into()), Some(&scope)));
    assert!(alive(&ScratchOwner::Team("team-b".into()), Some(&scope)));
    assert!(!alive(&ScratchOwner::Team("team-gone".into()), Some(&scope)));
    assert!(alive(&ScratchOwner::Team("team-gone".into()), None));
    assert!(alive(&ScratchOwner::Tab(TabId("tab-live".into())), Some(&scope)));
    assert!(!alive(&ScratchOwner::Tab(TabId("tab-closed".into())), Some(&scope)));
    assert!(!alive(&ScratchOwner::Tab(TabId("team-a".into())), Some(&scope)));
    assert!(alive(&ScratchOwner::Tab(TabId("tab-live".into())), Some(&HashSet::new())));
}

#[test]
fn switching_teams_uses_distinct_scratch_owner_keys() {
    let first = ScratchOwner::Team(team("team-a", r"C:\work\a", None, None).id);
    let second = ScratchOwner::Team(team("team-b", r"C:\work\b", None, None).id);
    let mut panels = HashMap::new();
    panels.insert(first.clone(), "a");
    panels.insert(second.clone(), "b");
    assert_eq!(panels.get(&first), Some(&"a"));
    assert_eq!(panels.get(&second), Some(&"b"));
}

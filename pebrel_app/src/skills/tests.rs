use std::path::Path;

use super::{
    Frontmatter, ScanReport, SkillCli, SkillError, SkillSource, SyncOutcome, default_skill_roots,
    parse_frontmatter, scan_skills, sync_skill,
};

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    std::fs::write(path, contents).expect("write file");
}

fn find<'a>(report: &'a ScanReport, id: &str) -> Option<&'a super::SkillSummary> {
    report.skills.iter().find(|skill| skill.id == id)
}

#[test]
fn default_roots_only_include_existing_cli_dirs() {
    let home = tempfile::tempdir().expect("home");
    let roots = default_skill_roots(home.path());
    assert_eq!(roots.primary, home.path().join(".agents").join("skills"));
    assert!(roots.optional.is_empty());

    std::fs::create_dir_all(home.path().join(".claude").join("skills")).expect("claude");
    let roots = default_skill_roots(home.path());
    assert_eq!(roots.optional.len(), 1);
    assert_eq!(roots.optional[0].0, SkillCli::Claude);

    std::fs::create_dir_all(home.path().join(".codex").join("skills")).expect("codex");
    let roots = default_skill_roots(home.path());
    assert_eq!(roots.optional.len(), 2);
    assert_eq!(roots.optional[0].0, SkillCli::Claude);
    assert_eq!(roots.optional[1].0, SkillCli::Codex);
}

#[test]
fn frontmatter_parses_standard_document() {
    let frontmatter =
        parse_frontmatter("---\nname: demo\ndescription: Does demo things\n---\n# Body\n");
    assert_eq!(frontmatter.name.as_deref(), Some("demo"));
    assert_eq!(frontmatter.description.as_deref(), Some("Does demo things"));

    let crlf = parse_frontmatter("---\r\nname: crlf\r\ndescription: Windows\r\n---\r\n");
    assert_eq!(crlf.name.as_deref(), Some("crlf"));
    assert_eq!(crlf.description.as_deref(), Some("Windows"));
}

#[test]
fn frontmatter_without_delimiters_is_empty() {
    assert_eq!(
        parse_frontmatter("name: demo\ndescription: nope"),
        Frontmatter { name: None, description: None }
    );
    assert_eq!(
        parse_frontmatter("---\nname: unterminated"),
        Frontmatter { name: None, description: None }
    );
}

#[test]
fn frontmatter_tolerates_colons_and_unknown_fields() {
    let colon = parse_frontmatter(
        "---\nname: demo\ndescription: Use when: the build breaks\n---\n",
    );
    assert_eq!(colon.name.as_deref(), Some("demo"));
    assert_eq!(colon.description.as_deref(), Some("Use when: the build breaks"));

    let unknown = parse_frontmatter(
        "---\nname: demo\ndescription: Known\nlicense: MIT\nmetadata:\n  owner: x\n---\n",
    );
    assert_eq!(unknown.name.as_deref(), Some("demo"));
    assert_eq!(unknown.description.as_deref(), Some("Known"));

    let quoted = parse_frontmatter("---\nname: \"quoted\"\ndescription: 'single'\n---\n");
    assert_eq!(quoted.name.as_deref(), Some("quoted"));
    assert_eq!(quoted.description.as_deref(), Some("single"));
}

#[test]
fn scan_reports_skills_and_skips_missing_or_symlinked_directories() {
    let home = tempfile::tempdir().expect("home");
    let skills = home.path().join(".agents").join("skills");
    write(
        &skills.join("pebrel-runtime").join("SKILL.md"),
        "---\nname: Pebrel Runtime\ndescription: Runtime bridge\n---\n# Body\n",
    );
    write(&skills.join("custom-tool").join("SKILL.md"), "# No frontmatter\n");
    write(&skills.join("no-skill-file").join("README.md"), "ignored\n");

    let external = home.path().join("external-skill");
    write(&external.join("SKILL.md"), "---\nname: External\n---\n");
    let linked = skills.join("linked-skill");
    if try_symlink_dir(&external, &linked) {
        let report = scan_skills(&default_skill_roots(home.path()));
        assert!(find(&report, "linked-skill").is_none(), "symlinked skill must be skipped");
    }

    let report = scan_skills(&default_skill_roots(home.path()));
    assert_eq!(report.skills.len(), 2, "only directories with SKILL.md are skills");
    let official = find(&report, "pebrel-runtime").expect("official skill");
    assert!(official.official);
    assert_eq!(official.name, "Pebrel Runtime");
    assert_eq!(official.description, "Runtime bridge");
    assert_eq!(official.source, SkillSource::Agents);
    assert!(official.path.ends_with("SKILL.md"));
    assert!(official.modified.is_some());

    let custom = find(&report, "custom-tool").expect("custom skill");
    assert!(!custom.official);
    assert_eq!(custom.name, "custom-tool");
    assert_eq!(custom.description, "");
}

#[test]
fn scan_marks_optional_cli_sources() {
    let home = tempfile::tempdir().expect("home");
    write(
        &home.path().join(".claude").join("skills").join("claude-skill").join("SKILL.md"),
        "---\nname: Claude Skill\n---\n",
    );
    write(
        &home.path().join(".codex").join("skills").join("codex-skill").join("SKILL.md"),
        "---\nname: Codex Skill\n---\n",
    );

    let report = scan_skills(&default_skill_roots(home.path()));
    assert_eq!(find(&report, "claude-skill").expect("claude").source, SkillSource::Claude);
    assert_eq!(find(&report, "codex-skill").expect("codex").source, SkillSource::Codex);
    assert!(report.warnings.is_empty(), "missing primary root is not a warning: {:?}", report.warnings);
}

#[test]
fn sync_copies_unchanged_and_backs_up_conflicts() {
    let temp = tempfile::tempdir().expect("temp");
    let source = temp.path().join("src").join("demo-skill");
    write(&source.join("SKILL.md"), "---\nname: Demo\n---\nversion one\n");
    write(&source.join("agents").join("openai.yaml"), "meta: one\n");
    let target_root = temp.path().join("targets");
    std::fs::create_dir_all(&target_root).expect("target root");

    assert_eq!(sync_skill(&source, &target_root).expect("first sync"), SyncOutcome::Copied);
    let target = target_root.join("demo-skill");
    assert_eq!(
        std::fs::read_to_string(target.join("SKILL.md")).expect("target skill"),
        "---\nname: Demo\n---\nversion one\n"
    );
    assert!(target.join("agents").join("openai.yaml").is_file());
    assert!(target.join(".pebrel-managed").is_file());

    assert_eq!(sync_skill(&source, &target_root).expect("second sync"), SyncOutcome::Unchanged);

    std::fs::write(source.join("SKILL.md"), "---\nname: Demo\n---\nversion two\n")
        .expect("edit source");
    let outcome = sync_skill(&source, &target_root).expect("conflict sync");
    let backup = match outcome {
        SyncOutcome::BackedUp { backup } => backup,
        other => panic!("expected backup, got {other:?}"),
    };
    assert!(backup.starts_with(target_root.join(".pebrel-backups")));
    assert_eq!(
        std::fs::read_to_string(backup.join("SKILL.md")).expect("backup skill"),
        "---\nname: Demo\n---\nversion one\n"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("SKILL.md")).expect("updated target"),
        "---\nname: Demo\n---\nversion two\n"
    );
    assert_eq!(sync_skill(&source, &target_root).expect("third sync"), SyncOutcome::Unchanged);
}

#[test]
fn sync_rejects_invalid_sources() {
    let temp = tempfile::tempdir().expect("temp");
    let target_root = temp.path().join("targets");
    std::fs::create_dir_all(&target_root).expect("target root");

    let empty = temp.path().join("not-a-skill");
    std::fs::create_dir_all(&empty).expect("empty dir");
    assert!(matches!(
        sync_skill(&empty, &target_root),
        Err(SkillError::InvalidSource(_))
    ));

    assert!(matches!(
        sync_skill(&temp.path().join("missing"), &target_root),
        Err(SkillError::InvalidSource(_))
    ));
}

#[test]
fn sync_refuses_linked_agents_roots_and_skill_directories() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source/demo");
    write(&source.join("SKILL.md"), "source");
    let external = temp.path().join("external");
    write(&external.join("skills/demo/SKILL.md"), "preserve");
    let home = temp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let agents = home.join(".agents");
    if !try_symlink_dir(&external, &agents) {
        return;
    }
    assert!(matches!(sync_skill(&source, &agents.join("skills")), Err(SkillError::InvalidSource(_))));
    assert_eq!(std::fs::read_to_string(external.join("skills/demo/SKILL.md")).unwrap(), "preserve");
    assert!(!external.join("skills/.pebrel-backups").exists());

    let root = home.join("plain-skills");
    std::fs::create_dir(&root).unwrap();
    assert!(try_symlink_dir(&external.join("skills/demo"), &root.join("demo")));
    assert!(matches!(sync_skill(&source, &root), Err(SkillError::InvalidSource(_))));
}

fn try_symlink_dir(original: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(original, link).is_ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _: (&Path, &Path) = (original, link);
        false
    }
}

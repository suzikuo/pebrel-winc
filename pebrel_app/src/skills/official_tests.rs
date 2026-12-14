use std::fs;

use super::official::{EMBEDDED, MANIFEST_JSON, ensure_from, sha256_hex};
use super::{SkillError, ensure_official_skills};

type Embedded<'a> = &'a [(&'a str, &'a str, &'a [u8])];

fn manifest(version: &str, name: &str, files: &[(&str, &str)]) -> String {
    let entries = files
        .iter()
        .map(|(path, contents)| {
            format!(
                "\"{path}\":{{\"sha256\":\"{}\",\"len\":{}}}",
                sha256_hex(contents.as_bytes()),
                contents.len()
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"version\":\"{version}\",\"skills\":[{{\"name\":\"{name}\",\"version\":\"{version}\",\"files\":{{{entries}}}}}]}}"
    )
}

#[test]
fn embedded_manifest_installs_both_official_skills() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("agents").join("skills");
    let report = ensure_official_skills(&root, false).expect("install");

    let mut installed = report.installed.clone();
    installed.sort();
    assert_eq!(installed, vec!["pebrel-multi-agent", "pebrel-runtime"]);
    assert!(report.updated.is_empty());
    assert!(report.backups.is_empty());

    let runtime = root.join("pebrel-runtime").join("SKILL.md");
    let markdown = fs::read_to_string(&runtime).expect("runtime skill");
    assert!(markdown.starts_with("---\nname: pebrel-runtime"));
    assert!(root.join("pebrel-runtime").join("agents").join("openai.yaml").is_file());
    assert!(root.join("pebrel-multi-agent").join("SKILL.md").is_file());

    let marker: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("pebrel-runtime").join(".pebrel-managed")).expect("marker"))
            .expect("marker json");
    assert!(marker["version"].as_str().is_some_and(|v| v.split('.').count() == 3));
    assert!(marker["files"]["SKILL.md"].as_str().is_some());

    // The runtime half must be executable as-is on Linux: real shebangs, LF,
    // scripts and web assets present (a lone SKILL.md causes ERR_MODULE_NOT_FOUND).
    let daemon = fs::read(root.join("pebrel-multi-agent").join("v2").join("orch-daemon.mjs"))
        .expect("orch-daemon");
    assert!(daemon.starts_with(b"#!/usr/bin/env node\n"));
    assert!(!daemon.contains(&b'\r'));
    let team = fs::read(root.join("pebrel-multi-agent").join("v2").join("team.mjs"))
        .expect("team.mjs");
    assert!(team.starts_with(b"#!/usr/bin/env node\n"));
    assert!(root.join("pebrel-multi-agent").join("v2/web/index.html").is_file());
    assert!(root.join("pebrel-multi-agent").join("team-templates.json").is_file());
}

#[test]
fn embedded_runtime_is_lf_and_matches_manifest() {
    let manifest: serde_json::Value = serde_json::from_str(MANIFEST_JSON).expect("manifest");
    let mut checked = 0usize;
    for skill in manifest["skills"].as_array().expect("skills") {
        let name = skill["name"].as_str().expect("name");
        for (relative, meta) in skill["files"].as_object().expect("files") {
            let content = EMBEDDED
                .iter()
                .find(|(skill, path, _)| *skill == name && *path == relative)
                .map(|(_, _, content)| *content)
                .unwrap_or_else(|| panic!("{name}/{relative} is missing from EMBEDDED"));
            assert!(!content.contains(&b'\r'), "{name}/{relative} must be LF-normalized");
            assert_eq!(sha256_hex(content), meta["sha256"].as_str().expect("sha256"));
            assert_eq!(content.len() as u64, meta["len"].as_u64().expect("len"));
            checked += 1;
        }
    }
    assert_eq!(checked, EMBEDDED.len(), "EMBEDDED must not carry files the manifest omits");
    assert!(EMBEDDED.iter().any(|(skill, path, _)| {
        *skill == "pebrel-multi-agent" && *path == "v2/orch-daemon.mjs"
    }));
    assert!(EMBEDDED.iter().any(|(skill, path, _)| {
        *skill == "pebrel-multi-agent" && *path == "v2/team.mjs"
    }));
    assert!(EMBEDDED.iter().any(|(skill, path, _)| {
        *skill == "pebrel-multi-agent" && *path == "v2/approval-preauth.mjs"
    }));
    assert!(!EMBEDDED.iter().any(|(skill, path, _)| {
        *skill == "pebrel-multi-agent" && matches!(*path, "scripts/team.mjs" | "scripts/preauth.mjs")
    }));
}

#[test]
fn same_version_is_up_to_date_and_does_not_touch_disk() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let source = manifest("1.0.0", "demo-skill", &[("SKILL.md", "v1")]);
    let embedded: Embedded = &[("demo-skill", "SKILL.md", b"v1")];
    assert_eq!(ensure_from(&source, embedded, &root, false).expect("install").installed, vec!["demo-skill"]);

    let file = root.join("demo-skill").join("SKILL.md");
    let mtime = fs::metadata(&file).expect("meta").modified().expect("mtime");
    let report = ensure_from(&source, embedded, &root, false).expect("same version");
    assert_eq!(report.up_to_date, vec!["demo-skill"]);
    assert!(report.updated.is_empty());
    assert_eq!(fs::metadata(&file).expect("meta").modified().expect("mtime"), mtime);
}

#[test]
fn newer_embedded_version_replaces_untouched_files_without_backup() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let v1 = manifest("1.0.0", "demo-skill", &[("SKILL.md", "one")]);
    ensure_from(&v1, &[("demo-skill", "SKILL.md", b"one")], &root, false).expect("install");

    let v2 = manifest("1.1.0", "demo-skill", &[("SKILL.md", "two")]);
    let report = ensure_from(&v2, &[("demo-skill", "SKILL.md", b"two")], &root, false).expect("upgrade");
    assert_eq!(report.updated, vec!["demo-skill"]);
    assert!(report.installed.is_empty());
    assert!(report.backups.is_empty(), "untouched file must not be backed up");
    assert_eq!(fs::read_to_string(root.join("demo-skill").join("SKILL.md")).expect("file"), "two");
}

#[test]
fn user_modified_file_is_backed_up_before_upgrade() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let v1 = manifest("1.0.0", "demo-skill", &[("SKILL.md", "official one")]);
    ensure_from(&v1, &[("demo-skill", "SKILL.md", b"official one")], &root, false).expect("install");

    let file = root.join("demo-skill").join("SKILL.md");
    fs::write(&file, "my local edit").expect("user edit");

    let v2 = manifest("1.2.0", "demo-skill", &[("SKILL.md", "official two")]);
    let report = ensure_from(&v2, &[("demo-skill", "SKILL.md", b"official two")], &root, false).expect("upgrade");
    assert_eq!(report.backups.len(), 1);
    let backup = &report.backups[0];
    assert_eq!(fs::read_to_string(backup).expect("backup"), "my local edit");
    let name = backup.file_name().and_then(|value| value.to_str()).expect("name");
    assert!(name.starts_with("SKILL.md.bak-"), "unexpected backup name: {name}");
    assert_eq!(fs::read_to_string(&file).expect("new file"), "official two");
}

#[test]
fn unmanaged_existing_skill_is_backed_up_and_updated() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let file = root.join("demo-skill").join("SKILL.md");
    fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    fs::write(&file, "legacy user skill").expect("legacy");

    let report = ensure_from(
        &manifest("0.1.0", "demo-skill", &[("SKILL.md", "official")]),
        &[("demo-skill", "SKILL.md", b"official")],
        &root,
        false,
    )
    .expect("sync");
    assert_eq!(report.updated, vec!["demo-skill"]);
    assert!(report.installed.is_empty());
    assert_eq!(report.backups.len(), 1);
    assert_eq!(fs::read_to_string(&report.backups[0]).expect("backup"), "legacy user skill");
    assert_eq!(fs::read_to_string(&file).expect("file"), "official");
}

#[test]
fn force_rewrites_same_version_but_skips_backup_when_unchanged() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let source = manifest("2.0.0", "demo-skill", &[("SKILL.md", "same")]);
    let embedded: Embedded = &[("demo-skill", "SKILL.md", b"same")];
    ensure_from(&source, embedded, &root, false).expect("install");

    let report = ensure_from(&source, embedded, &root, true).expect("force");
    assert_eq!(report.updated, vec!["demo-skill"]);
    assert!(report.up_to_date.is_empty());
    assert!(report.backups.is_empty());
}

#[test]
fn rejects_path_escape_and_unsafe_names() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let none: Embedded = &[];

    let escape = manifest("1.0.0", "demo-skill", &[("../evil.md", "x")]);
    assert!(matches!(ensure_from(&escape, none, &root, false), Err(SkillError::InvalidSource(_))));

    let nested = manifest("1.0.0", "demo-skill", &[("agents/../../evil.md", "x")]);
    assert!(matches!(ensure_from(&nested, none, &root, false), Err(SkillError::InvalidSource(_))));

    let absolute = manifest("1.0.0", "demo-skill", &[("C:/evil.md", "x")]);
    assert!(matches!(ensure_from(&absolute, none, &root, false), Err(SkillError::InvalidSource(_))));

    let unsafe_name = manifest("1.0.0", "../demo-skill", &[("SKILL.md", "x")]);
    assert!(matches!(ensure_from(&unsafe_name, none, &root, false), Err(SkillError::InvalidSource(_))));
}

#[test]
fn rejects_manifest_checksum_mismatch() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let tampered = "{\"version\":\"1.0.0\",\"skills\":[{\"name\":\"demo-skill\",\"version\":\"1.0.0\",\"files\":{\"SKILL.md\":{\"sha256\":\"00\",\"len\":1}}}]}";
    assert!(matches!(
        ensure_from(tampered, &[("demo-skill", "SKILL.md", b"x")], &root, false),
        Err(SkillError::InvalidSource(_))
    ));
}

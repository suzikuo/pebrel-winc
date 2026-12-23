use std::{collections::BTreeMap, fs, io, path::Path};

use super::official::{
    EMBEDDED, MANIFEST_JSON, RETIRED_MANIFESTS, RETIRED_PATHS, RetiredFileHash, RetiredManifest,
    ensure_from, ensure_from_with_retired_sources, sha256_hex,
};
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

    let marker: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("pebrel-runtime").join(".pebrel-managed")).expect("marker"),
    )
    .expect("marker json");
    assert!(marker["version"].as_str().is_some_and(|v| v.split('.').count() == 3));
    assert!(marker["files"]["SKILL.md"].as_str().is_some());

    // The runtime half must be executable as-is on Linux: real shebangs, LF,
    // and executable modules present (a lone SKILL.md causes ERR_MODULE_NOT_FOUND).
    let daemon = fs::read(root.join("pebrel-multi-agent").join("v2").join("orch-daemon.mjs"))
        .expect("orch-daemon");
    assert!(daemon.starts_with(b"#!/usr/bin/env node\n"));
    assert!(!daemon.contains(&b'\r'));
    let team =
        fs::read(root.join("pebrel-multi-agent").join("v2").join("team.mjs")).expect("team.mjs");
    assert!(team.starts_with(b"#!/usr/bin/env node\n"));
    assert!(root.join("pebrel-multi-agent").join("v2/orch-hub.mjs").is_file());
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
    assert!(
        EMBEDDED
            .iter()
            .any(|(skill, path, _)| { *skill == "pebrel-multi-agent" && *path == "v2/team.mjs" })
    );
    assert!(EMBEDDED.iter().any(|(skill, path, _)| {
        *skill == "pebrel-multi-agent" && *path == "v2/approval-preauth.mjs"
    }));
    let current_multi_agent = manifest["skills"]
        .as_array()
        .expect("skills")
        .iter()
        .find(|skill| skill["name"] == "pebrel-multi-agent")
        .expect("current multi-agent skill");
    for retired in RETIRED_PATHS {
        assert!(
            current_multi_agent["files"].get(*retired).is_none(),
            "retired path {retired} remains in the embedded manifest"
        );
    }
    assert!(!EMBEDDED.iter().any(|(skill, path, _)| {
        *skill == "pebrel-multi-agent"
            && matches!(*path, "scripts/team.mjs" | "scripts/preauth.mjs")
    }));
}

fn relative_import_targets(source: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for marker in ["from ", "import(", "import "] {
        let mut rest = source;
        while let Some(position) = rest.find(marker) {
            let after = rest[position + marker.len()..].trim_start();
            let quote = after.chars().next().filter(|value| *value == '"' || *value == '\'');
            if let Some(quote) = quote {
                if let Some(end) = after[1..].find(quote) {
                    let value = &after[1..1 + end];
                    if value.starts_with("./") || value.starts_with("../") {
                        targets.push(value.to_owned());
                    }
                }
            }
            rest = &rest[position + marker.len()..];
        }
    }
    targets
}

fn normalized_import_path(source_file: &str, target: &str) -> String {
    let mut parts: Vec<&str> = Path::new(source_file)
        .parent()
        .map(|parent| parent.to_str().unwrap_or("").split('/').filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

#[test]
fn manifest_relative_imports_are_also_managed() {
    let manifest: serde_json::Value = serde_json::from_str(MANIFEST_JSON).expect("manifest");
    let mut checked = 0usize;
    for skill in manifest["skills"].as_array().expect("skills") {
        let name = skill["name"].as_str().expect("name");
        let files = skill["files"].as_object().expect("files");
        for relative in files.keys().filter(|path| path.ends_with(".mjs")) {
            let content = EMBEDDED
                .iter()
                .find(|(skill_name, path, _)| *skill_name == name && *path == relative)
                .map(|(_, _, content)| std::str::from_utf8(*content).expect("utf8"))
                .unwrap_or_else(|| panic!("{name}/{relative} is missing from EMBEDDED"));
            for target in relative_import_targets(content) {
                let normalized = normalized_import_path(relative, &target);
                assert!(
                    files.contains_key(&normalized),
                    "{name}/{relative} imports {target}, but {normalized} is missing from manifest"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "expected managed .mjs files to contain relative imports");
}

#[test]
fn same_version_is_up_to_date_and_does_not_touch_disk() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let source = manifest("1.0.0", "demo-skill", &[("SKILL.md", "v1")]);
    let embedded: Embedded = &[("demo-skill", "SKILL.md", b"v1")];
    assert_eq!(
        ensure_from(&source, embedded, &root, false).expect("install").installed,
        vec!["demo-skill"]
    );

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
    let report =
        ensure_from(&v2, &[("demo-skill", "SKILL.md", b"two")], &root, false).expect("upgrade");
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
    ensure_from(&v1, &[("demo-skill", "SKILL.md", b"official one")], &root, false)
        .expect("install");

    let file = root.join("demo-skill").join("SKILL.md");
    fs::write(&file, "my local edit").expect("user edit");

    let v2 = manifest("1.2.0", "demo-skill", &[("SKILL.md", "official two")]);
    let report = ensure_from(&v2, &[("demo-skill", "SKILL.md", b"official two")], &root, false)
        .expect("upgrade");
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
fn historical_retirement_hashes_match_the_real_manifests() {
    for (raw, expected_version) in [
        (include_str!("testdata/official-manifest-2.8.9.json"), "2.8.9"),
        (include_str!("testdata/official-manifest-p87-2.8.10.json"), "2.8.10"),
    ] {
        let manifest: serde_json::Value = serde_json::from_str(raw).expect("historical manifest");
        let skill = manifest["skills"]
            .as_array()
            .expect("skills")
            .iter()
            .find(|skill| skill["name"] == "pebrel-multi-agent")
            .expect("multi-agent skill");
        assert_eq!(skill["version"], expected_version);
        let trusted = RETIRED_MANIFESTS
            .iter()
            .find(|source| source.version == expected_version)
            .expect("trusted historical source");
        assert_eq!(trusted.files.len(), RETIRED_PATHS.len());
        for path in RETIRED_PATHS {
            let historical_hash = skill["files"][*path]["sha256"]
                .as_str()
                .unwrap_or_else(|| panic!("{expected_version} manifest lacks {path}"));
            let trusted_hash =
                trusted.files.iter().find(|file| file.path == *path).expect("trusted path").sha256;
            assert_eq!(historical_hash, trusted_hash, "{expected_version}: {path}");
        }
    }
    let pre_b1_wait_hash = RETIRED_MANIFESTS[1]
        .files
        .iter()
        .find(|file| file.path == "scripts/coord-wait.mjs")
        .expect("P87 coord-wait hash")
        .sha256;
    assert_eq!(
        pre_b1_wait_hash,
        "07b16e59d9c7ba2b6044fc69ed733631728c9cc63c4c151802cb89040751aacf"
    );
}

#[test]
fn real_2_8_9_and_p87_2_8_10_markers_upgrade_in_temporary_installs() {
    let current: serde_json::Value = serde_json::from_str(MANIFEST_JSON).expect("manifest");
    let current_version = current["skills"]
        .as_array()
        .expect("skills")
        .iter()
        .find(|skill| skill["name"] == "pebrel-multi-agent")
        .expect("current multi-agent skill")["version"]
        .as_str()
        .expect("current multi-agent version");
    for (raw, expected_version) in [
        (include_str!("testdata/official-manifest-2.8.9.json"), "2.8.9"),
        (include_str!("testdata/official-manifest-p87-2.8.10.json"), "2.8.10"),
    ] {
        let historical: serde_json::Value = serde_json::from_str(raw).expect("historical manifest");
        let skill = historical["skills"]
            .as_array()
            .expect("skills")
            .iter()
            .find(|skill| skill["name"] == "pebrel-multi-agent")
            .expect("multi-agent skill");
        assert_eq!(skill["version"], expected_version);
        let old_files = skill["files"]
            .as_object()
            .expect("historical skill files")
            .iter()
            .map(|(path, meta)| {
                (path.clone(), meta["sha256"].as_str().expect("historical sha256").to_owned())
            })
            .collect::<BTreeMap<_, _>>();

        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().join("agents").join("skills");
        let target = root.join("pebrel-multi-agent");
        write_marker(&target, expected_version, old_files);
        let report =
            ensure_from(MANIFEST_JSON, EMBEDDED, &root, false).expect("upgrade historical install");
        assert!(report.updated.iter().any(|name| name == "pebrel-multi-agent"));
        assert!(!report.up_to_date.iter().any(|name| name == "pebrel-multi-agent"));
        let installed: serde_json::Value = serde_json::from_slice(
            &fs::read(target.join(".pebrel-managed")).expect("updated marker"),
        )
        .expect("updated marker JSON");
        assert_eq!(installed["version"], current_version);
    }
}

const RETIRED_TEST_PATH: &str = "scripts/mailbox.mjs";
const OLD_RETIRED_CONTENT: &[u8] = b"old official legacy script";
const UNKNOWN_RETIRED_CONTENT: &[u8] = b"unknown legacy script";

fn write_marker(target: &Path, version: &str, files: BTreeMap<String, String>) {
    fs::create_dir_all(target).expect("target directory");
    let marker = serde_json::json!({ "version": version, "files": files });
    fs::write(target.join(".pebrel-managed"), serde_json::to_vec(&marker).expect("marker JSON"))
        .expect("write marker");
}

fn tracked_file(path: &str, hash: &str) -> BTreeMap<String, String> {
    [(path.to_owned(), hash.to_owned())].into_iter().collect()
}

fn remove_test_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

fn run_retirement_upgrade(
    root: &Path,
    marker_version: &str,
    marker_files: BTreeMap<String, String>,
    trusted_version: &str,
    trusted_hash: &str,
    force: bool,
    remove_retired: fn(&Path) -> io::Result<()>,
) -> Result<super::SyncReport, SkillError> {
    let hashes = [RetiredFileHash { path: RETIRED_TEST_PATH, sha256: trusted_hash }];
    let sources = [RetiredManifest { version: trusted_version, files: &hashes }];
    let source = manifest("2.8.11", "pebrel-multi-agent", &[("SKILL.md", "current skill")]);
    let embedded: Embedded<'_> = &[("pebrel-multi-agent", "SKILL.md", b"current skill")];
    write_marker(&root.join("pebrel-multi-agent"), marker_version, marker_files);
    ensure_from_with_retired_sources(&source, embedded, root, force, &sources, remove_retired)
}

fn fail_retired_removal(_: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "simulated removal failure"))
}

#[test]
fn cleanup_removes_only_a_tracked_file_with_the_historical_hash() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let target = root.join("pebrel-multi-agent");
    let retired = target.join(RETIRED_TEST_PATH);
    fs::create_dir_all(retired.parent().expect("parent")).expect("scripts directory");
    fs::write(&retired, OLD_RETIRED_CONTENT).expect("old official file");
    let old_hash = sha256_hex(OLD_RETIRED_CONTENT);

    let report = run_retirement_upgrade(
        &root,
        "2.8.10",
        tracked_file(RETIRED_TEST_PATH, &old_hash),
        "2.8.10",
        &old_hash,
        false,
        remove_test_file,
    )
    .expect("upgrade");
    assert!(!retired.exists());
    assert!(report.updated.iter().any(|name| name == "pebrel-multi-agent"));
    assert!(report.warnings.is_empty());
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(target.join(".pebrel-managed")).expect("new marker"))
            .expect("new marker JSON");
    assert_eq!(marker["version"], "2.8.11");
    assert!(marker["files"].get(RETIRED_TEST_PATH).is_none());
}

#[test]
fn cleanup_preserves_modified_unknown_untracked_and_unrecognized_files() {
    let trusted_hash = sha256_hex(OLD_RETIRED_CONTENT);
    let unknown_hash = sha256_hex(UNKNOWN_RETIRED_CONTENT);
    let cases: [(&str, &str, &[u8], Option<&str>, &str); 4] = [
        ("modified", "2.8.10", b"local edit", Some(&trusted_hash), "modified retired path"),
        ("unknown", "2.8.10", UNKNOWN_RETIRED_CONTENT, Some(&unknown_hash), "hash is not trusted"),
        ("untracked", "2.8.10", OLD_RETIRED_CONTENT, None, "untracked retired path"),
        ("unsupported", "2.8.8", OLD_RETIRED_CONTENT, Some(&trusted_hash), "no trusted history"),
    ];
    for (name, marker_version, content, tracked_hash, expected_warning) in cases {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().join("skills");
        let target = root.join("pebrel-multi-agent");
        let retired = target.join(RETIRED_TEST_PATH);
        fs::create_dir_all(retired.parent().expect("parent")).expect("scripts directory");
        fs::write(&retired, content).expect("retired file");
        let marker_files =
            tracked_hash.map(|hash| tracked_file(RETIRED_TEST_PATH, hash)).unwrap_or_default();
        let report = run_retirement_upgrade(
            &root,
            marker_version,
            marker_files,
            "2.8.10",
            &trusted_hash,
            false,
            remove_test_file,
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(fs::read(&retired).expect("preserved file"), content, "{name}");
        assert!(
            report.warnings.iter().any(|warning| warning.contains(expected_warning)),
            "{name}: {:?}",
            report.warnings
        );
    }

    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let target = root.join("pebrel-multi-agent");
    let user_file = target.join("custom").join("user-file.json");
    fs::create_dir_all(user_file.parent().expect("parent")).expect("custom directory");
    fs::write(&user_file, "keep me").expect("user file");
    let mut marker_files = BTreeMap::new();
    marker_files.insert("custom/user-file.json".to_owned(), sha256_hex(b"keep me"));
    let report = run_retirement_upgrade(
        &root,
        "2.8.10",
        marker_files,
        "2.8.10",
        &trusted_hash,
        false,
        remove_test_file,
    )
    .expect("upgrade with unrelated user file");
    assert_eq!(fs::read_to_string(user_file).expect("user file remains"), "keep me");
    assert!(report.warnings.iter().any(|warning| warning.contains("unrecognized old marker path")));
}

#[test]
fn cleanup_preserves_symlinks_and_non_regular_retired_paths() {
    let trusted_hash = sha256_hex(OLD_RETIRED_CONTENT);
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let target = root.join("pebrel-multi-agent");
    let retired = target.join(RETIRED_TEST_PATH);
    let external = temp.path().join("external-script");
    fs::create_dir_all(retired.parent().expect("parent")).expect("scripts directory");
    fs::write(&external, OLD_RETIRED_CONTENT).expect("external file");
    if create_test_symlink(&external, &retired).is_ok() {
        let report = run_retirement_upgrade(
            &root,
            "2.8.10",
            tracked_file(RETIRED_TEST_PATH, &trusted_hash),
            "2.8.10",
            &trusted_hash,
            false,
            remove_test_file,
        )
        .expect("symlink upgrade");
        assert!(fs::symlink_metadata(&retired).expect("symlink remains").file_type().is_symlink());
        assert_eq!(fs::read(&external).expect("external unchanged"), OLD_RETIRED_CONTENT);
        assert!(report.warnings.iter().any(|warning| warning.contains("preserved retired path")));
    }

    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let target = root.join("pebrel-multi-agent");
    let retired = target.join(RETIRED_TEST_PATH);
    fs::create_dir_all(&retired).expect("non-regular retired directory");
    let report = run_retirement_upgrade(
        &root,
        "2.8.10",
        tracked_file(RETIRED_TEST_PATH, &trusted_hash),
        "2.8.10",
        &trusted_hash,
        false,
        remove_test_file,
    )
    .expect("directory upgrade");
    assert!(retired.is_dir());
    assert!(report.warnings.iter().any(|warning| warning.contains("non-regular retired path")));
}

#[test]
fn failed_retirement_does_not_advance_marker_and_retry_completes_cleanly() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let target = root.join("pebrel-multi-agent");
    let retired = target.join(RETIRED_TEST_PATH);
    fs::create_dir_all(retired.parent().expect("parent")).expect("scripts directory");
    fs::write(&retired, OLD_RETIRED_CONTENT).expect("old official file");
    let old_hash = sha256_hex(OLD_RETIRED_CONTENT);
    let marker_files = tracked_file(RETIRED_TEST_PATH, &old_hash);

    assert!(
        run_retirement_upgrade(
            &root,
            "2.8.10",
            marker_files.clone(),
            "2.8.10",
            &old_hash,
            false,
            fail_retired_removal,
        )
        .is_err()
    );
    let failed_marker: serde_json::Value = serde_json::from_slice(
        &fs::read(target.join(".pebrel-managed")).expect("marker remains old"),
    )
    .expect("marker JSON");
    assert_eq!(failed_marker["version"], "2.8.10");
    assert!(retired.is_file());

    let retry = run_retirement_upgrade(
        &root,
        "2.8.10",
        marker_files,
        "2.8.10",
        &old_hash,
        false,
        remove_test_file,
    )
    .expect("retry");
    assert!(!retired.exists());
    assert!(retry.backups.is_empty(), "retry must not back up already written official files");
    let retry_marker: serde_json::Value =
        serde_json::from_slice(&fs::read(target.join(".pebrel-managed")).expect("advanced marker"))
            .expect("marker JSON");
    assert_eq!(retry_marker["version"], "2.8.11");
}

#[test]
fn same_version_skips_retirement_and_force_runs_sync_without_deleting_unknown_file() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let target = root.join("pebrel-multi-agent");
    let old_hash = sha256_hex(OLD_RETIRED_CONTENT);
    let initial = target.join(RETIRED_TEST_PATH);
    fs::create_dir_all(initial.parent().expect("parent")).expect("scripts directory");
    fs::write(&initial, OLD_RETIRED_CONTENT).expect("legacy file");
    run_retirement_upgrade(
        &root,
        "2.8.10",
        tracked_file(RETIRED_TEST_PATH, &old_hash),
        "2.8.10",
        &old_hash,
        false,
        remove_test_file,
    )
    .expect("initial upgrade");

    let stale = target.join(RETIRED_TEST_PATH);
    fs::write(&stale, b"new untracked user file").expect("user file");
    let current_marker: serde_json::Value =
        serde_json::from_slice(&fs::read(target.join(".pebrel-managed")).expect("current marker"))
            .expect("marker JSON");
    let current_files: BTreeMap<String, String> = current_marker["files"]
        .as_object()
        .expect("current files")
        .iter()
        .map(|(path, hash)| (path.clone(), hash.as_str().expect("hash").to_owned()))
        .collect();
    let same = run_retirement_upgrade(
        &root,
        "2.8.11",
        current_files.clone(),
        "2.8.10",
        &old_hash,
        false,
        remove_test_file,
    )
    .expect("same version");
    assert!(same.up_to_date.iter().any(|name| name == "pebrel-multi-agent"));
    assert!(stale.is_file());

    let forced = run_retirement_upgrade(
        &root,
        "2.8.11",
        current_files,
        "2.8.10",
        &old_hash,
        true,
        remove_test_file,
    )
    .expect("forced same-version sync");
    assert!(forced.updated.iter().any(|name| name == "pebrel-multi-agent"));
    assert!(forced.warnings.iter().any(|warning| warning.contains("untracked retired path")));
    assert_eq!(fs::read(&stale).expect("unknown file preserved"), b"new untracked user file");
}

#[cfg(unix)]
fn create_test_symlink(source: &Path, destination: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(source, destination)
}

#[cfg(windows)]
fn create_test_symlink(source: &Path, destination: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(source, destination)
}

#[cfg(not(any(unix, windows)))]
fn create_test_symlink(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "symlink test unsupported"))
}

#[test]
fn rejects_path_escape_and_unsafe_names() {
    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().join("skills");
    let none: Embedded<'_> = &[];

    let escape = manifest("1.0.0", "demo-skill", &[("../evil.md", "x")]);
    assert!(matches!(ensure_from(&escape, none, &root, false), Err(SkillError::InvalidSource(_))));

    let nested = manifest("1.0.0", "demo-skill", &[("agents/../../evil.md", "x")]);
    assert!(matches!(ensure_from(&nested, none, &root, false), Err(SkillError::InvalidSource(_))));

    let absolute = manifest("1.0.0", "demo-skill", &[("C:/evil.md", "x")]);
    assert!(matches!(
        ensure_from(&absolute, none, &root, false),
        Err(SkillError::InvalidSource(_))
    ));

    let unsafe_name = manifest("1.0.0", "../demo-skill", &[("SKILL.md", "x")]);
    assert!(matches!(
        ensure_from(&unsafe_name, none, &root, false),
        Err(SkillError::InvalidSource(_))
    ));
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

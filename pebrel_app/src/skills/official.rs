//! Official core skills embedded into the binary.
//!
//! `manifest.json` and every listed file are compiled in with `include_str!`, so
//! installing or upgrading the official skills never depends on the network or a
//! source checkout. `ensure_official_skills` only rewrites an installed skill when
//! the embedded version is newer (or `force`), and user-modified files are copied
//! to `<file>.bak-<utc-secs>` before being overwritten — user edits are never
//! silently discarded.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{io_error, SkillError};

const MARKER_FILE: &str = ".pebrel-managed";
const MANIFEST_JSON: &str = include_str!("../../resources/skills/manifest.json");

/// (skill name, manifest-relative path, embedded contents)
const EMBEDDED: &[(&str, &str, &str)] = &[
    (
        "pebrel-runtime",
        "SKILL.md",
        include_str!("../../resources/skills/pebrel-runtime/SKILL.md"),
    ),
    (
        "pebrel-runtime",
        "agents/openai.yaml",
        include_str!("../../resources/skills/pebrel-runtime/agents/openai.yaml"),
    ),
    (
        "pebrel-multi-agent",
        "SKILL.md",
        include_str!("../../resources/skills/pebrel-multi-agent/SKILL.md"),
    ),
];

#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    skills: Vec<ManifestSkill>,
}

#[derive(Debug, Deserialize)]
struct ManifestSkill {
    name: String,
    version: String,
    files: BTreeMap<String, ManifestFile>,
}

#[derive(Debug, Deserialize)]
struct ManifestFile {
    sha256: String,
    len: u64,
}

#[derive(Debug, Deserialize, Serialize)]
struct Marker {
    version: String,
    files: BTreeMap<String, String>,
}

/// Result of one `ensure_official_skills` pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub installed: Vec<String>,
    pub updated: Vec<String>,
    pub up_to_date: Vec<String>,
    pub backups: Vec<PathBuf>,
}

/// Install or upgrade the embedded official skills under `target_root`
/// (normally `~/.agents/skills`). With `force`, up-to-date skills are rewritten
/// too; untouched files still avoid a backup.
pub fn ensure_official_skills(target_root: &Path, force: bool) -> Result<SyncReport, SkillError> {
    ensure_from(MANIFEST_JSON, EMBEDDED, target_root, force)
}

pub(super) fn ensure_from(
    manifest_json: &str,
    embedded: &[(&str, &str, &str)],
    target_root: &Path,
    force: bool,
) -> Result<SyncReport, SkillError> {    let manifest: Manifest = serde_json::from_str(manifest_json)
        .map_err(|error| invalid(format!("manifest.json: {error}")))?;
    // Keep the top-level version in the parsed shape so a corrupted manifest is
    // rejected even when every per-skill entry happens to be empty.
    if manifest.version.trim().is_empty() || manifest.skills.is_empty() {
        return Err(invalid("manifest.json: missing version or skills"));
    }
    let mut report = SyncReport::default();
    for skill in &manifest.skills {
        sync_one(skill, embedded, target_root, force, &mut report)?;
    }
    Ok(report)
}

fn sync_one(
    skill: &ManifestSkill,
    embedded: &[(&str, &str, &str)],
    target_root: &Path,
    force: bool,
    report: &mut SyncReport,
) -> Result<(), SkillError> {
    validate_skill_name(&skill.name)?;
    if skill.files.is_empty() {
        return Err(invalid(format!("{}: manifest lists no files", skill.name)));
    }
    let mut files: Vec<(PathBuf, &str)> = Vec::new();
    for (relative, meta) in &skill.files {
        let relative_path = validate_relative_path(relative)?;
        let content = embedded_content(embedded, &skill.name, relative).ok_or_else(|| {
            invalid(format!("{}: {relative} is listed but not embedded", skill.name))
        })?;
        let actual = sha256_hex(content.as_bytes());
        if actual != meta.sha256 || content.len() as u64 != meta.len {
            return Err(invalid(format!(
                "{}: {relative} embedded checksum does not match manifest.json",
                skill.name
            )));
        }
        files.push((relative_path, content));
    }

    let target = target_root.join(&skill.name);
    let marker = read_marker(&target);
    let exists = target.exists();
    let installed_version = marker.as_ref().map(|value| value.version.as_str()).unwrap_or("");
    if !force && exists && !version_is_newer(&skill.version, installed_version) {
        report.up_to_date.push(skill.name.clone());
        return Ok(());
    }

    for (relative, content) in &files {
        let path = target.join(relative);
        backup_user_file(&path, marker.as_ref(), &file_key(relative), report)?;
        crate::atomic_file::write(&path, content.as_bytes())
            .map_err(|error| io_error(&path, error))?;
    }
    let files_marker = files
        .iter()
        .map(|(relative, content)| (file_key(relative), sha256_hex(content.as_bytes())))
        .collect();
    write_marker(&target, &Marker { version: skill.version.clone(), files: files_marker })?;

    if exists {
        report.updated.push(skill.name.clone());
    } else {
        report.installed.push(skill.name.clone());
    }
    Ok(())
}

fn embedded_content<'a>(
    embedded: &[(&'a str, &'a str, &'a str)],
    name: &str,
    relative: &str,
) -> Option<&'a str> {
    embedded
        .iter()
        .find(|(skill, path, _)| *skill == name && *path == relative)
        .map(|(_, _, content)| *content)
}

/// A user-modified (or previously unrecorded) file is copied beside itself with
/// a `-<utc-secs>` suffix before the official content replaces it.
fn backup_user_file(
    path: &Path,
    marker: Option<&Marker>,
    key: &str,
    report: &mut SyncReport,
) -> Result<(), SkillError> {
    if !path.is_file() {
        return Ok(());
    }
    let contents = std::fs::read(path).map_err(|error| io_error(path, error))?;
    let current = sha256_hex(&contents);
    if marker.and_then(|value| value.files.get(key)) == Some(&current) {
        return Ok(());
    }
    let backup = unique_backup_path(path)?;
    std::fs::copy(path, &backup).map_err(|error| io_error(&backup, error))?;
    report.backups.push(backup);
    Ok(())
}

fn unique_backup_path(path: &Path) -> Result<PathBuf, SkillError> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| invalid(format!("{} has no file name", path.display())))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let mut attempt = 0u32;
    loop {
        let suffix = if attempt == 0 { String::new() } else { format!("-{attempt}") };
        let candidate = path.with_file_name(format!("{name}.bak-{stamp}{suffix}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
        attempt += 1;
    }
}

fn read_marker(target: &Path) -> Option<Marker> {
    let text = std::fs::read_to_string(target.join(MARKER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_marker(target: &Path, marker: &Marker) -> Result<(), SkillError> {
    let path = target.join(MARKER_FILE);
    let mut body = serde_json::to_vec_pretty(marker)
        .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
    body.push(b'\n');
    crate::atomic_file::write(&path, &body).map_err(|error| io_error(&path, error))
}

fn validate_skill_name(name: &str) -> Result<(), SkillError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
    {
        return Err(invalid(format!("unsafe skill name: {name:?}")));
    }
    Ok(())
}

fn validate_relative_path(raw: &str) -> Result<PathBuf, SkillError> {
    if raw.is_empty() || raw.contains('\\') || raw.contains(':') || raw.starts_with('/') {
        return Err(invalid(format!("unsafe manifest path: {raw:?}")));
    }
    let path = PathBuf::from(raw);
    if !path.components().all(|component| matches!(component, Component::Normal(_))) {
        return Err(invalid(format!("unsafe manifest path: {raw:?}")));
    }
    Ok(path)
}

fn file_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Non-semver versions sort before every valid version, so an unknown installed
/// version always upgrades and an unknown embedded version never does.
fn version_is_newer(candidate: &str, installed: &str) -> bool {
    let Some(candidate) = parse_version(candidate) else {
        return false;
    };
    match parse_version(installed) {
        Some(installed) => candidate > installed,
        None => true,
    }
}

fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};

    let mut digest = Sha256::new();
    digest.update(bytes);
    digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn invalid(message: impl Into<String>) -> SkillError {
    SkillError::InvalidSource(message.into())
}

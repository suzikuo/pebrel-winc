//! Skill discovery across installed CLIs and managed sync into their roots.
//!
//! Scan reads each skill directory's `SKILL.md` frontmatter; sync copies a skill
//! into another CLI root via a sha2 fingerprint marker and never overwrites an
//! unmanaged directory without keeping a full backup under `<root>/.pebrel-backups`.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

mod official;
pub(crate) mod wsl_sync;

pub use official::{SyncReport, ensure_official_skills};

const SKILL_FILE: &str = "SKILL.md";
const MARKER_FILE: &str = ".pebrel-managed";
const BACKUP_DIR: &str = ".pebrel-backups";

pub struct SkillRoots {
    pub primary: PathBuf,
    pub optional: Vec<(SkillCli, PathBuf)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillCli {
    Claude,
    Codex,
}

/// `~/.agents/skills` is always scanned; `.claude/skills` and `.codex/skills`
/// join only when those CLIs already exist on disk.
pub fn default_skill_roots(home: &Path) -> SkillRoots {
    let mut optional = Vec::new();
    for (cli, relative) in [
        (SkillCli::Claude, [".claude", "skills"]),
        (SkillCli::Codex, [".codex", "skills"]),
    ] {
        let path = home.join(relative[0]).join(relative[1]);
        if path.is_dir() {
            optional.push((cli, path));
        }
    }
    SkillRoots { primary: home.join(".agents").join("skills"), optional }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawFrontmatter {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// Parse optional `---` YAML frontmatter. Malformed input never panics: an
/// unparsable document falls back to a per-line `name:`/`description:` scan so a
/// description containing `: ` still yields a usable value.
pub fn parse_frontmatter(markdown: &str) -> Frontmatter {
    let Some((yaml, _body)) = split_frontmatter(markdown) else {
        return Frontmatter { name: None, description: None };
    };
    match serde_yaml::from_str::<RawFrontmatter>(yaml) {
        Ok(raw) => {
            Frontmatter { name: clean_value(raw.name), description: clean_value(raw.description) }
        }
        Err(_) => fallback_frontmatter(yaml),
    }
}

fn split_frontmatter(markdown: &str) -> Option<(&str, &str)> {
    let markdown = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let mut offset = 0usize;
    let mut body_start = None;
    for line in markdown.split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        match body_start {
            None => {
                if text.trim() != "---" {
                    return None;
                }
                body_start = Some(offset + line.len());
            }
            Some(start) => {
                if text.trim() == "---" || text.trim() == "..." {
                    return Some((&markdown[start..offset], &markdown[offset + line.len()..]));
                }
            }
        }
        offset += line.len();
    }
    None
}

fn fallback_frontmatter(yaml: &str) -> Frontmatter {
    let mut name = None;
    let mut description = None;
    for line in yaml.lines() {
        let Some((key, value)) = line.trim_start().split_once(':') else {
            continue;
        };
        let slot = match key.trim() {
            "name" => &mut name,
            "description" => &mut description,
            _ => continue,
        };
        if slot.is_none() {
            *slot = clean_value(Some(value.to_owned()));
        }
    }
    Frontmatter { name, description }
}

fn clean_value(value: Option<String>) -> Option<String> {
    let value = value?;
    let trimmed = value.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix('\'').and_then(|inner| inner.strip_suffix('\'')))
        .unwrap_or(trimmed)
        .trim();
    (!unquoted.is_empty()).then(|| unquoted.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillSource {
    Agents,
    Claude,
    Codex,
}

#[derive(Clone, Debug)]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Path to the skill's `SKILL.md`; the skill directory is its parent.
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub official: bool,
    pub source: SkillSource,
}

pub struct ScanReport {
    pub skills: Vec<SkillSummary>,
    pub warnings: Vec<String>,
}

/// Walk every configured root; directories without `SKILL.md` and symlinked
/// directories are skipped, I/O problems become warnings instead of panics.
pub fn scan_skills(roots: &SkillRoots) -> ScanReport {
    let mut report = ScanReport { skills: Vec::new(), warnings: Vec::new() };
    let mut sources = vec![(SkillSource::Agents, roots.primary.as_path())];
    for (cli, path) in &roots.optional {
        let source = match cli {
            SkillCli::Claude => SkillSource::Claude,
            SkillCli::Codex => SkillSource::Codex,
        };
        sources.push((source, path.as_path()));
    }
    for (source, root) in sources {
        scan_root(root, source, &mut report);
    }
    report
}

fn scan_root(root: &Path, source: SkillSource, report: &mut ScanReport) {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => {
            if root.exists() {
                report.warnings.push(format!("cannot read skill root {}: {error}", root.display()));
            }
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report.warnings.push(format!("cannot read entry in {}: {error}", root.display()));
                continue;
            }
        };
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let metadata = match std::fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) => {
                report
                    .warnings
                    .push(format!("cannot inspect skill {}: {error}", entry.path().display()));
                continue;
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let skill_path = entry.path().join(SKILL_FILE);
        let markdown = match std::fs::read_to_string(&skill_path) {
            Ok(markdown) => markdown,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                report.warnings.push(format!(
                    "cannot read {}: {error}",
                    skill_path.display()
                ));
                continue;
            }
        };
        let frontmatter = parse_frontmatter(&markdown);
        let modified = std::fs::metadata(&skill_path).and_then(|meta| meta.modified()).ok();
        report.skills.push(SkillSummary {
            id: id.clone(),
            name: frontmatter.name.unwrap_or_else(|| id.clone()),
            description: frontmatter.description.unwrap_or_default(),
            path: skill_path,
            modified,
            official: matches!(id.as_str(), "pebrel-runtime" | "pebrel-multi-agent"),
            source,
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    Copied,
    Unchanged,
    BackedUp { backup: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillError {
    Io(String),
    InvalidSource(String),
}

impl std::fmt::Display for SkillError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "skill I/O error: {message}"),
            Self::InvalidSource(message) => write!(formatter, "invalid skill source: {message}"),
        }
    }
}

impl std::error::Error for SkillError {}

/// Copy `source_dir` into `target_root/<id>`.
///
/// A `.pebrel-managed` marker records the sha2 fingerprint of the copied files.
/// A matching marker is `Unchanged`; a missing or differing one backs the whole
/// existing target up under `<target_root>/.pebrel-backups/<id>-<utc-secs>/`
/// before writing, so user edits are never silently discarded.
pub fn sync_skill(source_dir: &Path, target_root: &Path) -> Result<SyncOutcome, SkillError> {
    let id = validate_source(source_dir)?;
    let files = collect_files(source_dir)?;
    let fingerprint = fingerprint(&files);
    let target = target_root.join(&id);
    validate_skill_destination(target_root, &target.join(MARKER_FILE))?;

    let marker = std::fs::read_to_string(target.join(MARKER_FILE))
        .ok()
        .map(|value| value.trim().to_owned());
    if target.is_dir() && marker.as_deref() == Some(fingerprint.as_str()) {
        return Ok(SyncOutcome::Unchanged);
    }

    if target.exists() {
        let backup = unique_backup_dir(target_root, &id)?;
        copy_into(&target, &backup)?;
        remove_entry(&target)?;
        write_files(&target, &files)?;
        write_marker(&target, &fingerprint)?;
        return Ok(SyncOutcome::BackedUp { backup });
    }

    write_files(&target, &files)?;
    write_marker(&target, &fingerprint)?;
    Ok(SyncOutcome::Copied)
}

fn validate_source(source_dir: &Path) -> Result<String, SkillError> {
    let id = source_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .ok_or_else(|| {
            SkillError::InvalidSource(format!(
                "{} has no usable directory name",
                source_dir.display()
            ))
        })?;
    let definition = source_dir.join(SKILL_FILE);
    validate_skill_destination(source_dir.parent().unwrap_or(source_dir), &definition)?;
    if !definition.is_file() {
        return Err(SkillError::InvalidSource(format!(
            "{} is missing {SKILL_FILE}",
            source_dir.display()
        )));
    }
    Ok(id.to_owned())
}

fn collect_files(root: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>, SkillError> {
    let mut files = Vec::new();
    collect_files_in(root, Path::new(""), &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}

fn collect_files_in(
    root: &Path,
    relative: &Path,
    files: &mut Vec<(PathBuf, Vec<u8>)>,
) -> Result<(), SkillError> {
    let directory = root.join(relative);
    let entries = std::fs::read_dir(&directory).map_err(|error| io_error(&directory, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io_error(&directory, error))?;
        let name = entry.file_name();
        if name == MARKER_FILE || name == BACKUP_DIR {
            continue;
        }
        let relative_child = relative.join(&name);
        let metadata =
            std::fs::symlink_metadata(entry.path()).map_err(|error| io_error(&entry.path(), error))?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_files_in(root, &relative_child, files)?;
        } else if file_type.is_file() {
            let contents =
                std::fs::read(entry.path()).map_err(|error| io_error(&entry.path(), error))?;
            files.push((relative_child, contents));
        }
    }
    Ok(())
}

fn fingerprint(files: &[(PathBuf, Vec<u8>)]) -> String {
    use sha2::{Digest as _, Sha256};

    let mut digest = Sha256::new();
    for (path, contents) in files {
        digest.update(path.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(contents);
        digest.update([0]);
    }
    digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_files(target: &Path, files: &[(PathBuf, Vec<u8>)]) -> Result<(), SkillError> {
    for (relative, contents) in files {
        let path = target.join(relative);
        crate::atomic_file::write(&path, contents).map_err(|error| io_error(&path, error))?;
    }
    Ok(())
}

fn write_marker(target: &Path, fingerprint: &str) -> Result<(), SkillError> {
    let path = target.join(MARKER_FILE);
    crate::atomic_file::write(&path, format!("{fingerprint}\n").as_bytes())
        .map_err(|error| io_error(&path, error))
}

fn unique_backup_dir(target_root: &Path, id: &str) -> Result<PathBuf, SkillError> {
    let base = target_root.join(BACKUP_DIR);
    validate_skill_destination(target_root, &base)?;
    std::fs::create_dir_all(&base).map_err(|error| io_error(&base, error))?;
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let mut candidate = base.join(format!("{id}-{stamp}"));
    let mut attempt = 1u32;
    loop {
        match std::fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Err(error) => return Err(io_error(&candidate, error)),
            Ok(_) => {},
        }
        candidate = base.join(format!("{id}-{stamp}-{attempt}"));
        attempt += 1;
    }
}

/// Copy a directory (or single file) into `destination`, refusing linked entries.
fn copy_into(source: &Path, destination: &Path) -> Result<(), SkillError> {
    let metadata = std::fs::symlink_metadata(source).map_err(|error| io_error(source, error))?;
    validate_skill_destination(source, source)?;
    if metadata.file_type().is_dir() {
        std::fs::create_dir_all(destination).map_err(|error| io_error(destination, error))?;
        for entry in std::fs::read_dir(source).map_err(|error| io_error(source, error))? {
            let entry = entry.map_err(|error| io_error(source, error))?;
            copy_into(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else if metadata.is_file() {
        let contents = std::fs::read(source).map_err(|error| io_error(source, error))?;
        crate::atomic_file::write(destination, &contents)
            .map_err(|error| io_error(destination, error))?;
    }
    Ok(())
}

fn remove_entry(path: &Path) -> Result<(), SkillError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(path).map_err(|error| io_error(path, error))
    } else {
        std::fs::remove_file(path).map_err(|error| io_error(path, error))
    }
}

/// Refuse links between the managed root and the destination, including the
/// `.agents` parent, without requiring missing directories to exist yet.
pub(crate) fn validate_skill_destination(root: &Path, target: &Path) -> Result<(), SkillError> {
    if !target.starts_with(root) {
        return Err(SkillError::InvalidSource(format!("outside skill root: {}", target.display())));
    }
    let paths = target.ancestors().take_while(|path| path.starts_with(root));
    for path in paths.chain(root.parent().filter(|p| p.file_name().is_some_and(|n| n == ".agents"))) {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                let linked = meta.file_type().is_symlink();
                #[cfg(windows)]
                let linked = {
                    use std::os::windows::fs::MetadataExt;
                    linked || meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
                };
                if linked {
                    return Err(SkillError::InvalidSource(format!("linked skill path: {}", path.display())));
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(io_error(path, error)),
        }
    }
    Ok(())
}

fn io_error(path: &Path, error: std::io::Error) -> SkillError {
    SkillError::Io(format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod official_tests;
#[cfg(test)]
mod tests;

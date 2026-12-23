//! Process-local and on-disk draft lease tracking for hosted chat attachments.
//!
//! Each project keeps a dotfile sidecar at
//! `<project>/.agent-bus/attachments/.draft-refs.json` with the schema:
//! `{ "holders": { "<id>": { "updated_at": <epoch_ms>, "files": ["paste-....png"] } } }`.
//!
//! The desktop app updates this file atomically whenever a draft changes and
//! refreshes `updated_at` on a throttled interval while a draft remains active
//! or stashed. Because the image files' own mtimes are never mutated, thumbnail
//! caches stay hot while long-lived drafts and same-content reuses remain
//! protected from `bus_gc`.

use super::{attachments_dir, unique_suffix};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub(super) const DRAFT_REFS_FILE: &str = ".draft-refs.json";
const DRAFT_LEASE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Matches `gc.mjs::HOSTED_ATTACHMENT_RE` and `chat_files.rs::hosted_file_name`.
pub(super) fn is_hosted_attachment_name(name: &str) -> bool {
    name.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("paste-"))
        && name.get(6..).is_some_and(check_hosted_suffix)
}

fn check_hosted_suffix(rest: &str) -> bool {
    let Some((hex, ext)) = rest.split_once('.') else { return false };
    hex.len() == 16
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
        )
}

/// Extract the lowercased managed basename from a draft attachment string
/// (bare name, project-relative `.agent-bus/attachments/...`, or absolute path).
pub(super) fn hosted_basename(raw: &str) -> Option<String> {
    let norm = raw.trim().replace('\\', "/");
    if norm.is_empty() {
        return None;
    }
    if !norm.contains('/') {
        return is_hosted_attachment_name(&norm).then(|| norm.to_ascii_lowercase());
    }
    let (dir, base) = norm.rsplit_once('/')?;
    if !is_hosted_attachment_name(base) {
        return None;
    }
    let dir_base = dir.rsplit('/').next().unwrap_or(dir);
    let in_attachments = dir_base.eq_ignore_ascii_case("attachments")
        || norm.to_ascii_lowercase().contains(".agent-bus/attachments/");
    in_attachments.then(|| base.to_ascii_lowercase())
}

struct DraftLeaseState {
    holder_id: String,
    project_roots: HashMap<String, PathBuf>,
    panel_files: HashMap<gpui::EntityId, HashMap<PathBuf, HashSet<String>>>,
    last_refreshed: HashMap<PathBuf, Instant>,
}

impl Default for DraftLeaseState {
    fn default() -> Self {
        Self {
            holder_id: format!("p{}", unique_suffix()),
            project_roots: HashMap::new(),
            panel_files: HashMap::new(),
            last_refreshed: HashMap::new(),
        }
    }
}

fn lease_state() -> &'static Mutex<DraftLeaseState> {
    static STATE: OnceLock<Mutex<DraftLeaseState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DraftLeaseState::default()))
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn draft_refs_path(root: &Path) -> PathBuf {
    attachments_dir(root).join(DRAFT_REFS_FILE)
}

fn read_holders(path: &Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(serde_json::Map::new());
        }
        Err(_) => return None,
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    match object.get("holders") {
        None | Some(serde_json::Value::Null) => Some(serde_json::Map::new()),
        Some(serde_json::Value::Object(holders)) => Some(holders.clone()),
        Some(_) => None,
    }
}

fn write_holders(root: &Path, holders: &serde_json::Map<String, serde_json::Value>) {
    let path = draft_refs_path(root);
    if holders.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let directory = attachments_dir(root);
    if std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    let payload = serde_json::json!({ "holders": holders });
    let Ok(bytes) = serde_json::to_vec(&payload) else { return };
    let temp = directory.join(format!(".{DRAFT_REFS_FILE}.{}.tmp", unique_suffix()));
    if std::fs::write(&temp, bytes).is_err() {
        let _ = std::fs::remove_file(&temp);
        return;
    }
    if std::fs::rename(&temp, &path).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

fn update_holder(root: &Path, holder_id: &str, files: &HashSet<String>) {
    let path = draft_refs_path(root);
    if files.is_empty() && !path.exists() {
        return;
    }
    // Preserve fail-closed semantics if an existing sidecar is unreadable or corrupt.
    let Some(mut holders) = read_holders(&path) else { return };
    if files.is_empty() {
        holders.remove(holder_id);
    } else {
        let mut list: Vec<String> = files.iter().cloned().collect();
        list.sort();
        holders.insert(
            holder_id.to_owned(),
            serde_json::json!({
                "updated_at": epoch_millis(),
                "files": list,
            }),
        );
    }
    write_holders(root, &holders);
}

fn union_for_root(state: &DraftLeaseState, root: &Path) -> HashSet<String> {
    let mut union = HashSet::new();
    for by_root in state.panel_files.values() {
        if let Some(files) = by_root.get(root) {
            union.extend(files.iter().cloned());
        }
    }
    union
}

/// Immediately protect a newly written or reused hosted paste before
/// `TeamsPanel::add_files` finishes reconciling the full draft set.
pub(super) fn register_draft_ref(root: &Path, file: &str) {
    let Some(name) = hosted_basename(file) else { return };
    let holder_id = {
        let state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
        state.holder_id.clone()
    };
    let path = draft_refs_path(root);
    let Some(mut holders) = read_holders(&path) else { return };
    let mut files: HashSet<String> = holders
        .get(&holder_id)
        .and_then(|entry| entry.get("files"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter_map(hosted_basename)
                .collect()
        })
        .unwrap_or_default();
    files.insert(name);
    let mut list: Vec<String> = files.into_iter().collect();
    list.sort();
    holders.insert(
        holder_id,
        serde_json::json!({
            "updated_at": epoch_millis(),
            "files": list,
        }),
    );
    write_holders(root, &holders);
}

/// Release one hosted paste from this process's standalone draft lease.
pub(super) fn unregister_draft_ref(root: &Path, file: &str) {
    let Some(name) = hosted_basename(file) else { return };
    let holder_id = {
        let state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
        state.holder_id.clone()
    };
    let path = draft_refs_path(root);
    if !path.exists() {
        return;
    }
    let Some(mut holders) = read_holders(&path) else { return };
    let Some(mut files) = holders
        .get(&holder_id)
        .and_then(|entry| entry.get("files"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter_map(hosted_basename)
                .collect::<HashSet<_>>()
        })
    else {
        return;
    };
    if !files.remove(&name) {
        return;
    }
    if files.is_empty() {
        holders.remove(&holder_id);
    } else {
        let mut list: Vec<String> = files.into_iter().collect();
        list.sort();
        holders.insert(
            holder_id,
            serde_json::json!({
                "updated_at": epoch_millis(),
                "files": list,
            }),
        );
    }
    write_holders(root, &holders);
}

/// Reconcile this panel's live + stashed hosted draft attachments to each
/// project's `.draft-refs.json`, refreshing unchanged non-empty leases on a
/// throttled heartbeat so drafts stay protected past the mtime window.
pub(super) fn sync_panel_draft_refs<'a>(
    panel_id: gpui::EntityId,
    current_root: Option<&Path>,
    current_files: &[String],
    known_roots: &[(String, PathBuf)],
    stashed: impl Iterator<Item = (&'a str, &'a [String])>,
) {
    let now = Instant::now();
    let mut updates: Vec<(PathBuf, String, HashSet<String>)> = Vec::new();
    {
        let mut state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
        for (id, root) in known_roots {
            if !root.as_os_str().is_empty() {
                state.project_roots.insert(id.clone(), root.clone());
            }
        }
        let mut next_by_root: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        if let Some(root) = current_root.filter(|root| !root.as_os_str().is_empty()) {
            let mut set = HashSet::new();
            for file in current_files {
                if let Some(name) = hosted_basename(file) {
                    set.insert(name);
                }
            }
            if !set.is_empty() {
                next_by_root.insert(root.to_path_buf(), set);
            }
        }
        for (project_id, files) in stashed {
            let Some(root) = state.project_roots.get(project_id).cloned() else { continue };
            for file in files {
                if let Some(name) = hosted_basename(file) {
                    next_by_root.entry(root.clone()).or_default().insert(name);
                }
            }
        }
        let previous = state.panel_files.remove(&panel_id).unwrap_or_default();
        let mut affected: HashSet<PathBuf> = previous.keys().cloned().collect();
        affected.extend(next_by_root.keys().cloned());
        if !next_by_root.is_empty() {
            state.panel_files.insert(panel_id, next_by_root.clone());
        }
        let holder_id = state.holder_id.clone();
        for root in affected {
            let changed = previous.get(&root) != next_by_root.get(&root);
            let union = union_for_root(&state, &root);
            let due = !union.is_empty()
                && state
                    .last_refreshed
                    .get(&root)
                    .is_none_or(|last| now.duration_since(*last) >= DRAFT_LEASE_REFRESH_INTERVAL);
            if changed || due {
                if union.is_empty() {
                    state.last_refreshed.remove(&root);
                } else {
                    state.last_refreshed.insert(root.clone(), now);
                }
                updates.push((root, holder_id.clone(), union));
            }
        }
    }
    for (root, holder_id, files) in updates {
        update_holder(&root, &holder_id, &files);
    }
}

#[cfg(test)]
pub(super) fn clear_draft_leases() {
    *lease_state().lock().unwrap_or_else(|error| error.into_inner()) = DraftLeaseState::default();
}

#[cfg(test)]
pub(super) fn draft_ref_names(root: &Path) -> HashSet<String> {
    let Some(holders) = read_holders(&draft_refs_path(root)) else {
        return HashSet::new();
    };
    holders
        .values()
        .filter_map(|entry| entry.get("files"))
        .filter_map(serde_json::Value::as_array)
        .flat_map(|items| items.iter().filter_map(serde_json::Value::as_str))
        .filter_map(hosted_basename)
        .collect()
}

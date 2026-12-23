//! Process-local and cross-process draft lease tracking for hosted chat attachments.
//!
//! Each project keeps a dotfile sidecar at
//! `<project>/.agent-bus/attachments/.draft-refs.json` with the schema:
//! `{ "holders": { "<id>": { "updated_at": <epoch_ms>, "files": ["paste-....png"] } } }`.
//!
//! Every sidecar read-modify-write, every `host_pasted_image` reuse/publish
//! check, every immediate draft unlink, and every `v2/gc.mjs` per-file
//! verify+unlink is serialized by the generation-fenced cross-process lock
//! `<project>/.agent-bus/attachments/.attachments.lock.g.<N>` (atomic
//! `create_new` / `O_EXCL`) with `.attachments.lock.g.<N>.rel` release markers.
//! No active lock file is ever unlinked via check-then-unlink and no lock is
//! ever reclaimed solely by age. Because image files' own mtimes are never
//! mutated, thumbnail caches stay hot while long-lived drafts and same-content
//! reuses stay protected from GC.

use super::{attachments_dir, unique_suffix};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub(super) const DRAFT_REFS_FILE: &str = ".draft-refs.json";
pub(super) const ATTACHMENTS_LOCK_PREFIX: &str = ".attachments.lock";
const DRAFT_LEASE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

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

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn current_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

fn current_host_name() -> String {
    #[cfg(unix)]
    {
        let mut buffer = [0_u8; 256];
        // SAFETY: `buffer` is writable for exactly `buffer.len()` bytes.
        if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0
            && let Some(end) = buffer.iter().position(|&byte| byte == 0)
            && let Ok(name) = std::str::from_utf8(&buffer[..end])
            && !name.is_empty()
        {
            return name.to_ascii_lowercase();
        }
    }
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_ascii_lowercase();
            }
        }
    }
    String::new()
}

fn is_pid_definitively_dead(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else { return false };
        // SAFETY: signal 0 only checks process existence without sending a signal.
        let rc = unsafe { libc::kill(raw, 0) };
        if rc == 0 {
            return false;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
        };
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: `OpenProcess` returns NULL or a valid handle that we close before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return GetLastError() == ERROR_INVALID_PARAMETER;
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code);
            let _ = CloseHandle(handle);
            ok != 0 && exit_code != STILL_ACTIVE as u32
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

fn lock_gen_path(dir: &Path, generation: u64) -> PathBuf {
    dir.join(format!("{ATTACHMENTS_LOCK_PREFIX}.g.{generation}"))
}

fn lock_rel_path(dir: &Path, generation: u64) -> PathBuf {
    dir.join(format!("{ATTACHMENTS_LOCK_PREFIX}.g.{generation}.rel"))
}

fn draft_refs_path(root: &Path) -> PathBuf {
    attachments_dir(root).join(DRAFT_REFS_FILE)
}

fn parse_lock_generation_file(name: &str) -> Option<(u64, bool)> {
    let prefix = format!("{ATTACHMENTS_LOCK_PREFIX}.g.");
    let rest = name.strip_prefix(&prefix)?;
    let (digits, is_rel) = match rest.strip_suffix(".rel") {
        Some(digits) => (digits, true),
        None => (rest, false),
    };
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|&generation| generation > 0).map(|generation| (generation, is_rel))
}

struct LockGenerations {
    max_gen: u64,
    max_seen: u64,
    released: HashSet<u64>,
    entries: Vec<(String, u64)>,
}

fn list_lock_generations(dir: &Path) -> Option<LockGenerations> {
    let read_dir = std::fs::read_dir(dir).ok()?;
    let mut max_gen = 0_u64;
    let mut max_seen = 0_u64;
    let mut released = HashSet::new();
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let Some((generation, is_rel)) = parse_lock_generation_file(&name) else { continue };
        max_seen = max_seen.max(generation);
        if is_rel {
            released.insert(generation);
        } else {
            max_gen = max_gen.max(generation);
        }
        entries.push((name, generation));
    }
    Some(LockGenerations { max_gen, max_seen, released, entries })
}

fn is_lock_generation_reclaimable(dir: &Path, generation: u64) -> bool {
    let Ok(text) = std::fs::read_to_string(lock_gen_path(dir, generation)) else {
        // Missing or unreadable lock file: fail closed.
        return false;
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        // Empty (writer mid-publish) or corrupt payload: never reclaim.
        return false;
    };
    let Some(object) = value.as_object() else { return false };
    let host = current_host_name();
    let Some(lock_host) = object.get("host").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if host.is_empty() || !lock_host.eq_ignore_ascii_case(&host) {
        return false;
    }
    let Some(platform) = object.get("platform").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if platform != current_platform() {
        return false;
    }
    let Some(pid_u64) = object.get("pid").and_then(serde_json::Value::as_u64) else {
        return false;
    };
    let Ok(pid) = u32::try_from(pid_u64) else { return false };
    // Never reclaim solely by age: a slow live holder remains protected until
    // it releases or definitively exits on this same host + platform.
    is_pid_definitively_dead(pid)
}

fn gc_old_lock_generations(dir: &Path, state: &LockGenerations, my_gen: u64) {
    let keep_from = my_gen.saturating_sub(1);
    for (name, generation) in &state.entries {
        if *generation >= keep_from {
            continue;
        }
        let _ = std::fs::remove_file(dir.join(name));
    }
}

pub(super) struct AttachmentsLockGuard {
    dir: PathBuf,
    generation: u64,
}

impl Drop for AttachmentsLockGuard {
    fn drop(&mut self) {
        let Some(before) = list_lock_generations(&self.dir) else { return };
        if before.max_gen == self.generation && before.max_seen == self.generation {
            let _ = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(lock_rel_path(&self.dir, self.generation));
        }
    }
}

/// Acquire the generation-fenced cross-process attachments lock (same contract
/// as `gc.mjs`). Returns `Err` on timeout or I/O error so callers fail closed.
pub(super) fn acquire_attachments_lock(root: &Path) -> Result<AttachmentsLockGuard, String> {
    acquire_attachments_lock_with_timeout(root, LOCK_TIMEOUT, None)
}

fn acquire_attachments_lock_with_timeout(
    root: &Path,
    timeout: Duration,
    after_create: Option<&dyn Fn(u64)>,
) -> Result<AttachmentsLockGuard, String> {
    let dir = attachments_dir(root);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let token = unique_suffix();
    let host = current_host_name();
    let platform = current_platform();
    let deadline = Instant::now() + timeout;
    let mut backoff_ms = 2_u64;
    loop {
        let Some(state) = list_lock_generations(&dir) else {
            return Err("无法读取附件锁状态".into());
        };
        let can_attempt = if state.max_gen > 0 && !state.released.contains(&state.max_gen) {
            state.max_gen == state.max_seen && is_lock_generation_reclaimable(&dir, state.max_gen)
        } else {
            true
        };
        if can_attempt {
            let Some(next_gen) = state.max_seen.checked_add(1) else {
                return Err("附件锁代号溢出".into());
            };
            let gen_path = lock_gen_path(&dir, next_gen);
            match OpenOptions::new().write(true).create_new(true).open(&gen_path) {
                Ok(mut file) => {
                    let payload = serde_json::json!({
                        "pid": std::process::id(),
                        "host": host,
                        "platform": platform,
                        "token": token,
                        "created_at": epoch_millis(),
                        "gen": next_gen.to_string(),
                    });
                    if let Ok(bytes) = serde_json::to_vec(&payload) {
                        let _ = file.write_all(&bytes);
                        let _ = file.flush();
                    }
                    drop(file);
                    if let Some(hook) = after_create {
                        hook(next_gen);
                    }
                    if let Some(after) = list_lock_generations(&dir)
                        && after.max_gen == next_gen
                        && after.max_seen == next_gen
                    {
                        gc_old_lock_generations(&dir, &after, next_gen);
                        return Ok(AttachmentsLockGuard { dir, generation: next_gen });
                    }
                    // A newer generation appeared concurrently; yield without
                    // releasing or touching any other generation file.
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if Instant::now() >= deadline {
            return Err("附件目录正忙，请稍后重试".into());
        }
        std::thread::sleep(Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms * 2).min(25);
    }
}

struct DraftLeaseState {
    holder_id: String,
    project_roots: HashMap<String, PathBuf>,
    panel_files: HashMap<gpui::EntityId, HashMap<PathBuf, HashSet<String>>>,
    last_refreshed: HashMap<PathBuf, Instant>,
    dirty_roots: HashSet<PathBuf>,
}

impl Default for DraftLeaseState {
    fn default() -> Self {
        Self {
            holder_id: format!("p{}", unique_suffix()),
            project_roots: HashMap::new(),
            panel_files: HashMap::new(),
            last_refreshed: HashMap::new(),
            dirty_roots: HashSet::new(),
        }
    }
}

fn lease_state() -> &'static Mutex<DraftLeaseState> {
    static STATE: OnceLock<Mutex<DraftLeaseState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DraftLeaseState::default()))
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

fn write_holders(
    root: &Path,
    holders: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let path = draft_refs_path(root);
    if holders.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        };
    }
    let directory = attachments_dir(root);
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let payload = serde_json::json!({ "holders": holders });
    let bytes = serde_json::to_vec(&payload).map_err(|error| error.to_string())?;
    let temp = directory.join(format!(".{DRAFT_REFS_FILE}.{}.tmp", unique_suffix()));
    if let Err(error) = std::fs::write(&temp, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.to_string());
    }
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.to_string());
    }
    Ok(())
}

fn update_holder_locked(
    root: &Path,
    holder_id: &str,
    files: &HashSet<String>,
) -> Result<(), String> {
    let path = draft_refs_path(root);
    if files.is_empty() && !path.exists() {
        return Ok(());
    }
    let mut holders = read_holders(&path).ok_or_else(|| "无法读取附件租约文件".to_owned())?;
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
    write_holders(root, &holders)
}

fn update_holder(root: &Path, holder_id: &str, files: &HashSet<String>) -> Result<(), String> {
    if files.is_empty() && !draft_refs_path(root).exists() {
        return Ok(());
    }
    let _guard = acquire_attachments_lock(root)?;
    update_holder_locked(root, holder_id, files)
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

/// Immediately protect a hosted paste while the caller ALREADY holds
/// [`acquire_attachments_lock`]. Returns `Err` if the lease sidecar cannot be
/// read or written so callers never expose an unprotected image as drafted.
pub(super) fn register_draft_ref_locked(root: &Path, file: &str) -> Result<(), String> {
    let holder_id = {
        let state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
        state.holder_id.clone()
    };
    register_draft_ref_for_holder_locked(root, &holder_id, file)
}

/// Update one explicit holder's entry while the caller holds the lock.
fn register_draft_ref_for_holder_locked(
    root: &Path,
    holder_id: &str,
    file: &str,
) -> Result<(), String> {
    let Some(name) = hosted_basename(file) else {
        return Err("无法为非托管附件写入租约".into());
    };
    let path = draft_refs_path(root);
    let mut holders = read_holders(&path).ok_or_else(|| "无法读取附件租约文件".to_owned())?;
    let mut files: HashSet<String> = holders
        .get(holder_id)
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
        holder_id.to_owned(),
        serde_json::json!({
            "updated_at": epoch_millis(),
            "files": list,
        }),
    );
    write_holders(root, &holders)
}

fn holder_references_name(entry: &serde_json::Value, name: &str) -> bool {
    let Some(object) = entry.as_object() else {
        // Unparseable holder entry: fail closed and assume it may reference `name`.
        return true;
    };
    let Some(files) = object.get("files").and_then(serde_json::Value::as_array) else {
        return true;
    };
    files.iter().filter_map(serde_json::Value::as_str).filter_map(hosted_basename).any(|item| item == name)
}

/// Release `file` from this process's lease (unless another in-process panel
/// still references it) and run `on_safe_to_delete` while holding the
/// cross-process attachments lock ONLY when safety is confirmed (lock held,
/// `.draft-refs.json` readable, and no other in-process panel or external
/// holder references the file).
pub(super) fn release_draft_ref_and_maybe_delete(
    root: &Path,
    file: &str,
    exclude_panel: Option<gpui::EntityId>,
    on_safe_to_delete: impl FnOnce(),
) {
    let Some(name) = hosted_basename(file) else { return };
    let (holder_id, other_panel_holds) = {
        let state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
        let other = state.panel_files.iter().any(|(panel_id, by_root)| {
            Some(*panel_id) != exclude_panel
                && by_root.get(root).is_some_and(|files| files.contains(&name))
        });
        (state.holder_id.clone(), other)
    };
    let Ok(_guard) = acquire_attachments_lock(root) else {
        // Lock busy or unreadable: never delete immediately; leave to GC.
        return;
    };
    let path = draft_refs_path(root);
    let Some(mut holders) = read_holders(&path) else {
        // Corrupt/unreadable sidecar: fail closed and keep file for GC.
        return;
    };
    if !other_panel_holds {
        let should_write = if let Some(mut files) = holders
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
        {
            if files.remove(&name) {
                if files.is_empty() {
                    holders.remove(&holder_id);
                } else {
                    let mut list: Vec<String> = files.into_iter().collect();
                    list.sort();
                    holders.insert(
                        holder_id.clone(),
                        serde_json::json!({
                            "updated_at": epoch_millis(),
                            "files": list,
                        }),
                    );
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if should_write && write_holders(root, &holders).is_err() {
            // Could not persist lease update: fail closed and keep file on disk.
            return;
        }
    }
    if other_panel_holds {
        return;
    }
    let other_holder_refs = holders
        .iter()
        .any(|(id, entry)| id != &holder_id && holder_references_name(entry, &name));
    if !other_holder_refs {
        on_safe_to_delete();
    }
}

/// Reconcile this panel's live + stashed hosted draft attachments to each
/// project's `.draft-refs.json`, refreshing unchanged non-empty leases on a
/// throttled heartbeat so drafts stay protected past the mtime window.
/// Failed writes never advance `last_refreshed`, so the next sync retries.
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
        affected.extend(state.dirty_roots.iter().cloned());
        if !next_by_root.is_empty() {
            state.panel_files.insert(panel_id, next_by_root.clone());
        }
        let holder_id = state.holder_id.clone();
        for root in affected {
            let changed = previous.get(&root) != next_by_root.get(&root);
            if changed {
                state.dirty_roots.insert(root.clone());
            }
            let union = union_for_root(&state, &root);
            let dirty = state.dirty_roots.contains(&root);
            let due = !union.is_empty()
                && state
                    .last_refreshed
                    .get(&root)
                    .is_none_or(|last| now.duration_since(*last) >= DRAFT_LEASE_REFRESH_INTERVAL);
            if dirty || due {
                updates.push((root, holder_id.clone(), union));
            }
        }
    }
    let mut succeeded: Vec<(PathBuf, HashSet<String>)> = Vec::new();
    for (root, holder_id, files) in updates {
        if update_holder(&root, &holder_id, &files).is_ok() {
            succeeded.push((root, files));
        }
    }
    if !succeeded.is_empty() {
        let mut state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
        for (root, written) in succeeded {
            if union_for_root(&state, &root) == written {
                state.dirty_roots.remove(&root);
            }
            if written.is_empty() {
                state.last_refreshed.remove(&root);
            } else {
                state.last_refreshed.insert(root, now);
            }
        }
    }
}

#[cfg(test)]
pub(super) fn register_draft_ref_for_holder(root: &Path, holder_id: &str, file: &str) {
    let _guard = acquire_attachments_lock(root).expect("acquire lock");
    register_draft_ref_for_holder_locked(root, holder_id, file).expect("register draft ref");
}

#[cfg(test)]
pub(super) fn acquire_lock_with_hook_for_test(
    root: &Path,
    timeout: Duration,
    after_create: &dyn Fn(u64),
) -> Result<AttachmentsLockGuard, String> {
    acquire_attachments_lock_with_timeout(root, timeout, Some(after_create))
}

#[cfg(test)]
pub(super) fn test_lock_payload(pid: u32, host: &str, platform: &str, generation: u64) -> String {
    serde_json::json!({
        "pid": pid,
        "host": host,
        "platform": platform,
        "token": "test",
        "created_at": epoch_millis().saturating_sub(120_000),
        "gen": generation.to_string(),
    })
    .to_string()
}

#[cfg(test)]
pub(super) fn test_host_and_platform() -> (String, &'static str) {
    (current_host_name(), current_platform())
}

#[cfg(test)]
pub(super) fn test_set_last_refreshed(root: &Path, when: Instant) {
    let mut state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
    state.last_refreshed.insert(root.to_path_buf(), when);
}

#[cfg(test)]
pub(super) fn test_last_refreshed(root: &Path) -> Option<Instant> {
    let state = lease_state().lock().unwrap_or_else(|error| error.into_inner());
    state.last_refreshed.get(root).copied()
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

//! Local chat attachments, hosted clipboard images, bounded thumbnail cache and
//! links that reuse the existing wide chat and report preview.
use super::*;
use gpui::{ClipboardEntry, Image, ImageFormat};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Cursor, Read};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::SystemTime;

/// Project-relative directory that hosts pasted chat images. The same layout is
/// reclaimed by `v2/gc.mjs` (`bus_gc`), so keep the two in sync.
pub(super) const ATTACHMENTS_REL_DIR: &str = ".agent-bus/attachments";
const HOSTED_PREFIX: &str = "paste-";
const THUMBNAIL_MAX_EDGE: u32 = 320;
const THUMBNAIL_MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const THUMBNAIL_MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const THUMBNAIL_CACHE_ITEMS: usize = 64;
const THUMBNAIL_CACHE_BYTES: usize = 16 * 1024 * 1024;

fn local_path(raw: &str, root: &Path) -> Option<PathBuf> {
    let raw = raw.trim().trim_matches(['"', '`', '<', '>']);
    if raw.starts_with("file://") {
        return crate::file_uri::file_uri_to_local_path(raw);
    }
    if raw.is_empty() || raw.contains("://") || raw.starts_with("//") || raw.starts_with("\\\\") {
        return None;
    }
    let path = PathBuf::from(raw.replace("%20", " "));
    if path.is_absolute() {
        return Some(path);
    }
    if !root.is_absolute()
        || path.components().any(|part| {
            matches!(part, std::path::Component::ParentDir | std::path::Component::Prefix(_))
        })
    {
        return None;
    }
    Some(root.join(path))
}

/// Resolve a draft/message attachment against the project root. Hosted pastes
/// (`.agent-bus/attachments/...`), user-picked absolute paths and historical
/// `%TEMP%/pebrel-chat-*` files all resolve through this single entry point.
pub(super) fn attachment_path(raw: &str, root: &Path) -> Option<PathBuf> {
    local_path(raw, root)
}

/// Image attachments get an inline thumbnail; PDFs and documents stay chips.
pub(super) fn is_image_attachment(raw: &str) -> bool {
    Path::new(raw.trim()).extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
        matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
    })
}

pub(super) fn attachments_dir(root: &Path) -> PathBuf {
    root.join(".agent-bus").join("attachments")
}

pub(super) fn bare_path_tokens(body: &str) -> impl Iterator<Item = &str> {
    // Inline code backticks end a path token: punctuation or CJK prose after
    // the closing backtick must never be swallowed into the chip path.
    body.split(|c: char| c.is_whitespace() || c == '`')
        .map(|s| {
            s.trim_matches([
                '`', '"', '\'', '(', ')', '[', ']', '{', '}', ',', '，', '。', '、', ';', '；', ':',
                '：', '!', '！', '?', '？',
            ])
        })
        .filter(|s| {
            (s.starts_with("file://")
                || s.starts_with(".agent-bus/")
                || s.starts_with("pebrel_app/")
                || Path::new(s).is_absolute())
                && Path::new(s).extension().is_some()
        })
}

pub(super) fn bare_paths(body: &str) -> Vec<String> {
    bare_path_tokens(body).take(12).map(str::to_owned).collect()
}

// ---------------- Hosted clipboard images ----------------

/// Stored bytes plus the extension they are published under. BMP (clipboard
/// screenshots) is uncompressed and is transcoded to compact PNG; formats that
/// are already compact keep their original bytes.
fn encode_hosted_image(bytes: &[u8]) -> Result<(&'static str, Vec<u8>), String> {
    let format = image::guess_format(bytes).map_err(|_| "无法识别图片".to_owned())?;
    let extension = format.extensions_str().first().ok_or_else(|| "无法识别图片".to_owned())?;
    if format == image::ImageFormat::Bmp {
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| "无法识别图片".to_owned())?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(THUMBNAIL_MAX_DECODE_BYTES);
        reader.limits(limits);
        let decoded = reader.decode().map_err(|_| "无法识别图片".to_owned())?;
        let mut png = Cursor::new(Vec::new());
        decoded
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|_| "无法转存图片".to_owned())?;
        return Ok(("png", png.into_inner()));
    }
    Ok((extension, bytes.to_vec()))
}

fn hosted_file_name(extension: &str, bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(32);
    for byte in digest.iter().take(8) {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{HOSTED_PREFIX}{hex}.{extension}")
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", std::process::id())
}

/// Publish a pasted image into `<project>/.agent-bus/attachments/` and return
/// its project-relative path. Names are content-addressed so re-pasting the
/// same image reuses one file, and the file is published atomically (dotfile
/// temp + rename) so GC never observes a partial write.
pub(super) fn host_pasted_image(root: &Path, bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Err("无法识别图片".into());
    }
    let (extension, stored) = encode_hosted_image(bytes)?;
    let directory = attachments_dir(root);
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let name = hosted_file_name(extension, &stored);
    let relative = format!("{ATTACHMENTS_REL_DIR}/{name}");
    let target = directory.join(&name);
    if target.is_file() {
        // A file that already existed is either another draft's paste or a
        // message reference: never claim it as deletable for this draft.
        return Ok(relative);
    }
    let temp = directory.join(format!(".{name}.{}.tmp", unique_suffix()));
    if let Err(error) = std::fs::write(&temp, &stored) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.to_string());
    }
    match std::fs::rename(&temp, &target) {
        Ok(()) => {}
        Err(_) if target.is_file() => {
            let _ = std::fs::remove_file(&temp);
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            return Err(error.to_string());
        }
    }
    mark_unsent(&normalized_key(&target));
    Ok(relative)
}

fn normalized_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Hosted files created by a paste in this app session and not sent yet.
/// Sending transfers ownership to the stored message; removing an unsent draft
/// releases it. Files that already existed before a paste are never tracked.
fn unsent_registry() -> &'static Mutex<HashSet<PathBuf>> {
    static UNSENT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    UNSENT.get_or_init(Default::default)
}

fn mark_unsent(key: &Path) {
    let mut unsent = unsent_registry().lock().unwrap_or_else(|error| error.into_inner());
    unsent.insert(key.to_path_buf());
}

/// Ownership of sent attachments moves from the draft to the message.
pub(super) fn commit_sent_attachments(root: &Path, files: &[String]) {
    let mut unsent = unsent_registry().lock().unwrap_or_else(|error| error.into_inner());
    for file in files {
        if let Some(path) = attachment_path(file, root) {
            unsent.remove(&normalized_key(&path));
        }
    }
}

/// Drop one attachment from an unsent draft. Only a hosted paste created by
/// this session and not referenced by any other draft or message is deleted;
/// user-picked files, restored sent attachments and legacy Temp paths are kept.
pub(super) fn release_draft_attachment(root: &Path, file: &str, still_referenced: bool) {
    let Some(path) = attachment_path(file, root) else { return };
    let key = normalized_key(&path);
    let mut unsent = unsent_registry().lock().unwrap_or_else(|error| error.into_inner());
    if still_referenced || !unsent.contains(&key) {
        return;
    }
    unsent.remove(&key);
    drop(unsent);
    let _ = std::fs::remove_file(&path);
}

/// Refresh the retention window of hosted files still sitting in a stashed
/// draft so a long-lived session's active draft is never collected as orphan.
pub(super) fn touch_draft_attachments(root: &Path, files: &[String]) {
    let now = SystemTime::now();
    for file in files {
        if !file.trim_start().starts_with(ATTACHMENTS_REL_DIR) {
            continue;
        }
        let Some(path) = attachment_path(file, root) else { continue };
        if let Ok(handle) = std::fs::OpenOptions::new().write(true).open(&path) {
            let _ = handle.set_modified(now);
        }
    }
}

/// Test seam: forget all session-local unsent ownership.
#[cfg(test)]
pub(super) fn clear_unsent_attachments() {
    unsent_registry().lock().unwrap_or_else(|error| error.into_inner()).clear();
}

// ---------------- Bounded background thumbnail cache ----------------

#[derive(Clone, PartialEq, Eq, Hash)]
struct ThumbKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    length: u64,
}

/// Decoded thumbnail ready for `img(...)`: PNG bytes scaled to
/// [`THUMBNAIL_MAX_EDGE`] plus the original pixel dimensions.
pub(super) struct Thumbnail {
    pub(super) image: Arc<Image>,
    pub(super) width: u32,
    pub(super) height: u32,
}

struct CacheEntry {
    key: ThumbKey,
    result: Result<Arc<Thumbnail>, String>,
    bytes: usize,
}

struct CacheState {
    entries: VecDeque<CacheEntry>,
    bytes: usize,
    inflight: HashMap<ThumbKey, Arc<(Mutex<bool>, Condvar)>>,
}

fn cache_state() -> &'static Mutex<CacheState> {
    static CACHE: OnceLock<Mutex<CacheState>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(CacheState {
            entries: VecDeque::new(),
            bytes: 0,
            inflight: HashMap::new(),
        })
    })
}

fn store_entry(state: &mut CacheState, key: ThumbKey, result: Result<Arc<Thumbnail>, String>) {
    if let Some(index) = state.entries.iter().position(|entry| entry.key == key) {
        if let Some(old) = state.entries.remove(index) {
            state.bytes = state.bytes.saturating_sub(old.bytes);
        }
    }
    let bytes = result.as_ref().map(|thumbnail| thumbnail.image.bytes.len()).unwrap_or(0);
    state.bytes += bytes;
    state.entries.push_back(CacheEntry { key, result, bytes });
    while state.entries.len() > THUMBNAIL_CACHE_ITEMS || state.bytes > THUMBNAIL_CACHE_BYTES {
        if state.entries.len() <= 1 {
            break;
        }
        if let Some(old) = state.entries.pop_front() {
            state.bytes = state.bytes.saturating_sub(old.bytes);
        }
    }
}

fn decode_thumbnail(path: &Path) -> Result<Arc<Thumbnail>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| "附件不存在".to_owned())?
        .take(THUMBNAIL_MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取附件".to_owned())?;
    if bytes.len() as u64 > THUMBNAIL_MAX_FILE_BYTES {
        return Err("附件超出预览限制".into());
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "无法解码图片".to_owned())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(THUMBNAIL_MAX_DECODE_BYTES);
    reader.limits(limits);
    let original = reader.decode().map_err(|_| "无法解码图片".to_owned())?;
    let width = original.width();
    let height = original.height();
    let reduced = original.thumbnail(THUMBNAIL_MAX_EDGE, THUMBNAIL_MAX_EDGE);
    let mut png = Cursor::new(Vec::new());
    reduced.write_to(&mut png, image::ImageFormat::Png).map_err(|_| "无法缩放图片".to_owned())?;
    let image = Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner()));
    Ok(Arc::new(Thumbnail { image, width, height }))
}

fn decode_and_store(path: &Path, key: ThumbKey) -> Result<Arc<Thumbnail>, String> {
    let result = decode_thumbnail(path);
    let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    store_entry(&mut state, key, result.clone());
    result
}

/// Decode and scale one local image attachment off the UI thread. Results
/// (including missing/corrupt failures) are cached in a bounded LRU keyed by
/// path + modification time + length, so file changes invalidate the entry and
/// concurrent callers share a single decode.
pub(super) fn load_thumbnail(path: &Path) -> Result<Arc<Thumbnail>, String> {
    let metadata = std::fs::metadata(path).map_err(|_| "附件不存在".to_owned())?;
    if !metadata.is_file() || metadata.len() > THUMBNAIL_MAX_FILE_BYTES {
        return Err("附件超出预览限制".into());
    }
    let key = ThumbKey {
        path: path.to_path_buf(),
        modified: metadata.modified().ok(),
        length: metadata.len(),
    };
    let state = cache_state();
    let waiter = {
        let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(index) = state.entries.iter().position(|entry| entry.key == key) {
            if let Some(entry) = state.entries.remove(index) {
                let result = entry.result.clone();
                state.entries.push_back(entry);
                return result;
            }
        }
        match state.inflight.get(&key) {
            Some(waiter) => Some(waiter.clone()),
            None => {
                state.inflight.insert(key.clone(), Arc::new((Mutex::new(false), Condvar::new())));
                None
            }
        }
    };
    if let Some(waiter) = waiter {
        // Another thread is decoding this exact file version: wait for it and
        // reuse the cached outcome instead of decoding twice.
        let (lock, condvar) = &*waiter;
        let mut done = lock.lock().unwrap_or_else(|error| error.into_inner());
        while !*done {
            done = condvar.wait(done).unwrap_or_else(|error| error.into_inner());
        }
        drop(done);
        return load_thumbnail(path);
    }
    let result = decode_and_store(path, key.clone());
    let waiter = state.lock().unwrap_or_else(|error| error.into_inner()).inflight.remove(&key);
    if let Some(waiter) = waiter {
        let (lock, condvar) = &*waiter;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        condvar.notify_all();
    }
    result
}

/// Test seam: number of cached entries and encoded bytes.
#[cfg(test)]
pub(super) fn thumbnail_cache_len() -> (usize, usize) {
    let state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    (state.entries.len(), state.bytes)
}

/// Test seam: reset the shared thumbnail cache between cases.
#[cfg(test)]
pub(super) fn clear_thumbnail_cache() {
    let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    state.entries.clear();
    state.bytes = 0;
}

const THUMBNAIL_REGISTRY_SLOTS: usize = 128;

#[derive(Clone)]
enum ThumbSlot {
    Pending(u64),
    Ready(Arc<Thumbnail>),
    Failed,
}

pub(super) enum ThumbnailState {
    Loading,
    Ready(Arc<Thumbnail>),
    Failed,
}

#[derive(Clone)]
struct SlotEntry {
    slot: ThumbSlot,
    seq: u64,
}

#[derive(Default)]
struct RegistryState {
    entries: HashMap<String, SlotEntry>,
    next_generation: u64,
    next_seq: u64,
}

impl RegistryState {
    fn insert(&mut self, key: String, slot: ThumbSlot) {
        self.next_seq += 1;
        self.entries.insert(key, SlotEntry { slot, seq: self.next_seq });
        // Bound per-registry observations so a long-lived view never pins more
        // thumbnails than the shared LRU budget can retire. In-flight slots
        // are kept until their request lands.
        while self.entries.len() > THUMBNAIL_REGISTRY_SLOTS {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| !matches!(entry.slot, ThumbSlot::Pending(_)))
                .min_by_key(|(_, entry)| entry.seq)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    self.entries.remove(&key);
                }
                None => break,
            }
        }
    }

    fn state_for(&self, key: &str) -> ThumbnailState {
        match self.entries.get(key).map(|entry| &entry.slot) {
            Some(ThumbSlot::Ready(thumbnail)) => ThumbnailState::Ready(thumbnail.clone()),
            Some(ThumbSlot::Failed) => ThumbnailState::Failed,
            Some(ThumbSlot::Pending(_)) => ThumbnailState::Loading,
            None => ThumbnailState::Failed,
        }
    }

    fn begin(&mut self, key: &str) -> Option<u64> {
        if self.entries.contains_key(key) {
            return None;
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        self.insert(key.to_owned(), ThumbSlot::Pending(generation));
        Some(generation)
    }

    /// Store a background result only when it belongs to the still-pending
    /// request generation: a `forget`/`clear` followed by a new request must
    /// not accept the stale task's answer.
    fn accept(&mut self, key: &str, generation: u64, result: Result<Arc<Thumbnail>, String>) -> bool {
        let current = matches!(
            self.entries.get(key).map(|entry| &entry.slot),
            Some(ThumbSlot::Pending(current)) if *current == generation
        );
        if !current {
            return false;
        }
        let slot = match result {
            Ok(thumbnail) => ThumbSlot::Ready(thumbnail),
            Err(_) => ThumbSlot::Failed,
        };
        self.insert(key.to_owned(), slot);
        true
    }
}

/// Per-view thumbnail slots backed by the shared bounded decode cache. A view
/// stores one registry; rendering calls [`Self::resolve`] which never blocks
/// the UI thread and notifies the view when a background decode lands.
#[derive(Clone, Default)]
pub(super) struct ThumbnailRegistry {
    state: Arc<Mutex<RegistryState>>,
}

impl ThumbnailRegistry {
    pub(super) fn resolve<T: 'static>(
        &self,
        raw: &str,
        root: &Path,
        cx: &mut Context<T>,
    ) -> ThumbnailState {
        let Some(path) = attachment_path(raw, root) else {
            return ThumbnailState::Failed;
        };
        let key = path.to_string_lossy().into_owned();
        let generation = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.entries.contains_key(&key) {
                return state.state_for(&key);
            }
            match state.begin(&key) {
                Some(generation) => generation,
                None => return state.state_for(&key),
            }
        };
        let registry = self.clone();
        let slot_key = key;
        let load_path = path;
        let task = cx.background_executor().spawn(async move { load_thumbnail(&load_path) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            registry
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .accept(&slot_key, generation, result);
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        ThumbnailState::Loading
    }

    /// Drop one slot so the next render retries (for example after the file
    /// was replaced or restored). Any in-flight decode for the old generation
    /// is ignored when it lands.
    pub(super) fn forget(&self, raw: &str, root: &Path) {
        let Some(path) = attachment_path(raw, root) else { return };
        let key = path.to_string_lossy().into_owned();
        self.state.lock().unwrap_or_else(|error| error.into_inner()).entries.remove(&key);
    }

    pub(super) fn clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.entries.clear();
    }
}

#[test]
fn chat_paths_are_local_and_project_relative() {
    let root = std::env::temp_dir();
    assert_eq!(local_path(".agent-bus/a%20b.md", &root), Some(root.join(".agent-bus/a b.md")));
    assert!(local_path("https://example.com/a.md", &root).is_none());
    assert!(local_path("../a.md", &root).is_none());
    assert_eq!(
        bare_paths("报告 `.agent-bus/report.md` 和 pebrel_app/src/main.rs"),
        [".agent-bus/report.md", "pebrel_app/src/main.rs"]
    );
}

#[test]
fn bare_paths_stop_at_inline_code_end_and_trailing_punctuation() {
    assert_eq!(
        bare_paths(
            "已改 `pebrel_app/resources/skills/pebrel-multi-agent/v2/orch-daemon.mjs`, 但漏更新"
        ),
        ["pebrel_app/resources/skills/pebrel-multi-agent/v2/orch-daemon.mjs"]
    );
    assert_eq!(
        bare_paths("`pebrel_app/src/main.rs`，但漏更新；以及 `.agent-bus/report.md`。"),
        ["pebrel_app/src/main.rs", ".agent-bus/report.md"]
    );
    assert_eq!(
        bare_paths("`pebrel_app/src/main.rs`但漏更新"),
        ["pebrel_app/src/main.rs"]
    );
    assert_eq!(
        bare_paths(
            "先看 `.agent-bus/a.md`、再改 `pebrel_app/src/b.rs`，最后读 `file:///tmp/c.txt`。"
        ),
        [".agent-bus/a.md", "pebrel_app/src/b.rs", "file:///tmp/c.txt"]
    );
    // The reported tail without a project prefix must not produce a bogus chip.
    assert!(bare_paths("`orch-daemon.mjs`, 但漏更新").is_empty());
    // Markdown links stay owned by the markdown renderer, not bare chips.
    assert!(bare_paths("详见 [报告](pebrel_app/src/main.rs)。").is_empty());
}

impl TeamsPanel {
    fn add_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            let file = path.to_string_lossy().into_owned();
            if !self.chat_files.contains(&file) {
                self.chat_files.push(file);
            }
        }
        cx.notify();
    }

    pub(super) fn pick_chat_files(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("添加图片或文件".into()),
        });
        let key = self.draft_key();
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |panel, cx| {
                if key.is_none() || key != panel.draft_key() {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => panel.add_files(paths, cx),
                    Ok(Ok(None)) => (),
                    _ => {
                        panel.feedback_error(FeedbackSource::Chat, "无法打开文件选择器".into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Remove one attachment from the visible draft. Hosted pastes owned by
    /// this unsent draft are deleted at once; anything still referenced by
    /// another draft, a sent message or a legacy Temp path only leaves the
    /// draft list.
    pub(super) fn remove_draft_file(&mut self, file: &str, cx: &mut Context<Self>) {
        self.chat_files.retain(|item| item != file);
        let still_referenced = self.chat_files.iter().any(|item| item == file)
            || self.drafts.values().any(|draft| draft.files.iter().any(|item| item == file));
        if let Some(project) = &self.data.project {
            release_draft_attachment(Path::new(&project.root), file, still_referenced);
        }
        if self.release_deferred_follow(cx) {
            self.start_fetch(cx);
        }
        cx.notify();
    }

    pub(super) fn paste_chat_files(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else { return };
        let mut paths = Vec::new();
        for entry in &item.entries {
            if let ClipboardEntry::ExternalPaths(files) = entry {
                paths.extend(files.paths().iter().cloned());
            }
        }
        if paths.is_empty() {
            if let Some(bytes) = item.entries.iter().find_map(|e| match e {
                ClipboardEntry::Image(i) => Some(&i.bytes),
                _ => None,
            }) {
                let Some(project) = &self.data.project else {
                    self.feedback_error(FeedbackSource::Chat, "无法保存图片：当前没有选中的团队".into());
                    cx.notify();
                    return;
                };
                match host_pasted_image(Path::new(&project.root), bytes) {
                    Ok(relative) => paths.push(PathBuf::from(relative)),
                    Err(error) => {
                        self.feedback_error(FeedbackSource::Chat, error);
                        cx.notify();
                        return;
                    }
                }
            } else if let Some(text) = item.text() {
                let Some(project) = &self.data.project else { return };
                for line in text.lines() {
                    let Some(path) =
                        local_path(line, Path::new(&project.root)).filter(|p| p.is_file())
                    else {
                        return;
                    };
                    paths.push(path);
                }
                if paths.is_empty() {
                    return;
                }
            } else {
                return;
            }
        }
        cx.stop_propagation();
        self.add_files(paths, cx);
    }

    pub(super) fn open_chat_path(&mut self, raw: &str, cx: &mut Context<Self>) {
        let Some(project) = &self.data.project else { return };
        let Some(path) = local_path(raw, Path::new(&project.root)) else { return };
        let generation = self.generation;
        let load = cx.background_executor().spawn(async move {
            let meta = std::fs::metadata(&path).ok().filter(|meta| meta.is_file())?;
            let media = crate::platform::file_preview::supports(&path);
            let body = if media {
                Some(String::new())
            } else if meta.len() <= 2_000_000 {
                std::fs::read_to_string(&path).ok().filter(|s| !s.contains('\0'))
            } else {
                None
            };
            Some((path, media, body))
        });
        self.report_task = Some(cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = this.update(cx, |panel, cx| {
                if generation != panel.generation {
                    return;
                }
                let Some((path, media, body)) = result else {
                    panel.feedback_error(FeedbackSource::Chat, "找不到本地文件".into());
                    cx.notify();
                    return;
                };
                let Some(body) = body else {
                    let extension =
                        path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
                    if matches!(
                        extension.as_str(),
                        "doc"
                            | "docx"
                            | "xls"
                            | "xlsx"
                            | "ppt"
                            | "pptx"
                            | "pdf"
                            | "mp3"
                            | "mp4"
                            | "mov"
                            | "zip"
                            | "txt"
                            | "md"
                            | "csv"
                    ) {
                        panel.open_document(path, cx);
                    } else {
                        reveal_in_file_manager(&path);
                    }
                    return;
                };
                panel.preview_media = media.then(|| {
                    cx.new(|cx| crate::gpui_shell::file_preview::FilePreview::new(path.clone(), cx))
                });
                panel.report_preview =
                    Some(ReportPreview { title: path.display().to_string(), body, error: None });
                panel.local_preview = Some(path);
                cx.notify();
            });
        }));
    }

    pub(super) fn file_chips(
        &self,
        files: &[String],
        key: &str,
        draft: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        file_chips_element(files, key, draft, &cx.entity().downgrade())
    }
}

pub(super) fn file_chips_element(
    files: &[String],
    key: &str,
    draft: bool,
    panel: &gpui::WeakEntity<TeamsPanel>,
) -> gpui::AnyElement {
    let mut row = h_flex().w_full().flex_wrap().gap_1();
    for (index, file) in files.iter().enumerate() {
        let path = Path::new(file);
        let icon = if crate::platform::file_preview::supports(path) { "▧" } else { "↗" };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let open = file.clone();
        row = row.child(
            Button::new(SharedString::from(format!("file-{key}-{index}")))
                .small()
                .max_w(gpui::relative(0.8))
                .child(div().truncate().child(format!("{icon} {name}")))
                .on_click(chat_listener(panel, move |panel, _, _, cx| {
                    panel.open_chat_path(&open, cx)
                })),
        );
        if draft {
            let remove = file.clone();
            row = row.child(
                Button::new(SharedString::from(format!("remove-file-{index}")))
                    .small()
                    .ghost()
                    .label("×")
                    .on_click(chat_listener(panel, move |panel, _, _, cx| {
                        panel.remove_draft_file(&remove, cx);
                    })),
            );
        }
    }
    row.into_any_element()
}

#[cfg(test)]
#[path = "chat_files_tests.rs"]
mod tests;

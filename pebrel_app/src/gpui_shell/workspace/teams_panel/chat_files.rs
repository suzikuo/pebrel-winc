//! Local chat attachments, hosted clipboard images, bounded thumbnail cache and
//! links that reuse the existing wide chat and report preview.
use super::*;
use crate::gpui_shell::theme::{card_divider_color, settings_panel_bg};
use gpui::ClipboardEntry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Cursor, Read};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

#[path = "chat_files_lease.rs"]
mod lease;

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
/// WSL teams map guest POSIX paths, WSL-root-relative paths and same-distro
/// `\\wsl.localhost\<distro>\...` / `\\wsl$\<distro>\...` UNC paths onto one
/// canonical host UNC share so thumbnails, galleries, HD decode and Explorer
/// reveal all see one host location and resolved attachments round-trip.
pub(super) fn attachment_path(
    raw: &str,
    root: &Path,
    wsl_distro: Option<&str>,
) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches(['"', '`', '<', '>']);
    let distro = wsl_distro.map(str::trim).filter(|distro| !distro.is_empty());
    if let Some(distro) = distro {
        if !trimmed.is_empty() && !trimmed.starts_with("file://") && !trimmed.contains("://") {
            let decoded = trimmed.replace("%20", " ");
            if decoded.starts_with('/') && !decoded.starts_with("//") {
                if Path::new(&decoded)
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
                {
                    return None;
                }
                let guest = crate::display::side_panel::normalize_wsl_guest_path(&decoded);
                return Some(crate::shell_detect::wsl_unc_path(distro, &guest));
            }
            if decoded.starts_with("\\\\") || decoded.starts_with("//") {
                let Some(guest) = wsl_guest_root_for(&decoded, distro) else {
                    return None;
                };
                if Path::new(&guest)
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
                {
                    return None;
                }
                return Some(crate::shell_detect::wsl_unc_path(distro, &guest));
            }
            let path = Path::new(&decoded);
            if !path.is_absolute() {
                let root_raw = root.to_string_lossy();
                if let Some(guest_root) = wsl_guest_root_for(&root_raw, distro) {
                    if path.components().any(|part| {
                        matches!(
                            part,
                            std::path::Component::ParentDir | std::path::Component::Prefix(_)
                        )
                    }) {
                        return None;
                    }
                    let relative = decoded.replace('\\', "/");
                    let relative = relative.trim_start_matches('/');
                    if relative.is_empty() {
                        return None;
                    }
                    let guest = if guest_root == "/" {
                        format!("/{relative}")
                    } else {
                        format!("{guest_root}/{relative}")
                    };
                    return Some(crate::shell_detect::wsl_unc_path(distro, &guest));
                }
            }
        }
    }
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
    let extension = match format {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::Bmp => {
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
        _ => return Err("无法识别图片".into()),
    };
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
    // Hold the cross-process attachments lock across checking target.is_file(),
    // publishing any missing file, and writing the draft lease: this serializes
    // against `v2/gc.mjs` so GC can neither delete a reused expired orphan nor
    // leave us returning a path to a file it just unlinked.
    let _guard = lease::acquire_attachments_lock(root)?;
    if target.is_file() {
        lease::register_draft_ref_locked(root, &relative)?;
        return Ok(relative);
    }
    let temp = directory.join(format!(".{name}.{}.tmp", unique_suffix()));
    if let Err(error) = std::fs::write(&temp, &stored) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.to_string());
    }
    let created_new = match std::fs::rename(&temp, &target) {
        Ok(()) => true,
        Err(_) if target.is_file() => {
            let _ = std::fs::remove_file(&temp);
            false
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            return Err(error.to_string());
        }
    };
    if let Err(error) = lease::register_draft_ref_locked(root, &relative) {
        if created_new {
            let _ = std::fs::remove_file(&target);
        }
        return Err(error);
    }
    Ok(relative)
}

/// Drop one attachment from an unsent draft. Releases this process's draft
/// lease under the shared generation-fenced lock unless another draft in the
/// same project still references it. Physical deletion of hosted files is
/// delegated exclusively to `v2/gc.mjs` (`bus_gc`), which checks authoritative
/// persistent message references in SQLite under the same lock so a creator
/// can never unlink a file reused and sent by another holder.
pub(super) fn release_draft_attachment(root: &Path, file: &str, still_referenced: bool) {
    release_draft_attachment_for_panel(root, file, still_referenced, None);
}

fn release_draft_attachment_for_panel(
    root: &Path,
    file: &str,
    still_referenced: bool,
    exclude_panel: Option<gpui::EntityId>,
) {
    if still_referenced {
        return;
    }
    lease::release_draft_ref(root, file, exclude_panel);
}

#[cfg(test)]
pub(super) fn clear_draft_leases() {
    lease::clear_draft_leases();
}

#[cfg(test)]
pub(super) fn draft_ref_names(root: &Path) -> HashSet<String> {
    lease::draft_ref_names(root)
}

// ---------------- Bounded background thumbnail cache ----------------

#[derive(Clone, PartialEq, Eq, Hash)]
struct ThumbKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    length: u64,
}

/// Decoded thumbnail ready for `img(...)`: BGRA [`gpui::RenderImage`] scaled to
/// [`THUMBNAIL_MAX_EDGE`] plus the original pixel dimensions. Using
/// `RenderImage` keeps thumbnails strictly inside this module's bounded LRU
/// instead of GPUI's unbounded app asset cache.
pub(super) struct Thumbnail {
    pub(super) image: Arc<gpui::RenderImage>,
    pub(super) width: u32,
    pub(super) height: u32,
}

struct CacheEntry {
    key: ThumbKey,
    result: Result<Arc<Thumbnail>, String>,
    bytes: usize,
}

struct RetiredImage {
    image: Arc<gpui::RenderImage>,
    /// Tracks whether any view/registry still holds the owning `Thumbnail`.
    /// Once `owner.strong_count() == 0`, no view can render this texture again
    /// and the production retirement callback removes its atlas entry across
    /// all windows.
    owner: std::sync::Weak<Thumbnail>,
    bytes: usize,
}

struct CacheState {
    entries: VecDeque<CacheEntry>,
    bytes: usize,
    inflight: HashMap<ThumbKey, Arc<(Mutex<bool>, Condvar)>>,
    retired: Vec<RetiredImage>,
    retired_bytes: usize,
    /// Items and bytes temporarily moved out of `retired` while
    /// `flush_retired_thumbnails` calls `cx.drop_image` outside the mutex.
    /// Kept charged until atlas cleanup completes so concurrent background
    /// decodes can never exceed the global budget.
    flushing_items: usize,
    flushing_bytes: usize,
    /// Monotonically incremented only when at least one retired image is
    /// actually dropped from window atlases, waking `ThumbSlot::Backpressured`
    /// slots without idle retry thrash.
    retirement_epoch: u64,
    retirement_scheduled: bool,
}

impl CacheState {
    fn charged_items(&self) -> usize {
        self.entries.len() + self.retired.len() + self.flushing_items
    }

    fn charged_bytes(&self) -> usize {
        self.bytes + self.retired_bytes + self.flushing_bytes
    }
}

const CACHE_RECLAIMING_ERR: &str = "缩略图缓存正在回收";

fn cache_state() -> &'static Mutex<CacheState> {
    static CACHE: OnceLock<Mutex<CacheState>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(CacheState {
            entries: VecDeque::new(),
            bytes: 0,
            inflight: HashMap::new(),
            retired: Vec::new(),
            retired_bytes: 0,
            flushing_items: 0,
            flushing_bytes: 0,
            retirement_epoch: 0,
            retirement_scheduled: false,
        })
    })
}

fn current_retirement_epoch() -> u64 {
    cache_state().lock().unwrap_or_else(|error| error.into_inner()).retirement_epoch
}

fn retire_thumbnail(state: &mut CacheState, result: Result<Arc<Thumbnail>, String>, bytes: usize) {
    if let Ok(thumbnail) = result {
        state.retired_bytes += bytes;
        state.retired.push(RetiredImage {
            image: thumbnail.image.clone(),
            owner: Arc::downgrade(&thumbnail),
            bytes,
        });
    }
}

/// Remove unreferenced retired thumbnails from every window's sprite atlas.
/// Must run via `cx.defer` outside `render()` so all windows are present in
/// `App.windows`. Entries stay charged in `flushing_items` / `flushing_bytes`
/// throughout the unlocked `cx.drop_image` calls, and pinned entries return
/// to `retired` without advancing `retirement_epoch`.
fn flush_retired_thumbnails(cx: &mut App) {
    flush_retired_thumbnails_inner(cx, None);
}

fn flush_retired_thumbnails_inner(cx: &mut App, on_batch_taken: Option<&dyn Fn()>) {
    let (batch, batch_bytes) = {
        let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
        state.retirement_scheduled = false;
        if state.retired.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut state.retired);
        let batch_bytes = std::mem::replace(&mut state.retired_bytes, 0);
        state.flushing_items += batch.len();
        state.flushing_bytes += batch_bytes;
        (batch, batch_bytes)
    };
    if let Some(hook) = on_batch_taken {
        hook();
    }
    let batch_len = batch.len();
    let mut dropped_any = false;
    let mut still_pinned = Vec::new();
    let mut pinned_bytes = 0_usize;
    for item in batch {
        if item.owner.strong_count() == 0 {
            cx.drop_image(item.image, None);
            dropped_any = true;
        } else {
            pinned_bytes += item.bytes;
            still_pinned.push(item);
        }
    }
    {
        let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
        state.flushing_items = state.flushing_items.saturating_sub(batch_len);
        state.flushing_bytes = state.flushing_bytes.saturating_sub(batch_bytes);
        if !still_pinned.is_empty() {
            state.retired_bytes += pinned_bytes;
            state.retired.extend(still_pinned);
        }
        if dropped_any {
            state.retirement_epoch = state.retirement_epoch.wrapping_add(1);
        }
    }
    if dropped_any {
        cx.refresh_windows();
    }
}

fn schedule_retirement_flush(cx: &mut App) {
    let should_schedule = {
        let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
        if state.retired.is_empty() || state.retirement_scheduled {
            false
        } else {
            state.retirement_scheduled = true;
            true
        }
    };
    if should_schedule {
        cx.defer(flush_retired_thumbnails);
    }
}

fn store_entry(
    state: &mut CacheState,
    key: ThumbKey,
    result: Result<Arc<Thumbnail>, String>,
) -> Result<Arc<Thumbnail>, String> {
    if let Some(index) = state.entries.iter().position(|entry| entry.key == key) {
        if let Some(old) = state.entries.remove(index) {
            state.bytes = state.bytes.saturating_sub(old.bytes);
            retire_thumbnail(state, old.result, old.bytes);
        }
    }
    let bytes = result
        .as_ref()
        .ok()
        .and_then(|thumbnail| thumbnail.image.as_bytes(0))
        .map(<[u8]>::len)
        .unwrap_or(0);
    // Keep retired pixels fully charged against the same hard budget. Never
    // silently drop an evicted image before `cx.drop_image` removes its atlas
    // entry, and only retire one oldest entry per overflow so a single burst
    // does not drain the whole cache into `retired`.
    let over_items = state.charged_items() >= THUMBNAIL_CACHE_ITEMS;
    let over_bytes = state.charged_bytes() + bytes > THUMBNAIL_CACHE_BYTES
        && state.charged_items() > 0;
    if result.is_ok() && (over_items || over_bytes) {
        if let Some(old) = state.entries.pop_front() {
            state.bytes = state.bytes.saturating_sub(old.bytes);
            retire_thumbnail(state, old.result, old.bytes);
        }
        return Err(CACHE_RECLAIMING_ERR.to_owned());
    }
    if result.is_err() && over_items {
        return result;
    }
    state.bytes += bytes;
    state.entries.push_back(CacheEntry { key, result: result.clone(), bytes });
    result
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
    // Only downscale images larger than THUMBNAIL_MAX_EDGE; never upscale
    // small icons/screenshots and waste GPU atlas memory.
    let mut rgba = if width > THUMBNAIL_MAX_EDGE || height > THUMBNAIL_MAX_EDGE {
        original.thumbnail(THUMBNAIL_MAX_EDGE, THUMBNAIL_MAX_EDGE).into_rgba8()
    } else {
        original.into_rgba8()
    };
    // GPUI RenderImage expects BGRA pixels; resize in RGBA first, swap last.
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let image = Arc::new(gpui::RenderImage::new([image::Frame::new(rgba)]));
    Ok(Arc::new(Thumbnail { image, width, height }))
}

fn decode_and_store(path: &Path, key: ThumbKey) -> Result<Arc<Thumbnail>, String> {
    let result = decode_thumbnail(path);
    let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    store_entry(&mut state, key, result)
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

/// Test seam: number of retired entries awaiting atlas cleanup and their charged bytes.
#[cfg(test)]
pub(super) fn retired_thumbnail_counts() -> (usize, usize) {
    let state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    (state.retired.len(), state.retired_bytes)
}

/// Test seam: number of flushing entries currently outside the mutex and their charged bytes.
#[cfg(test)]
pub(super) fn flushing_thumbnail_counts() -> (usize, usize) {
    let state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    (state.flushing_items, state.flushing_bytes)
}

/// Test seam: trigger the production retirement flush callback.
#[cfg(test)]
pub(super) fn flush_retired_thumbnails_for_test(cx: &mut App) {
    schedule_retirement_flush(cx);
}

/// Test seam: run retirement flush synchronously with a hook invoked after
/// moving retired items into `flushing_*` and releasing the cache mutex.
#[cfg(test)]
pub(super) fn flush_retired_thumbnails_with_hook_for_test(cx: &mut App, hook: &dyn Fn()) {
    flush_retired_thumbnails_inner(cx, Some(hook));
}

/// Test seam: reset the shared thumbnail cache between cases.
#[cfg(test)]
pub(super) fn clear_thumbnail_cache() {
    let mut state = cache_state().lock().unwrap_or_else(|error| error.into_inner());
    state.entries.clear();
    state.bytes = 0;
    state.retired.clear();
    state.retired_bytes = 0;
    state.flushing_items = 0;
    state.flushing_bytes = 0;
    state.retirement_epoch = 0;
    state.retirement_scheduled = false;
}

/// Hard per-view budgets: at most this many decodes may be in flight and at
/// most this many settled (Ready/Failed) thumbnails are remembered. A render
/// pass with more unique images than the view capacity degrades the overflow
/// to the chip fallback without evicting settled entries, so nothing re-queues
/// on every frame; [`ThumbnailRegistry::retain`] recycles slots when the
/// visible window changes.
const THUMBNAIL_REGISTRY_PENDING: usize = 48;
const THUMBNAIL_REGISTRY_SETTLED: usize = 128;
/// Settled slots are revalidated against the file identity on this interval so
/// a replaced, deleted or restored image refreshes without blocking the UI.
const THUMBNAIL_REVALIDATE_AFTER: Duration = Duration::from_secs(3);

fn thumbnail_identity(path: &Path) -> Option<ThumbKey> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > THUMBNAIL_MAX_FILE_BYTES {
        return None;
    }
    Some(ThumbKey {
        path: path.to_path_buf(),
        modified: metadata.modified().ok(),
        length: metadata.len(),
    })
}

#[derive(Clone)]
enum ThumbSlot {
    Pending(u64),
    Ready(Arc<Thumbnail>),
    Failed,
    /// Deferred after `CACHE_RECLAIMING_ERR` observed at `retirement_epoch`.
    /// Stays degraded (no idle decode retries) until `retirement_epoch` advances.
    Backpressured(u64),
}

pub(super) enum ThumbnailState {
    Loading,
    Ready(Arc<Thumbnail>),
    Failed,
}

#[derive(Clone)]
struct SlotEntry {
    slot: ThumbSlot,
    identity: Option<ThumbKey>,
    checked_at: Instant,
}

enum Admission {
    Cached(ThumbnailState),
    Start(u64),
    Degraded,
}

#[derive(Default)]
struct RegistryState {
    entries: HashMap<String, SlotEntry>,
    next_generation: u64,
}

impl RegistryState {
    fn pending_count(&self) -> usize {
        self.entries.values().filter(|entry| matches!(entry.slot, ThumbSlot::Pending(_))).count()
    }

    fn settled_count(&self) -> usize {
        self.entries.len() - self.pending_count()
    }

    fn state_for(&self, key: &str) -> ThumbnailState {
        match self.entries.get(key).map(|entry| &entry.slot) {
            Some(ThumbSlot::Ready(thumbnail)) => ThumbnailState::Ready(thumbnail.clone()),
            Some(ThumbSlot::Failed | ThumbSlot::Backpressured(_)) => ThumbnailState::Failed,
            Some(ThumbSlot::Pending(_)) => ThumbnailState::Loading,
            None => ThumbnailState::Failed,
        }
    }

    fn admit(&mut self, key: &str, retirement_epoch: u64) -> Admission {
        if let Some(entry) = self.entries.get(key) {
            match entry.slot {
                ThumbSlot::Backpressured(seen_epoch) if seen_epoch != retirement_epoch => {
                    // Atlas cleanup reclaimed memory; fall through to retry once.
                    if self.pending_count() >= THUMBNAIL_REGISTRY_PENDING {
                        return Admission::Degraded;
                    }
                    self.next_generation += 1;
                    let generation = self.next_generation;
                    self.entries.insert(
                        key.to_owned(),
                        SlotEntry {
                            slot: ThumbSlot::Pending(generation),
                            identity: None,
                            checked_at: Instant::now(),
                        },
                    );
                    return Admission::Start(generation);
                }
                ThumbSlot::Backpressured(_) => return Admission::Degraded,
                _ => return Admission::Cached(self.state_for(key)),
            }
        }
        // Never evict a settled entry to admit a new one: re-queuing images
        // that are still on screen would thrash every frame. Candidates beyond
        // the capacity degrade to `Failed` (chip fallback) without being
        // recorded, so a later frame admits them once slots are released.
        if self.pending_count() >= THUMBNAIL_REGISTRY_PENDING
            || self.settled_count() >= THUMBNAIL_REGISTRY_SETTLED
        {
            return Admission::Degraded;
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        self.entries.insert(
            key.to_owned(),
            SlotEntry {
                slot: ThumbSlot::Pending(generation),
                identity: None,
                checked_at: Instant::now(),
            },
        );
        Admission::Start(generation)
    }

    fn due_for_recheck(&mut self, key: &str) -> bool {
        let Some(entry) = self.entries.get_mut(key) else { return false };
        if matches!(entry.slot, ThumbSlot::Pending(_) | ThumbSlot::Backpressured(_)) {
            return false;
        }
        if entry.checked_at.elapsed() < THUMBNAIL_REVALIDATE_AFTER {
            return false;
        }
        entry.checked_at = Instant::now();
        true
    }

    fn accept(
        &mut self,
        key: &str,
        generation: u64,
        result: Result<Arc<Thumbnail>, String>,
        identity: Option<ThumbKey>,
        observed_epoch: u64,
    ) -> bool {
        let current = matches!(
            self.entries.get(key).map(|entry| &entry.slot),
            Some(ThumbSlot::Pending(current)) if *current == generation
        );
        if !current {
            return false;
        }
        let slot = match result {
            Ok(thumbnail) => ThumbSlot::Ready(thumbnail),
            Err(error) if error == CACHE_RECLAIMING_ERR => {
                // Transient backpressure: stay degraded with zero decode retry
                // until `retirement_epoch` advances after actual atlas cleanup.
                ThumbSlot::Backpressured(observed_epoch)
            }
            Err(_) => ThumbSlot::Failed,
        };
        self.entries.insert(key.to_owned(), SlotEntry { slot, identity, checked_at: Instant::now() });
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
        wsl_distro: Option<&str>,
        cx: &mut Context<T>,
    ) -> ThumbnailState {
        let Some(path) = attachment_path(raw, root, wsl_distro) else {
            schedule_retirement_flush(cx);
            return ThumbnailState::Failed;
        };
        schedule_retirement_flush(cx);
        let key = path.to_string_lossy().into_owned();
        let retirement_epoch = current_retirement_epoch();
        let admission = self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .admit(&key, retirement_epoch);
        match admission {
            Admission::Degraded => ThumbnailState::Failed,
            Admission::Start(generation) => {
                let registry = self.clone();
                let slot_key = key;
                let load_path = path;
                let task = cx.background_executor().spawn(async move {
                    let before_epoch = current_retirement_epoch();
                    let result = load_thumbnail(&load_path);
                    (result, thumbnail_identity(&load_path), before_epoch)
                });
                cx.spawn(async move |this, cx| {
                    let (result, identity, before_epoch) = task.await;
                    registry
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .accept(&slot_key, generation, result, identity, before_epoch);
                    let _ = this.update(cx, |_, cx| {
                        schedule_retirement_flush(cx);
                        cx.notify();
                    });
                })
                .detach();
                ThumbnailState::Loading
            }
            Admission::Cached(cached) => {
                let due = self
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .due_for_recheck(&key);
                if due {
                    let registry = self.clone();
                    let slot_key = key;
                    let check_path = path;
                    let task = cx
                        .background_executor()
                        .spawn(async move { registry.revalidate(&slot_key, &check_path) });
                    cx.spawn(async move |this, cx| {
                        if task.await {
                            let _ = this.update(cx, |_, cx| {
                                schedule_retirement_flush(cx);
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                }
                cached
            }
        }
    }

    fn revalidate(&self, key: &str, path: &Path) -> bool {
        let stored_identity = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            match state.entries.get(key) {
                Some(entry) if !matches!(entry.slot, ThumbSlot::Pending(_)) => {
                    entry.identity.clone()
                }
                _ => return false,
            }
        };
        let current = thumbnail_identity(path);
        if current == stored_identity {
            return false;
        }
        let result = load_thumbnail(path);
        if matches!(&result, Err(error) if error == CACHE_RECLAIMING_ERR) {
            // Keep the existing settled slot intact and retry after cleanup.
            return false;
        }
        let identity = thumbnail_identity(path);
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let Some(entry) = state.entries.get_mut(key) else { return false };
        if matches!(entry.slot, ThumbSlot::Pending(_)) {
            return false;
        }
        entry.slot = match result {
            Ok(thumbnail) => ThumbSlot::Ready(thumbnail),
            Err(_) => ThumbSlot::Failed,
        };
        entry.identity = identity;
        entry.checked_at = Instant::now();
        true
    }

    /// Recycle settled slots that are no longer part of the rendered window so
    /// a long transcript can admit newly visible images. In-flight requests
    /// and every path in `raws` are kept.
    pub(super) fn retain(&self, raws: &[String], root: &Path, wsl_distro: Option<&str>) {
        let keep: HashSet<String> = raws
            .iter()
            .filter_map(|raw| attachment_path(raw, root, wsl_distro))
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state
            .entries
            .retain(|key, entry| keep.contains(key) || matches!(entry.slot, ThumbSlot::Pending(_)));
    }

    /// Drop one slot so the next render retries (for example after the file
    /// was replaced or restored). Any in-flight decode for the old generation
    /// is ignored when it lands.
    pub(super) fn forget(&self, raw: &str, root: &Path, wsl_distro: Option<&str>) {
        let Some(path) = attachment_path(raw, root, wsl_distro) else { return };
        let key = path.to_string_lossy().into_owned();
        self.state.lock().unwrap_or_else(|error| error.into_inner()).entries.remove(&key);
    }

    pub(super) fn clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn keys(&self) -> Vec<String> {
        let mut keys: Vec<_> = self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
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

fn same_attachment(left: &str, right: &str, root: &Path, wsl_distro: Option<&str>) -> bool {
    if left == right {
        return true;
    }
    match (attachment_path(left, root, wsl_distro), attachment_path(right, root, wsl_distro)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

impl TeamsPanel {
    /// Synchronize active and recoverable stashed draft attachments to each
    /// project's `.draft-refs.json` lease sidecar. Called on draft changes and
    /// throttled polls so live drafts survive past the GC mtime window without
    /// touching image mtimes.
    pub(super) fn sync_draft_refs(&self, cx: &Context<Self>) {
        let mut known_roots: Vec<(String, PathBuf)> = self
            .data
            .all_projects
            .iter()
            .filter(|project| !project.root.is_empty())
            .map(|project| (project.id.clone(), PathBuf::from(&project.root)))
            .collect();
        let current_root = self.data.project.as_ref().map(|project| {
            let root = PathBuf::from(&project.root);
            if !project.root.is_empty() {
                known_roots.push((project.id.clone(), root.clone()));
            }
            root
        });
        lease::sync_panel_draft_refs(
            cx.entity_id(),
            current_root.as_deref(),
            &self.chat_files,
            &known_roots,
            self.drafts.iter().map(|((project_id, _), draft)| {
                (project_id.as_str(), draft.files.as_slice())
            }),
        );
    }

    fn add_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            let file = path.to_string_lossy().into_owned();
            if !self.chat_files.contains(&file) {
                self.chat_files.push(file);
            }
        }
        self.sync_draft_refs(cx);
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

    /// Remove one attachment from the visible draft. Releases the draft lease
    /// unless another draft in the *same* project still references it; actual
    /// deletion of hosted files is left to `v2/gc.mjs` (`bus_gc`) under the
    /// shared lock with authoritative persistent message references.
    pub(super) fn remove_draft_file(&mut self, file: &str, cx: &mut Context<Self>) {
        self.chat_files.retain(|item| item != file);
        if let Some(project) = &self.data.project {
            let root = Path::new(&project.root);
            let wsl_distro =
                wsl_distro_for(project.runtime.as_deref(), project.wsl_distro.as_deref());
            let current_project_id = project.id.as_str();
            let still_referenced = self
                .chat_files
                .iter()
                .any(|item| same_attachment(item, file, root, wsl_distro))
                || self.drafts.iter().any(|((draft_project_id, _), draft)| {
                    draft_project_id == current_project_id
                        && draft
                            .files
                            .iter()
                            .any(|item| same_attachment(item, file, root, wsl_distro))
                });
            release_draft_attachment_for_panel(root, file, still_referenced, Some(cx.entity_id()));
        }
        self.sync_draft_refs(cx);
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
                let root = Path::new(&project.root);
                let wsl_distro =
                    wsl_distro_for(project.runtime.as_deref(), project.wsl_distro.as_deref());
                for line in text.lines() {
                    let Some(path) =
                        attachment_path(line, root, wsl_distro).filter(|p| p.is_file())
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
        let root = Path::new(&project.root);
        let reveal_distro =
            wsl_distro_for(project.runtime.as_deref(), project.wsl_distro.as_deref())
                .map(str::to_owned);
        let Some(path) = attachment_path(raw, root, reveal_distro.as_deref()) else { return };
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
                        reveal_in_file_manager_with_distro(&path, reveal_distro.as_deref());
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

    pub(super) fn close_report_preview(&mut self) {
        self.report_task = None;
        self.preview_media = None;
        self.local_preview = None;
        self.report_preview = None;
        self.report_loading = None;
    }

    /// Read-only view of a report the hub proxied. The header names the file and
    /// badges the source («Hub 只读加载») so the text is never mistaken for a
    /// local document tab; the body is plain monospaced text, nothing editable.
    pub(super) fn render_report_preview(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let Some(preview) = self.report_preview.as_ref() else {
            return div().into_any_element();
        };
        let title = preview.title.clone();
        let body = preview.body.clone();
        let error = preview.error.clone();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let secondary = theme.secondary;
        let danger = theme.danger;
        let mono = theme.mono_font_family.clone();

        let mut lines =
            v_flex().w_full().gap_1().debug_selector(|| "teams-report-preview-body".to_owned());
        if let Some(media) = &self.preview_media {
            lines = lines.child(media.clone());
        } else if body.is_empty() && error.is_none() {
            lines = lines.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(language.pick("报告内容为空", "The report is empty")),
            );
        }
        for line in body.lines() {
            lines = lines.child(div().text_xs().font_family(mono.clone()).child(line.to_owned()));
        }

        v_flex()
            .mx_2()
            .mb_2()
            .flex_1()
            .min_h_0()
            .gap_2()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(card_divider_color(cx))
            .bg(settings_panel_bg(cx))
            .debug_selector(|| "teams-report-preview".to_owned())
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .debug_selector(|| "teams-report-preview-title".to_owned())
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .rounded_full()
                            .bg(secondary)
                            .text_xs()
                            .text_color(muted)
                            .debug_selector(|| "teams-report-preview-proxy".to_owned())
                            .child(if self.local_preview.is_some() {
                                "本地只读预览"
                            } else {
                                "Hub 代理只读加载"
                            }),
                    )
                    .child(
                        Button::new("teams-report-preview-close")
                            .small()
                            .ghost()
                            .debug_selector(|| "teams-report-preview-close".to_owned())
                            .label(language.pick("关闭", "Close"))
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.close_report_preview();
                                cx.notify();
                            })),
                    ),
            )
            .when_some(error, |column, error| {
                column.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .debug_selector(|| "teams-report-preview-error".to_owned())
                        .child(error),
                )
            })
            .child(
                div()
                    .id("teams-report-preview-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(lines),
            )
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "chat_files_tests.rs"]
mod tests;

//! Local chat attachments and links use the existing wide chat and report preview.
use super::*;
use gpui::ClipboardEntry;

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

fn pasted_image(bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let format = image::guess_format(bytes).map_err(|e| e.to_string())?;
    let extension = format.extensions_str().first().ok_or("无法识别图片")?;
    let mut file = tempfile::Builder::new()
        .prefix("pebrel-chat-")
        .suffix(&format!(".{extension}"))
        .tempfile()
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.keep().map(|(_, path)| path).map_err(|e| e.to_string())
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
                    },
                }
            });
        })
        .detach();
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
                match pasted_image(bytes) {
                    Ok(path) => paths.push(path),
                    Err(error) => {
                        self.feedback_error(FeedbackSource::Chat, error);
                        cx.notify();
                    },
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
                        panel.chat_files.retain(|f| f != &remove);
                        if panel.release_deferred_follow(cx) {
                            panel.start_fetch(cx);
                        }
                        cx.notify();
                    })),
            );
        }
    }
    row.into_any_element()
}

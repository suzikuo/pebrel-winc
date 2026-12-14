//! 路径来源复用文件匹配器；shell 转义只由命令上下文负责。

use pebrel_completions::command_context::{CommandContext, ShellSyntax};
use pebrel_completions::semantic::{Context, Source};
use pebrel_completions::{CompletionOptions, SemanticSuggestion, Span, SuggestionKind};

use crate::directory_history::DirectoryHistory;
use crate::display::suggest_engine::Input;

/// 路径候选及其后续历史提权需要避让的深层提示。
#[derive(Default)]
pub(crate) struct Completion {
    pub candidates: Vec<SemanticSuggestion>,
    pub pending: Option<String>,
    /// 追加在真实直接匹配之后的深层目录提示位置。
    pub history_hint: Option<usize>,
}

pub(crate) fn complete(
    input: &Input<'_>,
    syntax: ShellSyntax,
    history: &DirectoryHistory,
    _style: crate::display::CompletionStyle,
    semantic: Option<&Context>,
    cancelled: &dyn Fn() -> bool,
) -> Completion {
    if cancelled() {
        return Completion::default();
    }
    let parsed;
    let context = if let Some(semantic) = semantic {
        semantic.input()
    } else {
        parsed = CommandContext::parse(input.line, input.line.len(), syntax);
        let Some(context) = parsed.as_ref() else { return Completion::default() };
        context
    };
    let want_dir = semantic.map_or_else(
        || crate::display::nebula_path_wants_directory(input.line),
        |context| matches!(context.source, Source::Paths { directories_only: true }),
    );
    let prefix = semantic.map_or_else(|| context.prefix(), Context::value_prefix);
    let mut cwd = input.cwd.to_owned();
    if let Some(semantic) = semantic {
        for directory in &semantic.directories {
            if directory.is_empty() {
                continue;
            }
            if input.env.is_this_machine() {
                let path = std::path::Path::new(directory);
                if !path.is_absolute() && cwd.is_empty() {
                    return Completion::default();
                }
                cwd = std::path::Path::new(&cwd).join(path).to_string_lossy().into_owned();
            } else if directory.starts_with('/') {
                cwd = directory.clone();
            } else if cwd.starts_with('/') {
                cwd = format!("{}/{directory}", cwd.trim_end_matches('/'));
            } else {
                return Completion::default();
            }
        }
    }
    let make = |path: &str, is_dir| {
        semantic.map_or_else(|| context.candidate(path), |semantic| semantic.candidate(path)).map(
            |suggestion| {
                SemanticSuggestion::with_kind(
                    suggestion,
                    if is_dir { SuggestionKind::Directory } else { SuggestionKind::File },
                )
            },
        )
    };
    if !input.env.is_this_machine() {
        // 方言未知时只插入通用字面量；绝不能落到宿主目录扫描。
        if !input.env.can_query_remote_paths()
            || crate::display::nebula_is_command_position(input.line) && !prefix.contains('/')
        {
            return Completion::default();
        }
        let Some(request) = crate::remote_dirs::path_request(prefix, &cwd) else {
            return Completion::default();
        };
        let Some(entries) = crate::remote_dirs::lookup(input.env, &request.dir) else {
            return Completion { pending: Some(request.dir), ..Default::default() };
        };
        let candidates = crate::remote_dirs::candidates(&request, &entries)
            .into_iter()
            .take_while(|_| !cancelled())
            .filter(|(_, is_dir)| !want_dir || *is_dir)
            .filter_map(|(suffix, is_dir)| make(&format!("{prefix}{suffix}"), is_dir))
            .take(256)
            .collect();
        return if cancelled() {
            Completion::default()
        } else {
            Completion { candidates, ..Default::default() }
        };
    }
    let expanded;
    let prefix = if context.expands_home() {
        expanded = pebrel_completions::file::expand_home(prefix);
        let Some(expanded) = expanded.as_deref() else { return Completion::default() };
        expanded
    } else {
        prefix
    };
    if !std::path::Path::new(prefix).has_root() && cwd.is_empty() {
        return Completion::default();
    }
    let options = CompletionOptions {
        case_sensitive: crate::platform::local_paths::completion_case_sensitive(),
        ..Default::default()
    };
    let matches = pebrel_completions::file::complete_literal_with_cancel(
        want_dir,
        Span::new(0, prefix.len()),
        prefix,
        &[cwd.as_str()],
        &options,
        cancelled,
    );
    if cancelled() {
        return Completion::default();
    }
    // 目录请求按访问频率排列真实直接匹配；普通文件保持补全器的原始顺序，
    // 不对每个文件候选持有目录历史锁重排。深层提示统一追加在直接匹配之后。
    let matches = if want_dir { history.rank_file_suggestions(matches, &cwd) } else { matches };
    let mut candidates: Vec<SemanticSuggestion> = Vec::new();
    for item in matches.into_iter().take_while(|_| !cancelled()) {
        let path = crate::platform::local_paths::completion_spelling(&item.path, syntax);
        if let Some(candidate) = make(&path, item.is_dir)
            && !candidates.iter().any(|seen| seen.suggestion.value == candidate.suggestion.value)
        {
            candidates.push(candidate);
        }
        if candidates.len() == 256 {
            break;
        }
    }
    // Keep useful deeper directory hints, but let real cwd matches be the
    // default and first items in both inline and popup completion.
    let mut history_hint = None;
    if candidates.len() < 256
        && semantic.is_none_or(|context| context.directories.is_empty())
        && want_dir
        && prefix
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '/' | '\\' | ':' | '.' | '_' | '-'))
        && let Some(suffix) = history.hint_with_cancel(&format!("cd {prefix}"), &cwd, cancelled)
        && let Some(candidate) = make(
            &crate::platform::local_paths::completion_spelling(
                &format!("{prefix}{suffix}"),
                syntax,
            ),
            true,
        )
        && !candidates.iter().any(|seen| seen.suggestion.value == candidate.suggestion.value)
    {
        history_hint = Some(candidates.len());
        candidates.push(candidate);
    }
    if cancelled() {
        Completion::default()
    } else {
        Completion { candidates, pending: None, history_hint }
    }
}

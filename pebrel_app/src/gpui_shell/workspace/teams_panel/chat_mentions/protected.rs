//! Lexical exclusions for message routing. Keep these rules in step with
//! the bundled runtime's v2/mentions.mjs. Use the original byte ranges even
//! when tabs expand for column-based container and indentation matching.

use regex::Regex;
use std::{borrow::Cow, ops::Range, sync::LazyLock};

static LIST_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[-+*]|[0-9]{1,9}[.)])(?: +|$)").unwrap());

static PROTECTED_TEXT: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        Regex::new(concat!(
            r"(?i-u:\b(?:[a-z][a-z0-9+.-]*://|www\.|mailto:))",
            r#"[^\u0009-\u000d\u0020\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff<>"'`]+"#,
        )).unwrap(),
        Regex::new(r"[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)+").unwrap(),
        Regex::new(r"\\(?s:.)").unwrap(),
    ]
});

#[derive(Clone, Copy)]
enum Container {
    Quote,
    List(usize),
}

struct Fence {
    marker: u8,
    width: usize,
    start: usize,
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&byte| byte == b' ').count()
}

fn quote_content(line: &str) -> Option<&str> {
    let start = leading_spaces(line);
    if start > 3 {
        return None;
    }
    let rest = line[start..].strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

fn expand_tabs(line: &str) -> Cow<'_, str> {
    if !line.contains('\t') {
        return Cow::Borrowed(line);
    }
    let mut expanded = String::with_capacity(line.len());
    let mut column = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 4 - column % 4;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            expanded.push(ch);
            column += 1;
        }
    }
    Cow::Owned(expanded)
}

fn marker_run(text: &str, marker: u8) -> usize {
    text.bytes().take_while(|&byte| byte == marker).count()
}

fn block_code(text: &str, protected: &mut [bool]) {
    let mut offset = 0;
    let mut fence: Option<Fence> = None;
    let mut containers = Vec::new();
    for raw in text.split_inclusive('\n') {
        let start = offset;
        offset += raw.len();
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        let line = expand_tabs(raw.strip_suffix('\r').unwrap_or(raw));
        let mut content = line.as_ref();
        let retained = containers
            .iter()
            .take_while(|container| {
                let next = match container {
                    Container::Quote => quote_content(content),
                    Container::List(indent) => {
                        let spaces = leading_spaces(content);
                        if spaces == content.len() {
                            Some("")
                        } else if spaces >= *indent {
                            Some(&content[*indent..])
                        } else {
                            None
                        }
                    },
                };
                if let Some(next) = next {
                    content = next;
                }
                next.is_some()
            })
            .count();
        let kept_all = retained == containers.len();
        containers.truncate(retained);

        if let Some(open) = &fence {
            if kept_all {
                let spaces = leading_spaces(content);
                let width = marker_run(&content[spaces..], open.marker);
                if spaces <= 3
                    && width >= open.width
                    && content[spaces + width..].bytes().all(|byte| byte == b' ')
                {
                    protected[open.start..start + raw.len()].fill(true);
                    fence = None;
                }
                continue;
            }
            protected[open.start..start].fill(true);
            fence = None;
        }

        loop {
            if let Some(rest) = quote_content(content) {
                containers.push(Container::Quote);
                content = rest;
                continue;
            }
            let spaces = leading_spaces(content);
            if spaces > 3 {
                break;
            }
            let Some(marker) = LIST_MARKER.find(&content[spaces..]) else { break };
            let width = spaces + marker.end();
            let empty_padding = !marker.as_str().ends_with(' ');
            containers.push(Container::List(width + usize::from(empty_padding)));
            content = &content[width..];
        }
        let spaces = leading_spaces(content);
        let trimmed = &content[spaces..];
        if spaces >= 4 && !trimmed.is_empty() {
            protected[start..start + raw.len()].fill(true);
        } else if let Some(&marker @ (b'`' | b'~')) = trimmed.as_bytes().first() {
            let width = marker_run(trimmed, marker);
            if width >= 3 {
                fence = Some(Fence { marker, width, start });
            }
        }
    }
    if let Some(open) = fence {
        protected[open.start..].fill(true);
    }
}

fn inline_code(text: &str, protected: &mut [bool]) {
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut next = 0;
    for (offset, _) in text.match_indices('`') {
        if offset >= next && !protected[offset] {
            next = offset + marker_run(&text[offset..], b'`');
            runs.push(offset..next);
        }
    }
    let mut index = 0;
    while let Some(open) = runs.get(index) {
        if let Some(relative) = runs[index + 1..].iter().position(|close| open.len() == close.len())
        {
            index += relative + 1;
            protected[open.start..runs[index].end].fill(true);
        }
        index += 1;
    }
}

pub(super) fn routing_mask(text: &str) -> Vec<bool> {
    let mut protected = vec![false; text.len()];
    block_code(text, &mut protected);
    inline_code(text, &mut protected);
    for regex in PROTECTED_TEXT.iter() {
        for span in regex.find_iter(text) {
            protected[span.range()].fill(true);
        }
    }
    protected
}

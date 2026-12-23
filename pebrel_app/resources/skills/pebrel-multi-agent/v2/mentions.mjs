// Single Node `@`-mention scanner for chat routing, protocol membership and
// joint review ordering. Matches only complete known member ids plus the
// broadcast aliases, and never splits an ASCII id run or reads protected spans.

export const BROADCAST_ALIASES = ["all", "全员", "所有人"];

const BROADCAST_SET = new Set(BROADCAST_ALIASES);
const ASCII_RUN_CHAR = /[A-Za-z0-9_-]/;
const FENCE_LINE = /^ {0,3}(`{3,}|~{3,})/;
const URL_RE = /\b(?:[a-z][a-z0-9+.-]*:\/\/|www\.|mailto:)[^\s<>"'`]+/gi;
const EMAIL_RE = /[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)+/g;

function markRange(mask, start, end) {
  for (let i = Math.max(0, start); i < Math.min(mask.length, end); i += 1) mask[i] = 1;
}

const QUOTE_PREFIX = /^ {0,3}> ?/;
const LIST_MARKER = /^ {0,3}([-+*]|\d{1,9}[.)])([ \t]+|$)/;

// Tab stops are 4-column aligned and measured from the absolute line column,
// so a tab inside a blockquote or list item expands relative to the column
// where the container content actually starts.
function columnWidth(text, startCol = 0) {
  let cols = startCol;
  for (const ch of text) cols = ch === "\t" ? cols + 4 - (cols % 4) : cols + 1;
  return cols - startCol;
}

function consumeColumns(text, startCol, columns) {
  const target = startCol + columns;
  let cols = startCol;
  let i = 0;
  while (i < text.length && cols < target) {
    if (text[i] === " ") cols += 1;
    else if (text[i] === "\t") cols += 4 - (cols % 4);
    else break;
    i += 1;
  }
  return { index: i, col: cols };
}

// Expand tabs to 4-column tab stops before container matching so that columns
// of a tab that survive past a container content column remain as content
// indentation (`\t  @全员` after a 2-column list item is six columns).
function expandTabs(line) {
  if (!line.includes("\t")) return line;
  let out = "";
  let col = 0;
  for (const ch of line) {
    if (ch === "\t") {
      const spaces = 4 - (col % 4);
      out += " ".repeat(spaces);
      col += spaces;
    } else {
      out += ch;
      col += 1;
    }
  }
  return out;
}

// Container prefixes (blockquotes and list items) decide where a line's content
// starts and when a container opened earlier ends. Fences and indented code
// belong to the containers they were opened in: closing the container closes
// them, so a fence inside a quote or list item can never swallow following text.
function matchContainers(line, containers) {
  let pos = 0;
  let col = 0;
  const kept = [];
  for (const container of containers) {
    const rest = line.slice(pos);
    if (container.type === "quote") {
      const quote = QUOTE_PREFIX.exec(rest);
      if (!quote) return { ok: false, kept, pos, col };
      pos += quote[0].length;
      col += quote[0].length;
      kept.push(container);
    } else if (/^[ \t]*$/.test(rest)) {
      kept.push(container);
      pos = line.length;
    } else if (columnWidth(/^[ \t]*/.exec(rest)[0], col) >= container.indent) {
      const consumed = consumeColumns(rest, col, container.indent);
      pos += consumed.index;
      col = consumed.col;
      kept.push(container);
    } else {
      return { ok: false, kept, pos, col };
    }
  }
  return { ok: true, kept, pos, col };
}

function openContainers(line, pos, col, containers) {
  while (true) {
    const rest = line.slice(pos);
    const quote = QUOTE_PREFIX.exec(rest);
    if (quote) {
      containers.push({ type: "quote" });
      pos += quote[0].length;
      col += quote[0].length;
      continue;
    }
    const list = LIST_MARKER.exec(rest);
    if (!list) break;
    const width = columnWidth(list[0], col);
    containers.push({ type: "list", indent: list[2].length === 0 ? width + 1 : width });
    pos += list[0].length;
    col += width;
  }
  return { pos, col };
}

function protectedMask(text) {
  const mask = new Uint8Array(text.length);
  // Fenced code blocks (backtick or tilde) and column-width indented code
  // blocks are protected line-wise, honouring blockquote and list containers.
  let offset = 0;
  let fence = null;
  let fenceStart = 0;
  let containers = [];
  while (offset < text.length) {
    const newline = text.indexOf("\n", offset);
    const lineEnd = newline === -1 ? text.length : newline;
    const line = expandTabs(text.slice(offset, lineEnd).replace(/\r$/, ""));
    const matched = matchContainers(line, containers);
    if (fence != null) {
      if (matched.ok) {
        containers = matched.kept;
        const closing = new RegExp(`^ {0,3}${fence.char}{${fence.length},}[ \\t]*$`);
        if (closing.test(line.slice(matched.pos))) {
          markRange(mask, fenceStart, lineEnd);
          fence = null;
        }
        offset = newline === -1 ? text.length : newline + 1;
        continue;
      }
      // The fence's container ended on this line, so the fence ends too.
      markRange(mask, fenceStart, offset);
      fence = null;
    }
    containers = matched.kept;
    const opened = openContainers(line, matched.pos, matched.col, containers);
    const content = line.slice(opened.pos);
    const open = FENCE_LINE.exec(content);
    if (open) {
      fence = { char: open[1][0], length: open[1].length };
      fenceStart = offset;
    } else {
      // Indented code is decided by column width, so mixed space/tab
      // indentation (`   \t`, ` \t`, ...) reaching four columns counts.
      const leading = /^[ \t]+/.exec(content);
      if (leading && content.length > leading[0].length
        && columnWidth(leading[0], opened.col) >= 4) {
        markRange(mask, offset, lineEnd);
      }
    }
    offset = newline === -1 ? text.length : newline + 1;
  }
  if (fence != null) markRange(mask, fenceStart, text.length);

  // Inline code spans outside fences: matching backtick runs of the same length.
  let i = 0;
  while (i < text.length) {
    if (mask[i] || text[i] !== "`") {
      i += 1;
      continue;
    }
    let run = 1;
    while (text[i + run] === "`") run += 1;
    const close = findBacktickRun(text, mask, i + run, run);
    if (close !== -1) {
      markRange(mask, i, close + run);
      i = close + run;
    } else {
      i += run;
    }
  }

  // URLs and e-mail addresses never produce recipients.
  for (const re of [URL_RE, EMAIL_RE]) {
    re.lastIndex = 0;
    for (let match = re.exec(text); match; match = re.exec(text)) {
      markRange(mask, match.index, match.index + match[0].length);
    }
  }

  // Escaped `@` and the character directly after a backslash.
  for (let pos = 0; pos < text.length - 1; pos += 1) {
    if (text[pos] === "\\") {
      markRange(mask, pos, pos + 2);
      pos += 1;
    }
  }
  return mask;
}

function findBacktickRun(text, mask, from, run) {
  let i = from;
  while (i < text.length) {
    if (mask[i]) {
      i += 1;
      continue;
    }
    if (text[i] === "`") {
      let length = 1;
      while (text[i + length] === "`") length += 1;
      if (length === run) return i;
      i += length;
      continue;
    }
    i += 1;
  }
  return -1;
}

// Known ids win over broadcast aliases only by length; both are matched
// case-sensitively. A candidate ending in an ASCII id character is rejected
// when the next character continues that ASCII run, so `@pm2` never resolves
// to a known `pm`. Chinese text may touch the id on both sides.
function boundaryAllows(text, token, end) {
  if (end >= text.length) return true;
  if (!ASCII_RUN_CHAR.test(token[token.length - 1])) return true;
  return !ASCII_RUN_CHAR.test(text[end]);
}

export function scanMentions(body, knownIds = []) {
  const text = String(body ?? "");
  if (!text.includes("@")) return [];
  const candidates = [];
  const seen = new Set();
  for (const raw of knownIds ?? []) {
    const id = typeof raw === "string" ? raw : "";
    if (!id || seen.has(id) || BROADCAST_SET.has(id)) continue;
    seen.add(id);
    candidates.push({ token: id, broadcast: false });
  }
  for (const alias of BROADCAST_ALIASES) {
    if (!seen.has(alias)) candidates.push({ token: alias, broadcast: true });
  }
  candidates.sort((a, b) => b.token.length - a.token.length);

  const mask = protectedMask(text);
  const mentions = [];
  for (let i = 0; i < text.length;) {
    if (mask[i]) {
      i += 1;
      continue;
    }
    if (text[i] !== "@") {
      i += 1;
      continue;
    }
    const start = i + 1;
    let matched = null;
    for (const candidate of candidates) {
      if (!text.startsWith(candidate.token, start)) continue;
      const end = start + candidate.token.length;
      if (!boundaryAllows(text, candidate.token, end)) continue;
      if (mask.slice(start, end).some(Boolean)) continue;
      matched = { id: candidate.token, broadcast: candidate.broadcast, start: i, end };
      break;
    }
    if (!matched) {
      i += 1;
      continue;
    }
    mentions.push(matched);
    i = matched.end;
  }
  return mentions;
}

// Convenience view shared by the send paths: broadcast wins over named ids,
// and named ids keep first-seen order without duplicates.
export function mentionTargets(body, knownIds = []) {
  const mentions = scanMentions(body, knownIds);
  const ids = [];
  const seen = new Set();
  for (const mention of mentions) {
    if (mention.broadcast || seen.has(mention.id)) continue;
    seen.add(mention.id);
    ids.push(mention.id);
  }
  return { broadcast: mentions.some((mention) => mention.broadcast), ids };
}

export function isBroadcastAlias(token) {
  return BROADCAST_SET.has(String(token ?? ""));
}

// Named mentions only. Broadcast aliases stay with the human group path so an
// agent message cannot fan out to every seat.
export function sideMentionIds(body, knownIds, allowedIds, self, direct) {
  const allowed = new Set(allowedIds);
  const seen = new Set();
  const ids = [];
  for (const id of mentionTargets(body, knownIds).ids) {
    if (seen.has(id) || id === self || id === "approver" || id === direct || !allowed.has(id)) continue;
    seen.add(id);
    ids.push(id);
  }
  return ids;
}

export function revokeQueuedSideReceipts(receipts, toId) {
  const next = { ...receipts };
  for (const member of Object.keys(next)) {
    if (member !== toId && ["queued", "skipped", "held"].includes(next[member])) next[member] = "revoked";
  }
  return next;
}

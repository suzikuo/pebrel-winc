#!/usr/bin/env node
// P16-1 cross-shell static command parser (PS 5.1 / CMD / Bash / WSL).
// Zero dependencies, pure functions, no filesystem writes, no import side effects.
// Pipeline: normalize -> quote-aware split & embedded extraction -> wrapper
// unwrapping (depth-bounded) -> flat statements with virtual CWD tracking.

export const MAX_DEPTH = 4;
export const MAX_LEN = 16384;

const PS_ESCAPE_CHARS = new Set(["n", "r", "t", "0", '"', "`"]);
const SHELL_HEADS = new Set(["bash", "sh", "zsh", "dash"]);
const PS_HEADS = new Set(["powershell", "pwsh"]);
const CD_HEADS = new Set(["cd", "set-location", "sl", "pushd"]);
const SCRIPT_HEADS = new Set(["node", "python", "python3", "py"]);

function fail(reason, detail, statements = []) {
  return { ok: false, reason, detail, statements };
}

// ---- Stage 1: pre-checks & normalization ----------------------------------

function mergeContinuations(text) {
  // Bash `\` + newline and PS backtick + newline both join the next line.
  return text.replace(/\\\n/g, "").replace(/`\n/g, "");
}

function normalizeBackticks(text) {
  let out = "";
  let quote = null;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote === "'") {
      out += ch;
      if (ch === "'" && text[i + 1] === "'") {
        out += "'";
        i += 1;
      } else if (ch === "'") {
        quote = null;
      }
      continue;
    }
    if (ch === "'" && quote === null) {
      quote = "'";
      out += ch;
      continue;
    }
    if (ch === '"') {
      quote = quote === '"' ? null : quote === null ? '"' : quote;
      out += ch;
      continue;
    }
    if (ch === "`" && i + 1 < text.length) {
      const next = text[i + 1];
      const prev = text[i - 1] ?? "";
      if (quote === '"') {
        if (PS_ESCAPE_CHARS.has(next)) {
          out += ch + next;
          i += 1;
          continue;
        }
        // A non-escape backtick inside double quotes is command substitution.
        out += ch;
        continue;
      }
      if (/[\w-]/.test(prev) && /[\w-]/.test(next)) {
        // PS backtick confusion inside a word: gi`t -> git, --fo`rce -> --force.
        continue;
      }
      // Standalone backtick: keep it so the segment scanner can extract the
      // substitution (or fail closed when it is unterminated).
      out += ch;
      continue;
    }
    out += ch;
  }
  return out;
}

// ---- low-level scanners ----------------------------------------------------

function extractBalanced(text, openIdx, open, close) {
  let depth = 0;
  let quote = null;
  for (let i = openIdx; i < text.length; i += 1) {
    const ch = text[i];
    if (quote) {
      if (ch === "\\" && quote === '"' && i + 1 < text.length) {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      continue;
    }
    if (ch === open) depth += 1;
    else if (ch === close) {
      depth -= 1;
      if (depth === 0) return { content: text.slice(openIdx + 1, i), end: i };
    }
  }
  return null;
}

function extractBacktick(text, openIdx) {
  for (let i = openIdx + 1; i < text.length; i += 1) {
    if (text[i] === "`") return { content: text.slice(openIdx + 1, i), end: i };
  }
  return null;
}

function readHeredoc(text, idx) {
  // idx points at first '<' of '<<'
  let i = idx + 2;
  let stripTabs = false;
  if (text[i] === "-") {
    stripTabs = true;
    i += 1;
  }
  while (i < text.length && (text[i] === " " || text[i] === "\t")) i += 1;
  let term = "";
  const q = text[i] === "'" || text[i] === '"' ? text[i] : null;
  if (q) i += 1;
  while (i < text.length && !/\s/.test(text[i]) && (q ? text[i] !== q : true)) {
    term += text[i];
    i += 1;
  }
  if (q && text[i] === q) i += 1;
  if (!term) return null;
  const nl = text.indexOf("\n", i);
  if (nl === -1) return null;
  let lineStart = nl + 1;
  while (lineStart <= text.length) {
    let lineEnd = text.indexOf("\n", lineStart);
    if (lineEnd === -1) lineEnd = text.length;
    let line = text.slice(lineStart, lineEnd);
    if (stripTabs) line = line.replace(/^\t+/, "");
    if (line.trim() === term) return { end: lineEnd };
    if (lineEnd === text.length) return null;
    lineStart = lineEnd + 1;
  }
  return null;
}

function readHereString(text, idx) {
  // idx points at '@' followed by ' or "
  const quote = text[idx + 1];
  const closer = `${quote}@`;
  let search = idx + 2;
  while (true) {
    const hit = text.indexOf(closer, search);
    if (hit === -1) return null;
    const atLineStart = hit === 0 || text[hit - 1] === "\n";
    if (atLineStart) return { end: hit + 1 };
    search = hit + 1;
  }
}

// Stage 2: split top-level statements, collect embedded executable snippets.
function splitSegments(text) {
  const segments = [];
  let cur = "";
  let embedded = [];
  let quote = null;
  let braceDepth = 0;

  const pushSegment = () => {
    const t = cur.trim();
    if (t) segments.push({ text: t, embedded });
    cur = "";
    embedded = [];
  };

  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote === "'") {
      cur += ch;
      if (ch === "'" && text[i + 1] === "'") {
        cur += "'";
        i += 1;
      } else if (ch === "'") {
        quote = null;
      }
      continue;
    }
    if (quote === '"') {
      if (ch === "\\" && i + 1 < text.length && '"\\$`'.includes(text[i + 1])) {
        cur += ch + text[i + 1];
        i += 1;
        continue;
      }
      if (ch === '"' && text[i + 1] === '"') {
        cur += '""';
        i += 1;
        continue;
      }
      if (ch === '"') {
        quote = null;
        cur += ch;
        continue;
      }
      if (ch === "$" && text[i + 1] === "(") {
        const b = extractBalanced(text, i + 1, "(", ")");
        if (!b) return { ok: false, reason: "unbalanced_syntax" };
        embedded.push({ content: b.content, source: "subst" });
        cur += text.slice(i, b.end + 1);
        i = b.end;
        continue;
      }
      if (ch === "`") {
        if (PS_ESCAPE_CHARS.has(text[i + 1])) {
          cur += ch + text[i + 1];
          i += 1;
          continue;
        }
        const b = extractBacktick(text, i);
        if (!b) return { ok: false, reason: "unbalanced_syntax" };
        embedded.push({ content: b.content, source: "subst" });
        cur += text.slice(i, b.end + 1);
        i = b.end;
        continue;
      }
      cur += ch;
      continue;
    }
    // outside quotes
    if (ch === "'") {
      quote = "'";
      cur += ch;
      continue;
    }
    if (ch === '"') {
      quote = '"';
      cur += ch;
      continue;
    }
    if (ch === "@" && (text[i + 1] === "'" || text[i + 1] === '"')) {
      const hs = readHereString(text, i);
      if (!hs) return { ok: false, reason: "unbalanced_syntax" };
      cur += text.slice(i, hs.end + 1);
      i = hs.end;
      continue;
    }
    if (ch === "<" && text[i + 1] === "<" && text[i + 2] !== "<") {
      const hd = readHeredoc(text, i);
      if (!hd) return { ok: false, reason: "unbalanced_syntax" };
      cur += text.slice(i, hd.end);
      i = hd.end - 1;
      continue;
    }
    if (ch === "$" && text[i + 1] === "(") {
      const b = extractBalanced(text, i + 1, "(", ")");
      if (!b) return { ok: false, reason: "unbalanced_syntax" };
      embedded.push({ content: b.content, source: "subst" });
      cur += text.slice(i, b.end + 1);
      i = b.end;
      continue;
    }
    if ((ch === "<" || ch === ">") && text[i + 1] === "(") {
      const b = extractBalanced(text, i + 1, "(", ")");
      if (!b) return { ok: false, reason: "unbalanced_syntax" };
      embedded.push({ content: b.content, source: "subst" });
      cur += text.slice(i, b.end + 1);
      i = b.end;
      continue;
    }
    if (ch === "`") {
      const b = extractBacktick(text, i);
      if (!b) return { ok: false, reason: "unbalanced_syntax" };
      embedded.push({ content: b.content, source: "subst" });
      cur += text.slice(i, b.end + 1);
      i = b.end;
      continue;
    }
    if (ch === "{" && text[i - 1] !== "@" && text[i - 1] !== "$") {
      const b = extractBalanced(text, i, "{", "}");
      if (!b) return { ok: false, reason: "unbalanced_syntax" };
      embedded.push({ content: b.content, source: "scriptblock" });
      cur += text.slice(i, b.end + 1);
      i = b.end;
      continue;
    }
    if (ch === "{" ) {
      braceDepth += 1;
      cur += ch;
      continue;
    }
    if (ch === "}") {
      if (braceDepth > 0) braceDepth -= 1;
      cur += ch;
      continue;
    }
    if (braceDepth > 0) {
      cur += ch;
      continue;
    }
    if (ch === "\n" || ch === ";") {
      pushSegment();
      continue;
    }
    if (ch === "&" && text[i + 1] === "&") {
      pushSegment();
      i += 1;
      continue;
    }
    if (ch === "&" && text[i + 1] === ">") {
      cur += "&>";
      i += 1;
      continue;
    }
    if (ch === "&") {
      if (cur.trim() === "") {
        // PS call operator at statement start: drop, command follows.
        continue;
      }
      pushSegment();
      continue;
    }
    if (ch === "|" && text[i + 1] === "|") {
      pushSegment();
      i += 1;
      continue;
    }
    if (ch === "|" && text[i + 1] === "&") {
      pushSegment();
      i += 1;
      continue;
    }
    if (ch === "|") {
      pushSegment();
      continue;
    }
    cur += ch;
  }
  if (quote) return { ok: false, reason: "unbalanced_syntax" };
  if (braceDepth > 0) return { ok: false, reason: "unbalanced_syntax" };
  pushSegment();
  return { ok: true, segments };
}

// ---- tokenizer -------------------------------------------------------------

function tokenize(text) {
  const tokens = [];
  let cur = "";
  let started = false;
  let quote = null;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote === "'") {
      if (ch === "'") {
        if (text[i + 1] === "'") {
          cur += "'";
          i += 1;
        } else {
          quote = null;
        }
      } else {
        cur += ch;
      }
      started = true;
      continue;
    }
    if (quote === '"') {
      if (ch === "\\" && i + 1 < text.length && '"\\$`'.includes(text[i + 1])) {
        cur += text[i + 1];
        i += 1;
      } else if (ch === '"' && text[i + 1] === '"') {
        cur += '"';
        i += 1;
      } else if (ch === '"') {
        quote = null;
      } else {
        cur += ch;
      }
      started = true;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      started = true;
      continue;
    }
    if (ch === "\\" && i + 1 < text.length) {
      const next = text[i + 1];
      if (/[\s"'\\$`;&|()<>*?[\]{}]/.test(next)) {
        cur += next;
        i += 1;
      } else {
        cur += ch; // Windows path separator, not a shell escape
      }
      started = true;
      continue;
    }
    if (/\s/.test(ch)) {
      if (started || cur) {
        tokens.push(cur);
        cur = "";
        started = false;
      }
      continue;
    }
    cur += ch;
    started = true;
  }
  if (started || cur) tokens.push(cur);
  return tokens;
}

export function normalizeHeadToken(token) {
  const raw = String(token ?? "").trim().replace(/^["']+|["']+$/g, "");
  const posix = raw.replace(/\\/g, "/");
  const base = posix.split("/").pop() || posix;
  return base.replace(/\.(exe|cmd|bat|ps1|com)$/i, "").toLowerCase();
}

const CMD_STYLE_HEADS = new Set([
  "rd", "rmdir", "del", "erase", "cmd", "reg", "sc", "schtasks", "findstr",
  "format", "shutdown", "netsh", "icacls", "takeown", "diskpart", "bcdedit",
  "vssadmin", "attrib", "xcopy", "robocopy",
]);

function isCmdFlag(tok, head) {
  if (/^--?[A-Za-z][\w-]*$/.test(tok)) return true;
  if (/^\/[A-Za-z]{1,3}$/.test(tok) && CMD_STYLE_HEADS.has(head)) return true;
  return false;
}

function isRedirectOp(tok) {
  return /^(\d*|&)(>>?|>&)$/.test(tok) || /^>>?$/.test(tok) || /^&>$/.test(tok);
}

function extractRedirects(tokens, head, argsOut, flagsOut, redirectsOut) {
  for (let i = 0; i < tokens.length; i += 1) {
    const tok = tokens[i];
    if (/^\d*>&\d+$/.test(tok) || /^>&\d+$/.test(tok)) continue; // fd duplication
    if (isRedirectOp(tok)) {
      const target = tokens[i + 1] ?? "";
      if (target && !isRedirectOp(target)) {
        redirectsOut.push({ op: tok, target });
        i += 1;
      }
      continue;
    }
    const m = /^(\d*|&)(>>?)(.+)$/.exec(tok);
    if (m && m[3] && !m[3].startsWith("&")) {
      redirectsOut.push({ op: `${m[1]}${m[2]}`, target: m[3] });
      continue;
    }
    const ps = /^-(OutFile|FilePath|Destination)$/i.exec(tok);
    if (ps && tokens[i + 1] != null) {
      redirectsOut.push({ op: ">", target: tokens[i + 1] });
      i += 1;
      continue;
    }
    if (isCmdFlag(tok, head)) {
      flagsOut.push(tok);
      continue;
    }
    argsOut.push(tok);
  }
}

// ---- Stage 3: wrapper unwrapping ------------------------------------------

function decodeUtf16leBase64(b64) {
  const s = String(b64 ?? "").trim();
  if (!s || !/^[A-Za-z0-9+/]+={0,2}$/.test(s)) return null;
  try {
    const decoded = Buffer.from(s, "base64").toString("utf16le");
    if (!decoded) return null;
    return decoded;
  } catch {
    return null;
  }
}

function skipFlagValues(tokens, start, set) {
  let i = start;
  while (i < tokens.length) {
    const t = tokens[i];
    if (set.takesValue.has(t)) {
      i += 2;
      continue;
    }
    if ([...set.takesValue].some((f) => t.startsWith(`${f}=`))) {
      i += 1;
      continue;
    }
    if (t.startsWith("-") || t.startsWith("--")) {
      i += 1;
      continue;
    }
    break;
  }
  return i;
}

function tryUnwrap(tokens, ctx, depth) {
  let toks = tokens;
  if (toks[0] === "&") toks = toks.slice(1);
  const head = normalizeHeadToken(toks[0]);
  if (!head) return null;

  if (SHELL_HEADS.has(head)) {
    const ci = toks.findIndex((t, i) => i > 0 && (t === "-c" || t === "--command"));
    if (ci === -1) return null;
    const inner = toks.slice(ci + 1).join(" ");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (PS_HEADS.has(head)) {
    for (let i = 1; i < toks.length; i += 1) {
      const t = toks[i];
      if (/^-(encodedcommand|enc|ec)$/i.test(t) || /^-(e)$/i.test(t)) {
        const decoded = decodeUtf16leBase64(toks[i + 1] ?? "");
        if (decoded === null) return { kind: "decode_failed" };
        return { kind: "recurse", inner: decoded };
      }
      if (/^-(command|c)$/i.test(t) || /^\/command$/i.test(t)) {
        const inner = toks.slice(i + 1).join(" ");
        return inner.trim() ? { kind: "recurse", inner } : null;
      }
    }
    return null;
  }
  if (head === "cmd") {
    const ci = toks.findIndex((t, i) => i > 0 && /^\/(c|k)$/i.test(t));
    if (ci === -1) return null;
    const inner = toks.slice(ci + 1).join(" ").replace(/\^/g, "");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (head === "wsl") {
    let i = 1;
    let cwd = null;
    while (i < toks.length) {
      const t = toks[i];
      if (t === "--") {
        i += 1;
        break;
      }
      if (t === "-d" || t === "--distribution" || t === "-u" || t === "--user") {
        i += 2;
        continue;
      }
      if (t === "--cd") {
        cwd = toks[i + 1] ?? null;
        i += 2;
        continue;
      }
      if (t.startsWith("--cd=")) {
        cwd = t.slice(5);
        i += 1;
        continue;
      }
      if (t.startsWith("-")) {
        i += 1;
        continue;
      }
      break;
    }
    const inner = toks.slice(i).join(" ");
    return inner.trim() ? { kind: "recurse", inner, cwd } : null;
  }
  if (head === "env") {
    let i = 1;
    while (i < toks.length) {
      const t = toks[i];
      if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(t)) {
        i += 1;
        continue;
      }
      if (t === "-u" || t === "--unset" || t === "-S" || t === "--split-string") {
        i += 2;
        continue;
      }
      if (t.startsWith("-")) {
        i += 1;
        continue;
      }
      break;
    }
    const inner = toks.slice(i).join(" ");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (head === "timeout") {
    let i = 1;
    while (i < toks.length && (toks[i] === "-k" || toks[i] === "--kill-after" || toks[i] === "-s" || toks[i] === "--signal")) i += 2;
    if (i < toks.length && !toks[i].startsWith("-")) i += 1; // duration
    const inner = toks.slice(i).join(" ");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (head === "nohup" || head === "command") {
    const inner = toks.slice(1).join(" ");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (head === "nice") {
    const i = skipFlagValues(toks, 1, { takesValue: new Set(["-n", "--adjustment"]) });
    const inner = toks.slice(i).join(" ");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (head === "xargs") {
    const i = skipFlagValues(toks, 1, {
      takesValue: new Set(["-d", "-n", "-L", "-I", "-P", "-s", "-a", "-E", "--delimiter", "--max-args", "--max-lines", "--replace", "--max-procs", "--max-chars", "--arg-file", "--eof"]),
    });
    const inner = toks.slice(i).join(" ");
    return inner.trim() ? { kind: "recurse", inner } : null;
  }
  if (SCRIPT_HEADS.has(head)) {
    const evalFlag = toks.slice(1).some((t) => t === "-e" || t === "--eval" || t === "-p" || t === "--print" || (head.startsWith("py") && t === "-c"));
    if (evalFlag) return { kind: "script" };
    return null;
  }
  return null;
}

// ---- Stage 4: statements + virtual CWD ------------------------------------

function resolveDir(dir, base) {
  if (dir == null || dir === "") return null;
  const d = String(dir);
  if (d.startsWith("~")) {
    const home = process.env.HOME || process.env.USERPROFILE || "";
    return home ? d.replace(/^~(?=$|[\\/])/, home) : null;
  }
  const hasVar = /[$%]/.test(d) || d.includes("`");
  if (hasVar) return null;
  if (base && !/^[A-Za-z]:/.test(d) && !d.startsWith("/") && !d.startsWith("\\")) {
    return `${base}/${d}`;
  }
  return d;
}

function makeStatement(segText, tokens, ctx, source, depth, isEmbedded) {
  const st = {
    raw: segText,
    head: "",
    rawHead: tokens[0] ?? "",
    args: [],
    flags: [],
    redirects: [],
    virtualCwd: ctx.cwd ?? null,
    cwdTainted: ctx.cwdTainted === true,
    depth,
    isEmbedded,
    source,
  };
  st.head = normalizeHeadToken(tokens[0]);
  extractRedirects(tokens.slice(1), st.head, st.args, st.flags, st.redirects);
  if (st.head === "tee" && !st.redirects.some((r) => r.op === "tee")) {
    const target = st.args.find((a) => !a.startsWith("-"));
    if (target) st.redirects.push({ op: "tee", target });
  }
  return st;
}

function applyCwdTracking(st, ctx) {
  if (CD_HEADS.has(st.head)) {
    const dir = st.args.find((a) => !a.startsWith("-"));
    if (!dir) {
      ctx.cwdTainted = true;
      ctx.cwd = null;
      return;
    }
    const resolved = resolveDir(dir, ctx.cwd || null);
    if (resolved === null) {
      ctx.cwdTainted = true;
      ctx.cwd = null;
    } else {
      if (st.head === "pushd") {
        if (!ctx.stack) ctx.stack = [];
        ctx.stack.push(ctx.cwd);
      }
      ctx.cwd = resolved;
    }
    return;
  }
  if (st.head === "popd") {
    if (ctx.stack && ctx.stack.length > 0) ctx.cwd = ctx.stack.pop();
    else {
      ctx.cwdTainted = true;
      ctx.cwd = null;
    }
  }
}

function parseCore(text, opts) {
  const { depth, ctx, source } = opts;
  const split = splitSegments(text);
  if (!split.ok) return fail(split.reason);
  const statements = [];
  for (const seg of split.segments) {
    const tokens = tokenize(seg.text);
    if (tokens.length === 0) continue;
    const head = normalizeHeadToken(tokens[0]);
    if (head && !(tokens[0] === "&")) {
      const unwrap = tryUnwrap(tokens, ctx, depth);
      if (unwrap) {
        if (unwrap.kind === "decode_failed") return { ok: false, reason: "decode_failed", statements };
        if (unwrap.kind === "recurse") {
          if (depth >= MAX_DEPTH) return { ok: false, reason: "depth_exceeded", statements };
          const childCtx = { ...ctx, stack: ctx.stack ? [...ctx.stack] : [] };
          if (unwrap.cwd) {
            const dir = resolveDir(unwrap.cwd, ctx.cwd || null);
            if (dir === null) {
              childCtx.cwd = null;
              childCtx.cwdTainted = true;
            } else {
              childCtx.cwd = dir;
            }
          }
          const inner = parseCore(unwrap.inner, { depth: depth + 1, ctx: childCtx, source: "wrap" });
          if (!inner.ok) return { ...inner, statements: [...statements, ...(inner.statements || [])] };
          statements.push(...inner.statements);
          continue;
        }
        // script statement (node -e / python -c) falls through
      }
    }
    const st = makeStatement(seg.text, tokens, ctx, source, depth, depth > 0 && source !== "wrap");
    statements.push(st);
    applyCwdTracking(st, ctx);
    for (const emb of seg.embedded) {
      if (depth >= MAX_DEPTH) return { ok: false, reason: "depth_exceeded", statements };
      const childCtx = { ...ctx, stack: ctx.stack ? [...ctx.stack] : [] };
      const inner = parseCore(emb.content, { depth: depth + 1, ctx: childCtx, source: emb.source });
      if (!inner.ok) return { ...inner, statements: [...statements, ...(inner.statements || [])] };
      for (const s of inner.statements) s.isEmbedded = true;
      statements.push(...inner.statements);
    }
  }
  return { ok: true, statements };
}

export function parseCommand(raw, opts = {}) {
  const s = String(raw ?? "");
  if (s.length > MAX_LEN) return fail("too_long", `length=${s.length}`);
  if (s.includes("\0")) return fail("nul_byte");
  let text = s.replace(/\r\n?/g, "\n");
  text = mergeContinuations(text);
  text = normalizeBackticks(text);
  const ctx = {
    platform: opts.platform || (process.platform === "win32" ? "win32" : "linux"),
    cwd: opts.cwd != null ? String(opts.cwd) : null,
    cwdTainted: false,
    stack: [],
  };
  const res = parseCore(text, { depth: opts.depth ?? 0, ctx, source: "top" });
  if (!res.ok) return { ok: false, reason: res.reason, detail: res.detail, statements: res.statements || [] };
  return { ok: true, statements: res.statements, raw: s };
}

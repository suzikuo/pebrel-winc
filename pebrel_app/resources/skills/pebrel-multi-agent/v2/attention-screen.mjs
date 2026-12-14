// Shared v2 terminal attention-screen parser.

const ANSI_ESCAPE_RE =
  // eslint-disable-next-line no-control-regex
  /\x1b(?:\][^\x07\x1b]*(?:\x07|\x1b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])/g;
const DIVIDER_RE = /^[\s─━═\-_=╭╮╰╯]+$/;
const AFFIRMATIVE_OPT_RE = /^[>❯▶]\s*(?:\d+\.\s*|\([a-z]\)\s*)?(?:Yes\b|Allow\s+once\b|Allow\b|Trust\b|信任文件夹|允许一次|允许)/i;
const DENY_OPT_RE = /\b(No|Deny|Reject|Cancel)\b|不信任|拒绝|取消/i;

function stripAnsi(s) {
  return typeof s === "string" ? s.replace(ANSI_ESCAPE_RE, "") : "";
}

function isTruncatedToken(s) {
  return /\.\.\.|…/.test(String(s || ""));
}

/**
 * Deterministically parse a worker's terminal screen when in `attention`.
 * Extracts ONLY the action envelope (file-write target path OR command text)
 * and verifies an affirmative single-action option is currently highlighted.
 * Never returns the diff body, so file contents cannot confuse path checks.
 */
export function parseAttentionScreen(rawText) {
  const cleanLines = stripAnsi(rawText)
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n")
    .split("\n")
    .map((l) => l.trimEnd());
  const nonEmpty = cleanLines.map((l) => l.trim()).filter(Boolean);
  const excerpt = nonEmpty.slice(-8);

  // 1. Verify an affirmative option is currently highlighted near the bottom
  // Scan from the bottom up so an earlier user chat prompt (`> ...`) never masks the menu selector.
  const tailWindow = nonEmpty.slice(-14);
  let highlighted = null;
  for (let i = tailWindow.length - 1; i >= 0; i -= 1) {
    if (/^[>❯▶]\s*(?:\d+\.\s*|\([a-z]\)\s*|(?:Yes|No|Allow|Deny|Reject|Cancel|Trust)\b|信任文件夹|不信任|允许|拒绝|取消)/i.test(tailWindow[i])) {
      highlighted = tailWindow[i];
      break;
    }
  }
  if (!highlighted || !AFFIRMATIVE_OPT_RE.test(highlighted) || DENY_OPT_RE.test(highlighted)) {
    return {
      kind: "unknown",
      reason: "no-affirmative-option-highlighted",
      highlighted: highlighted || null,
      excerpt,
    };
  }

  // 1b. Pattern 0: Folder Trust dialog (Qoder / Claude / Codex workspace trust, single or multi-folder `--add-dir`)
  let trustIdx = -1;
  for (let i = nonEmpty.length - 1; i >= Math.max(0, nonEmpty.length - 24); i -= 1) {
    if (
      /你信任此文件夹中的文件吗|Do you trust the files in this folder|Do you trust the following folders|Trust this folder|^Trust Folders$/i.test(
        nonEmpty[i],
      )
    ) {
      trustIdx = i;
      break;
    }
  }
  if (trustIdx >= 0) {
    const folderPaths = [];
    for (let i = trustIdx + 1; i < nonEmpty.length; i += 1) {
      const line = nonEmpty[i];
      if (/^[>❯]/.test(line)) break;
      const cleaned = line.replace(/^[-*•]\s+/, "").trim();
      if (/^(?:[A-Za-z]:[\\/]|\/)[^\s]+/.test(cleaned)) {
        folderPaths.push(cleaned);
      }
    }
    if (folderPaths.length > 0) {
      return {
        kind: "folder-trust",
        provider: "trust-dialog",
        tool: "TrustFolder",
        targetPath: folderPaths[0],
        targetPaths: folderPaths,
        truncated: folderPaths.some((p) => isTruncatedToken(p)),
        highlighted,
        excerpt,
      };
    }
  }

  // 1c. Pattern Pi: @gotgenes/pi-permission-system ("Permission Required" -> "tool : ..." -> "command : ..." / "path : ...")
  let piIdx = -1;
  for (let i = nonEmpty.length - 1; i >= Math.max(0, nonEmpty.length - 36); i -= 1) {
    if (/^Permission Required$/i.test(nonEmpty[i]) && nonEmpty.slice(i + 1, i + 6).some((l) => /^tool\s{2,}:\s*/i.test(l) || /^surface\s*:/i.test(l))) {
      piIdx = i;
      break;
    }
  }
  if (piIdx >= 0) {
    let piTool = null;
    let piRule = null;
    let piFullCmdLines = [];
    let piCmdLines = [];
    let piPath = null;
    let activeCmdField = null; // "full" | "cmd" | null
    for (let i = piIdx + 1; i < nonEmpty.length; i += 1) {
      const line = nonEmpty[i];
      if (/^[>❯▶]\s*\([a-z]\)/i.test(line) || /^↑\/↓\s*move/i.test(line)) break;
      const kv = /^([a-z_ ]+?)\s*:\s*(.*)$/i.exec(line);
      if (kv) {
        const k = kv[1].trim().toLowerCase();
        const v = kv[2].trim();
        activeCmdField = null;
        if (k === "tool") piTool = v;
        else if (k === "rule" || k === "surface") piRule = piRule ? `${piRule}:${v}` : v;
        else if (k === "full command") {
          piFullCmdLines = v ? [v] : [];
          activeCmdField = "full";
        } else if (k === "command") {
          piCmdLines = v ? [v] : [];
          activeCmdField = "cmd";
        } else if (k === "path" || k === "file" || k === "file_path") {
          piPath = v;
        }
      } else if (activeCmdField === "full") {
        piFullCmdLines.push(line.trim());
      } else if (activeCmdField === "cmd") {
        piCmdLines.push(line.trim());
      }
    }
    const fullCmdText = piFullCmdLines.join(" ").replace(/\s+/g, " ").trim();
    const subCmdText = piCmdLines.join(" ").replace(/\s+/g, " ").trim();
    // Always preserve all wrapped continuation lines; when both "full command" and "command"
    // are present, keep the complete command for safety inspection and append the sub-command/rule
    // suffix so sequential sub-prompts on one compound command don't trip repeat-prompt dedup.
    const primaryPiCmd = fullCmdText || subCmdText;
    const fullPiCmd = fullCmdText && subCmdText && subCmdText !== fullCmdText
      ? `${fullCmdText} # ${subCmdText} (${piRule || "pi"})`
      : primaryPiCmd;
    if (piTool && /^(bash|shell|run|command|terminal)$/i.test(piTool) && fullPiCmd) {
      return {
        kind: "command",
        provider: "pi",
        tool: piTool,
        command: fullPiCmd,
        truncated: isTruncatedToken(primaryPiCmd),
        highlighted,
        excerpt,
      };
    }
    if (piTool && /^(write|edit|create|update|patch)$/i.test(piTool) && piPath) {
      return {
        kind: "file-write",
        provider: "pi",
        tool: piTool,
        targetPath: piPath,
        truncated: isTruncatedToken(piPath),
        highlighted,
        excerpt,
      };
    }
    if (piTool && /^(read|view|list|glob|grep|find)$/i.test(piTool) && piPath) {
      return {
        kind: "file-read",
        provider: "pi",
        tool: piTool,
        targetPath: piPath,
        truncated: isTruncatedToken(piPath),
        highlighted,
        excerpt,
      };
    }
  }

  // 2. Pattern A: Qoder CLI ("Permission Required" -> "Tool: ..." -> "File: ..." / "Command: ...")
  let qoderIdx = -1;
  for (let i = nonEmpty.length - 1; i >= 0; i -= 1) {
    if (/^Permission\s+Required$/i.test(nonEmpty[i])) {
      qoderIdx = i;
      break;
    }
  }
  if (qoderIdx >= 0) {
    let tool = null;
    let fileVal = null;
    let cmdVal = null;
    for (let i = qoderIdx + 1; i < Math.min(nonEmpty.length, qoderIdx + 10); i += 1) {
      const line = nonEmpty[i];
      if (DIVIDER_RE.test(line)) continue;
      if (/^[╭┌]/.test(line)) break;
      const tm = /^Tool:\s*(.+)$/i.exec(line);
      if (tm) { tool = tm[1].trim(); continue; }
      const fm = /^(?:File|Path):\s*(.+)$/i.exec(line);
      if (fm) { fileVal = fm[1].trim(); continue; }
      const cm = /^Command:\s*(.+)$/i.exec(line);
      if (cm) { cmdVal = cm[1].trim(); continue; }
    }
    if (tool && /^(Write|Edit|Create|MultiEdit|Patch|Update)$/i.test(tool) && fileVal) {
      return {
        kind: "file-write",
        provider: "qoder",
        tool,
        targetPath: fileVal,
        truncated: isTruncatedToken(fileVal),
        highlighted,
        excerpt,
      };
    }
    if (tool && /^(Read|View|Open|Glob|Grep|ListDir|LS)$/i.test(tool) && fileVal) {
      return {
        kind: "file-read",
        provider: "qoder",
        tool,
        targetPath: fileVal,
        truncated: isTruncatedToken(fileVal),
        highlighted,
        excerpt,
      };
    }
    if (tool && /^(Bash|Shell|Run|Command|Terminal)$/i.test(tool) && cmdVal) {
      return {
        kind: "command",
        provider: "qoder",
        tool,
        command: cmdVal,
        truncated: isTruncatedToken(cmdVal),
        highlighted,
        excerpt,
      };
    }
  }

  // 3. Pattern B: Antigravity ("Create file" / "Edit file" / "Run command" / "Command" -> divider -> path/cmd)
  let agyIdx = -1;
  let agyHeader = null;
  for (let i = nonEmpty.length - 1; i >= 0; i -= 1) {
    const m = /^(Create file|Edit file|Write file|Update file|Read file|Delete file|Run command|Command)$/i.exec(nonEmpty[i]);
    if (m) {
      agyIdx = i;
      agyHeader = m[1];
      break;
    }
  }
  if (agyIdx >= 0 && agyHeader) {
    if (/^Delete file$/i.test(agyHeader)) {
      return { kind: "unknown", reason: "delete-file-requires-human", excerpt };
    }
    // Newer Antigravity multi-line Command prompt:
    //   Command
    //   ─────
    //   Requesting permission for:
    //      <cmd line 1>
    //      <cmd line 2>
    //   Run this command?
    if (/^Command$/i.test(agyHeader)) {
      let reqIdx = -1;
      for (let i = agyIdx + 1; i < Math.min(nonEmpty.length, agyIdx + 6); i += 1) {
        if (/^Requesting permission for:$/i.test(nonEmpty[i])) {
          reqIdx = i;
          break;
        }
      }
      if (reqIdx >= 0) {
        const cmdParts = [];
        for (let i = reqIdx + 1; i < nonEmpty.length; i += 1) {
          const line = nonEmpty[i];
          if (/^Run this command\??$/i.test(line) || /^[>❯]/.test(line)) break;
          cmdParts.push(line.trim());
        }
        const fullCmd = cmdParts.join(" ").replace(/\s+/g, " ").trim();
        if (fullCmd) {
          return {
            kind: "command",
            provider: "agy",
            tool: "Command",
            command: fullCmd,
            truncated: isTruncatedToken(fullCmd),
            highlighted,
            excerpt,
          };
        }
      }
    }
    let payload = null;
    for (let i = agyIdx + 1; i < Math.min(nonEmpty.length, agyIdx + 5); i += 1) {
      if (DIVIDER_RE.test(nonEmpty[i])) continue;
      payload = nonEmpty[i];
      break;
    }
    if (payload && /^(Create|Edit|Write|Update)\s+file$/i.test(agyHeader)) {
      // Strip trailing diff stats like "  +22" or "  +10 -3"
      const targetPath = payload.replace(/\s+[+-]\d+(?:\s+[+-]\d+)*\s*$/, "").trim();
      if (targetPath) {
        return {
          kind: "file-write",
          provider: "agy",
          tool: agyHeader,
          targetPath,
          truncated: isTruncatedToken(targetPath),
          highlighted,
          excerpt,
        };
      }
    }
    if (payload && /^Read\s+file$/i.test(agyHeader)) {
      const targetPath = payload.trim();
      if (targetPath) {
        return {
          kind: "file-read",
          provider: "agy",
          tool: agyHeader,
          targetPath,
          truncated: isTruncatedToken(targetPath),
          highlighted,
          excerpt,
        };
      }
    }
    if (payload && /^Run command$/i.test(agyHeader)) {
      return {
        kind: "command",
        provider: "agy",
        tool: agyHeader,
        command: payload,
        truncated: isTruncatedToken(payload),
        highlighted,
        excerpt,
      };
    }
  }

  // 3b. Pattern B2: Antigravity scrolled/compact file prompt ("Allow creation/edit of this file?" / "Accept this file edit?" + "<path>  +<n>")
  let agyFileQuestionIdx = -1;
  for (let i = nonEmpty.length - 1; i >= Math.max(0, nonEmpty.length - 16); i -= 1) {
    if (
      /^(?:Allow\s+(?:creation|edit|editing|modification|writing)\s+of\s+this\s+file\?|Accept\s+this\s+(?:file\s+edit|change)\?)$/i.test(
        nonEmpty[i],
      )
    ) {
      agyFileQuestionIdx = i;
      break;
    }
  }
  if (agyFileQuestionIdx >= 0) {
    for (let i = agyFileQuestionIdx - 1; i >= 0; i -= 1) {
      const m = /^((?:[A-Za-z]:[\\/]|\/|\.\.?[\\/]|[^\s/\\]+[\\/])[^\s]+)\s+[+-]\d+(?:\s+[+-]\d+)*$/.exec(nonEmpty[i]);
      if (m) {
        const targetPath = m[1].trim();
        return {
          kind: "file-write",
          provider: "agy",
          tool: "file-diff",
          targetPath,
          truncated: isTruncatedToken(targetPath),
          highlighted,
          excerpt,
        };
      }
    }
  }

  // 4. Pattern C: Generic Claude / Codex prompts
  for (let i = nonEmpty.length - 1; i >= Math.max(0, nonEmpty.length - 25); i -= 1) {
    const fm = /Do you want to (?:create|edit|write|make this edit to)\s+([^\s?]+)\??/i.exec(nonEmpty[i]);
    if (fm) {
      const targetPath = fm[1].replace(/^["'`]|["'`]$/g, "");
      return {
        kind: "file-write",
        provider: "generic",
        tool: "edit",
        targetPath,
        truncated: isTruncatedToken(targetPath),
        highlighted,
        excerpt,
      };
    }
    const cm = /Do you want to run\s+(.+?)\??$/i.exec(nonEmpty[i]);
    if (cm) {
      const command = cm[1].trim();
      return {
        kind: "command",
        provider: "generic",
        tool: "command",
        command,
        truncated: isTruncatedToken(command),
        highlighted,
        excerpt,
      };
    }
  }

  return {
    kind: "unknown",
    reason: "unrecognized-attention-prompt",
    highlighted,
    excerpt,
  };
}

/**
 * Layer 3 stateless fast small-model referee for gray-area commands ONLY.
 * Never called on hard-deny red lines (rm, git push, curl, out-of-scope paths, etc.).
 * Spec formats: "agy:gemini-4-hydrogen-low:low", "qodercli:dfmodel:low", "pi:magpie/muyuan/gpt-6.2-sol:low".
 */

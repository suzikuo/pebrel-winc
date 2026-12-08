#!/usr/bin/env node
/**
 * Direct Client-to-Agent Requirement & Attachment Intake ("直投需求/拖拽附件").
 *
 * - Zero PowerShell / zero OS clipboard polling (no AV/Huorong false positives,
 *   no accidental clipboard grabs).
 * - Supports drag-and-drop or pasted local file/image paths inside the input text:
 *   detected existing files (<= 25 MB) are archived into `<taskDir>/inbox/` so
 *   downstream dev & QA workers can inspect the exact original files.
 * - Supports selecting any active target member (PM default, or dev/QA via Tab).
 * - Dispatches directly via `pebrel pane send` with 0 CEO tokens.
 */

import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";

function stampNow() {
  const d = new Date();
  const pad = (n) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
}

export function ensureInboxDir(taskDir) {
  const dir = path.join(taskDir, "inbox");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function isPmLike(w) {
  const id = String(w?.id || "").toLowerCase();
  const role = String(w?.role || "").toLowerCase();
  const tag = String(w?.role_tag || "").toLowerCase();
  return id === "pm" || tag === "pm" || role.includes("产品") || role.includes("产研") || role.includes("pm");
}

/**
 * List all active selectable targets for a task (PM first, then other workers).
 */
export function listIntakeTargets(task) {
  if (!task) return [];
  const targets = [];
  const seen = new Set();
  const workers = Array.isArray(task.workers) ? task.workers : [];
  const ordered = [
    ...workers.filter((w) => isPmLike(w)),
    ...workers.filter((w) => !isPmLike(w)),
  ];
  for (const w of ordered) {
    const pid = w?.paneId ?? w?.pane?.paneId;
    if (pid == null || seen.has(Number(pid))) continue;
    seen.add(Number(pid));
    targets.push({
      id: w.id || `pane-${pid}`,
      paneId: Number(pid),
      windowId: w.windowId ?? w.pane?.windowId ?? 1,
      label: w.role || w.name || w.id || `pane ${pid}`,
      isPm: isPmLike(w),
    });
  }
  return targets;
}

export function findPmTarget(task) {
  const targets = listIntakeTargets(task);
  return targets[0] || null;
}

/**
 * Extract existing local file paths from dragged/pasted input text (quoted or unquoted),
 * archive small files (<= 25 MB) into `<taskDir>/inbox/`, and return { cleanText, attachmentPaths }.
 */
export function extractAndArchivePaths(taskDir, rawText) {
  const input = String(rawText || "");
  if (!input.trim()) return { cleanText: "", attachmentPaths: [] };

  // Match quoted Windows/Unix absolute paths or unquoted Windows drive paths (e.g. C:\foo\bar.png or F:/a/b.jpg)
  const pathRe = /"([A-Za-z]:[\\/][^"]+)"|'([A-Za-z]:[\\/][^']+)'|([A-Za-z]:[\\/][^\s"'<>|]+)/g;
  const found = [];
  let remaining = input;
  const matches = [...input.matchAll(pathRe)];
  const inboxDir = taskDir ? ensureInboxDir(taskDir) : null;
  const stamp = stampNow();

  for (const m of matches) {
    const candidate = (m[1] || m[2] || m[3] || "").trim().replace(/[.,;，。；]+$/, "");
    if (!candidate) continue;
    try {
      if (!fs.existsSync(candidate)) continue;
      const st = fs.statSync(candidate);
      let archived = candidate.replace(/\\/g, "/");
      if (inboxDir && st.isFile() && st.size <= 25 * 1024 * 1024) {
        const safeBase = path.basename(candidate).replace(/[^\w.\-\u4e00-\u9fa5]/g, "_");
        const dst = path.join(inboxDir, `${stamp}-${safeBase}`);
        fs.copyFileSync(candidate, dst);
        archived = dst.replace(/\\/g, "/");
      }
      if (!found.includes(archived)) found.push(archived);
      remaining = remaining.replace(m[0], " ");
    } catch {
      // Not a valid local path — keep in text
    }
  }

  return {
    cleanText: remaining.replace(/\s+/g, " ").trim(),
    attachmentPaths: found,
  };
}

export function dispatchInboxToTarget({ task, target, text, attachmentPaths = [] }) {
  if (!task?.dir) {
    return { ok: false, message: "未找到当前任务目录 (.agent-bus/<task>)" };
  }
  const resolvedTarget = target || findPmTarget(task);
  if (!resolvedTarget) {
    return { ok: false, message: "未找到在线的可投递成员 pane" };
  }

  const extracted = extractAndArchivePaths(task.dir, text);
  const cleanText = extracted.cleanText;
  const allPaths = [...new Set([...(attachmentPaths || []), ...extracted.attachmentPaths])]
    .map((p) => String(p).replace(/\\/g, "/"))
    .filter(Boolean);

  if (!cleanText && allPaths.length === 0) {
    return { ok: false, message: "请输入需求说明或拖入/粘贴文件绝对路径" };
  }

  const inboxDir = ensureInboxDir(task.dir);
  const stamp = stampNow();
  const reqFile = path.join(inboxDir, `req-${stamp}.md`).replace(/\\/g, "/");
  const md = [
    `# 客户直投需求 (${stamp})`,
    "",
    `- **任务**: ${task.taskId}`,
    `- **接收人**: ${resolvedTarget.label} (pane ${resolvedTarget.paneId})`,
    "",
    "## 需求说明",
    cleanText || "(见附件)",
    "",
    "## 附件清单（团队成员均可直接读取原件）",
    ...(allPaths.length > 0 ? allPaths.map((p) => `- \`${p}\``) : ["- (无附件)"]),
    "",
  ].join("\n");
  fs.writeFileSync(reqFile, md, "utf8");

  const slug = String(task.taskId || "task").replace(/^\d{8}-/, "");
  const attachPart = allPaths.length > 0 ? ` 附件原件: ${allPaths.join(" , ")} 。` : "";
  const tailHint = resolvedTarget.isPm
    ? "请直接查阅附件并全权拆解任务单（写 brief.md 时请附上上述附件路径供研发与测试共享查看）并调度推进。"
    : "请直接查阅附件并按要求处理，完成后汇报结果。";
  const prompt = `[${slug} · 客户直投] ${cleanText || "请查看客户投递的附件"} —${attachPart}（留痕: ${reqFile}）。${tailHint}`;

  const cli = process.env.PEBREL_CLI || process.env.NEBULA_CLI || "pebrel";
  const args = ["pane", "send", String(resolvedTarget.paneId), prompt];
  if (resolvedTarget.windowId != null) args.push("--window", String(resolvedTarget.windowId));
  const r = spawnSync(cli, args, { encoding: "utf8", timeout: 8000, windowsHide: true });
  if (r.error || r.status !== 0) {
    return { ok: false, message: `发送给 ${resolvedTarget.label} 失败: ${r.error?.message || (r.stderr || "").trim()}` };
  }
  return {
    ok: true,
    reqFile,
    target: resolvedTarget,
    attachmentPaths: allPaths,
    message: `✓ 已直投给 ${resolvedTarget.label} (pane ${resolvedTarget.paneId})${allPaths.length > 0 ? ` · 附 ${allPaths.length} 个附件` : ""}`,
  };
}

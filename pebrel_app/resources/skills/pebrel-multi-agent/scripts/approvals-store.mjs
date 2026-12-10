#!/usr/bin/env node
/**
 * Shared pending-approvals queue store & human approval action dispatcher.
 *
 * Used by:
 *   - approver-daemon.mjs (writes/syncs escalated prompts per taskDir)
 *   - agent-board.mjs     (reads multi-pane pending queue & executes y/n/o/d actions)
 *
 * Zero external dependencies. Supports concurrent multi-pane approvals cleanly.
 */

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import { parseAttentionScreen } from "./coord-wait.mjs";
import { getCli } from "./cli-catalog.mjs";

const PENDING_FILENAME = "pending-approvals.json";

export function pendingFilePath(taskDir) {
  return path.join(taskDir, PENDING_FILENAME);
}

export function computeApprovalFingerprint(parsed) {
  const raw = `${parsed?.kind || "unknown"}|${parsed?.targetPath || parsed?.command || ""}|${(parsed?.excerpt || []).slice(-4).join("\n")}`;
  return crypto.createHash("sha1").update(raw).digest("hex").slice(0, 12);
}

export function readPendingApprovals(taskDir) {
  if (!taskDir) return [];
  const fp = pendingFilePath(taskDir);
  try {
    if (!fs.existsSync(fp)) return [];
    const data = JSON.parse(fs.readFileSync(fp, "utf8"));
    return Array.isArray(data?.items) ? data.items : [];
  } catch {
    return [];
  }
}

function writePendingApprovalsAtomic(taskDir, items) {
  if (!taskDir) return;
  const fp = pendingFilePath(taskDir);
  const tmp = `${fp}.${process.pid}.${Date.now()}.tmp`;
  const sorted = [...items].sort((a, b) => String(a.created_at || "").localeCompare(String(b.created_at || "")));
  const payload = {
    version: 1,
    updated_at: new Date().toISOString(),
    items: sorted,
  };
  try {
    fs.mkdirSync(taskDir, { recursive: true });
    fs.writeFileSync(tmp, JSON.stringify(payload, null, 2) + "\n", "utf8");
    fs.renameSync(tmp, fp);
  } catch {
    try {
      fs.writeFileSync(fp, JSON.stringify(payload, null, 2) + "\n", "utf8");
    } catch {}
    try {
      if (fs.existsSync(tmp)) fs.unlinkSync(tmp);
    } catch {}
  }
}

export function upsertPendingApproval(taskDir, entry) {
  if (!taskDir || !entry || entry.pane_id == null) return null;
  const items = readPendingApprovals(taskDir);
  const paneId = Number(entry.pane_id);
  const idx = items.findIndex((x) => Number(x.pane_id) === paneId);
  const nowIso = new Date().toISOString();
  const normalized = {
    id: entry.id || `p${paneId}-${Date.now()}`,
    task_id: entry.task_id || path.basename(taskDir),
    task_dir: taskDir,
    window_id: entry.window_id != null ? Number(entry.window_id) : null,
    pane_id: paneId,
    worker: entry.worker || `pane-${paneId}`,
    role: entry.role || entry.worker || `pane-${paneId}`,
    provider: entry.provider || "unknown",
    kind: entry.kind || "unknown",
    tool: entry.tool || "",
    subject: String(entry.subject || ""),
    reason: String(entry.reason || ""),
    summary_zh: String(entry.summary_zh || ""),
    risk: ["low", "medium", "high"].includes(String(entry.risk || "").toLowerCase())
      ? String(entry.risk).toLowerCase()
      : "medium",
    truncated: Boolean(entry.truncated),
    fingerprint: String(entry.fingerprint || ""),
    excerpt: Array.isArray(entry.excerpt) ? entry.excerpt.slice(-14) : [],
    created_at: idx >= 0 && items[idx].fingerprint === entry.fingerprint
      ? (items[idx].created_at || nowIso)
      : (entry.created_at || nowIso),
    updated_at: nowIso,
  };
  if (idx >= 0) items[idx] = normalized;
  else items.push(normalized);
  writePendingApprovalsAtomic(taskDir, items);
  return normalized;
}

export function removePendingApproval(taskDir, paneId) {
  if (!taskDir || paneId == null) return false;
  const items = readPendingApprovals(taskDir);
  const next = items.filter((x) => Number(x.pane_id) !== Number(paneId));
  if (next.length === items.length) return false;
  writePendingApprovalsAtomic(taskDir, next);
  return true;
}

export function summarizeApprovalZh({ kind, tool, subject, reason, truncated, summary_zh, risk }) {
  const rLower = String(reason || "").toLowerCase();
  const sLower = String(subject || "").toLowerCase();
  let inferredRisk = ["low", "medium", "high"].includes(String(risk || "").toLowerCase())
    ? String(risk).toLowerCase()
    : null;
  if (!inferredRisk) {
    if (
      /delete-file|destructive|hard|rm -rf|git push|reset --hard|privilege|sudo|untrusted|repeat-prompt/i.test(rLower) ||
      /\b(rm\s+-rf|git\s+push|git\s+reset\s+--hard|format-volume|shutdown)\b/i.test(sLower)
    ) {
      inferredRisk = "high";
    } else if (/truncated|out-of-scope|network|curl|wget|npm install|pip install|unknown/i.test(rLower) || truncated) {
      inferredRisk = "medium";
    } else {
      inferredRisk = "low";
    }
  }

  let zh = String(summary_zh || "").trim();
  if (!zh) {
    if (kind === "file-write") {
      zh = `写入/修改文件：${path.basename(String(subject || "")) || subject}`;
    } else if (kind === "file-read") {
      zh = `读取工作区外文件：${path.basename(String(subject || "")) || subject}`;
    } else if (kind === "folder-trust") {
      zh = `请求信任目录：${subject}`;
    } else if (/delete-file/i.test(rLower)) {
      zh = "请求删除文件（高危，需人工确认）";
    } else if (/repeat-prompt/i.test(rLower)) {
      zh = "30秒内重复弹出相同权限请求（防死循环）";
    } else if (truncated || /truncated/i.test(rLower)) {
      zh = "长命令被终端截断，审批员无法看到完整尾部";
    } else if (/curl|wget|network|http/i.test(rLower) || /\b(curl|wget|invoke-webrequest)\b/i.test(sLower)) {
      zh = "包含网络下载/外部请求，需人工确认目标安全";
    } else if (/out-of-scope/i.test(rLower)) {
      zh = "涉及工作区外路径的命令操作，需人工确认";
    } else if (kind === "unknown") {
      zh = "无法识别的交互/权限弹窗，请按 f 跳转原 pane 查看";
    } else {
      zh = `执行 ${tool || kind || "命令"} 操作，审批员请求人工确认`;
    }
  }
  return { summary_zh: zh, risk: inferredRisk };
}

function runPebrel(args, timeoutMs = 6000) {
  const cli = process.env.PEBREL_CLI || process.env.NEBULA_CLI || "pebrel";
  const r = spawnSync(cli, args, { encoding: "utf8", timeout: timeoutMs, windowsHide: true });
  if (r.error || r.status !== 0) return { ok: false, error: r.error?.message || (r.stderr || "").trim() || `exit ${r.status}` };
  try {
    return JSON.parse(r.stdout);
  } catch {
    return { ok: true, raw: r.stdout };
  }
}

function readPaneScreenText(paneId, windowId, lines = 45) {
  const args = ["pane", "read", String(paneId), "--lines", String(lines)];
  if (windowId != null) args.push("--window", String(windowId));
  const res = runPebrel(args, 5000);
  if (!res?.ok) return null;
  return res.result?.text ?? res.text ?? "";
}

function appendHumanAudit(taskDir, { decision, paneId, worker, subject, reason }) {
  if (!taskDir) return;
  try {
    const line = JSON.stringify({
      ts: new Date().toISOString(),
      decision,
      policy: "human-console",
      rule: `human:${decision.toLowerCase()}`,
      subject: String(subject || "").slice(0, 200),
      reason: String(reason || ""),
      pane: Number(paneId),
      worker: worker || null,
    });
    fs.appendFileSync(path.join(taskDir, "audit.log"), line + "\n", "utf8");
  } catch {}
}

/**
 * Execute a human approval action from the interactive console:
 *   - "allow"   : TOCTOU-verify prompt, send CLI-appropriate allow key, audit, remove pending
 *   - "deny"    : TOCTOU-verify prompt, send CLI-appropriate deny key, audit, remove pending
 *   - "expand"  : For pi truncated prompts, send Ctrl+O and re-read full command into pending store
 *   - "dismiss" : Remove stale/already-handled item without sending keys
 */
export function executeHumanApprovalAction(item, action) {
  if (!item || item.pane_id == null) {
    return { ok: false, message: "无效的待审批项" };
  }
  const paneId = Number(item.pane_id);
  const winId = item.window_id != null ? Number(item.window_id) : null;
  const taskDir = item.task_dir || null;
  const provider = String(item.provider || "").toLowerCase();

  if (action === "dismiss") {
    if (taskDir) removePendingApproval(taskDir, paneId);
    return { ok: true, removed: true, message: `已移除 pane ${paneId} (${item.role || item.worker}) 的待审提示` };
  }

  if (action === "expand") {
    const key = getCli(provider)?.tui_approval?.expand_key || "o";
    const keyArgs = ["ctl", "send-key", "--pane", String(paneId), "--key", key, "--control"];
    if (winId != null) keyArgs.push("--window", String(winId));
    const kr = runPebrel(keyArgs, 5000);
    if (!kr?.ok) {
      return { ok: false, message: `展开失败: ${kr?.error || "send-key error"}` };
    }
    // Brief sync wait (~350ms) for TUI redraw without async complexity
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 350);
    const screen = readPaneScreenText(paneId, winId, 90);
    if (screen) {
      const parsed = parseAttentionScreen(screen);
      if (parsed && parsed.kind !== "unknown") {
        const nextSubject = String(parsed.targetPath || parsed.command || item.subject || "");
        const nextFp = computeApprovalFingerprint(parsed);
        upsertPendingApproval(taskDir, {
          ...item,
          subject: nextSubject,
          truncated: Boolean(parsed.truncated),
          fingerprint: nextFp,
          excerpt: parsed.excerpt || item.excerpt,
        });
        return {
          ok: true,
          refreshed: true,
          message: parsed.truncated
            ? `已发送 Ctrl+O，命令仍较长，可按 f 跳转 pane ${paneId} 查看`
            : `已展开 pane ${paneId} 完整命令，请确认后按 y/n`,
        };
      }
    }
    return { ok: true, refreshed: true, message: `已向 pane ${paneId} 发送 Ctrl+O 展开请求` };
  }

  // TOCTOU check for allow / deny: verify current pane still shows the same prompt
  const liveScreen = readPaneScreenText(paneId, winId, 50);
  if (liveScreen != null) {
    const liveParsed = parseAttentionScreen(liveScreen);
    const hasPrompt = liveParsed && (liveParsed.kind !== "unknown" || /Permission Required|Requesting permission for:|Run this command\?|▶\s*\(y\)/i.test(liveScreen));
    if (!hasPrompt) {
      if (taskDir) removePendingApproval(taskDir, paneId);
      return { ok: false, stale: true, removed: true, message: `pane ${paneId} 弹窗已消失（可能已处理），已自动清理` };
    }
    if (item.fingerprint && liveParsed && liveParsed.kind !== "unknown") {
      const liveFp = computeApprovalFingerprint(liveParsed);
      if (liveFp !== item.fingerprint) {
        const nextSubject = String(liveParsed.targetPath || liveParsed.command || "");
        upsertPendingApproval(taskDir, {
          ...item,
          provider: liveParsed.provider || item.provider,
          kind: liveParsed.kind,
          tool: liveParsed.tool || item.tool,
          subject: nextSubject,
          truncated: Boolean(liveParsed.truncated),
          fingerprint: liveFp,
          excerpt: liveParsed.excerpt || [],
          reason: "弹窗内容已变化，请重新核对",
        });
        return { ok: false, stale: true, refreshed: true, message: `⚠ pane ${paneId} 弹窗内容已变化，已刷新，请重新核对后再按 y/n` };
      }
    }
  }

  const replies = getCli(provider)?.tui_approval?.responses;
  let sendRes;
  if (action === "allow") {
    if (replies?.allow) {
      const args = ["pane", "send", String(paneId), replies.allow];
      if (winId != null) args.push("--window", String(winId));
      sendRes = runPebrel(args, 6000);
    } else {
      const args = ["ctl", "send-key", "--pane", String(paneId), "--key", "enter"];
      if (winId != null) args.push("--window", String(winId));
      sendRes = runPebrel(args, 6000);
    }
    if (!sendRes?.ok) {
      return { ok: false, message: `放行失败: ${sendRes?.error || "pebrel error"}` };
    }
    appendHumanAudit(taskDir, {
      decision: "HUMAN_ALLOW",
      paneId,
      worker: item.worker,
      subject: item.subject,
      reason: item.reason,
    });
    if (taskDir) removePendingApproval(taskDir, paneId);
    return { ok: true, removed: true, message: `✓ 已放行 pane ${paneId} (${item.role || item.worker})` };
  }

  if (action === "deny") {
    if (replies?.deny) {
      const args = ["pane", "send", String(paneId), replies.deny];
      if (winId != null) args.push("--window", String(winId));
      sendRes = runPebrel(args, 6000);
    } else {
      const args = ["ctl", "send-key", "--pane", String(paneId), "--key", "escape"];
      if (winId != null) args.push("--window", String(winId));
      sendRes = runPebrel(args, 6000);
    }
    if (!sendRes?.ok) {
      return { ok: false, message: `拒绝失败: ${sendRes?.error || "pebrel error"}` };
    }
    appendHumanAudit(taskDir, {
      decision: "HUMAN_DENY",
      paneId,
      worker: item.worker,
      subject: item.subject,
      reason: item.reason,
    });
    if (taskDir) removePendingApproval(taskDir, paneId);
    return { ok: true, removed: true, message: `✕ 已拒绝 pane ${paneId} (${item.role || item.worker})` };
  }

  return { ok: false, message: `未知操作: ${action}` };
}

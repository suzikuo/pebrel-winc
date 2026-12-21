import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";
import {
  CardError,
  decorateCardState,
  formatCardSummary,
  normalizeCardDefinition,
  validateCardResponse,
} from "./cards.mjs";
import { listDueWakes } from "./delivery.mjs";
import { startDaemon } from "./orch-daemon.mjs";
import { startHub } from "./orch-hub.mjs";

function storeFixture(t, { nowFn } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-cards-"));
  const dbPath = path.join(dir, "state.sqlite");
  const store = new OrchStore(dbPath, nowFn ? { nowFn } : {});
  store.upsertMember({ id: "pm", role: "pm", cli: "pi" });
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return { dir, dbPath, store, reopen: (options = {}) => new OrchStore(dbPath, options) };
}

const cardInput = (overrides = {}) => ({
  title: "先做哪项？",
  description: "请一次性选择并补充说明",
  questions: [
    { id: "priority", type: "single", prompt: "优先级", options: [{ id: "high", label: "先做高优" }, { id: "low", label: "先做低优" }] },
    {
      id: "areas",
      type: "multi",
      prompt: "涉及范围",
      min: 1,
      max: 2,
      options: [{ id: "ui", label: "界面" }, { id: "hub", label: "服务端" }, { id: "docs", label: "文档" }],
    },
    { id: "note", type: "text", prompt: "补充反馈", max_length: 20, placeholder: "一句话备注" },
  ],
  ...overrides,
});

const answers = (overrides = []) => ({
  answers: overrides.length ? overrides : [
    { question_id: "priority", option_ids: ["high"] },
    { question_id: "areas", option_ids: ["ui", "hub"] },
    { question_id: "note", text: "尽快开始" },
  ],
});

function addCard(store, definition, from = "pm") {
  const normalized = normalizeCardDefinition(definition, { roster: ["pm", "dev"], nowMs: store._now() });
  return store.sendCard({ thread_id: "general", from_id: from, card: normalized });
}

test("card definition normalization keeps a bounded versioned schema", () => {
  const def = normalizeCardDefinition(cardInput(), { roster: ["pm", "dev"], nowMs: 1_700_000_000_000 });
  assert.equal(def.version, 1);
  assert.equal(def.visibility, "author");
  assert.deepEqual(def.responders, ["human"]);
  assert.equal(def.questions[2].required, false);
  assert.equal(def.questions[1].min, 1);
  assert.ok(formatCardSummary(def).includes("先做高优"));
  assert.ok(formatCardSummary(def).includes("补充反馈"));

  const quick = normalizeCardDefinition({
    title: "继续吗？",
    quick_submit: true,
    responders: ["all"],
    questions: [{ id: "go", type: "single", prompt: "确认", options: ["继续", "暂停"].map((label, i) => ({ id: `o${i}`, label })) }],
  }, { roster: ["pm", "dev"] });
  assert.equal(quick.quick_submit, true);
  assert.deepEqual(quick.responders, ["human", "pm", "dev"]);

  assert.throws(
    () => normalizeCardDefinition({ ...cardInput(), quick_submit: true }, { roster: ["pm"] }),
    (error) => error instanceof CardError && error.code === "invalid_quick_card",
  );
  assert.throws(
    () => normalizeCardDefinition(cardInput({ version: 2 }), { roster: ["pm"] }),
    (error) => error instanceof CardError && error.code === "unsupported_card_version",
  );
  assert.throws(
    () => normalizeCardDefinition(cardInput({ responders: ["ghost"] }), { roster: ["pm"] }),
    (error) => error instanceof CardError && error.code === "invalid_card_responders",
  );
});

test("response validation reports per-field errors for tampering and limits", () => {
  const def = normalizeCardDefinition(cardInput(), { roster: ["pm", "dev"] });
  const ok = validateCardResponse(def, answers());
  assert.deepEqual(ok.answers[0], { question_id: "priority", option_ids: ["high"] });
  assert.deepEqual(ok.answers[2], { question_id: "note", text: "尽快开始" });

  const fails = (payload, code, field) => assert.throws(
    () => validateCardResponse(def, payload),
    (error) => error instanceof CardError && error.code === code && (!field || error.field === field),
  );
  fails({ answers: [{ question_id: "priority", option_ids: ["nope"] }, { question_id: "areas", option_ids: ["ui"] }] }, "invalid_option", "priority");
  fails({ answers: [{ question_id: "areas", option_ids: ["ui"] }] }, "missing_answer", "priority");
  fails({ answers: [{ question_id: "priority", option_ids: ["high"] }, { question_id: "areas", option_ids: [] }] }, "missing_answer", "areas");
  fails({ answers: [{ question_id: "priority", option_ids: ["high"] }, { question_id: "areas", option_ids: ["ui", "hub", "docs"] }] }, "selection_limit", "areas");
  fails({ answers: [{ question_id: "priority", option_ids: ["high"] }, { question_id: "areas", option_ids: ["ui"] }, { question_id: "note", text: "这是一条超过二十个字符限制的反馈内容会被拒绝" }] }, "text_too_long", "note");
  fails({ answers: [...answers().answers, { question_id: "ghost", text: "x" }] }, "unknown_question", "ghost");

  const shared = normalizeCardDefinition(cardInput({ visibility: "shared" }), { roster: ["pm", "dev"] });
  assert.equal(shared.visibility, "shared");
  const state = { answered_by: "human", answered_at: "2026-12-18T00:00:00.000Z", response_json: JSON.stringify(ok) };
  const authorHidden = decorateCardState(def, { from_id: "pm" }, state, "dev", Date.parse("2026-12-18T00:01:00.000Z"));
  assert.equal(authorHidden.status, "answered");
  assert.equal(authorHidden.response, undefined);
  const authorVisible = decorateCardState(def, { from_id: "pm" }, state, "human", Date.parse("2026-12-18T00:01:00.000Z"));
  assert.deepEqual(authorVisible.response, ok);
  const sharedVisible = decorateCardState(shared, { from_id: "pm" }, state, "dev", Date.parse("2026-12-18T00:01:00.000Z"));
  assert.deepEqual(sharedVisible.response, ok);
});

test("card submission persists once, delivers one structured result and survives reopen", (t) => {
  const { store, reopen } = storeFixture(t);
  const card = addCard(store, cardInput());
  assert.equal(card.kind, "card");
  assert.equal(card.to_id, "all");
  assert.ok(card.body.includes("先做哪项？"), "old clients read the text summary");
  assert.equal(card.card.version, 1);
  assert.equal(card.card_state.status, "open");
  assert.equal(listDueWakes(store, { now: store._now() }).length, 0, "creating a card does not wake the initiator");

  const first = store.submitCard({ messageId: card.id, responder: "human", response: answers() });
  assert.equal(first.idempotent, false);
  assert.equal(first.card_state.status, "answered");
  assert.equal(first.result_message.kind, "reply");
  assert.equal(first.result_message.to_id, "pm");
  assert.equal(first.result_message.thread_id, "general");
  assert.equal(first.result_message.card_result.card_id, card.id);
  assert.equal(first.result_message.card_result.answers[1].labels.join("、"), "界面、服务端");
  assert.ok(first.result_message.body.includes("先做哪项？"));
  const wakesAfterSubmit = listDueWakes(store, { now: store._now() }).filter((item) => item.member_id === "pm");
  assert.equal(wakesAfterSubmit.length, 1, "one result wake is queued for the initiator");
  const resultMessages = store.listThreadMessages("general", 100, "pm").filter((row) => row.card_result);
  assert.equal(resultMessages.length, 1);
  const bystanderRow = store.listThreadMessages("general", 100, "dev").find((row) => row.id === first.result_message.id);
  assert.equal(bystanderRow.card_result_hidden, true);
  assert.equal(bystanderRow.card_result, undefined);
  assert.ok(!bystanderRow.body.includes("尽快开始"));

  // Network retry / double click from the same responder is a no-op idempotent success.
  const retry = store.submitCard({ messageId: card.id, responder: "human", response: answers() });
  assert.equal(retry.idempotent, true);
  assert.equal(retry.result_message.id, first.result_message.id);
  assert.equal(store.listThreadMessages("general", 100, "pm").filter((row) => row.card_result).length, 1);
  assert.equal(listDueWakes(store, { now: store._now() }).filter((item) => item.member_id === "pm").length, 1);

  // Another eligible responder cannot replace or add a second answer.
  const late = store.sendCard({
    thread_id: "general", from_id: "pm",
    card: normalizeCardDefinition(cardInput({ responders: ["human", "dev"] }), { roster: ["pm", "dev"] }),
  });
  store.submitCard({ messageId: late.id, responder: "human", response: answers() });
  assert.throws(
    () => store.submitCard({ messageId: late.id, responder: "dev", response: answers() }),
    (error) => error instanceof CardError && error.code === "card_already_answered" && error.status === 409,
  );

  const reopened = reopen();
  try {
    const listed = reopened.listThreadMessages("general", 100, "human");
    const reopenedCard = listed.find((row) => row.id === card.id);
    assert.equal(reopenedCard.card_state.status, "answered");
    assert.deepEqual(reopenedCard.card_state.response, answers());
    assert.equal(listed.filter((row) => row.card_result?.card_id === card.id).length, 1);
    const repeatAfterRestart = reopened.submitCard({ messageId: card.id, responder: "human", response: answers() });
    assert.equal(repeatAfterRestart.idempotent, true);
    assert.equal(reopened.listThreadMessages("general", 100, "pm").filter((row) => row.card_result?.card_id === card.id).length, 1);
    const inbox = reopened.listInbox("pm", { statuses: ["queued", "delivered"] });
    assert.equal(inbox.filter((row) => row.card_result?.card_id === card.id).length, 1);
  } finally {
    reopened.close?.();
  }
});

test("expired, closed, unauthorized and tampered submissions fail with stable codes", (t) => {
  let now = Date.parse("2026-12-18T10:00:00.000Z");
  const { store } = storeFixture(t, { nowFn: () => now });
  const expiring = addCard(store, cardInput({ expires_in_sec: 60 }));
  now += 61_000;
  assert.throws(
    () => store.submitCard({ messageId: expiring.id, responder: "human", response: answers() }),
    (error) => error instanceof CardError && error.code === "card_expired" && error.status === 410
      && error.card_state.status === "expired",
  );
  assert.equal(store.listThreadMessages("general").find((row) => row.id === expiring.id).card_state.status, "expired");

  const restricted = addCard(store, cardInput({ responders: ["pm"] }));
  assert.throws(
    () => store.submitCard({ messageId: restricted.id, responder: "human", response: answers() }),
    (error) => error instanceof CardError && error.code === "responder_not_allowed" && error.status === 403,
  );

  const closable = addCard(store, cardInput());
  assert.throws(
    () => store.submitCard({
      messageId: closable.id, responder: "human",
      response: { answers: [{ question_id: "priority", option_ids: ["tampered"] }, { question_id: "areas", option_ids: ["ui"] }] },
    }),
    (error) => error instanceof CardError && error.code === "invalid_option" && error.field === "priority",
  );
  const closed = store.closeCard({ messageId: closable.id, actor: "pm", reason: "已换方案" });
  assert.equal(closed.card_state.status, "closed");
  assert.equal(closed.card_state.reason, "已换方案");
  assert.equal(store.closeCard({ messageId: closable.id, actor: "pm", reason: "again" }).idempotent, true);
  assert.throws(
    () => store.submitCard({ messageId: closable.id, responder: "human", response: answers() }),
    (error) => error instanceof CardError && error.code === "card_closed" && error.status === 409
      && error.card_state.reason === "已换方案",
  );
});

async function daemonFixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-cards-"));
  const hub = await startHub({
    port: 0, quiet: true, registryPath: path.join(dir, "registry.json"),
    pebrelRunner: () => ({ ok: true, result: { panes: [] } }),
  });
  const root = path.join(dir, "project");
  fs.mkdirSync(root);
  const init = await fetch(`${hub.meta.url}/api/projects/init`, {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ root, name: "cards", group: "group-cards" }),
  }).then((res) => res.json());
  assert.ok(init.project?.id);
  const daemon = await startDaemon({
    busDir: init.project.bus, projectRoot: root, port: 0, enablePebrel: false,
    hubUrl: hub.meta.url, hubToken: hub.hubToken, hubProjectId: init.project.id,
    pebrelListFn: () => ({ ok: false, error: "no_panes_in_fixture" }),
  });
  daemon.store.upsertMember({ id: "pm", role: "pm", cli: "pi" });
  daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  t.after(async () => {
    await daemon.stop();
    await hub.stop();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const mcp = async (member, name, args = {}) => {
    const res = await fetch(`${daemon.meta.url}/mcp?member=${member}`, {
      method: "POST",
      headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }),
    });
    const rpc = await res.json();
    return JSON.parse(rpc.result.content[0].text);
  };
  const request = async (route, body, headers = {}) => {
    const res = await fetch(`${hub.meta.url}${route}`, body === undefined ? { headers } : {
      method: "POST", headers: { "Content-Type": "application/json", ...headers }, body: JSON.stringify(body),
    });
    return { status: res.status, data: await res.json() };
  };
  const direct = async (route, body, headers = {}) => {
    const auth = { Authorization: `Bearer ${daemon.meta.token}` };
    const res = await fetch(`${daemon.meta.url}${route}`, body === undefined
      ? { headers: { ...auth, ...headers } }
      : { method: "POST", headers: { ...auth, "Content-Type": "application/json", ...headers }, body: JSON.stringify(body) });
    return { status: res.status, data: await res.json() };
  };
  return { dir, hub, daemon, project: init.project, mcp, request, direct };
}

test("MCP card creation -> Hub submit -> one initiator result over the real group chat path", async (t) => {
  const f = await daemonFixture(t);
  const sent = await f.mcp("pm", "team_card_send", cardInput());
  assert.equal(sent.ok, true);
  const cardId = sent.message.id;
  assert.equal(sent.message.kind, "card");
  assert.equal(sent.message.card_state.status, "open");
  assert.equal(sent.message.to_id, "all");

  const before = await f.direct("/threads/general/messages");
  const listed = before.data.messages.find((row) => row.id === cardId);
  assert.equal(listed.card.title, "先做哪项？");
  assert.equal(listed.card_state.status, "open");
  const wakesBefore = listDueWakes(f.daemon.store, { now: f.daemon.store._now() }).filter((item) => item.member_id === "pm");
  assert.equal(wakesBefore.length, 0, "sending a card never wakes the initiator");

  const submitted = await f.request(`/api/projects/${f.project.id}/messages/${cardId}/card/submit`, answers());
  assert.equal(submitted.status, 200);
  assert.equal(submitted.data.ok, true);
  assert.equal(submitted.data.card_state.status, "answered");
  assert.deepEqual(submitted.data.response, answers());

  const inbox = await f.mcp("pm", "team_inbox", { include_acked: true });
  const results = (inbox.messages || []).filter((row) => row.card_result?.card_id === cardId);
  assert.equal(results.length, 1, "the initiator receives the structured result exactly once");
  assert.equal(results[0].card_result.responder, "human");
  assert.equal(results[0].card_result.answers[0].labels[0], "先做高优");
  assert.ok(results[0].body.includes("先做哪项？"));

  const retried = await f.request(`/api/projects/${f.project.id}/messages/${cardId}/card/submit`, answers());
  assert.equal(retried.status, 200);
  assert.equal(retried.data.idempotent, true);
  const inboxAgain = await f.mcp("pm", "team_inbox", { include_acked: true });
  assert.equal((inboxAgain.messages || []).filter((row) => row.card_result?.card_id === cardId).length, 1);
  assert.equal(
    f.daemon.store.listThreadMessages("general", 100, "pm").filter((row) => row.card_result?.card_id === cardId).length,
    1,
    "retries never create a second result message",
  );
});

test("concurrent submissions record one answer and later responders see answered", async (t) => {
  const f = await daemonFixture(t);
  const sent = await f.mcp("pm", "team_card_send", cardInput({ responders: ["human", "dev"] }));
  const cardId = sent.message.id;
  const [a, b] = await Promise.all([
    f.request(`/api/projects/${f.project.id}/messages/${cardId}/card/submit`, answers()),
    f.request(`/api/projects/${f.project.id}/messages/${cardId}/card/submit`, answers()),
  ]);
  assert.equal(a.status, 200);
  assert.equal(b.status, 200);
  assert.deepEqual([a.data.idempotent, b.data.idempotent].sort(), [false, true]);
  assert.equal(f.daemon.store.listThreadMessages("general", 100, "pm").filter((row) => row.card_result?.card_id === cardId).length, 1);

  const second = await f.mcp("pm", "team_card_send", cardInput({ responders: ["human", "dev"] }));
  const [first, other] = await Promise.all([
    f.request(`/api/projects/${f.project.id}/messages/${second.message.id}/card/submit`, answers()),
    f.direct(`/messages/${second.message.id}/card/submit`, answers(), { "X-Orch-Principal": "dev" }),
  ]);
  const statuses = [first.status, other.status].sort();
  assert.deepEqual(statuses, [200, 409]);
  const conflict = first.status === 409 ? first.data : other.data;
  assert.equal(conflict.error, "card_already_answered");
  assert.equal(f.daemon.store.listThreadMessages("general", 100, "pm").filter((row) => row.card_result?.card_id === second.message.id).length, 1);
});

test("HTTP card close/expiry/permission/tamper feedback and MCP responder identity", async (t) => {
  const f = await daemonFixture(t);
  const expiredInput = cardInput({ expires_at: new Date(Date.now() - 5000).toISOString() });
  const expired = await f.mcp("pm", "team_card_send", expiredInput);
  assert.equal(expired.ok, true);
  const expiredSubmit = await f.request(`/api/projects/${f.project.id}/messages/${expired.message.id}/card/submit`, answers());
  assert.equal(expiredSubmit.status, 410);
  assert.equal(expiredSubmit.data.error, "card_expired");
  assert.equal(expiredSubmit.data.card_state.status, "expired");

  const closable = await f.mcp("pm", "team_card_send", cardInput());
  const deniedClose = await f.direct(`/messages/${closable.message.id}/card/close`, { reason: "x" }, { "X-Orch-Principal": "dev" });
  assert.equal(deniedClose.status, 403);
  assert.equal(deniedClose.data.error, "card_not_closable");
  const closed = await f.mcp("pm", "team_card_close", { message_id: closable.message.id, reason: "已关闭测试" });
  assert.equal(closed.ok, true);
  assert.equal(closed.card_state.status, "closed");
  const closedSubmit = await f.request(`/api/projects/${f.project.id}/messages/${closable.message.id}/card/submit`, answers());
  assert.equal(closedSubmit.status, 409);
  assert.equal(closedSubmit.data.error, "card_closed");
  assert.equal(closedSubmit.data.card_state.reason, "已关闭测试");

  const forPm = await f.mcp("pm", "team_card_send", cardInput({ responders: ["pm"] }));
  const humanDenied = await f.request(`/api/projects/${f.project.id}/messages/${forPm.message.id}/card/submit`, answers());
  assert.equal(humanDenied.status, 403);
  assert.equal(humanDenied.data.error, "responder_not_allowed");
  const devDenied = await f.mcp("dev", "team_card_submit", { message_id: forPm.message.id, answers: answers().answers });
  assert.equal(devDenied.ok, false);
  assert.equal(devDenied.error, "responder_not_allowed");
  const pmAnswered = await f.mcp("pm", "team_card_submit", { message_id: forPm.message.id, answers: answers().answers });
  assert.equal(pmAnswered.ok, true);
  assert.equal(pmAnswered.card_state.status, "answered");

  const tampered = await f.mcp("pm", "team_card_send", cardInput());
  const bad = await f.request(`/api/projects/${f.project.id}/messages/${tampered.message.id}/card/submit`, {
    answers: [{ question_id: "priority", option_ids: ["forged"] }, { question_id: "areas", option_ids: ["ui"] }],
  });
  assert.equal(bad.status, 400);
  assert.equal(bad.data.error, "invalid_option");
  assert.equal(bad.data.field, "priority");
});

test("quick single-choice card submits on the option payload and normal messages stay unchanged", async (t) => {
  const f = await daemonFixture(t);
  const plain = f.daemon.store.sendMessage({ thread_id: "general", from_id: "pm", to_id: "human", body: "普通消息" });
  const listed = await f.direct("/threads/general/messages");
  const plainView = listed.data.messages.find((row) => row.id === plain.id);
  assert.equal(plainView.card, undefined);
  assert.equal(plainView.card_state, undefined);
  assert.equal(plainView.card_result, undefined);

  const quick = await f.mcp("pm", "team_card_send", {
    title: "现在继续吗？", quick_submit: true,
    questions: [{ id: "go", type: "single", prompt: "确认", options: [{ id: "go", label: "继续" }, { id: "stop", label: "暂停" }] }],
  });
  assert.equal(quick.ok, true);
  const submitted = await f.request(`/api/projects/${f.project.id}/messages/${quick.message.id}/card/submit`, {
    answers: [{ question_id: "go", option_ids: ["go"] }],
  });
  assert.equal(submitted.status, 200);
  assert.equal(submitted.data.response.answers[0].option_ids[0], "go");
  const inbox = await f.mcp("pm", "team_inbox", { include_acked: true });
  const result = (inbox.messages || []).find((row) => row.card_result?.card_id === quick.message.id);
  assert.equal(result.card_result.answers[0].labels[0], "继续");
});

async function readSseUntil(url, token, predicate, timeoutMs = 3000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  const frames = [];
  try {
    const res = await fetch(url, { headers: { Authorization: `Bearer ${token}` }, signal: controller.signal });
    assert.equal(res.status, 200);
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let index;
      while ((index = buffer.indexOf("\n\n")) >= 0) {
        const frame = buffer.slice(0, index);
        buffer = buffer.slice(index + 2);
        const data = frame.split("\n").filter((line) => line.startsWith("data:"))
          .map((line) => line.slice(5).trimStart()).join("");
        if (!data) continue;
        let event;
        try { event = JSON.parse(data); } catch { continue; }
        frames.push(event);
        if (predicate(event, frames)) {
          await reader.cancel().catch(() => {});
          controller.abort();
          return frames;
        }
      }
    }
    return frames;
  } catch (error) {
    if (controller.signal.aborted) return frames;
    throw error;
  } finally {
    clearTimeout(timer);
    controller.abort();
  }
}

test("author-visible card results stay private in history, snapshots, events, context and inbox", async (t) => {
  const f = await daemonFixture(t);
  const secret = "尽快开始";
  const sent = await f.mcp("pm", "team_card_send", cardInput({ responders: ["human", "pm", "dev"] }));
  assert.equal(sent.ok, true);
  const cardId = sent.message.id;
  const seqBefore = f.daemon.store.latestSeq();
  const submitted = await f.request(`/api/projects/${f.project.id}/messages/${cardId}/card/submit`, answers());
  assert.equal(submitted.status, 200);
  const resultId = submitted.data.result_message.id;
  assert.equal(submitted.data.result_message.card_result.answers[2].text, secret);

  // Author: full result in group history, replies, snapshot preview, inbox once, context and reads.
  const authorHistory = await f.direct("/threads/general/messages", undefined, { "X-Orch-Principal": "pm" });
  const authorResult = authorHistory.data.messages.find((row) => row.id === resultId);
  assert.ok(authorResult.body.includes(secret));
  assert.equal(authorResult.card_result.card_id, cardId);
  const authorReplies = await f.direct(`/messages/${cardId}/replies`, undefined, { "X-Orch-Principal": "pm" });
  assert.ok(authorReplies.data.replies.find((row) => row.id === resultId).body.includes(secret));
  const authorSnapshot = await f.direct("/snapshot", undefined, { "X-Orch-Principal": "pm" });
  assert.ok(authorSnapshot.data.recent_messages.find((row) => row.id === resultId).body.includes(secret));
  assert.ok(authorSnapshot.data.threads.find((row) => row.id === "general").last_message_preview.includes(secret));
  const authorContext = f.daemon.store.threadContext("pm", "sess-author", "general", [], { commit: false });
  assert.ok(authorContext.messages.some((row) => row.id === resultId && row.body.includes(secret)));
  assert.ok(f.daemon.store.readMessageForMember("pm", resultId).message.body.includes(secret));
  const authorInbox = await f.mcp("pm", "team_inbox", { include_acked: true });
  const authorResults = (authorInbox.messages || []).filter((row) => row.id === resultId);
  assert.equal(authorResults.length, 1);
  assert.ok(authorResults[0].body.includes(secret));
  assert.equal(authorResults[0].card_result.answers[2].text, secret);
  assert.equal((authorInbox.messages || []).filter((row) => row.card_result?.card_id === cardId).length, 1);

  // Bystander (an eligible responder who did not answer): no body, structured answer or card response.
  const devHistory = await f.direct("/threads/general/messages", undefined, { "X-Orch-Principal": "dev" });
  const devResult = devHistory.data.messages.find((row) => row.id === resultId);
  assert.equal(devResult.card_result_hidden, true);
  assert.equal(devResult.card_result, undefined);
  assert.equal(devResult.card_result_json, undefined);
  assert.ok(!devResult.body.includes(secret));
  const devCard = devHistory.data.messages.find((row) => row.id === cardId);
  assert.equal(devCard.card_state.status, "answered");
  assert.equal(devCard.card_state.response, undefined);
  const devPage = await f.direct("/messages?limit=100", undefined, { "X-Orch-Principal": "dev" });
  assert.ok(!devPage.data.messages.find((row) => row.id === resultId).body.includes(secret));
  assert.equal(devPage.data.messages.find((row) => row.id === resultId).card_result, undefined);
  const devReplies = await f.direct(`/messages/${cardId}/replies`, undefined, { "X-Orch-Principal": "dev" });
  assert.ok(!devReplies.data.replies.find((row) => row.id === resultId).body.includes(secret));
  const devSnapshot = await f.direct("/snapshot", undefined, { "X-Orch-Principal": "dev" });
  assert.ok(!devSnapshot.data.recent_messages.find((row) => row.id === resultId).body.includes(secret));
  assert.ok(!devSnapshot.data.threads.find((row) => row.id === "general").last_message_preview.includes(secret));
  const devContext = f.daemon.store.threadContext("dev", "sess-dev", "general", [], { commit: false });
  assert.ok(!JSON.stringify(devContext).includes(secret));
  const devRead = f.daemon.store.readMessageForMember("dev", resultId);
  assert.equal(devRead.ok, true);
  assert.ok(!devRead.message.body.includes(secret));

  // Global event/SSE stream never carries private answer content, including seen events.
  const sseFrames = await readSseUntil(`${f.daemon.meta.url}/events?since=${seqBefore}`, f.daemon.meta.token,
    (event) => event.kind === "message.queued" && event.payload?.id === resultId);
  const queuedEvent = sseFrames.find((event) => event.kind === "message.queued" && event.payload?.id === resultId);
  assert.ok(queuedEvent);
  assert.equal(queuedEvent.payload.card_result_hidden, true);
  assert.equal(queuedEvent.payload.card_result, undefined);
  assert.equal(queuedEvent.payload.card_result_json, undefined);
  assert.ok(!queuedEvent.payload.body.includes(secret));
  assert.ok(!JSON.stringify(sseFrames).includes(secret), "SSE payloads never contain the private answer");
  const seenEvent = f.daemon.store.listEventsSince(seqBefore, 200)
    .find((event) => event.kind === "message.seen" && event.entity_id === resultId);
  assert.ok(seenEvent);
  assert.ok(!seenEvent.payload.body.includes(secret));
  assert.equal(seenEvent.payload.card_result, undefined);

  // Shared visibility keeps the same result readable to the group and on the event stream.
  const sharedSent = await f.mcp("pm", "team_card_send", cardInput({ visibility: "shared", responders: ["human", "pm", "dev"] }));
  assert.equal(sharedSent.ok, true);
  const sharedSeq = f.daemon.store.latestSeq();
  const sharedSubmit = await f.request(`/api/projects/${f.project.id}/messages/${sharedSent.message.id}/card/submit`, answers());
  assert.equal(sharedSubmit.status, 200);
  const sharedResultId = sharedSubmit.data.result_message.id;
  const devSharedHistory = await f.direct("/threads/general/messages", undefined, { "X-Orch-Principal": "dev" });
  const devSharedResult = devSharedHistory.data.messages.find((row) => row.id === sharedResultId);
  assert.ok(devSharedResult.body.includes(secret));
  assert.equal(devSharedResult.card_result.card_id, sharedSent.message.id);
  assert.equal(devSharedHistory.data.messages.find((row) => row.id === sharedSent.message.id).card_state.response.answers[2].text, secret);
  const devSharedSnapshot = await f.direct("/snapshot", undefined, { "X-Orch-Principal": "dev" });
  assert.ok(devSharedSnapshot.data.recent_messages.find((row) => row.id === sharedResultId).body.includes(secret));
  assert.ok(devSharedSnapshot.data.threads.find((row) => row.id === "general").last_message_preview.includes(secret));
  const devSharedContext = f.daemon.store.threadContext("dev", "sess-dev-shared", "general", [], { commit: false });
  assert.ok(devSharedContext.messages.some((row) => row.id === sharedResultId && row.body.includes(secret)));
  const sharedSse = await readSseUntil(`${f.daemon.meta.url}/events?since=${sharedSeq}`, f.daemon.meta.token,
    (event) => event.kind === "message.queued" && event.payload?.id === sharedResultId);
  const sharedEvent = sharedSse.find((event) => event.kind === "message.queued" && event.payload?.id === sharedResultId);
  assert.ok(sharedEvent.payload.body.includes(secret));
  assert.equal(sharedEvent.payload.card_result.card_id, sharedSent.message.id);
  assert.equal(f.daemon.store.listThreadMessages("general").find((row) => row.id === sharedResultId).card_result.card_id, sharedSent.message.id);
});

test("card submit rechecks live thread eligibility after roster changes while keeping idempotent retry", async (t) => {
  const f = await daemonFixture(t);
  f.daemon.store.upsertMember({ id: "pm", role: "pm", cli: "pi", is_coordinator: true });
  f.daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const created = await f.direct("/threads", {
    id: "cards-thread", protocol: "pair-chat", participants: { pm: "first", dev: "second" }, created_by: "pm",
  });
  assert.equal(created.status, 200);
  assert.equal(created.data.ok, true);
  const rosterRevision = created.data.protocol.revision;

  const deniedCard = await f.mcp("pm", "team_card_send", {
    ...cardInput({ responders: ["human", "pm", "dev"] }), thread_id: "cards-thread",
  });
  assert.equal(deniedCard.ok, true);
  const retryCard = await f.mcp("pm", "team_card_send", {
    ...cardInput({ responders: ["human", "pm", "dev"] }), thread_id: "cards-thread",
  });
  assert.equal(retryCard.ok, true);
  const humanCard = await f.mcp("pm", "team_card_send", {
    ...cardInput({ responders: ["human", "pm"] }), thread_id: "cards-thread",
  });
  assert.equal(humanCard.ok, true);

  const answered = await f.mcp("dev", "team_card_submit", { message_id: retryCard.message.id, answers: answers().answers });
  assert.equal(answered.ok, true);
  assert.equal(answered.idempotent, false);
  const firstResultId = answered.result_message.id;

  const narrowed = await f.direct("/threads/cards-thread/human_override", {
    actor_id: "pm", revision: rosterRevision, participants: { pm: "first" },
  });
  assert.equal(narrowed.status, 200);
  assert.deepEqual(narrowed.data.protocol.participants, { pm: "first" });

  const deniedMcp = await f.mcp("dev", "team_card_submit", { message_id: deniedCard.message.id, answers: answers().answers });
  assert.equal(deniedMcp.ok, false);
  assert.equal(deniedMcp.error, "responder_not_allowed");
  const deniedHttp = await f.direct(`/messages/${deniedCard.message.id}/card/submit`, answers(), { "X-Orch-Principal": "dev" });
  assert.equal(deniedHttp.status, 403);
  assert.equal(deniedHttp.data.error, "responder_not_allowed");
  assert.equal(f.daemon.store.listThreadMessages("cards-thread", 100, "pm")
    .filter((row) => row.card_result?.card_id === deniedCard.message.id).length, 0);

  const retryMcp = await f.mcp("dev", "team_card_submit", { message_id: retryCard.message.id, answers: answers().answers });
  assert.equal(retryMcp.ok, true);
  assert.equal(retryMcp.idempotent, true);
  assert.deepEqual(retryMcp.response, answers());
  assert.equal(retryMcp.result_message.id, firstResultId);
  const retryHttp = await f.direct(`/messages/${retryCard.message.id}/card/submit`, answers(), { "X-Orch-Principal": "dev" });
  assert.equal(retryHttp.status, 200);
  assert.equal(retryHttp.data.idempotent, true);
  assert.equal(retryHttp.data.result_message.id, firstResultId);
  assert.equal(f.daemon.store.listThreadMessages("cards-thread", 100, "pm")
    .filter((row) => row.card_result?.card_id === retryCard.message.id).length, 1);

  const humanHttp = await f.direct(`/messages/${humanCard.message.id}/card/submit`, answers());
  assert.equal(humanHttp.status, 200);
  assert.equal(humanHttp.data.ok, true);
  const pmCard = await f.mcp("pm", "team_card_send", {
    ...cardInput({ responders: ["human", "pm"] }), thread_id: "cards-thread",
  });
  assert.equal(pmCard.ok, true);
  const pmOk = await f.mcp("pm", "team_card_submit", { message_id: pmCard.message.id, answers: answers().answers });
  assert.equal(pmOk.ok, true);
  assert.equal(pmOk.idempotent, false);
});

test("protocol thread eligibility is enforced at submit and persisted retry survives reopen", (t) => {
  const { store, reopen } = storeFixture(t);
  store.ensureThread({ id: "peer", title: "peer", kind: "protocol", created_by: "pm" });
  store.db.prepare(`INSERT INTO thread_protocols
    (thread_id, definition_json, participants_json, moderator, state, revision, entered_at, visits_json)
    VALUES (?, ?, ?, NULL, 'active', 1, ?, '{}')`)
    .run("peer", JSON.stringify({ id: "chat", context_mode: "sticky", initial: "active", states: { active: {} }, terminals: ["aborted"] }),
      JSON.stringify({ pm: "member", dev: "member" }), store._now());
  const definition = normalizeCardDefinition(cardInput({ responders: ["human", "pm", "dev"] }), { roster: ["pm", "dev"], nowMs: store._now() });
  const answeredCard = store.sendCard({ thread_id: "peer", from_id: "pm", card: definition });
  const deniedCard = store.sendCard({ thread_id: "peer", from_id: "pm", card: definition });

  const first = store.submitCard({ messageId: answeredCard.id, responder: "dev", response: answers() });
  assert.equal(first.idempotent, false);
  store.db.prepare("UPDATE thread_protocols SET participants_json = ? WHERE thread_id = ?")
    .run(JSON.stringify({ pm: "member" }), "peer");
  assert.throws(
    () => store.submitCard({ messageId: deniedCard.id, responder: "dev", response: answers() }),
    (error) => error instanceof CardError && error.code === "responder_not_allowed" && error.status === 403,
  );

  const reopened = reopen();
  try {
    const retry = reopened.submitCard({ messageId: answeredCard.id, responder: "dev", response: answers() });
    assert.equal(retry.idempotent, true);
    assert.equal(retry.result_message.id, first.result_message.id);
    assert.deepEqual(retry.response, answers());
    assert.throws(
      () => reopened.submitCard({ messageId: deniedCard.id, responder: "dev", response: answers() }),
      (error) => error instanceof CardError && error.code === "responder_not_allowed" && error.status === 403,
    );
    const pmStillMember = reopened.submitCard({ messageId: deniedCard.id, responder: "pm", response: answers() });
    assert.equal(pmStillMember.idempotent, false);
  } finally {
    reopened.close?.();
  }
});

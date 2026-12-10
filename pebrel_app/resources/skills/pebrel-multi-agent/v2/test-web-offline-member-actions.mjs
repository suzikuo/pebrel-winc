import assert from "node:assert/strict";
import { test } from "node:test";
import { renderMembers, renderMemberMenu } from "./web/render/members.js";

const member = (patch = {}) => ({
  id: "dev",
  role: "研发",
  cli: "pi",
  model: "test-model",
  state: "offline",
  persona: "",
  ...patch,
});

const hasAction = (html, action) => html.includes(`data-action="${action}"`);
const cardOf = (list, projectId, opts) => renderMembers(list, projectId, undefined, opts);

test("offline project menu disables online-only actions and keeps dismissal", () => {
  const html = renderMemberMenu(member(), "demo", { offline: true });
  assert.ok(html.includes("上班（需先启动团队）"), "restart stays visible as a disabled hint");
  assert.ok(html.includes("放假（需先启动团队）"), "leave stays visible as a disabled hint");
  assert.ok(html.includes("绑定窗格（需先启动团队）"), "bind keeps its online hint");
  assert.equal(hasAction(html, "restart-member"), false);
  assert.equal(hasAction(html, "member-stop"), false);
  assert.equal(hasAction(html, "member-leave"), false);
  assert.equal(hasAction(html, "member-bind"), false);
  assert.equal(hasAction(html, "member-dismiss"), true, "offline dismissal works without the daemon");
  assert.ok(html.includes("daemon 离线"), "disabled items explain why they are unavailable");
});

test("offline project member card does not offer a clickable restart", () => {
  const html = cardOf([member()], "demo", { offline: true });
  assert.equal(hasAction(html, "restart-member"), false);
  assert.ok(html.includes("↻ 上班"), "restart entry stays visible with an explanation");
  assert.ok(html.includes("daemon 离线，启动团队后可让成员上班"));
});

test("online project keeps the normal offline-member actions", () => {
  const menu = renderMemberMenu(member(), "demo", { offline: false });
  assert.equal(hasAction(menu, "restart-member"), true);
  assert.equal(hasAction(menu, "member-leave"), true);
  assert.equal(hasAction(menu, "member-dismiss"), true);
  assert.equal(hasAction(menu, "member-bind"), true);
  assert.equal(hasAction(menu, "member-stop"), false, "an offline member has nothing left to stop");

  const card = cardOf([member()], "demo", { offline: false });
  assert.equal(hasAction(card, "restart-member"), true);
});

test("online running member can be stopped or put on leave", () => {
  const html = renderMemberMenu(member({ state: "running", pane_id: 7, window_id: 2 }), "demo", { offline: false });
  assert.equal(hasAction(html, "member-stop"), true);
  assert.equal(hasAction(html, "member-leave"), true);
  assert.equal(hasAction(html, "restart-member"), false);
  assert.equal(hasAction(html, "member-dismiss"), true);
});

test("on-leave members do not offer leave again", () => {
  const html = renderMemberMenu(member({ on_leave: true }), "demo", { offline: false });
  assert.equal(hasAction(html, "member-leave"), false);
  assert.equal(hasAction(html, "restart-member"), true, "on-leave members can still be brought back");
});

test("coordinator is protected from stop, leave, restart and dismissal", () => {
  const online = renderMemberMenu(member({ id: "lead", is_coordinator: true, state: "running", pane_id: 3 }), "demo", {
    offline: false,
  });
  for (const action of ["member-stop", "member-leave", "restart-member", "member-dismiss"]) {
    assert.equal(hasAction(online, action), false, `${action} must stay protected`);
  }
  assert.equal(hasAction(online, "member-bind"), true);

  const offline = renderMemberMenu(member({ id: "lead", is_coordinator: true }), "demo", { offline: true });
  for (const action of ["member-stop", "member-leave", "restart-member", "member-dismiss", "member-bind"]) {
    assert.equal(hasAction(offline, action), false);
  }
  assert.ok(offline.includes("绑定窗格（需先启动团队）"));
});

test("quota cards show the deadline and surface retry only when the daemon is online", () => {
  const paused = member({ state: "quota_paused", resume_at: "2026-12-10T12:02:00Z", agent_action_error: "fixture<&>" });
  const online = cardOf([paused], "demo", { offline: false });
  assert.ok(online.includes("配额暂停 · 预计"));
  assert.ok(online.includes("fixture&lt;&amp;&gt;"));
  assert.equal(hasAction(online, "retry-member-quota"), true);
  assert.equal(hasAction(online, "restart-member"), false);
  assert.equal(hasAction(cardOf([paused], "demo", { offline: true }), "retry-member-quota"), false);
});

test("approver rows render the built-in engine note instead of shift actions", () => {
  const html = renderMemberMenu(member({ id: "approver", is_approver: true, state: "online" }), "demo", {
    offline: false,
  });
  assert.ok(html.includes("内置审批引擎"));
  for (const action of ["restart-member", "member-stop", "member-leave", "member-dismiss", "member-bind"]) {
    assert.equal(hasAction(html, action), false);
  }
});

import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { uniquePaneIds } from './pebrel-agent-session.mjs';

const cli = fileURLToPath(new URL('./orch.mjs', import.meta.url));
const reserved = new Set(['all', 'human', 'user', 'system', 'lead', 'pm', 'qa', 'approver']);

function reject(code, status = 400) {
  throw Object.assign(new Error(code), { status });
}

export function ephemeralWake(bus, member, thread, work) {
  const text = work.map(item => `${item.from_id}：${item.body}`).join('\n');
  return `临时团队 · ${member}\n${text}\n请用以下命令回复群聊，替换最后的占位内容：\n` +
    `node "${cli}" send --bus "${path.resolve(bus)}" --from "${member}" --to all --thread "${thread}" --body "<你的回复>"`;
}

// Only the Hub can edit this roster. The runtime scan establishes the current
// generation before the store acquires its normal cross-project pane claims.
export async function updateEphemeralPanes(store, team, body, listPanes, save) {
  const action = body?.action ?? 'add';
  const inputs = body?.panes ?? [body];
  if (!Array.isArray(inputs) || !inputs.length || inputs.some(p => !Number.isSafeInteger(p?.pane_id) || p.pane_id < 1)) {
    reject('invalid_pane_id');
  }
  const ids = new Set(inputs.map(p => p.pane_id));
  if (ids.size !== inputs.length) reject('duplicate_pane');
  if (action === 'remove' || action === 'unbind') {
    const removed = team.members.filter(m => ids.has(m.pane_id));
    if (removed.length !== ids.size) reject('pane_not_bound', 404);
    save({ ...team, members: team.members.filter(m => !ids.has(m.pane_id)),
      retired: [...(team.retired ?? []), ...removed.map(m => m.id)] });
    for (const m of removed) store.removeMember(m.id);
    return;
  }
  if (action !== 'add' && action !== 'bind') reject('invalid_pane_action');
  const scan = await listPanes();
  if (!scan?.ok || !scan.result?.instance_generation) reject('pebrel_instance_unavailable', 409);
  const panes = uniquePaneIds(scan.result.panes ?? []);
  const members = [...team.members];
  const used = new Set([...(team.retired ?? []), ...members.map(m => m.id)]);
  let sequence = team.sequence ?? 0;
  for (const input of inputs) {
    const { pane_id, window_id, cwd } = input;
    const pane = panes.get(pane_id);
    if (!pane || pane.exited || pane.ambiguous || pane.rpc_session || !pane.agent ||
        (window_id != null && pane.window_id !== window_id)) reject('invalid_agent_pane', 409);
    if (members.some(m => m.pane_id === pane_id)) reject('pane_already_bound', 409);
    const label = String(input.label ?? '').trim();
    let id = label;
    if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,31}$/.test(id) || reserved.has(id.toLowerCase()) || used.has(id)) {
      do { id = `pane-${++sequence}`; } while (used.has(id));
    }
    used.add(id);
    members.push({ id, role: label || id, label: label || id, cli: pane.agent.kind || 'pty',
      transport: 'pty', channel: 'pty', pane_id, window_id: pane.window_id, ...(typeof cwd === 'string' && { cwd }) });
  }
  const added = [];
  try {
    for (const member of members.slice(team.members.length)) {
      store.upsertMember({ ...member, pebrel_generation: scan.result.instance_generation, pebrel_process_id: scan.result.process_id });
      added.push(member.id);
      store.db.prepare("UPDATE members SET channel='pty' WHERE id=?").run(member.id);
    }
    save({ ...team, sequence, members });
  } catch (error) {
    for (const id of added) store.removeMember(id);
    throw error;
  }
}

// Count once per accepted reply, independent of fan-out, idle retries or tab
// count. Only message receipts drive delivery. The notice has no PTY target.
export function ephemeralChat(store, maxRounds = 3) {
  const rounds = new Map();
  return body => {
    const { thread_id = 'general', from_id, to_id } = body;
    if (typeof thread_id !== 'string' || !/^[\p{L}\p{N}_:.-]+$/u.test(thread_id)) reject('invalid_thread_id');
    const human = ['human', 'user'].includes(from_id);
    if (typeof from_id !== 'string' || typeof to_id !== 'string') reject('invalid_participant');
    if (!human && !store.getMember(from_id)?.pane_id) reject('unknown_sender');
    if (!['all', 'human'].includes(to_id) && !store.getMember(to_id)) reject('unknown_recipient');
    const count = human ? 0 : (rounds.get(thread_id) ?? 0) + 1;
    const capped = count >= maxRounds;
    const targets = store.listMembers().filter(m => m.pane_id != null && m.id !== from_id).map(m => m.id);
    const recipients = capped ? [] : human && /@[\p{L}\p{N}_-]+/u.test(body.body) ? undefined : targets;
    const message = store.sendMessage({ ...body, to_id: capped && to_id !== 'human' ? 'all' : to_id }, null, recipients);
    rounds.set(thread_id, count);
    if (count === maxRounds) {
      // A busy pane may still have queued peer messages from the previous round.
      const queued = store.db.prepare(`SELECT item_id, member_id FROM delivery_work WHERE kind='message'
        AND thread_id=? AND from_id NOT IN ('human','user','system')`).all(thread_id);
      for (const item of queued) store.ackMessage(item.item_id, item.member_id);
      store.sendMessage({ thread_id, from_id: 'system', to_id: 'human', kind: 'chat',
        body: `已达 ${maxRounds} 轮上限，等待你的插话或指令` });
    }
    return message;
  };
}

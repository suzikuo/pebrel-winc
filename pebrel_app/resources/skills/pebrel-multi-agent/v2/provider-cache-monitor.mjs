export function cacheMissDetail(channel, previous, turn) {
  if (!previous || previous.context < 20_000 || !Number.isSafeInteger(turn.context)) return null;
  const detail = {
    channel,
    prev_ctx: previous.context,
    curr_ctx: turn.context,
    idle_ms: Math.max(0, turn.startedAt - previous.endedAt),
  };
  if (channel === "rpc") {
    const threshold = previous.context * 0.3;
    const read = turn.first_cache_read;
    return Number.isSafeInteger(read) && read >= 0 && read < threshold
      ? { ...detail, first_cache_read: read, threshold, formula: "first_cache_read < prev_ctx * 0.3" } : null;
  }
  const input = turn.usage?.input_tokens;
  const read = turn.usage?.cache_read_tokens;
  const write = turn.usage?.cache_write_tokens ?? 0;
  if (channel !== "acp" || ![input, read, write].every(value => Number.isSafeInteger(value) && value >= 0)) return null;
  const contextGrowth = Math.max(turn.context - previous.context, 0);
  const unhit = input + write - contextGrowth;
  const threshold = previous.context * 0.6;
  return unhit >= threshold ? { ...detail, input_tokens: input, cache_read_tokens: read,
    cache_write_tokens: write, context_growth: contextGrowth, extra_unhit: unhit, threshold,
    formula: "(input + cache_write) - max(curr_ctx - prev_ctx, 0) >= prev_ctx * 0.6" } : null;
}

export function createProviderCacheMonitor(channel) {
  let previous = null;
  let startedAt = null;
  let sequence = 0;
  let notices = [];
  let maintenanceTurn = false;
  let pendingCompact = null;

  function add(kind, detail, at) {
    notices = [...notices.slice(-31), { seq: ++sequence, kind, detail, at }];
  }

  return {
    start(at) { startedAt = at; },
    end(turn, at) {
      if (maintenanceTurn) {
        if (pendingCompact) add("compact", { ...pendingCompact, after_tokens: turn.context ?? null }, at);
        pendingCompact = null;
        maintenanceTurn = false;
        previous = null;
      } else {
        if (startedAt != null && !turn.aborted && !turn.failed) {
          const detail = cacheMissDetail(channel, previous, { ...turn, startedAt });
          if (detail) add("cache_miss", detail, at);
        }
        previous = !turn.aborted && !turn.failed && Number.isSafeInteger(turn.context)
          ? { context: turn.context, endedAt: at } : null;
      }
      startedAt = null;
    },
    reset() {
      previous = null;
      startedAt = null;
      maintenanceTurn = false;
      pendingCompact = null;
    },
    compact({ mode, before_tokens, after_tokens, waitForTurn }, at) {
      previous = null;
      const detail = { mode, before_tokens: before_tokens ?? null, after_tokens: after_tokens ?? null };
      maintenanceTurn = startedAt != null;
      if (waitForTurn && maintenanceTurn) pendingCompact = detail;
      else add("compact", detail, at);
    },
    get notices() { return notices; },
  };
}

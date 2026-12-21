// Hub and daemon accept the same --flag, --key value and --key=value syntax.
export function parseCliArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const eq = a.indexOf("=");
    if (eq > 0) {
      out[a.slice(2, eq)] = a.slice(eq + 1);
    } else {
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        out[a.slice(2)] = next;
        i += 1;
      } else {
        out[a.slice(2)] = true;
      }
    }
  }
  return out;
}

export function lastJsonObject(text) {
  const s = String(text || "");
  const end = s.lastIndexOf("}");
  if (end < 0) return null;
  for (let start = s.indexOf("{"); start >= 0 && start < end; start = s.indexOf("{", start + 1)) {
    try {
      return JSON.parse(s.slice(start, end + 1));
    } catch {}
  }
  return null;
}

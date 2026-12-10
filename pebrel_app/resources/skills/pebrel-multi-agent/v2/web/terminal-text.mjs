export function cleanTerminalText(text) {
  return String(text ?? "")
    // OSC and other control strings, followed by CSI and simple ESC sequences.
    .replace(/(?:\x1b\]|\x9d)[^\x07\x1b\x9c]*(?:\x07|\x1b\\|\x9c|$)/g, "")
    .replace(/(?:\x1b[P^_X]|[\x90\x98\x9e\x9f])[^\x1b\x9c]*(?:\x1b\\|\x9c|$)/g, "")
    .replace(/(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|\x1b[ -/]*[@-Z\\-_]/g, "")
    .replace(/\r\n?/g, "\n")
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, "");
}

// Keep line identities when a bounded terminal snapshot drops older rows.
export function terminalLineOffset(previous, next) {
  if (previous[0] === next[0] || next.length < 2) return 0;
  for (let dropped = 1; dropped + 1 < previous.length; dropped += 1) {
    const overlap = Math.min(previous.length - dropped, next.length);
    if (previous.slice(dropped, dropped + overlap).every((line, i) => line === next[i])) return dropped;
  }
  return 0;
}

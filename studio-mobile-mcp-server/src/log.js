// One JSON object per line. Tokens never reach it: callers pass key ids
// (first 8 characters of a key), never keys or tokens.
export function makeLogger(sink = (line) => process.stdout.write(line + '\n')) {
  const emit = (level, msg, extra) => sink(JSON.stringify({ ts: new Date().toISOString(), level, msg, ...extra }));
  return {
    info: (msg, extra) => emit('info', msg, extra),
    warn: (msg, extra) => emit('warn', msg, extra),
    error: (msg, extra) => emit('error', msg, extra),
  };
}

/** A key as it may be logged. */
export const keyId = (key) => String(key).slice(0, 8);

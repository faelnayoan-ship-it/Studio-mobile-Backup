// Configuration from environment variables only. No secrets in the repository.
const int = (name, def, min = 0) => {
  const raw = process.env[name];
  if (raw === undefined || raw === '') return def;
  const n = Number.parseInt(raw, 10);
  if (!Number.isFinite(n) || n < min) throw new Error(`${name} must be an integer >= ${min}`);
  return n;
};

export function loadConfig(env = process.env) {
  const saved = process.env;
  process.env = env;
  try {
    return {
      port: int('PORT', 8080, 0),
      host: env.HOST || '0.0.0.0',
      /** Seconds a tool call may take before the client gets a 504. */
      requestTimeoutMs: int('REQUEST_TIMEOUT_SECONDS', 120, 1) * 1000,
      heartbeatMs: int('HEARTBEAT_SECONDS', 25, 1) * 1000,
      maxBodyBytes: int('MAX_BODY_BYTES', 8 << 20, 1024),
      maxResponseBytes: int('MAX_RESPONSE_BYTES', 16 << 20, 1024),
      maxPendingPerDevice: int('MAX_PENDING_PER_DEVICE', 32, 1),
      /** Requests per minute per key (after authentication). */
      rateLimitPerMinute: int('RATE_LIMIT_PER_MINUTE', 240, 1),
      /** Failed logins and device registrations per minute per IP. */
      authFailPerMinute: int('AUTH_FAIL_PER_MINUTE', 20, 1),
      /** How many reverse proxies sit in front (to read X-Forwarded-For). */
      trustProxyHops: int('TRUST_PROXY_HOPS', 0, 0),
      maxKeys: int('MAX_KEYS', 10000, 1),
      keyTtlDays: int('KEY_TTL_DAYS', 30, 1),
      stateFile: env.STATE_FILE || '',
      adminToken: env.ADMIN_TOKEN || '',
      shutdownGraceMs: int('SHUTDOWN_GRACE_SECONDS', 5, 0) * 1000,
    };
  } finally {
    process.env = saved;
  }
}

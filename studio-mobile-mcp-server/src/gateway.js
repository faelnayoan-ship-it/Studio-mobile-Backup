// The relay: device WebSocket connections on /device, MCP clients on
// /mcp/<key>[/<token>]. A client's HTTP request becomes a frame to the
// device, which runs it against its own local MCP server and answers with
// a frame. The relay never touches project data and never answers an MCP
// call itself: with the device offline the client gets a 503.
import http from 'node:http';
import { randomUUID } from 'node:crypto';
import { WebSocketServer } from 'ws';
import { RateLimiter } from './limiter.js';
import { KEY_RE, Registry } from './registry.js';
import { keyId, makeLogger } from './log.js';

export const VERSION = '0.1.0';
const MCP_PATH = /^\/mcp\/([A-Za-z0-9_-]+)(?:\/([A-Za-z0-9_-]+))?\/?$/;
/** Request headers handed to the device. */
const FORWARD_REQ = ['content-type', 'accept', 'mcp-session-id', 'mcp-protocol-version', 'user-agent'];
/** Response headers handed back to the client. */
const FORWARD_RES = ['content-type', 'mcp-session-id', 'www-authenticate', 'allow'];

const rpcError = (code, message, id = null) => JSON.stringify({ jsonrpc: '2.0', id, error: { code, message } });

export function createGateway(config, { registry = new Registry(config), log = makeLogger() } = {}) {
  const started = Date.now();
  const server = http.createServer();
  const wss = new WebSocketServer({ noServer: true, maxPayload: config.maxResponseBytes + 65536 });
  const perKey = new RateLimiter(config.rateLimitPerMinute);
  const perIpFail = new RateLimiter(config.authFailPerMinute);
  /** key -> { ws, pending: Map(id -> entry), name, alive } */
  const devices = new Map();
  const stats = { requests: 0, ok: 0, failed: 0, unauthorized: 0, rateLimited: 0, timeouts: 0 };
  let closing = false;

  const clientIp = (req) => {
    const hops = config.trustProxyHops;
    if (hops > 0) {
      const xff = String(req.headers['x-forwarded-for'] || '').split(',').map((s) => s.trim()).filter(Boolean);
      if (xff.length >= hops) return xff[xff.length - hops];
    }
    return req.socket.remoteAddress || 'unknown';
  };

  const send = (res, status, body, headers = {}) => {
    if (res.headersSent) return;
    const buf = Buffer.from(body, 'utf8');
    res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8', 'Content-Length': buf.length, 'Cache-Control': 'no-store', ...headers });
    res.end(buf);
  };

  const failPending = (dev, status, message) => {
    for (const [, p] of dev.pending) {
      clearTimeout(p.timer);
      send(p.res, status, rpcError(-32000, message, p.rpcId));
      stats.failed++;
    }
    dev.pending.clear();
  };

  function readBody(req) {
    return new Promise((resolve, reject) => {
      const chunks = [];
      let size = 0;
      let tooBig = false;
      req.on('data', (c) => {
        size += c.length;
        if (size > config.maxBodyBytes) {
          tooBig = true;
          chunks.length = 0;
          // Keep draining so the client can read our 413; cut off only if it keeps sending.
          if (size > config.maxBodyBytes * 4) req.destroy();
          return;
        }
        if (!tooBig) chunks.push(c);
      });
      req.on('end', () =>
        tooBig ? reject(Object.assign(new Error('body too large'), { status: 413 })) : resolve(Buffer.concat(chunks)));
      req.on('error', reject);
    });
  }

  async function handleMcp(req, res, m) {
    stats.requests++;
    const ip = clientIp(req);
    const key = m[1];
    const header = req.headers.authorization || '';
    const bearer = /^bearer\s+(\S+)$/i.exec(header)?.[1];
    const token = bearer || m[2] || '';
    // A wrong key and a wrong token look the same, and count against the IP.
    if (!KEY_RE.test(key) || !token || !registry.verify(key, token)) {
      stats.unauthorized++;
      if (!perIpFail.take(ip)) {
        stats.rateLimited++;
        return send(res, 429, rpcError(-32000, 'too many failed attempts, slow down'), { 'Retry-After': '60' });
      }
      return send(res, 401, JSON.stringify({ error: 'missing or wrong token' }), { 'WWW-Authenticate': 'Bearer' });
    }
    if (!perKey.take(key)) {
      stats.rateLimited++;
      return send(res, 429, rpcError(-32000, 'rate limit reached for this device'), { 'Retry-After': '10' });
    }
    if (req.method === 'GET') return send(res, 405, '', { Allow: 'POST, DELETE' });
    if (req.method !== 'POST' && req.method !== 'DELETE') return send(res, 405, '', { Allow: 'POST, DELETE' });
    const dev = devices.get(key);
    if (!dev || dev.ws.readyState !== 1) {
      stats.failed++;
      return send(res, 503, rpcError(-32000, 'The STUDIO MOBILE device is offline. Open the app and turn MCP on, then try again.'));
    }
    if (dev.pending.size >= config.maxPendingPerDevice) {
      stats.rateLimited++;
      return send(res, 429, rpcError(-32000, 'the device has too many calls in progress'), { 'Retry-After': '5' });
    }
    let body;
    try {
      body = await readBody(req);
    } catch (e) {
      stats.failed++;
      return send(res, e.status || 400, rpcError(-32700, e.message));
    }
    const text = body.toString('utf8');
    let rpcId = null;
    try {
      const parsed = JSON.parse(text || 'null');
      if (parsed && (typeof parsed.id === 'string' || typeof parsed.id === 'number')) rpcId = parsed.id;
    } catch {
      if (req.method === 'POST') {
        stats.failed++;
        return send(res, 400, rpcError(-32700, 'Parse error'));
      }
    }
    const headers = { authorization: `Bearer ${token}` };
    for (const h of FORWARD_REQ) if (req.headers[h]) headers[h] = String(req.headers[h]);
    const id = randomUUID();
    const t0 = Date.now();
    const entry = { res, rpcId, t0, timer: null };
    entry.timer = setTimeout(() => {
      if (!dev.pending.delete(id)) return;
      stats.timeouts++;
      stats.failed++;
      try { dev.ws.send(JSON.stringify({ t: 'cancel', id })); } catch { /* socket gone */ }
      send(res, 504, rpcError(-32000, 'The device did not answer in time.', rpcId));
      log.warn('request timed out', { key: keyId(key), ms: Date.now() - t0 });
    }, config.requestTimeoutMs);
    dev.pending.set(id, entry);
    res.on('close', () => {
      // The client went away first: stop waiting, tell the device.
      if (dev.pending.delete(id)) {
        clearTimeout(entry.timer);
        try { dev.ws.send(JSON.stringify({ t: 'cancel', id })); } catch { /* socket gone */ }
      }
    });
    try {
      dev.ws.send(JSON.stringify({ t: 'req', id, method: req.method, path: '/mcp', headers, body: text }));
    } catch (e) {
      dev.pending.delete(id);
      clearTimeout(entry.timer);
      stats.failed++;
      send(res, 502, rpcError(-32000, 'could not reach the device', rpcId));
    }
  }

  function onFrame(key, dev, raw) {
    let f;
    try { f = JSON.parse(raw.toString('utf8')); } catch { return; }
    if (f?.t === 'res' && typeof f.id === 'string') {
      const p = dev.pending.get(f.id);
      if (!p) return; // answered late: the client is already gone
      dev.pending.delete(f.id);
      clearTimeout(p.timer);
      const status = Number.isInteger(f.status) && f.status >= 200 && f.status < 600 ? f.status : 502;
      const headers = {};
      for (const h of FORWARD_RES) if (f.headers?.[h]) headers[h] = String(f.headers[h]);
      send(p.res, status, typeof f.body === 'string' ? f.body : '', headers);
      if (status < 400) stats.ok++; else stats.failed++;
      dev.lastLatencyMs = Date.now() - p.t0;
      registry.touch(key);
    } else if (f?.t === 'forget') {
      registry.revoke(key);
      log.info('device revoked its key', { key: keyId(key) });
      dev.ws.close(1000, 'revoked');
    }
  }

  wss.on('connection', (ws, req) => {
    const ip = clientIp(req);
    let dev = null;
    let key = null;
    const helloTimer = setTimeout(() => ws.close(4001, 'hello timeout'), 10000);
    ws.on('message', (raw) => {
      if (dev) return onFrame(key, dev, raw);
      clearTimeout(helloTimer);
      let f;
      try { f = JSON.parse(raw.toString('utf8')); } catch { f = null; }
      const refuse = (code, message) => {
        ws.send(JSON.stringify({ t: 'error', code, message }));
        ws.close(4003, code);
      };
      if (f?.t !== 'hello') return refuse('bad_hello', 'first frame must be hello');
      if (!perIpFail.take(`dev:${ip}`)) return refuse('rate_limited', 'too many registrations from this address');
      const claim = registry.claim(f.key, f.token);
      if (!claim.ok) return refuse(claim.code, claim.message);
      key = f.key;
      const old = devices.get(key);
      if (old) {
        failPending(old, 502, 'The device reconnected.');
        old.ws.close(4000, 'replaced by a newer connection');
      }
      dev = { ws, pending: new Map(), name: String(f.name || 'device').slice(0, 64), alive: true, since: Date.now() };
      devices.set(key, dev);
      ws.send(JSON.stringify({ t: 'hello_ok', heartbeatMs: config.heartbeatMs, version: VERSION }));
      log.info('device online', { key: keyId(key), name: dev.name });
    });
    ws.on('pong', () => { if (dev) dev.alive = true; });
    ws.on('close', () => {
      clearTimeout(helloTimer);
      if (dev && devices.get(key) === dev) {
        devices.delete(key);
        failPending(dev, 502, 'The device went offline.');
        log.info('device offline', { key: keyId(key) });
      }
    });
    ws.on('error', () => {});
  });

  const heartbeat = setInterval(() => {
    for (const dev of devices.values()) {
      if (!dev.alive) { dev.ws.terminate(); continue; }
      dev.alive = false;
      try { dev.ws.ping(); } catch { /* closing */ }
    }
  }, config.heartbeatMs);
  heartbeat.unref();

  server.on('upgrade', (req, socket, head) => {
    if (closing || new URL(req.url, 'http://x').pathname !== '/device') {
      socket.write('HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n');
      return socket.destroy();
    }
    wss.handleUpgrade(req, socket, head, (ws) => wss.emit('connection', ws, req));
  });

  server.on('request', (req, res) => {
    const pathname = new URL(req.url, 'http://x').pathname;
    if (pathname === '/health' || pathname === '/healthz') {
      return send(res, closing ? 503 : 200, JSON.stringify({
        ok: !closing, version: VERSION, uptimeSeconds: Math.round((Date.now() - started) / 1000),
        devicesOnline: devices.size, pendingRequests: [...devices.values()].reduce((n, d) => n + d.pending.size, 0),
      }));
    }
    if (pathname === '/stats' && config.adminToken && req.headers.authorization === `Bearer ${config.adminToken}`) {
      return send(res, 200, JSON.stringify({ ...stats, devicesOnline: devices.size, registeredKeys: registry.keys.size }));
    }
    const admin = /^\/admin\/keys\/([A-Za-z0-9_-]+)$/.exec(pathname);
    if (admin && req.method === 'DELETE' && config.adminToken && req.headers.authorization === `Bearer ${config.adminToken}`) {
      const had = registry.revoke(admin[1]);
      devices.get(admin[1])?.ws.close(4002, 'revoked');
      return send(res, had ? 200 : 404, JSON.stringify({ revoked: had }));
    }
    const m = MCP_PATH.exec(pathname);
    if (!m || closing) {
      return send(res, closing ? 503 : 404, JSON.stringify({ error: closing ? 'shutting down' : 'not found' }));
    }
    handleMcp(req, res, m).catch((e) => {
      log.error('unhandled error', { message: String(e?.message || e) });
      send(res, 500, rpcError(-32603, 'internal error'));
    });
  });

  return {
    server,
    registry,
    stats,
    devices,
    listen: () => new Promise((resolve) => server.listen(config.port, config.host, () => resolve(server.address()))),
    /** Stops taking new work, lets calls in progress finish (up to the grace period), then closes. */
    async close() {
      closing = true;
      clearInterval(heartbeat);
      const deadline = Date.now() + config.shutdownGraceMs;
      while (Date.now() < deadline && [...devices.values()].some((d) => d.pending.size)) {
        await new Promise((r) => setTimeout(r, 50));
      }
      for (const dev of devices.values()) {
        failPending(dev, 503, 'The server is shutting down.');
        dev.ws.close(1001, 'server shutting down');
      }
      registry.saveNow();
      await new Promise((r) => { wss.close(); server.close(() => r()); server.closeAllConnections?.(); });
    },
  };
}

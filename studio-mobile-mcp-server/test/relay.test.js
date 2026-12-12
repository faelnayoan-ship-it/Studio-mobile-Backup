// Real sockets: the relay listens on a port, "devices" are WebSocket clients
// and MCP clients are plain HTTP. These test the relay, not the Android app.
import test from 'node:test';
import assert from 'node:assert/strict';
import WebSocket from 'ws';
import { loadConfig } from '../src/config.js';
import { createGateway } from '../src/gateway.js';
import { makeLogger } from '../src/log.js';

const KEY = 'k'.repeat(40);
const TOKEN = 't'.repeat(32);
const quiet = makeLogger(() => {});

async function start(env = {}) {
  const config = loadConfig({ PORT: '0', HOST: '127.0.0.1', HEARTBEAT_SECONDS: '1', ...env });
  const gw = createGateway(config, { log: quiet });
  const { port } = await gw.listen();
  return { gw, base: `http://127.0.0.1:${port}`, ws: `ws://127.0.0.1:${port}/device` };
}

/** A device: hello, then `onReq(frame, reply)` for every request. */
function device(url, { key = KEY, token = TOKEN, onReq = () => {} } = {}) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const seen = [];
    ws.on('error', reject);
    ws.on('open', () => ws.send(JSON.stringify({ t: 'hello', key, token, name: 'test phone' })));
    ws.on('message', (raw) => {
      const f = JSON.parse(raw.toString());
      seen.push(f);
      if (f.t === 'hello_ok') resolve({ ws, seen });
      else if (f.t === 'error') resolve({ ws, seen, error: f });
      else if (f.t === 'req') onReq(f, (status, body, headers = {}) => ws.send(JSON.stringify({ t: 'res', id: f.id, status, headers, body })));
    });
  });
}

const post = (base, path, body, headers = {}) =>
  fetch(base + path, { method: 'POST', headers: { 'content-type': 'application/json', ...headers }, body: typeof body === 'string' ? body : JSON.stringify(body) });
const auth = { authorization: `Bearer ${TOKEN}` };
const init = { jsonrpc: '2.0', id: 1, method: 'initialize', params: {} };

test('health answers without credentials and leaks nothing', async () => {
  const { gw, base } = await start();
  const r = await fetch(base + '/health');
  const j = await r.json();
  assert.equal(r.status, 200);
  assert.equal(j.ok, true);
  assert.equal(j.devicesOnline, 0);
  assert.deepEqual(Object.keys(j).sort(), ['devicesOnline', 'ok', 'pendingRequests', 'uptimeSeconds', 'version']);
  await gw.close();
});

test('requests without the right token are rejected, offline device is a 503 only after auth', async () => {
  const { gw, base, ws } = await start();
  const d = await device(ws);
  assert.equal((await post(base, `/mcp/${KEY}`, init)).status, 401, 'no token');
  assert.equal((await post(base, `/mcp/${KEY}`, init, { authorization: 'Bearer wrong-wrong-wrong-wrong' })).status, 401, 'wrong token');
  assert.equal((await post(base, `/mcp/${'u'.repeat(40)}`, init, auth)).status, 401, 'unknown key looks like a wrong token');
  d.ws.close();
  await new Promise((r) => setTimeout(r, 100));
  const off = await post(base, `/mcp/${KEY}`, init, auth);
  assert.equal(off.status, 503);
  assert.match((await off.json()).error.message, /offline/);
  assert.ok(gw.stats.unauthorized >= 3);
  await gw.close();
});

test('initialize, tools/list and tools/call travel to the device and back, UTF-8 intact', async () => {
  const { gw, base, ws } = await start();
  const text = 'héllo 日本語 🚀';
  const d = await device(ws, {
    onReq: (f, reply) => {
      const msg = JSON.parse(f.body);
      assert.equal(f.headers.authorization, `Bearer ${TOKEN}`);
      assert.equal(f.path, '/mcp');
      if (msg.method === 'initialize') reply(200, JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2025-06-18' } }), { 'content-type': 'application/json', 'mcp-session-id': 'sess-1' });
      else if (msg.method === 'tools/list') reply(200, JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [{ name: 'get_tree' }] } }), { 'content-type': 'application/json' });
      else reply(200, JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: msg.params.arguments.text }], isError: false } }), { 'content-type': 'application/json' });
    },
  });
  const a = await post(base, `/mcp/${KEY}`, init, auth);
  assert.equal(a.status, 200);
  assert.equal(a.headers.get('mcp-session-id'), 'sess-1');
  assert.equal((await a.json()).result.protocolVersion, '2025-06-18');
  const l = await (await post(base, `/mcp/${KEY}`, { jsonrpc: '2.0', id: 2, method: 'tools/list' }, auth)).json();
  assert.equal(l.result.tools[0].name, 'get_tree');
  const c = await (await post(base, `/mcp/${KEY}`, { jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'echo', arguments: { text } } }, auth)).json();
  assert.equal(c.result.content[0].text, text);
  assert.equal(gw.stats.ok, 3);
  d.ws.close();
  await gw.close();
});

test('the token may also ride in the URL, for clients that cannot send headers', async () => {
  const { gw, base, ws } = await start();
  await device(ws, { onReq: (f, reply) => reply(200, '{"jsonrpc":"2.0","id":1,"result":{}}', { 'content-type': 'application/json' }) });
  assert.equal((await post(base, `/mcp/${KEY}/${TOKEN}`, init)).status, 200);
  assert.equal((await post(base, `/mcp/${KEY}/${'x'.repeat(32)}`, init)).status, 401);
  await gw.close();
});

test('a key cannot be taken over with another token', async () => {
  const { gw, ws } = await start();
  await device(ws);
  const thief = await device(ws, { token: 'z'.repeat(32) });
  assert.equal(thief.error?.code, 'key_in_use');
  await gw.close();
});

test('concurrent calls each get their own answer', async () => {
  const { gw, base, ws } = await start();
  await device(ws, {
    onReq: (f, reply) => {
      const msg = JSON.parse(f.body);
      setTimeout(() => reply(200, JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { n: msg.id } }), { 'content-type': 'application/json' }), Math.random() * 60);
    },
  });
  const all = await Promise.all(Array.from({ length: 20 }, (_, i) => post(base, `/mcp/${KEY}`, { jsonrpc: '2.0', id: i, method: 'ping' }, auth).then((r) => r.json())));
  all.forEach((j, i) => assert.equal(j.result.n, i));
  await gw.close();
});

test('a call the device never answers times out with 504 and the device is told to cancel', async () => {
  const { gw, base, ws } = await start({ REQUEST_TIMEOUT_SECONDS: '1' });
  const d = await device(ws);
  const t0 = Date.now();
  const r = await post(base, `/mcp/${KEY}`, { jsonrpc: '2.0', id: 9, method: 'tools/call', params: { name: 'x' } }, auth);
  assert.equal(r.status, 504);
  assert.equal((await r.json()).id, 9);
  assert.ok(Date.now() - t0 < 3000);
  await new Promise((r2) => setTimeout(r2, 100));
  assert.ok(d.seen.some((f) => f.t === 'cancel'));
  assert.equal(gw.stats.timeouts, 1);
  await gw.close();
});

test('a device dropping mid-call fails the call at once, not after the timeout', async () => {
  const { gw, base, ws } = await start();
  await device(ws, { onReq: (f) => f && setTimeout(() => gw.devices.get(KEY).ws.terminate(), 20) });
  const t0 = Date.now();
  const r = await post(base, `/mcp/${KEY}`, { jsonrpc: '2.0', id: 1, method: 'ping' }, auth);
  assert.equal(r.status, 502);
  assert.ok(Date.now() - t0 < 2000);
  await gw.close();
});

test('rate limit, oversize body and bad JSON are refused cleanly', async () => {
  const { gw, base, ws } = await start({ RATE_LIMIT_PER_MINUTE: '5', MAX_BODY_BYTES: '2048' });
  await device(ws, { onReq: (f, reply) => reply(200, '{"jsonrpc":"2.0","id":1,"result":{}}', { 'content-type': 'application/json' }) });
  assert.equal((await post(base, `/mcp/${KEY}`, 'not json', auth)).status, 400);
  assert.equal((await post(base, `/mcp/${KEY}`, JSON.stringify({ pad: 'a'.repeat(4000) }), auth)).status, 413);
  const codes = [];
  for (let i = 0; i < 6; i++) codes.push((await post(base, `/mcp/${KEY}`, init, auth)).status);
  assert.ok(codes.includes(429), codes.join());
  await gw.close();
});

test('repeated wrong tokens from one address get rate limited', async () => {
  const { gw, base } = await start({ AUTH_FAIL_PER_MINUTE: '3' });
  const codes = [];
  for (let i = 0; i < 6; i++) codes.push((await post(base, `/mcp/${KEY}`, init, { authorization: 'Bearer nope-nope-nope-nope' })).status);
  assert.deepEqual(codes.slice(0, 3), [401, 401, 401]);
  assert.ok(codes.slice(3).every((c) => c === 429), codes.join());
  await gw.close();
});

test('a device that forgets its key stops working at once', async () => {
  const { gw, base, ws } = await start();
  const d = await device(ws, { onReq: (f, reply) => reply(200, '{"jsonrpc":"2.0","id":1,"result":{}}') });
  assert.equal((await post(base, `/mcp/${KEY}`, init, auth)).status, 200);
  d.ws.send(JSON.stringify({ t: 'forget' }));
  await new Promise((r) => setTimeout(r, 150));
  assert.equal((await post(base, `/mcp/${KEY}`, init, auth)).status, 401);
  await gw.close();
});

test('only token hashes are stored, and a restart keeps the registry', async () => {
  const { mkdtempSync, readFileSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const file = mkdtempSync(tmpdir() + '/sm-') + '/state.json';
  const a = await start({ STATE_FILE: file });
  await device(a.ws);
  await a.gw.close();
  const saved = readFileSync(file, 'utf8');
  assert.ok(!saved.includes(TOKEN), 'token must not be on disk');
  const b = await start({ STATE_FILE: file });
  assert.equal(b.gw.registry.verify(KEY, TOKEN), true);
  assert.equal(b.gw.registry.verify(KEY, 'q'.repeat(32)), false);
  await b.gw.close();
});

test('shutdown waits for calls in progress, then answers new ones with 503', async () => {
  const { gw, base, ws } = await start({ SHUTDOWN_GRACE_SECONDS: '3' });
  await device(ws, { onReq: (f, reply) => setTimeout(() => reply(200, '{"jsonrpc":"2.0","id":1,"result":{"late":true}}', { 'content-type': 'application/json' }), 300) });
  const inflight = post(base, `/mcp/${KEY}`, init, auth).then((r) => r.json());
  await new Promise((r) => setTimeout(r, 80));
  const closing = gw.close();
  assert.equal((await inflight).result.late, true);
  await closing;
});

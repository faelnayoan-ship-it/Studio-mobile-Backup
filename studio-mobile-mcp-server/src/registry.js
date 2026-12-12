// Device registry and authentication. A device claims a key the first time
// it connects, with a token; only the SHA-256 of the token is kept. Later
// connections and every MCP client request must present the same token.
import { createHash, timingSafeEqual } from 'node:crypto';
import fs from 'node:fs';

export const KEY_RE = /^[A-Za-z0-9_-]{32,128}$/;
export const TOKEN_RE = /^[A-Za-z0-9_-]{16,256}$/;

const sha256 = (s) => createHash('sha256').update(s).digest();

export class Registry {
  constructor({ stateFile = '', maxKeys = 10000, keyTtlDays = 30, now = () => Date.now() } = {}) {
    this.stateFile = stateFile;
    this.maxKeys = maxKeys;
    this.ttlMs = keyTtlDays * 86400000;
    this.now = now;
    /** key -> { hash: hex, createdAt, lastSeen } */
    this.keys = new Map();
    this.saveTimer = null;
    this.load();
  }

  load() {
    if (!this.stateFile) return;
    try {
      const data = JSON.parse(fs.readFileSync(this.stateFile, 'utf8'));
      for (const [k, v] of Object.entries(data.keys || {})) {
        if (KEY_RE.test(k) && /^[0-9a-f]{64}$/.test(v?.hash)) this.keys.set(k, v);
      }
    } catch (e) {
      if (e.code !== 'ENOENT') throw new Error(`cannot read STATE_FILE: ${e.message}`);
    }
  }

  save() {
    if (!this.stateFile || this.saveTimer) return;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      this.saveNow();
    }, 500);
    this.saveTimer.unref?.();
  }

  saveNow() {
    if (!this.stateFile) return;
    const tmp = `${this.stateFile}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify({ keys: Object.fromEntries(this.keys) }), { mode: 0o600 });
    fs.renameSync(tmp, this.stateFile);
  }

  /** Whether `token` belongs to `key`. Unknown keys and wrong tokens look the same. */
  verify(key, token) {
    const entry = typeof key === 'string' ? this.keys.get(key) : undefined;
    // Always hash and compare, so timing doesn't say whether the key exists.
    const given = sha256(typeof token === 'string' ? token : '');
    const want = entry ? Buffer.from(entry.hash, 'hex') : Buffer.alloc(32);
    return timingSafeEqual(given, want) && Boolean(entry);
  }

  /**
   * A device's hello. New keys are claimed; known keys need their token.
   * Returns { ok: true } or { ok: false, code, message }.
   */
  claim(key, token) {
    if (!KEY_RE.test(String(key))) return { ok: false, code: 'bad_key', message: 'key must be 32-128 URL-safe characters' };
    if (!TOKEN_RE.test(String(token))) return { ok: false, code: 'bad_token', message: 'token must be 16-256 URL-safe characters' };
    const entry = this.keys.get(key);
    if (entry) {
      if (!this.verify(key, token)) return { ok: false, code: 'key_in_use', message: 'this key belongs to another device' };
      entry.lastSeen = this.now();
    } else {
      this.prune();
      if (this.keys.size >= this.maxKeys) return { ok: false, code: 'full', message: 'the server has no room for new devices' };
      const t = this.now();
      this.keys.set(key, { hash: sha256(token).toString('hex'), createdAt: t, lastSeen: t });
    }
    this.save();
    return { ok: true };
  }

  touch(key) {
    const e = this.keys.get(key);
    if (e) e.lastSeen = this.now();
  }

  /** Revokes a key: its token stops working at once. */
  revoke(key) {
    const had = this.keys.delete(key);
    if (had) this.save();
    return had;
  }

  /** Drops keys not seen within the TTL. */
  prune() {
    const cutoff = this.now() - this.ttlMs;
    for (const [k, v] of this.keys) if (v.lastSeen < cutoff) this.keys.delete(k);
  }
}

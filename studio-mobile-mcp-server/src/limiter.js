// Token buckets: `perMinute` requests refill evenly over a minute.
export class RateLimiter {
  constructor(perMinute, now = () => Date.now(), maxEntries = 50000) {
    this.capacity = perMinute;
    this.ratePerMs = perMinute / 60000;
    this.now = now;
    this.maxEntries = maxEntries;
    this.buckets = new Map();
  }
  /** Takes one token; false when the bucket is empty. */
  take(id) {
    const t = this.now();
    let b = this.buckets.get(id);
    if (!b) {
      if (this.buckets.size >= this.maxEntries) this.sweep(t);
      b = { tokens: this.capacity, at: t };
      this.buckets.set(id, b);
    }
    b.tokens = Math.min(this.capacity, b.tokens + (t - b.at) * this.ratePerMs);
    b.at = t;
    if (b.tokens < 1) return false;
    b.tokens -= 1;
    return true;
  }
  sweep(t = this.now()) {
    for (const [id, b] of this.buckets) if (t - b.at > 120000) this.buckets.delete(id);
    // Still full: drop the oldest so memory stays bounded.
    while (this.buckets.size >= this.maxEntries) this.buckets.delete(this.buckets.keys().next().value);
  }
}

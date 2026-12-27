import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { test } from 'node:test';
import { plainSha256, sha256 } from '../src/client/sha256.ts';

test('SHA-256 の計算が、crypto.subtle を使わなくても、Node と同じになる', async () => {
  for (const n of [...Array.from({ length: 200 }, (_, i) => i), 1000, 1024 * 1024, 1024 * 1024 + 1, 4 * 1024 * 1024]) {
    const bytes = new Uint8Array(randomBytes(n));
    const want = createHash('sha256').update(bytes).digest('hex');
    assert.equal(await plainSha256(bytes), want, String(n));
    assert.equal(await sha256(bytes), want, String(n));
  }
});

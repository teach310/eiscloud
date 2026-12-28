import assert from 'node:assert/strict';
import { test } from 'node:test';
import { lockstep } from './lockstep.ts';

// 長く回すのは npm run test:long -- --lockstep <種の数>

test('同じ種と操作なら、TypeScript 版と Rust 版は、1手ごとに同じになる', async () => {
  const tally: Record<string, number> = {};
  for (let seed = 1; seed <= 8; seed++) assert.equal(await lockstep(seed, 150, tally), null);
  // 送り直しも、割り込みも、送れなかった分も通っている
  for (const what of ['書く', '同期', '割り込まれる同期', '間の同期', '登録', '全部消す', '戻す', 'resend']) assert.ok(tally[what], what);
});

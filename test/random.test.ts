import assert from 'node:assert/strict';
import { test } from 'node:test';
import { rounds as count } from './harness.ts';
import { simulate } from './simulate.ts';

// 毎回ちがう種で回す。失敗したら、再現のしかたがエラーに出る
const base = Math.floor(Math.random() * 1e9);

test('同じ種なら、途中の返事も最後のデータも、まったく同じになる', async () => {
  for (const [i, opts] of [{ steps: 200 }, { steps: 200, longGaps: true }, { steps: 200, rewind: true }].entries()) {
    const seed = base + i;
    const first = await simulate(seed, opts);
    assert.equal(await simulate(seed, opts), first, `種 ${seed}`);
    assert.notEqual(await simulate(seed + 1, opts), first);
  }
});

for (const [name, all, opts] of [
  ['ランダムな操作と切断のあと、全端末がそろい、何も消えず、二重にならず、漏れない', 60, { steps: 200 }],
  ['何十日も間が空いても、全端末がそろい、漏れない', 30, { steps: 200, longGaps: true }],
] as const) {
  const rounds = count(all);
  test(`${name}（種 ${base} から ${rounds} 回）`, async () => {
    for (let i = 0; i < rounds; i++) await simulate(base + i, opts);
  });
}

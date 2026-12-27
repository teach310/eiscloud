import { test } from 'node:test';
import { simulate } from './simulate.ts';

// 毎回ちがう種で回す。失敗したら、再現のしかたがエラーに出る
const base = Math.floor(Math.random() * 1e9);

for (const [name, rounds, opts] of [
  ['ランダムな操作と切断のあと、全端末がそろい、何も消えず、二重にならず、漏れない', 150, { steps: 120 }],
  ['何十日も間が空いても、全端末がそろい、漏れない', 80, { steps: 120, longGaps: true }],
] as const) {
  test(`${name}（種 ${base} から ${rounds} 回）`, async () => {
    for (let i = 0; i < rounds; i++) await simulate(base + i, opts);
  });
}

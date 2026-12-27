import { test } from 'node:test';
import { simulate } from './simulate.ts';

// 毎回ちがう種で回す。失敗したら、再現のしかたがエラーに出る
const base = Math.floor(Math.random() * 1e9);

for (const [name, rounds, opts] of [
  ['途中で控えの時点に戻しても、端末にあったものは消えず、漏れない', 120, { steps: 150, rewind: true }],
] as const) {
  test(`${name}（種 ${base} から ${rounds} 回）`, async () => {
    for (let i = 0; i < rounds; i++) await simulate(base + i, opts);
  });
}

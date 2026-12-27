import { test } from 'node:test';
import { simulate } from './simulate.ts';

// 毎回ちがう種で回す。失敗したら、再現のしかたがエラーに出る
const base = Math.floor(Math.random() * 1e9);
const rounds = 25;

test(`控えのどれかに戻しても、控えなしで作り直しても、端末にあったものは消えず、漏れない（種 ${base} から ${rounds} 回）`, async () => {
  for (let i = 0; i < rounds; i++) await simulate(base + i, { steps: 240, backup: true });
});

import { parseArgs } from 'node:util';
import { type Engine, testing } from './harness.ts';
import { lockstep } from './lockstep.ts';
import { type SimOptions, simulate, tally } from './simulate.ts';
import { type Name, Small, type SmallOptions } from './small.ts';

const { values } = parseArgs({
  options: {
    seed: { type: 'string' },
    minutes: { type: 'string', default: '10' },
    steps: { type: 'string', default: '300' },
    gaps: { type: 'boolean', default: false },
    rewind: { type: 'boolean', default: false },
    backup: { type: 'boolean', default: false },
    // 控えなしの作り直しも混ぜる
    rebuild: { type: 'boolean', default: false },
    // 小さな場面を、この手数まで全通り調べる。ほかの3つで、1つの組だけに絞れる
    small: { type: 'string' },
    devices: { type: 'string' },
    start: { type: 'string' },
    scope: { type: 'string' },
    // 2つの版に同じ操作をして、1手ごとに比べる。比べる種の数。--seed は、はじめの種
    lockstep: { type: 'string' },
    // 端末の同期の部品に、どの版を使うか（ts、rust、mix）
    client: { type: 'string', default: testing.client },
  },
});
const steps = Number(values.steps);
testing.client = values.client as Engine;

if (values.small !== undefined) {
  let failed = 0;
  const seed = Number(values.seed ?? Math.floor(Math.random() * 1e9));
  console.log(`種 ${seed}`);
  for (const devices of [['phone', 'other'], ['phone', 'mac'], ['phone', 'mac', 'other']] as Name[][])
    for (const start of ['あり', '遅れ', 'なし', '印'] as SmallOptions['start'][]) for (const scope of ['family', 'private'] as const) {
      if ((values.devices ?? devices.join()) !== devices.join() || (values.start ?? start) !== start || (values.scope ?? scope) !== scope) continue;
      const from = Date.now();
      const s = await Small.open({ devices, start, scope, steps: Number(values.small), rebuild: values.rebuild, seed });
      const { states } = await s.explore((path, e) => {
        if (failed++ < 10) console.log(`手順「${path.join(' ')}」で失敗`, e);
      });
      console.log(`${devices.join('、')}、控えに${start}、${scope}${values.rebuild ? '、作り直しも' : ''}：${values.small} 手まで ${states} 通り、${s.transitions} 手、緩めた分岐 ${s.eased} 回、${Math.round((Date.now() - from) / 1000)} 秒`);
      s.end();
    }
  console.log(failed ? `${failed} 通りで失敗` : 'すべて通った');
  process.exitCode = failed ? 1 : 0;
} else if (values.lockstep !== undefined) {
  const [from, count] = [Number(values.seed ?? Math.floor(Math.random() * 1e9)), Number(values.lockstep)];
  const done: Record<string, number> = {};
  let different = 0;
  for (let seed = from; seed < from + count; seed++) {
    const found = await lockstep(seed, steps, done);
    if (found && different++ < 5) console.log(found);
  }
  console.log(`種 ${from} から ${count} 個、${steps} 手ずつ。違い ${different} 個`, done);
  process.exitCode = different ? 1 : 0;
} else if (values.seed !== undefined) {
  await simulate(Number(values.seed), { steps, longGaps: values.gaps, rewind: values.rewind, backup: values.backup });
  console.log(`通った（緩めた分岐 ${tally.eased} 回、送りかけを残した起動し直し ${tally.resumed} 回）`);
} else {
  const until = Date.now() + Number(values.minutes) * 60_000;
  const all: SimOptions[] = [{ steps }, { steps, longGaps: true }, { steps, rewind: true }, { steps, backup: true }];
  const kinds = values.backup ? [all[3]!] : values.rewind ? [all[2]!] : values.gaps ? [all[1]!] : all;
  let seed = Math.floor(Math.random() * 1e9);
  let rounds = 0;
  for (; Date.now() < until; seed++, rounds++) await simulate(seed, kinds[rounds % kinds.length]!);
  console.log(`${rounds} 回、すべて通った（緩めた分岐 ${tally.eased} 回、送りかけを残した起動し直し ${tally.resumed} 回）`);
}

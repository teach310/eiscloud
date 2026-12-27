import { parseArgs } from 'node:util';
import { type SimOptions, simulate } from './simulate.ts';

const { values } = parseArgs({
  options: {
    seed: { type: 'string' },
    minutes: { type: 'string', default: '10' },
    steps: { type: 'string', default: '300' },
    gaps: { type: 'boolean', default: false },
    rewind: { type: 'boolean', default: false },
  },
});
const steps = Number(values.steps);

if (values.seed !== undefined) {
  await simulate(Number(values.seed), { steps, longGaps: values.gaps, rewind: values.rewind });
  console.log('通った');
} else {
  const until = Date.now() + Number(values.minutes) * 60_000;
  const all: SimOptions[] = [{ steps }, { steps, longGaps: true }, { steps, rewind: true }];
  const kinds = values.rewind ? [all[2]!] : values.gaps ? [all[1]!] : all;
  let seed = Math.floor(Math.random() * 1e9);
  let rounds = 0;
  for (; Date.now() < until; seed++, rounds++) await simulate(seed, kinds[rounds % kinds.length]!);
  console.log(`${rounds} 回、すべて通った`);
}

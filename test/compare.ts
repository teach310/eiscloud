// 書きかえる前のサーバー（TypeScript）と、いまのサーバー（Rust）に、壊れたものも含めて同じリクエストを送って比べる。
// 使い方: EISCLOUD_BOTH=1 node test/compare.ts <秒> [種]
import { LIMITS } from '../src/shared/protocol.ts';
import { MIN, World, random } from './harness.ts';
import * as both from './both.ts';
import { STRINGS, damage, oddJson } from './odd-json.ts';

const seconds = Number(process.argv[2] ?? 60);
let seed = Number(process.argv[3] ?? Math.floor(Math.random() * 1e9));
const until = Date.now() + seconds * 1000;
const statuses: Record<string, number> = {};
let requests = 0;
let nested = 0;

const limits: { pageRows: number } = LIMITS;
type Fields = [string, string][];
const s = (v: unknown): string => JSON.stringify(v);

/** でたらめな操作では、めったに起きない場面 */
function scenes(): void {
  limits.pageRows = 500;
  const w = new World(random(1));
  const p = w.person('one');
  const [a, b, c] = [0, 1, 2].map(() => (w.call('/v1/register', null, { code: w.app.accounts.issueCode(p)!.code, name: 'd' }).body as { key: string }).key) as [string, string, string];
  const group = `${p}.${'a'.repeat(32)}`;
  let n = 0;
  const send = (key: string, op: object, token: string | null = null) =>
    w.call('/v1/sync', key, { token, now: w.now, ops: [{ uid: `s${n++}`, group, at: w.now, base: 0, baseVer: null, scope: 'private', ...op }] }).body as { token: string; more: boolean };
  send(a, { kind: 'group', service: 'notes' });
  // 同じ時刻に負けた版が2つある件を、どちらも知らずに消す
  const at = w.now - MIN;
  send(a, { kind: 'put', id: 'x', data: 'win', uid: 'win' });
  for (const [key, data] of [[b, 'lose1'], [c, 'lose2']] as const) send(key, { kind: 'put', id: 'x', data, at });
  send(a, { kind: 'delete', id: 'x', baseVer: 'win' });
  // 受け取り済みの uid で、まとまりや件の ID が壊れたもの
  for (const odd of [undefined, null, true, false, 0, -0, 1.5, '', 'x', group, [], [1], {}, { a: 1 }, { '?1': 1 }]) {
    for (const kind of ['group', 'share', 'put', 'delete', 'x', undefined]) {
      for (const bad of [{ group: odd }, { id: odd }, { group: odd, id: odd }]) send(a, { uid: 'win', kind, id: 'x', group, ...bad });
    }
  }
  // 1ページの量の目安（1MB）を、ちょうど、1バイト超える、大きく超える
  for (const size of [131072 - 200, 131072 - 199, 200_000]) {
    for (let i = 0; i < 10; i++) send(a, { kind: 'put', id: `${size}-${i}`, data: 'x'.repeat(size - 2) });
  }
  for (let r = send(b, { kind: 'delete', id: 'none' }), k = 0; k < 9; k++) {
    if (!r.more) break;
    r = w.call('/v1/sync', b, { token: r.token, now: 0, ops: [] }).body as typeof r;
  }
  w.failures.length = 0;
  w.end();
}
try {
  scenes();
} catch (e) {
  console.log('場面', (both.mismatches[0] ?? String((e as Error).stack)).slice(0, 3000));
  process.exit(1);
}

while (Date.now() < until) {
  const r = random(seed);
  const w = new World(random(seed + 1));
  const heavy = r.chance(0.25);
  limits.pageRows = r.pick([500, 3, 1, 7]);
  try {
    const people = [w.person('one', true), w.person('two')];
    const keys = people.flatMap((p) => [0, 1].map(() => (w.call('/v1/register', null, { code: w.app.accounts.issueCode(p)!.code, name: 'd' }).body as { key: string }).key));
    const byKey = keys.map((): string[] => []);
    let who = 0;
    let tokens = byKey[0]!;
    let rewound = 0;
    let codes: string[] = ['BAD'];
    const groups = people.flatMap((p) => ['a', 'b'].map((c) => `${p}.${c.repeat(32)}`));
    const uids = Array.from({ length: 12 }, (_, i) => `u${i}`);
    let made = 0;
    const revs: string[] = [];
    let base = w.now;
    let saved: string | null = null;

    /** たまに、項目を欠けさせる、おかしな値にする、2つにする、余分に足す */
    const object = (fields: Fields, odd: number): string => {
      const out: string[] = [];
      for (const [k, v] of fields) {
        if (r.chance(odd / 3)) continue;
        const value = r.chance(odd) ? (r.chance(0.3) ? r.pick(['null', '""', '0', '-1', 'false', '[]', '{}', '1.5']) : oddJson(r, 2)) : v;
        if (r.chance(odd / 3)) out.push(`${s(k)}:${oddJson(r, 1)}`);
        out.push(`${s(k)}:${value}`);
      }
      if (r.chance(odd)) out.push(`${r.pick(['"extra"', '"__proto__"', '"uid"', '"kind"'])}:${oddJson(r, 1)}`);
      return `{${out.join(',')}}`;
    };
    const uid = (): string => s(r.chance(0.7) || made === 0 ? `n${made++}` : r.chance(0.5) ? r.pick(uids) : `n${Math.max(0, made - 1 - r.int(8))}`);
    const data = (): string => {
      if (r.chance(0.04)) {
        const n = r.pick([98, 99, 100, 101, 102]);
        nested++;
        return r.chance(0.5) ? '['.repeat(n) + ']'.repeat(n) : '{"a":'.repeat(n) + '1' + '}'.repeat(n);
      }
      if (r.chance(heavy ? 0.6 : 0)) return s('x'.repeat(r.pick([1024 * 128 - 202, 1024 * 128 - 201, 200_000]))); // 量でページが分かれる場合
      if (r.chance(0.02)) { // 大きさの上限は、書き直したあとの UTF-8 のバイト数
        const c = r.pick(['a', 'é', '日', '😀', '\\u00e9', '\\ud800', '\\/', '\\n', '\\u0001']);
        const bytes = Buffer.byteLength(JSON.stringify(JSON.parse(`"${c}"`))) - 2;
        return `"${c.repeat(Math.floor((256 * 1024 - 2) / bytes) + r.pick([-1, 0, 1]))}"`;
      }
      return oddJson(r);
    };
    // 時刻や番号がちょうど同じになる場合を、わざと多くする
    const at = (): string => (r.chance(0.9) ? String(r.pick([w.now, w.now - 1, base, base + 1, base + 1000, w.now + MIN])) : r.pick(['0', '-5', '1e300', '1.5', '-1e300', '9007199254740993', String(w.now + 0.5)]));
    const rev = (): string => (r.chance(0.5) && revs.length > 0 ? String(Number(revs.at(-1 - r.int(Math.min(12, revs.length)))) + r.pick([0, 0, 0, -1, 1])) : r.chance(0.7) ? r.pick(['0', String(w.now * 1000 + r.int(300))]) : r.pick(['0', '9007199254740991', '9007199254740992', '1.5']));
    const op = (odd: number): string => {
      const head: Fields = [['uid', uid()], ['group', s(r.pick(r.chance(0.7) ? groups.slice(0, 1) : groups))], ['at', at()]];
      const scope = s(r.pick(['private', 'family']));
      const kind = r.pick(['group', 'share', 'share', 'put', 'put', 'put', 'put', 'delete']);
      const loser = r.chance(0.3); // 画面にない版を相手に、同じ時刻に書く
      const item: Fields = [['id', s(r.pick(['x', 'x', 'x', 'y', 'z', '__proto__']))], ['base', loser ? '0' : rev()], ['baseVer', loser ? 'null' : r.pick(['null', uid()])]];
      if (loser) head[2] = ['at', String(base)];
      const more: Fields = kind === 'group' ? [['service', s(r.pick(['notes', 'things']))]]
        : kind === 'share' ? [['scope', scope], ['base', loser ? '0' : rev()], ['seen', r.chance(0.5) || tokens.length === 0 ? 'null' : s(r.pick(tokens))],
          ['shown', s(Array.from({ length: made }, (_, i) => `n${i}`).concat(uids))], ['cancels', r.chance(0.8) ? '[]' : `[${uid()}]`]]
        : kind === 'put' ? [...item, ['data', data()], ['scope', scope]] : item;
      return object([...head, ['kind', s(kind)], ...more], odd);
    };
    const token = (): string => (tokens.length > 0 && r.chance(0.8) ? s(r.chance(0.7) ? tokens.at(-1 - r.int(Math.min(4, tokens.length))) : r.pick(tokens)) : 'null');
    const list = (one: () => string): string => `[${Array.from({ length: r.int(6) }, one).join(',')}]`;

    for (let i = 0; i < 300; i++) {
      requests++;
      w.now += r.pick([0, 0, 1, 1000]);
      if (r.chance(0.05)) base = w.now;
      const odd = r.pick([0, 0, 0.03, 0.15]);
      const cursor = r.pick(['null', '0', '-1', '5', String(w.now * 1000), '1.5', '9007199254740991', '9007199254740992', '-0', '1e3']);
      who = r.int(keys.length);
      tokens = byKey[r.chance(0.95) ? who : r.int(keys.length)]!;
      const [path, fields] = r.pick<() => [string, Fields]>([
        () => ['/v1/sync', [['token', token()], ['tab', r.pick(['null', '"t1"'])], ['now', at()], ['ops', list(() => op(odd))]]],
        () => ['/v1/sync', [['token', token()], ['now', String(w.now)], ['ops', list(() => op(odd))]]],
        ...Array.from({ length: 5 }, () => (): [string, Fields] => ['/v1/sync', [['token', token()], ['tab', r.pick(['null', '"t1"'])], ['now', String(w.now)], ['ops', list(() => op(odd))]]]),
        ...Array.from({ length: rewound > 0 ? 12 : 1 }, () => (): [string, Fields] => ['/v1/recover', [['token', rewound > 0 && tokens.length > 0 ? s(tokens.at(-1)) : token()],
          ['groups', list(() => object([['group', s(r.pick(groups))], ['service', '"notes"'], ['scope', s(r.pick(['private', 'family']))], ['stamp', at()], ['rev', rev()]], odd))],
          ['items', list(() => object([['group', s(r.pick(groups))], ['id', '"x"'], ['deleted', r.pick(['true', 'false'])], ['data', data()], ['ver', uid()], ['was', r.pick(['null', uid()])],
            ['stamp', at()], ['rev', rev()], ['scope', s(r.pick(['private', 'family']))]], odd))]]]),
        () => ['/v1/history', [['group', s(r.pick(groups))], ['id', s(r.pick(['x', 'y']))], ['before', cursor]]],
        () => ['/v1/trash', [['before', cursor]]],
        () => ['/v1/me', []], () => ['/v1/devices', []],
        () => ['/v1/devices/remove', [['device', r.pick(['"nobodyxx"', '5'])]]],
        () => ['/v1/people/add', [['name', r.chance(0.5) ? r.pick(STRINGS) : r.pick(['"three"', '" "', '"\\u3000\\ufeff"', '"\\u0085"', '"\\u200b"', '"\\ud800"', '"\\u0000x"', s('😀'.repeat(32)), s('😀'.repeat(32) + 'a'), s('a'.repeat(65))])]]],
        () => ['/v1/codes', [['person', s(r.pick(people))]]],
        () => ['/v1/register', [['code', s(r.pick(codes))], ['name', r.chance(0.5) ? r.pick(STRINGS) : r.pick(['"d"', '""', '"\\ud83d"'])]]],
        () => ['/v1/no', []],
      ])();
      let raw: Buffer = Buffer.from(object(fields, odd));
      if (r.chance(0.08)) raw = damage(r, raw);
      if (r.chance(0.01)) raw = Buffer.from(oddJson(r, 4, true));
      const auth = r.chance(0.97) ? `Bearer ${keys[who]!}` : r.pick([null, '', 'Bearer', `bearer ${keys[0]!}`, `Bearer ${keys[0]!} `, `Bearer  ${keys[0]!}`, `Bearer ${keys[0]!.slice(1)}`]);
      const { status, text } = w.app.call(path, auth, raw);
      statuses[`${path} ${status}`] = (statuses[`${path} ${status}`] ?? 0) + 1;
      if (path === '/v1/sync') for (const m of text.matchAll(/"status":"(\w+)"/g)) statuses[`op ${m[1]!}`] = (statuses[`op ${m[1]!}`] ?? 0) + 1;
      if (path === '/v1/recover' && status === 200) for (const m of text.matchAll(/"(ok|invalid|unseen|not_found|forbidden|scope_changed)"/g)) statuses[`recover ${m[1]!}`] = (statuses[`recover ${m[1]!}`] ?? 0) + 1;
      rewound--;
      if (!(rewound > 0 && path === '/v1/recover')) for (const m of text.matchAll(/"token":"([^"]+)"/g)) tokens.push(m[1]!);
      for (const m of text.matchAll(/"code":"([^"]+)"/g)) codes = [m[1]!, 'BAD'];
      if (!saved && r.chance(0.03)) saved = w.backup();
      if (saved && r.chance(0.02)) { w.restore(saved); saved = null; rewound = 40; }
      if (r.chance(0.02)) { // 残す長さ（30日）の、ちょうど境目
        w.now = r.chance(0.5) ? w.now + 20 * 24 * 60 * MIN : base + 30 * 24 * 60 * MIN + r.pick([-1, 0, 1]);
        if (r.chance(0.7)) w.app.room.sweep();
      }
      if (path === '/v1/sync') for (const m of text.matchAll(/"rev":(\d+)/g)) revs.push(m[1]!);
    }
    w.failures.length = 0; // 500 も、両方が同じように返すかだけを見る
    w.end();
  } catch (e) {
    console.log(`種 ${seed}`, (both.mismatches[0] ?? String((e as Error).stack)).slice(0, 3000));
    process.exit(1);
  }
  seed += 2;
}
console.log(JSON.stringify({ requests, nested, compared: both.compared, statuses }, null, 1));

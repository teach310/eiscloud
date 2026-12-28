import { inspect, isDeepStrictEqual } from 'node:util';
import { type Table, TABLES } from '../src/client/store.ts';
import { LIMITS, type Scope } from '../src/shared/protocol.ts';
import { DAY, Device, type Engine, MIN, World, random, testing } from './harness.ts';
import { RustStore } from './rust-client.ts';

// 同じ種と同じ操作を、TypeScript 版だけの世界と Rust 版だけの世界に行い、1手ごとに、
// 端末の記録、画面に出るもの、送った本文と返事、サーバーの表を比べる。
// 比べないのは、送り直しの途中で、同じ記録を使う別の画面が先に同期したとき。Rust 版は、そこで送り直しをやめる（docs/design.md）

const limits: { pageRows: number } = LIMITS;
const SCOPES: Scope[] = ['family', 'private'];
type Log = [what: string, value: unknown][];

/** 項目の並び順と、版の一覧の並び順の違いは、見ない */
function canon(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(canon);
  if (v === null || typeof v !== 'object') return v;
  const all = Object.entries(v).filter(([, x]) => x !== undefined).sort(([a], [b]) => (a < b ? -1 : 1));
  return Object.fromEntries(all.map(([k, x]) => [k, k === 'shown' ? (x as unknown[]).map((y) => JSON.stringify(y)).sort() : canon(x)]));
}
const by = <T>(key: (v: T) => string) => (a: T, b: T): number => (key(a) < key(b) ? -1 : 1);

async function screen(d: Device): Promise<unknown> {
  const tables: Partial<Record<Table, unknown[]>> = {};
  for (const t of TABLES) tables[t] = d.store instanceof RustStore ? d.store.rows(t) : await d.store.tx('readonly', (tx) => tx.all(t));
  // 送信待ちの番号の 0 は、書いてあってもなくても同じ
  tables.meta = (tables.meta as { k: string; v: unknown }[]).filter((m) => m.k !== 'n' || m.v !== 0);
  const c = d.cloud;
  return canon({
    tables,
    items: (await c.items('notes')).sort(by((i) => `${i.group}/${i.id}`)),
    states: await Promise.all((await c.groups('notes')).map((g) => g.group).sort().concat('x').flatMap((g) => [0, 1, 2, 3].map((n) => c.item(g, `i${n}`)))),
    groups: (await c.groups('notes')).sort(by((g) => g.group)),
    held: await c.held(),
    blocked: (await c.blockedShares()).sort(),
    rest: [c.person, c.rebuilt, await c.pendingCount()],
  });
}

async function run(seed: number, steps: number, engine: Engine): Promise<Log> {
  const before = testing.client;
  testing.client = engine;
  const w = new World(random(seed));
  const r = random(seed ^ 0x5bd1e995); // 操作を選ぶ乱数。ID の乱数とは分ける
  const log: Log = [];
  limits.pageRows = r.pick([1, 2, 5, 500]);
  const mergeMs = r.pick([0, 50, MIN]);
  // 2人が、2台ずつ。1台に、同じ記録を使う画面が2つ
  const screens: Device[] = [];
  const [one, two] = [w.person('one'), w.person('two')];
  for (const p of [one, one, two, two]) {
    const d = await w.device(p, { mergeMs });
    const tab = new Device(w, p, { store: d.store, mergeMs });
    await tab.reopen();
    d.skew = tab.skew = r.pick([0, 0, 3 * MIN, -DAY, 400 * DAY]);
    screens.push(d, tab);
  }
  for (const d of screens) d.fault = () => r.pick(['none', 'none', 'none', 'none', 'drop_request', 'drop_reply'] as const);
  let last = '';
  const call = w.call.bind(w);
  w.call = (path, key, body) => {
    const res = call(path, key, body);
    last = path === '/v1/recover' ? 'rewound' : String((res.body as { status?: string }).status);
    log.push(['送受信', canon({ path, key, body, res })]);
    return res;
  };
  const go = async (what: string, f: () => Promise<unknown>) => {
    const out = await f().catch((e: { code?: string; items?: unknown }) => `!${e.code ?? String(e)}${e.items ? JSON.stringify(canon(e.items)) : ''}`);
    log.push([what, out ?? null]);
  };
  const id = () => `i${r.int(4)}`;
  const groups: string[] = [];
  const saved: string[] = [];
  let n = 0;
  const write = async (d: Device) => {
    const mine = (await d.cloud.groups('notes')).map((g) => g.group).sort();
    const ops = Array.from({ length: 1 + r.int(4) }, () => ({
      what: r.pick(['put', 'put', 'put', 'remove', 'share', 'create', 'putIf', 'removeIf'] as const),
      seen: r.pick(['now', 'now', 'now', 'none', 'old'] as const),
      group: r.chance(0.05) && groups.length ? r.pick(groups) : mine.length ? r.pick(mine) : '',
      files: r.chance(0.08) ? ['nofile0123456789', 'nofile9876543210'].slice(r.int(2)) : undefined,
      id: id(),
      scope: r.pick(SCOPES),
      data: r.pick([`t${n++}`, { b: n, a: [n, -0, 1e21], 10: 'x' }, null, '\ud800', '"\\\n']),
    }));
    // 前に見た版。たまに、古いままのものや、ないはずと言う
    const vers = new Map((await d.cloud.items('notes')).map((i) => [`${i.group}/${i.id}`, i.ver]));
    const seen = (o: (typeof ops)[number], group: string) => (o.seen === 'none' ? null : o.seen === 'old' ? '0'.repeat(32) : (vers.get(`${group}/${o.id}`) ?? null));
    await go('書く', async () => {
      const made = await d.cloud.write((t) => {
        let made = '';
        for (const o of ops) {
          const group = o.group || made;
          if (o.what === 'create' || !group) {
            made = t.createGroup('notes', o.scope);
            if (groups.length === 0 || o.id === 'i0') t.put(made, o.id, o.data);
            return made;
          }
          if (o.what === 'put') t.put(group, o.id, o.data, o.files);
          if (o.what === 'remove') t.remove(group, o.id);
          if (o.what === 'putIf') t.putIf(group, o.id, o.data, seen(o, group), o.files);
          if (o.what === 'removeIf') t.removeIf(group, o.id, seen(o, group) ?? '');
          if (o.what === 'share') t.share(group, o.scope);
        }
        return made;
      });
      if (made && groups.length < 6) groups.push(made);
      return made;
    });
  };
  /** 返事を待つ間に、同じ端末の別の画面か、同じ画面が動く */
  const cut = async (d: Device) => {
    const other = screens[screens.indexOf(d) ^ 1]!;
    const what = r.pick(['sync', 'sync', 'write', 'type'] as const);
    let done = false;
    d.afterReply = async () => {
      if (done || (last === 'rewound' && what === 'sync')) return;
      done = r.chance(0.6);
      if (what === 'sync') await go('間の同期', () => other.cloud.sync());
      else await write(what === 'write' ? other : d);
    };
    await go('割り込まれる同期', () => d.cloud.sync());
    d.afterReply = null;
  };
  const useHeld = async (d: Device) => {
    const all = (await d.cloud.held()).sort(by((h) => h.k));
    if (all.length === 0) return;
    const { k } = r.pick(all);
    const scope = r.pick(SCOPES);
    const what = r.pick(['resend', 'resend', 'new', 'discard'] as const);
    await go(what, () => (what === 'resend' ? d.cloud.resendHeld(k, scope) : what === 'new' ? d.cloud.saveHeldAsNew(k) : d.cloud.discardHeld(k)));
  };
  const goBack = async (d: Device) => {
    const seen = (await d.cloud.groups('notes')).map((g) => g.group).sort();
    const [group, item, scope, trash] = [seen.length ? r.pick(seen) : 'x', id(), r.pick(SCOPES), r.chance(0.5)];
    await go('戻す', async () => {
      const all = trash ? (await d.cloud.trash()).items : (await d.cloud.history(group, item)).versions;
      if (all.length) await d.cloud.restore(r.pick(all), scope);
      return all;
    });
  };
  const rebuild = async () => {
    w.rebuild();
    saved.length = r.int(saved.length + 1);
    for (const d of screens.filter((_, i) => i % 2 === 0)) {
      if (r.chance(0.1)) continue;
      const { fault } = d;
      d.fault = () => 'none';
      await go('登録', () => d.register());
      d.fault = fault;
    }
  };
  const step = async (d: Device) => {
    const p = r.int(100);
    if (p < 42) await write(d);
    else if (p < 70) {
      let out = '';
      await go('同期', async () => (out = await d.cloud.sync()));
      if (out === 'unregistered' && r.chance(0.7)) await go('登録', () => d.register());
    } else if (p < 76) await cut(d);
    else if (p < 82) await useHeld(d);
    else if (p < 87) await goBack(d);
    else if (p < 90) await d.reopen();
    else if (p < 91) {
      await go('全部消す', () => d.cloud.forget());
      await go('登録', () => d.register());
    } else if (p < 92) await go('登録', () => d.register());
    else if (p < 96) saved.push(w.backup());
    else if (p < 99) {
      if (saved.length) w.restore(r.pick(saved));
    } else if (r.chance(0.5)) await rebuild();
  };
  try {
    for (let s = 0; s < steps; s++) {
      w.now += r.pick([1, 20, 1000, MIN, DAY]);
      await step(r.pick(screens));
      for (const [i, d] of screens.entries()) if (i % 2 === 0) log.push([`端末${i / 2}`, await screen(d)]);
      log.push(['サーバー', ['groups', 'items', 'versions'].map((t) => w.app.db.all(`SELECT * FROM ${t}`))]);
    }
    for (const d of screens) d.fault = () => 'none';
    for (let k = 0; k < 3; k++) for (const d of screens) await go('同期', () => d.cloud.sync());
    for (const d of screens) log.push(['終わり', await screen(d)]);
    log.push(['返事の全部', w.replies.map((x) => x.text)]);
  } finally {
    for (const d of screens) d.cloud.close();
    limits.pageRows = 500;
    testing.client = before;
    w.end();
  }
  return log;
}

/** 違う所を1行ずつ */
function* differ(ts: unknown, rust: unknown, at: string): Generator<string> {
  if (isDeepStrictEqual(ts, rust)) return;
  if (ts && rust && typeof ts === 'object' && typeof rust === 'object') {
    const [a, b] = [ts, rust] as Record<string, unknown>[];
    for (const k of new Set([...Object.keys(a!), ...Object.keys(b!)])) yield* differ(a![k], b![k], `${at}.${k}`);
  } else yield `${at}: TypeScript 版 ${inspect(ts)}、Rust 版 ${inspect(rust)}`;
}

/** 違いがなければ null。あれば、はじめて違った所と、その前の操作。どの操作を何回したかを tally に足す */
export async function lockstep(seed: number, steps: number, tally: Record<string, number> = {}): Promise<string | null> {
  const [ts, rust] = [await run(seed, steps, 'ts'), await run(seed, steps, 'rust')];
  for (const [what] of ts) if (!what.startsWith('端末')) tally[what] = (tally[what] ?? 0) + 1;
  const at = ts.findIndex((x, i) => !isDeepStrictEqual(x, rust[i]));
  if (at < 0 && ts.length === rust.length) return null;
  const moves = ts.slice(0, at < 0 ? undefined : at).filter(([what]) => !/^(端末|サーバー)/.test(what)).slice(-3);
  const where = at < 0 ? `長さが違う（${ts.length} と ${rust.length}）` : [...differ(ts[at]![1], rust[at]?.[1], ts[at]![0])].slice(0, 20).join('\n');
  return `種 ${seed}、${steps} 手。直前の操作 ${inspect(moves, { depth: 3 })}\n${where}`;
}

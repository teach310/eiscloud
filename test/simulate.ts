import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { CloudError, NotSavedError, type KeyStore } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { LIMITS, type Op, type OpResult, type RecoverItem } from '../src/shared/protocol.ts';
import { DAY, Device, type Fault, MIN, World, random } from './harness.ts';

const SERVICES = ['notes', 'things'] as const;
const TOKEN = /tok\d+x/g;
const ITEM = /itm\d+x/g;
const GROUP = /[0-9a-f]{24}\.[0-9a-f]{32}/g;
/** 同期の印。最後の署名は乱数と同じなので、たまたま tok1x などの並びが出る。署名だけを除き、ほかの部分は調べる */
const SIGNATURE = /([\w-]{1,40}:\d{1,16}:\d{1,16}:\d{1,16}:[\w-]{1,40}:[\w-]{1,40}:)[\w-]{43}/g;

export interface SimOptions {
  steps: number;
  /** 何日も時間を飛ばす。30日で消えるものが出るので、「書いたものが全部どこかにある」は見ない */
  longGaps?: boolean;
  /** 途中で、サーバーを控えの時点に戻す。半分は2回戻す */
  rewind?: boolean;
}

/**
 * ランダムな操作、順番、切断、時計のずれ、複数のタブ、端末のデータの全消し、サーバーの巻き戻り。
 * 最後に全部つないで、あるべき姿かを見る。途中で起きたこと全部の要約（同じ種なら同じ）を返す。
 */
export async function simulate(seed: number, opts: SimOptions): Promise<string> {
  const w = new World(random(seed ^ 0x5bd1e995).bytes); // ID と鍵も種から作る。並び順が ID で決まる所がある
  const limits: { pageRows: number } = LIMITS;
  const { pageRows } = limits;
  if (seed % 2 === 0) limits.pageRows = 3; // 受け取りが何ページにも分かれる場合
  try {
    return await new Simulation(seed, opts, w).run();
  } catch (e) {
    const flags = `${opts.longGaps ? ' --gaps' : ''}${opts.rewind ? ' --rewind' : ''} --steps ${opts.steps}`;
    throw new Error(`種 ${seed} で失敗（再現: npm run test:long -- --seed ${seed}${flags}）`, { cause: e });
  } finally {
    limits.pageRows = pageRows;
    w.end();
  }
}

const ownerOf = (group: string): string => group.split('.')[0]!;
const flat = <T>(lists: Promise<T[]>[]): Promise<T[]> => Promise.all(lists).then((l) => l.flat());

class Simulation {
  readonly opts: SimOptions;
  readonly w: World;
  readonly r: ReturnType<typeof random>;
  /** 画面の数だけある。端末に残す動きでは、同じ端末のタブが1つの store を共有する */
  readonly screens: Device[] = [];
  readonly online = new Set<Device>();
  readonly summary = createHash('sha256');
  mergeMs = 0;
  mayForget = true;
  n = 0;

  readonly groups: string[] = [];
  /** 中身（token）と件（item）ごとの、書いた人と、入ったまとまり */
  readonly by = new Map<string, string>();
  readonly inGroups = new Map<string, Set<string>>();
  /** 「送れなかった分」を、本人が送り直した・新しい件にした回数 */
  readonly resent = new Map<string, number>();
  /** そのうち、オンラインだけの画面で、届いたか分からない返事だった回数。手元にも残るので、もう一度送れる */
  readonly unsure = new Map<string, number>();
  /** なくなってよい中身：まとめで置き換えた、本人が端末から全部消した、「書けていない」と返した */
  readonly mayVanish = new Set<string>();

  /** 画面（store）ごとの、これまでに出たことのある中身 */
  readonly shown = new Map<unknown, Set<string>>();
  /** 利用者が消した件の中身のうち、消した画面に出たことのあるもの。直しが断られて、削除だけが前の版に届くこともある */
  readonly removed = new Set<string>();
  /** 控えから戻したあとに届いた、利用者の削除（uid）と、押したとき画面に出ていた版。削除の変更は、利用者が押したときにしかできない */
  readonly removedLater = new Map<string, { at: string; rev: number; ver: string | null }>();
  rewound = false;
  /** 断った共有（uid）と、そのうち、押した画面にある中身だけだったもの */
  readonly refused = new Set<string>();
  readonly tooStrict: string[] = [];

  /**
   * 家族に見えてよいもの。サーバーの表は使わず、利用者の画面と操作だけから決める。
   * 1. 持ち主が「家族にする」を押したとき画面にあり、それがサーバーに届いたときにも画面にあった中身
   *    （押したあと、届く前に、押した画面で書いた分も、届いたとき画面にあれば入る）
   * 2. すでに「家族」のまとまりに、「家族」の画面で書いた中身。控えから戻したあとの送り直しも同じ。
   *    （控えでは「家族」で、「自分だけ」に戻したことを、サーバーも書いた端末もまだ知らない場合に起きる）
   */
  readonly allowed = new Set<string>();
  /** 「家族」の画面で書いた中身 */
  readonly meant = new Set<string>();
  /** 押したが、まだ届いていない「家族にする」。画面（store）とまとまりごとに、押したとき画面にあったもの */
  readonly pressed = new Map<unknown, Map<string, Set<string>>>();

  /** 送信中に全部消した端末の、消す直前の画面。送信はもう出ているので、届いたときはこちらで見る */
  leaving: { store: unknown; screens: Map<string, Set<string>> } | null = null;

  constructor(seed: number, opts: SimOptions, w: World) {
    this.opts = opts;
    this.w = w;
    this.r = random(seed);
  }

  async run(): Promise<string> {
    const { w, r, opts } = this;
    this.mergeMs = r.pick([0, MIN]);
    for (const p of [w.person('one'), w.person('two')]) {
      for (let i = 0; i < 2; i++) {
        const d = await w.device(p, { mergeMs: this.mergeMs });
        const tab = new Device(w, p, { store: d.store, mergeMs: this.mergeMs });
        await tab.reopen();
        d.skew = tab.skew = r.pick([0, 0, 3 * MIN, -DAY, 400 * DAY]);
        this.screens.push(d, tab);
      }
      let me: ReturnType<KeyStore['load']> = null;
      const keys: KeyStore = { load: () => me, save: (v) => void (me = v) };
      for (let i = 0; i < 2; i++) {
        const lan = new Device(w, p, { mode: 'online', keys, store: new MemoryStore() });
        await lan.reopen();
        if (!me) await lan.register();
        this.screens.push(lan);
        this.online.add(lan);
      }
    }
    for (const d of this.screens) d.onArrive = (path, body) => this.arrive(d, path, body as { ops: Op[] });
    this.faults(['none', 'none', 'none', 'drop_request', 'drop_reply']);

    let mustKeep: string[] = [];
    const part = Math.floor(opts.steps / (opts.rewind ? 3 : 1));
    await this.go(part);
    if (opts.rewind) {
      const [saved, again] = [w.backup(), w.backup()];
      await this.go(part);
      if (r.chance(0.5)) await this.settle();
      this.checkReplies();
      mustKeep = await this.onScreens();
      w.restore(saved);
      this.rewound = true;
      this.mayForget = false; // 残っているのがその端末だけかもしれないので、戻したあとは消さない
      this.faults(['none', 'none', 'drop_request', 'drop_reply']);
      await this.go(part);
      if (r.chance(0.5)) {
        // 控えを選び直して、もう一度戻す。前と同じ控えのことも、1回目のあとの控えのこともある
        const next = r.chance(0.5) ? again : w.backup();
        await this.go(Math.floor(part / 2));
        this.checkReplies();
        mustKeep = await this.onScreens();
        w.restore(next);
        await this.go(Math.floor(part / 2));
      }
    }
    await this.settle();
    await this.assertSettled(opts.rewind ? mustKeep : [...this.by.keys()].filter((k) => k.startsWith('tok')));
    for (const t of ['groups', 'items', 'versions', 'boots']) this.summary.update(JSON.stringify(w.app.db.all(`SELECT * FROM ${t}`)));
    return this.summary.digest('hex');
  }

  faults(kinds: Fault[]): void {
    for (const d of this.screens) d.fault = () => this.r.pick(kinds);
  }

  // ---- 見えてよいものを数える ----

  async onScreen(d: Device, group: string): Promise<Set<string>> {
    if (this.leaving?.store === d.store) return this.leaving.screens.get(group) ?? new Set();
    const items = (await flat(SERVICES.map((s) => d.cloud.items(s, group)))).flatMap((i) => [i.id, String(i.data)]);
    return new Set(items);
  }
  press(d: Device, group: string, seen: Set<string>): void {
    const key = d.store;
    if (!this.pressed.has(key)) this.pressed.set(key, new Map());
    this.pressed.get(key)!.set(group, seen);
  }
  wrote(d: Device, group: string, ...what: string[]): void {
    const seen = this.pressed.get(d.store)?.get(group);
    for (const v of what) seen?.add(v);
  }
  /** 変更がサーバーに届く瞬間。届く前の画面と、処理する前後の共有の状態を見る */
  async arrive(d: Device, path: string, body: { ops: Op[]; items?: RecoverItem[] }): Promise<(reply: unknown) => void> {
    const now = (g: string) => this.w.app.db.get<{ scope: string; seq: number }>('SELECT scope, seq FROM groups WHERE id = ?', g);
    const isFamily = (g: string) => now(g)?.scope === 'family';
    for (const i of (path === '/v1/recover' && body.items) || []) {
      if (i.scope === 'family' && isFamily(i.group) && this.meant.has(String(i.data))) [i.id, String(i.data)].forEach((v) => this.allowed.add(v));
    }
    if (path !== '/v1/sync') return () => undefined;
    for (const op of body.ops) if (op.kind === 'put' && op.scope === 'family') this.meant.add(String(op.data));
    const before = new Map<string, { family: boolean; seq: number | undefined; screen: Set<string> }>();
    for (const op of body.ops) {
      if (!before.has(op.group)) before.set(op.group, { family: false, seq: undefined, screen: await this.onScreen(d, op.group) });
    }
    for (const [g, b] of before) {
      b.family = isFamily(g);
      b.seq = now(g)?.seq;
    }
    return (reply) => {
      const results = (reply as { results?: OpResult[] }).results;
      if (!results) return;
      body.ops.forEach((op, i) => {
        // 断りすぎない。断るのは、押した画面になかった中身が本当にあるときだけ（控えから戻したあとは、それだけで断ることがある）。
        // 断った返事が届かず、同じ共有がもう一度来たら、前と同じ結果を返すだけなので見ない。
        // ここで例外を投げると、端末には「つながらない」と見えてしまうので、記録しておいて、あとで調べる
        if (op.kind === 'share' && results[i]!.status === 'unseen' && !this.rewound && !this.refused.has(op.uid)) {
          this.refused.add(op.uid);
          const atPress = this.pressed.get(d.store)?.get(op.group) ?? new Set();
          const live = this.w.app.db.all<{ data: string }>('SELECT data FROM items WHERE group_id = ? AND deleted = 0', op.group);
          const seen = (v: string) => atPress.has(v) && before.get(op.group)!.screen.has(v);
          if (live.every((x) => seen(JSON.parse(x.data) as string))) this.tooStrict.push(op.uid);
        }
        if (results[i]!.status !== 'ok') return;
        if (op.kind === 'delete' && this.rewound) this.removedLater.set(op.uid, { at: `${op.group}/${op.id}`, rev: op.base, ver: op.baseVer });
        const b = before.get(op.group)!;
        const { family, screen } = b;
        // 1回の送信の中で何度か切り替わることがある。番号が同じままなら、別の端末の新しい切り替えに負けていて、何も変わっていない
        if (op.kind === 'share' && now(op.group)?.seq !== b.seq) b.family = op.scope === 'family';
        if (op.kind === 'put' && op.scope === 'family' && family) [op.group, op.id, String(op.data)].forEach((v) => this.allowed.add(v));
        if (op.kind === 'share' && op.scope === 'family' && !family && isFamily(op.group)) {
          const atPress = this.pressed.get(d.store)?.get(op.group) ?? new Set();
          this.allowed.add(op.group);
          for (const v of screen) if (atPress.has(v)) this.allowed.add(v);
        }
      });
    };
  }
  checkReplies(): void {
    assert.deepEqual(this.tooStrict, [], '押した画面にある中身だけなのに、共有を断った');
    for (const { person, path, text: raw } of this.w.replies.splice(0)) {
      this.summary.update(raw);
      const text = raw.replace(SIGNATURE, '$1');
      const made = (v: string) => this.inGroups.has(v);
      const mine = (v: string) => this.by.get(v) === person || [...this.inGroups.get(v)!].some((g) => ownerOf(g) === person);
      for (const v of [...(text.match(TOKEN) ?? []), ...(text.match(ITEM) ?? [])].filter(made)) assert.ok(this.allowed.has(v) || mine(v), `${path}: ${v} が漏れた`);
      for (const g of text.match(GROUP) ?? []) assert.ok(ownerOf(g) === person || this.allowed.has(g), `${path}: まとまりの ID が漏れた`);
    }
  }

  // ---- 操作 ----

  make(kind: 'tok' | 'itm', d: Device, group: string): string {
    const v = `${kind}${this.n++}x`;
    this.by.set(v, d.person);
    this.inGroups.set(v, new Set([group]));
    return v;
  }
  show(d: Device, ...what: string[]): void {
    const seen = this.shown.get(d.store) ?? new Set();
    this.shown.set(d.store, seen);
    for (const v of what) seen.add(v);
  }
  async put(d: Device, group: string, id: string): Promise<void> {
    const waiting = async () =>
      d.store.tx('readonly', async (tx) => (await tx.all('outbox')).flatMap(({ op }) => (op.kind === 'put' ? [String(op.data)] : [])));
    const before = await waiting();
    const token = this.make('tok', d, group);
    // 「家族」で作ろうとして失敗し、送り直した場合は、作ったときに ID が分からず、まだ記録していない
    const views = await flat(SERVICES.map((s) => d.cloud.groups(s)));
    if (!this.pressed.get(d.store)?.has(group) && views.some((v) => v.group === group && v.scope === 'family')) this.press(d, group, new Set());
    this.wrote(d, group, id, token);
    this.mayVanish.add(token);
    await d.put(group, id, token);
    this.show(d, `${group}/${id}/${token}`);
    this.mayVanish.delete(token); // ここまで来たら「書けた」と返している
    const after = new Set(await waiting());
    for (const t of before) if (!after.has(t)) this.mayVanish.add(t); // 60秒以内の書き直しで、まとめられた
  }
  async share(d: Device, group: string, scope: 'private' | 'family'): Promise<void> {
    if (scope === 'family') this.press(d, group, await this.onScreen(d, group));
    await d.share(group, scope);
    if (scope === 'private') this.pressed.get(d.store)?.delete(group);
  }
  async sync(d: Device): Promise<void> {
    if ((await d.cloud.sync()) !== 'unregistered') return;
    // 端末の全消しや、控えから戻したことで、登録がなくなっていた
    await this.quietly(d, () => d.register());
  }
  async quietly(d: Device, fn: () => Promise<void>): Promise<void> {
    const { fault, offline } = d;
    d.fault = () => 'none';
    d.offline = false;
    await fn();
    d.fault = fault;
    d.offline = offline;
  }

  async act(d: Device): Promise<void> {
    const { r, w } = this;
    w.now += r.int(5 * MIN) * (r.chance(0.5) ? 0.1 : 1); // 60秒のまとめに入る間隔も作る
    w.now = Math.trunc(w.now);
    const views = await flat(SERVICES.map((s) => d.cloud.groups(s)));
    const items = await flat(SERVICES.map((s) => d.cloud.items(s)));
    this.show(d, ...items.map((i) => `${i.group}/${i.id}/${String(i.data)}`));
    const g = views.length > 0 ? r.pick(views) : null;
    const roll = r.int(100);
    if (!g || roll < 6) {
      const scope = r.pick(['private', 'family'] as const);
      const made = await d.create(r.pick(SERVICES), scope);
      this.groups.push(made);
      if (scope === 'family') this.press(d, made, new Set());
    } else if (roll < 22) {
      await this.put(d, g.group, this.make('itm', d, g.group));
    } else if (roll < 44 && items.length > 0) {
      const i = r.pick(items);
      await this.put(d, i.group, i.id);
    } else if (roll < 54 && items.length > 0) {
      const i = r.pick(items);
      for (const v of this.shown.get(d.store)!) if (v.startsWith(`${i.group}/${i.id}/`)) this.removed.add(v);
      await d.remove(i.group, i.id);
    } else if (roll < 64 && g.mine) {
      await this.share(d, g.group, g.scope === 'family' ? 'private' : 'family');
    } else if (roll < 66) {
      const [group] = await d.cloud.blockedShares();
      if (group && views.some((v) => v.group === group && v.scope === 'private')) await this.share(d, group, 'family');
    } else if (roll < 69) {
      if (!this.online.has(d)) await d.reopen();
    } else if (roll < 74 && this.groups.length > 0) {
      // 見えないはずのまとまりの履歴も、わざと尋ねる
      const all = [...this.inGroups].filter(([v]) => v.startsWith('itm'));
      const [id, groups] = all.length > 0 ? r.pick(all) : ['itm0x', new Set(['x'])];
      await d.cloud.history(r.pick([...groups]), id).catch(() => undefined);
    } else if (roll < 78) {
      const trash = await d.cloud.trash().catch(() => null);
      const v = trash?.items[0];
      if (v && views.some((x) => x.group === v.group) && r.chance(0.5)) await this.put(d, v.group, v.id);
    } else if (roll < 82) {
      await this.rescue(d, views);
    } else if (roll < 83 && this.mayForget) {
      await this.forget(d);
    } else if (this.opts.longGaps && roll < 85) {
      w.now += r.int(45) * DAY;
      w.app.room.sweep();
    } else {
      const tab = this.screens.find((x) => x !== d && x.store === d.store);
      if (tab) tab.offline = d.offline;
      if (tab && r.chance(0.3)) await Promise.all([this.sync(d), tab.cloud.sync()]);
      else await this.sync(d);
      if (tab) tab.offline = false;
    }
  }
  async resend(token: string, send: () => Promise<unknown>): Promise<void> {
    this.resent.set(token, (this.resent.get(token) ?? 0) + 1);
    try {
      await send();
    } catch (e) {
      if (e instanceof NotSavedError && e.maybeSaved) this.unsure.set(token, (this.unsure.get(token) ?? 0) + 1);
      throw e;
    }
  }
  async rescue(d: Device, views: { group: string; scope: 'private' | 'family' }[]): Promise<void> {
    const [h] = await d.cloud.held();
    if (!h) return;
    const token = String(h.data);
    const at = views.find((x) => x.group === h.group);
    if (h.reason === 'scope_changed' && at) {
      this.wrote(d, h.group, h.id, token);
      await this.resend(token, () => d.cloud.resendHeld(h.k, at.scope));
    } else if (h.reason === 'not_found') {
      await this.resend(token, async () => {
        const fresh = await d.cloud.saveHeldAsNew(h.k);
        this.groups.push(fresh);
        for (const v of [token, h.id]) this.inGroups.get(v)!.add(fresh);
      });
    }
  }
  /** 端末のデータを全部消して、登録し直す。別のタブの同期と重なることもある */
  async forget(d: Device): Promise<void> {
    const tab = this.screens.find((x) => x !== d && x.store === d.store);
    for (const t of await d.store.tx('readonly', async (tx) => [
      ...(await tx.all('outbox')).map((p) => (p.op.kind === 'put' ? String(p.op.data) : '')),
      ...(await tx.all('held')).map((h) => String(h.data)),
    ])) this.mayVanish.add(t);
    const screens = new Map<string, Set<string>>();
    for (const g of await d.groups()) screens.set(g, await this.onScreen(d, g));
    this.leaving = { store: d.store, screens };
    await Promise.all([tab?.cloud.sync(), d.cloud.forget()]);
    this.leaving = null;
    this.pressed.delete(d.store);
    assert.deepEqual([await d.view(), await d.groups(), await d.cloud.pendingCount()], [{}, [], 0]);
    await this.quietly(d, () => d.register());
  }

  async go(steps: number): Promise<void> {
    const { r } = this;
    // 端末ごとにしばらく続けて動かし、オフラインの期間を作る
    for (let i = 0; i < steps; ) {
      const d = r.pick(this.screens);
      d.offline = r.chance(0.5);
      for (let k = r.int(8); k >= 0 && i < steps; k--, i++) {
        try {
          await this.act(d);
        } catch (e) {
          // 「オンラインだけ」は、だめなら書けないとはっきり返す。残す動きで断ってよいのは、登録がないときだけ
          if (!(e instanceof CloudError) || !(this.online.has(d) || e.code === 'unregistered')) throw e;
          if (e instanceof NotSavedError && r.chance(0.5)) await e.retry().catch(() => undefined);
          else if (e.code === 'unregistered') await this.sync(d);
        }
        this.checkReplies();
      }
      d.offline = false;
    }
  }
  async settle(): Promise<void> {
    const faults = this.screens.map((d) => d.fault);
    for (const d of this.screens) d.fault = () => 'none';
    for (let i = 0; i < 4; i++) for (const d of this.screens) await this.sync(d);
    this.checkReplies();
    this.screens.forEach((d, i) => (d.fault = faults[i]!));
  }
  async onScreens(): Promise<string[]> {
    const held = await flat(this.screens.map((d) => d.cloud.held()));
    const views = await Promise.all(this.screens.map((d) => d.view()));
    return [...views.flatMap((v) => Object.values(v)), ...held.map((h) => h.data)].map(String);
  }

  // ---- 最後の姿 ----

  async assertSettled(mustKeep: string[]): Promise<void> {
    const { db } = this.w.app;
    const live = db.all<{ g: string; id: string; data: string; ver: string; scope: string; owner: string }>(
      `SELECT i.group_id AS g, i.id, i.data, i.ver, g.scope, g.owner FROM items i JOIN groups g ON g.id = i.group_id WHERE i.deleted = 0`,
    );
    const groups = db.all<{ id: string; scope: string; owner: string }>('SELECT id, scope, owner FROM groups ORDER BY id');
    for (const d of this.screens) {
      const sees = (x: { scope: string; owner: string }) => x.scope === 'family' || x.owner === d.person;
      assert.equal(await d.cloud.pendingCount(), 0);
      assert.deepEqual(await d.groups(), groups.filter(sees).map((g) => g.id));
      const want = live.filter(sees).map((x) => [`${x.g}/${x.id}`, JSON.parse(x.data)] as const);
      assert.deepEqual(await d.view(), Object.fromEntries(want.sort(([a], [b]) => (a < b ? -1 : 1))));
    }

    const kept = db.all<{ g: string; id: string; data: string; ver: string }>('SELECT group_id AS g, id, data, ver FROM versions');
    const all = [...live, ...kept];
    const twice = (list: string[]) => list.filter((v, i) => list.indexOf(v) !== i);
    // 1回の書き込み（ver）が、2つの版になっていない。どんな場合も例外はない
    assert.deepEqual(twice(all.map((x) => x.ver)), [], '同じ書き込みが二重に入っている');
    // 同じまとまりの画面に、同じ中身が2つ出ていない。これも例外はない
    assert.deepEqual(twice(live.map((x) => `${x.g} ${x.data}`)), [], '同じまとまりに、同じ中身が2つ見えている');
    // 同じ中身の数。「送れなかった分」を本人が送り直したり新しい件にしたりすると、そのたびに新しい書き込みになる。
    // 返事が切れていただけの元の版が、控えから戻したあとに別の端末から戻ると、両方が残る。
    // その場合に限って、本人が選んだ回数だけ多くてよい。控えから戻さないときは、届いたか分からなかった回数だけ
    const count = new Map<string, number>();
    for (const x of all) count.set(JSON.parse(x.data) as string, (count.get(JSON.parse(x.data) as string) ?? 0) + 1);
    for (const [t, c] of count) {
      const extra = (this.opts.rewind ? this.resent : this.unsure).get(t) ?? 0;
      assert.ok(c <= 1 + extra, `${t} が ${c} つある（本人が送り直したのは ${extra} 回）`);
    }

    // 消えている件は、その中身が画面に出たことのある人が消したものだけ。
    // 「書けていない」と返したが届いていた分は、画面にないまま、同じ画面の削除で消えることがある
    // 控えから戻したときは、失われた新しい版を画面で見て消した操作が、残っていた古い版に効くこともある。
    // 認めるのは、消えた版がゴミ箱にあるときだけ。消した人が見ていない、あとから書かれた版は、認めない
    for (const x of db.all<{ g: string; id: string; data: string; by: string; ver: string; rev: number; trash: number }>(
      `SELECT i.group_id AS g, i.id, i.ver AS by, v.data, v.ver, v.rev, v.trash
         FROM items i JOIN versions v ON v.group_id = i.group_id AND v.id = i.id AND v.ver = i.was WHERE i.deleted = 1`,
    )) {
      const data = JSON.parse(x.data) as string;
      const press = this.removedLater.get(x.by);
      const sawNewer = press?.at === `${x.g}/${x.id}` && press.ver !== x.ver && press.rev > x.rev && x.trash === 1;
      assert.ok(this.removed.has(`${x.g}/${x.id}/${data}`) || this.mayVanish.has(data) || sawNewer, `${x.id}（${data}）は、誰も消していないのに消えた`);
    }

    if (this.opts.longGaps) return;
    const held = (await flat(this.screens.map((d) => d.cloud.held()))).map((h) => String(h.data));
    const somewhere = new Set([...count.keys(), ...held]);
    // 書いたものは、いまの版、履歴、「送れなかった分」のどれかに必ずある。
    // 控えから戻したときは、その時点で端末の画面にあったものについて見る（履歴はサーバーにしかない）
    for (const t of mustKeep) assert.ok(somewhere.has(t) || this.mayVanish.has(t), `${t} が消えた`);
  }
}

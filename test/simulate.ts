import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { cpSync, mkdirSync, readdirSync, rmSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { CloudError, NotSavedError, type KeyStore } from '../src/client/index.ts';
import { MemoryStore, type StoredFile } from '../src/client/store.ts';
import { type HistoryResponse, LIMITS, type Op, type OpResult, type RecoverItem } from '../src/shared/protocol.ts';
import { DAY, Device, type Fault, MIN, World, random } from './harness.ts';
import { tool } from './testkit.ts';

const SERVICES = ['notes', 'things'] as const;
const TOKEN = /tok\d+x/g;
const ITEM = /itm\d+x/g;
const GROUP = /[0-9a-f]{32}\.[0-9a-f]{32}/g;
/** 同期の印。最後の署名は乱数と同じなので、たまたま tok1x などの並びが出る。署名だけを除き、ほかの部分は調べる */
const SIGNATURE = /([\w-]{1,40}:\d{1,16}:\d{1,16}:\d{1,16}:[\w-]{1,40}:[\w-]{1,40}:)[\w-]{43}/g;

export interface SimOptions {
  steps: number;
  /** 何日も時間を飛ばす。30日で消えるものが出るので、「書いたものが全部どこかにある」は見ない */
  longGaps?: boolean;
  /** 途中で、サーバーを控えの時点に戻す。半分は2回戻す */
  rewind?: boolean;
  /** 途中で何度か、控えのコマンドで取った控えのどれかに戻すか、控えなしで作り直す。その前に、何十日か空くこともある */
  backup?: boolean;
}

/**
 * ランダムな操作、順番、切断、時計のずれ、複数のタブ、端末のデータの全消し、サーバーの巻き戻り。
 * 最後に全部つないで、あるべき姿かを見る。途中で起きたこと全部の要約（同じ種なら同じ）を返す。
 */
export async function simulate(seed: number, opts: SimOptions): Promise<string> {
  const w = new World(random(seed ^ 0x5bd1e995)); // ID と鍵も種から作る。並び順が ID で決まる所がある
  const limits: { pageRows: number } = LIMITS;
  const { pageRows } = limits;
  if (seed % 2 === 0) limits.pageRows = 3; // 受け取りが何ページにも分かれる場合
  try {
    return await new Simulation(seed, opts, w).run();
  } catch (e) {
    const flags = `${opts.longGaps ? ' --gaps' : ''}${opts.rewind ? ' --rewind' : ''}${opts.backup ? ' --backup' : ''} --steps ${opts.steps}`;
    throw new Error(`種 ${seed} で失敗（再現: npm run test:long -- --seed ${seed}${flags}）`, { cause: e });
  } finally {
    limits.pageRows = pageRows;
    w.end();
  }
}

const ownerOf = (group: string): string => group.split('.')[0]!;
const flat = <T>(lists: Promise<T[]>[]): Promise<T[]> => Promise.all(lists).then((l) => l.flat());

/** eased は、「消した件に生き返った版が、控えの版に負けて履歴に入ってよい」と認めた回数。resumed は、ファイルの送りかけを残したまま、サーバーを起動し直した回数 */
export const tally = { eased: 0, resumed: 0 };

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
  /** 控えから戻したあとに届いた、利用者の削除（uid）と、押したとき画面に出ていた版と、届く直前のいまの版（stood。返事が切れると、同じ削除が何度も届く）。since は、それがいまの版になった番号（送り直された版では rev。docs/design.md の「見ていたか」と同じ）。削除の変更は、利用者が押したときにしかできない */
  readonly removedLater = new Map<string, { at: string; rev: number; ver: string | null; stood: { ver: string; since: number }[] }>();
  rewound = false;
  /** 「まとまり/件 版」ごとの、いまの版になったときに付いてよい番号。負けて履歴にあった版が、いまの版に戻ると、もう1つ増える */
  readonly borns = new Map<string, Set<number>>();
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
  /** 共有を押したあとに、その端末で書き直したか消した中身。押した画面にあった版には数えない（まとまり/件/中身） */
  readonly dropped = new Map<unknown, Set<string>>();

  /** 送信中に全部消した端末の、消す直前の画面。送信はもう出ているので、届いたときはこちらで見る */
  leaving: { store: unknown; screens: Map<string, Set<string>> } | null = null;

  /** 送ったファイルの ID ごとの中身 */
  readonly texts = new Map<string, string>();
  /** 「まとまり 中身（token）」ごとの、使っているファイル */
  readonly uses = new Map<string, string[]>();
  /** addFile が ID を返した中身のうち、まだサーバーが預かっていないもの。本人が消すまで、端末になければならない */
  readonly promised = new Map<string, { store: Device['store']; group: string; id: string; person: string; at: number }>(); // at は、最後に使った（外した）時の、端末の時計
  /** 足しただけで、まだ書いていないファイル */
  readonly loose = new Map<string, { store: Device['store']; group: string }>();
  /** ファイルを取りやめて、書き込みごと取り消したことのあるまとまり。画面の版が1つ前に戻るので、共有は断りすぎてよい */
  readonly stopped = new Set<string>();
  /** 残す動きの端末ごとの、件に入った最後の変更を書いた時刻と、もう入った変更。控えから戻したあとは見ない */
  readonly applied = new WeakMap<object, { uids: Set<string>; last: Map<string, number> }>();
  readonly outOfOrder: string[] = [];
  /** ファイルの置き場所まで、控えの時点に戻したことがある */
  lostDisk = false;
  /** 最後に控えから戻した時刻と、そのあと180日のうちに使う版が届かず、期限で消えてよいファイルの、ディスクでの名前 */
  restoredAt = Infinity;
  readonly expired = new Set<string>();

  constructor(seed: number, opts: SimOptions, w: World) {
    this.opts = opts;
    this.w = w;
    this.r = random(seed);
  }

  async run(): Promise<string> {
    const { w, r, opts } = this;
    this.mergeMs = r.pick([0, MIN]);
    w.onFile = (person, id, bytes) => {
      assert.equal(bytes.toString(), this.texts.get(id), `${id} の中身が違う`);
      assert.ok(this.maySeeFile(person, id), `ファイル ${id} が漏れた`);
    };
    if (r.chance(0.3)) this.reopenServer({ limit: 150 + r.int(300) });
    for (const p of [w.person('one'), w.person('two')]) {
      for (let i = 0; i < 2; i++) {
        const store = w.store(r.chance(0.3) ? 60 + r.int(100) : null);
        const d = await w.device(p, { mergeMs: this.mergeMs, store });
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
    const part = Math.floor(opts.steps / (opts.rewind ? 3 : opts.backup ? 4 : 1));
    await this.go(part);
    for (let i = 0; opts.backup && i < 3; i++) {
      mustKeep = await this.disaster();
      await this.go(part);
    }
    if (opts.rewind) {
      let [saved, again] = [this.backup(), this.backup()];
      const still = r.chance(0.4);
      if (still) this.mayForget = false;
      await this.go(part);
      // 途中の、持ち主が直してから消すまでの間に取った控えも使う
      const middle = r.int(4);
      if (still) for (let i = 0; i < 4; i++) await this.late(() => i === middle && ([saved, again] = [this.backup(), this.backup()]));
      if (still || r.chance(0.5)) await this.settle();
      this.checkReplies();
      mustKeep = await this.onScreens();
      const before = this.live();
      this.restore(saved);
      this.rewound = true;
      this.mayForget = false; // 残っているのがその端末だけかもしれないので、戻したあとは消さない
      this.faults(['none', 'none', 'drop_request', 'drop_reply']);
      if (still) await this.checkStill(before, again);
      await this.go(part);
      if (r.chance(0.5)) {
        // 控えを選び直して、もう一度戻す。前と同じ控えのことも、1回目のあとの控えのこともある
        const next = r.chance(0.5) ? again : this.backup();
        await this.go(Math.floor(part / 2));
        this.checkReplies();
        mustKeep = await this.onScreens();
        this.restore(next);
        await this.go(Math.floor(part / 2));
      }
    }
    await this.settle();
    await this.assertFiles();
    await this.assertSettled(opts.rewind || opts.backup ? mustKeep : [...this.by.keys()].filter((k) => k.startsWith('tok')));
    for (const t of ['groups', 'items', 'versions', 'boots', 'files', 'uses']) this.summary.update(JSON.stringify(w.app.db.all(`SELECT * FROM ${t}`)));
    return this.summary.digest('hex');
  }

  /** サーバーの目印ごとの、控えの置き場所。作り直したサーバーは、別の場所に控える */
  readonly shelves = new Map<string, string>();
  /** いまのデータより前の時点の世代。それぞれの世代より前の世代は、before に残す */
  past = new Set<string>();
  readonly before = new Map<string, Set<string>>();
  /** 控えのコマンドで控える。途中で止まることもある */
  takeBackup(): void {
    const { r, w } = this;
    w.now += r.pick([MIN, DAY, DAY, 7 * DAY]);
    const options = { days: r.pick([1, 3, 7]), weeks: r.pick([0, 4]) };
    const to = this.shelves.get(w.app.id) ?? join(w.dir, `shelf${this.shelves.size}`);
    if (!this.shelves.has(w.app.id)) mkdirSync(to);
    this.shelves.set(w.app.id, to);
    if (r.chance(0.3)) {
      const cut = tool.backup(w.places(to), { ...options, new: true, die: 1 + r.int(60), onlyTo: r.chance(0.5) });
      if (!cut.ok) assert.ok(cut.error, '失敗したのに、理由がない');
    }
    const done = tool.backup(w.places(to), { ...options, new: true });
    assert.deepEqual([done.ok, done.saved, done.error, done.broken, done.damaged, done.repaired], [true, true, null, 0, 0, 0]);
    // 一覧のとおりに、ファイルがある
    const { names, damaged } = tool.list(w.places(to));
    assert.equal(damaged, 0);
    this.past.add(`${to} ${names[0]!}`);
    this.before.set(`${to} ${names[0]!}`, new Set(this.past));
    for (const name of names) {
      const c = tool.check(w.places(to), { name });
      assert.deepEqual([c.error, c.badDb, c.bad], [null, false, 0]);
    }
  }
  /** 控えを何度か取ってから、機械が壊れる。戻す前に端末にあったものを返す */
  async disaster(): Promise<string[]> {
    const { r, w } = this;
    for (let i = r.int(4); i > 0; i--) {
      this.takeBackup();
      if (r.chance(0.7)) await this.go(r.int(15));
    }
    if (r.chance(0.3)) {
      // 控えが、消した印や履歴の期限より古くなる
      w.now += r.int(60) * DAY;
      this.sweep();
      if (r.chance(0.5)) await this.go(r.int(15));
    }
    const still = r.chance(0.3);
    if (still) await this.settle();
    this.checkReplies();
    const kept = await this.onScreens();
    const [before, groups] = [this.live(), this.scopes()];
    const borns = new Map(w.app.db.all<{ at: string; born: number }>("SELECT group_id || '/' || id AS at, born FROM items WHERE deleted = 0").map((i) => [i.at, i.born]));
    const vers = new Map(w.app.db.all<{ at: string; ver: string }>("SELECT group_id || '/' || id AS at, ver FROM items WHERE deleted = 0").map((i) => [i.at, i.ver]));
    if (r.chance(0.2)) {
      // 次の機械の時計は遅れている。端末の時計は、そのまま
      const late = r.int(r.pick([MIN, DAY, 20 * DAY]));
      w.now -= late;
      for (const d of this.screens) d.skew += late;
    }
    const generations = [...this.shelves.values()].flatMap((to) => tool.list(w.places(to)).names.map((name) => ({ to, name })));
    let older = true;
    if (generations.length > 0 && r.chance(0.75)) {
      const g = r.pick(r.chance(0.5) ? generations : generations.slice(-1));
      this.restoreFrom(g);
      // 前にもっと古い世代へ戻していると、いまのデータより先に進んだ世代もある。そこで書き直したり消したりしていた件は、その姿になる
      older = this.past.has(`${g.to} ${g.name}`);
      this.past = new Set(this.before.get(`${g.to} ${g.name}`));
    } else {
      w.rebuild();
      this.past.clear();
      this.lostDisk = true;
    }
    this.rewound = true;
    this.mayForget = false;
    this.faults(['none', 'none', 'drop_request', 'drop_reply']);
    if (still) {
      const now = this.scopes();
      const over = new Set(w.app.db.all<{ at: string }>("SELECT group_id || '/' || id || ' ' || data AS at FROM versions WHERE lost = 0").map((v) => v.at));
      // 控えの、いまの版
      const stood = new Map(w.app.db.all<{ at: string; ver: string; born: number }>("SELECT group_id || '/' || id AS at, ver, born FROM items WHERE deleted = 0").map((i) => [i.at, i]));
      const removed = new Map(w.app.db.all<{ at: string; was: string | null; known: string | null }>("SELECT group_id || '/' || id AS at, was, known FROM items WHERE deleted = 1").map((i) => [i.at, i]));
      for (let i = 0; i < 20; i++) await this.sync(r.pick(this.screens));
      await this.settle();
      const after = this.live();
      // 控えのあとに「自分だけ」に戻したことは、戻る
      for (const [g, scope] of older ? groups : []) if (/^private [1-9]/.test(scope)) assert.match(this.scopes().get(g)!, /^private/, `${g} が「家族」に戻った`);
      for (const [at, data] of older ? before : []) {
        // 作り直されて「自分だけ」のまま、控えの「家族」に戻った分は、「送れなかった分」に入る（docs/design.md）
        const g = at.split('/')[0]!;
        if (groups.get(g) === 'private 0' && now.get(g)?.startsWith('family')) continue;
        // 書き直されて消え、履歴も期限で消えたあとに、長くつながらなかった端末から生き返っていた版。
        // 控えの履歴には「見て書き直された版」として残っているので、控えのとおりになる
        if (after.get(at) !== data && over.has(`${at} ${data}`)) {
          assert.ok(w.app.db.get('SELECT 1 FROM versions WHERE group_id = ? AND id = ? AND data = ?', g, at.split('/')[1]!, data), `${at} が履歴にない`);
          continue;
        }
        // 消したことが忘れられて生き返っていた版。控えに、ちょうどこの版を消した記録があれば、控えのとおり消した件になり、ゴミ箱に入る
        const [ver, mark] = [vers.get(at)!, removed.get(at)];
        if (after.get(at) === undefined && mark && (mark.was === ver || mark.known === ver)) {
          assert.ok(w.app.db.get('SELECT 1 FROM versions WHERE group_id = ? AND id = ? AND ver = ? AND trash > 0', g, at.split('/')[1]!, ver), `${at} がゴミ箱にない`);
          continue;
        }
        // 消した件に、書き直される前の版が、つながっていなかった端末から生き返っていた。控えのいまの版が、消す前の、もっと新しい版なら、
        // そちらがいまの版になる。生き返っていた版は、中身もファイルもそのまま、「同時に直して負けた版」として履歴に残る（docs/design.md）
        const [group, id] = at.split('/') as [string, string];
        const [stand, born] = [stood.get(at), borns.get(at)!];
        const cur = w.app.db.get<{ ver: string }>('SELECT ver FROM items WHERE group_id = ? AND id = ? AND deleted = 0', group, id);
        if (after.get(at) !== data && stand && cur?.ver === stand.ver && stand.born > born && this.borns.get(`${at} ${ver}`)?.has(born) && [...this.removed].some((v) => v.startsWith(`${at}/`))) {
          assert.ok(w.app.db.get('SELECT 1 FROM versions WHERE group_id = ? AND id = ? AND ver = ? AND data = ? AND lost = 1', group, id, ver, data), `${at} が履歴にない`);
          const files = w.app.db.all<{ id: string }>('SELECT id FROM uses WHERE group_id = ? AND item = ? AND ver = ? ORDER BY pos', group, id, ver).map((f) => f.id);
          assert.deepEqual(files, this.uses.get(`${group} ${JSON.parse(data) as string}`) ?? [], `${at} の履歴の版の、使うファイルが違う`);
          tally.eased++;
          continue;
        }
        assert.equal(after.get(at), data, `${at} は、だれも書いていないのに、戻すと変わった`);
      }
    }
    return kept;
  }
  scopes(): Map<string, string> {
    return new Map(this.w.app.db.all<{ id: string; scope: string; stamp: number }>('SELECT id, scope, stamp FROM groups').map((g) => [g.id, `${g.scope} ${g.stamp}`]));
  }
  /** 控えのコマンドで戻す。別の機械の、空の場所に戻すこともある */
  restoreFrom({ to, name }: { to: string; name: string }): void {
    const { r, w } = this;
    w.app.close();
    if (r.chance(0.5)) {
      this.lostDisk = true;
      const old = w.files;
      w.filesDir = `${w.file()}-files`;
      w.path = w.file();
      rmSync(old, { recursive: true });
    }
    // どこで止まっても、やり直せる
    while (r.chance(0.3)) {
      const cut = tool.restore(w.places(to), { name, die: 1 + r.int(60) });
      if (cut.error === null) break;
    }
    assert.equal(tool.finish(w.places(to)).error, null);
    assert.equal(tool.restore(w.places(to), { name }).error, null);
    w.reopen();
    this.restoredAt = w.now;
  }

  live(): Map<string, string> {
    return new Map(this.w.app.db.all<{ g: string; id: string; data: string }>('SELECT group_id AS g, id, data FROM items WHERE deleted = 0').map((i) => [`${i.g}/${i.id}`, i.data]));
  }
  /**
   * 全員の画面をそろえてから戻し、だれも書かずに同期だけをする。戻す前のいまの版は、何回戻しても、いまの版のまま。
   * （控えのあとに消した件が戻ることはあるので、増えるほうは見ない）
   */
  async checkStill(before: Map<string, string>, again: { db: string; files: string }): Promise<void> {
    const { r, w } = this;
    for (let times = r.pick([1, 2]); times > 0; times--) {
      for (let i = 0; i < 20; i++) {
        w.now += r.int(5 * MIN);
        if (r.chance(0.1)) this.reopenServer(); // 戻したあとの再起動
        await this.sync(r.pick(this.screens));
      }
      await this.settle();
      const after = this.live();
      for (const [at, data] of before) assert.equal(after.get(at), data, `${at} は、だれも書いていないのに、控えから戻すと変わった`);
      if (times === 2) this.restore(again);
    }
  }
  /** 家族がオフラインで書いたあと、持ち主が直して消し、「自分だけ」にしてから「家族」に戻す。家族の書き込みは、古い時刻で最後に届く */
  async late(between: () => void): Promise<void> {
    const { r, w } = this;
    const d = r.pick(this.screens.filter((x) => !this.online.has(x)));
    await this.sync(d);
    const theirs = (await flat(SERVICES.map((s) => d.cloud.items(s)))).filter((i) => ownerOf(i.group) !== d.person);
    if (theirs.length === 0) return;
    const { group, id } = r.pick(theirs);
    d.offline = true;
    await this.put(d, group, id);
    w.now += r.int(20 * MIN);
    const o = r.pick(this.screens.filter((x) => ownerOf(group) === x.person && !this.online.has(x)));
    await this.quietly(o, async () => {
      const ready = async () => (await this.onScreen(o, group)).has(id);
      await o.sync();
      if (r.chance(0.7) && (await ready())) await this.put(o, group, id);
      await o.sync();
      between();
      if (await ready()) await this.remove(o, group, id);
      await this.share(o, group, 'private');
      await o.sync();
      await this.share(o, group, 'family');
      await o.sync();
    });
    d.offline = false;
    await this.sync(d);
  }
  async remove(d: Device, group: string, id: string): Promise<void> {
    this.show(d, ...(await flat(SERVICES.map((x) => d.cloud.items(x, group)))).map((i) => `${i.group}/${i.id}/${String(i.data)}`));
    for (const v of this.shown.get(d.store)!) if (v.startsWith(`${group}/${id}/`)) this.removed.add(v);
    const now = await d.cloud.item(group, id);
    if (now.state === 'here' && this.r.chance(0.5)) {
      this.w.now += 11;
      await d.cloud.write((x) => x.removeIf(group, id, now.item.ver));
    } else await d.remove(group, id);
    this.replaced(d, group, id);
  }

  /** 同じデータベースのまま、サーバーを起動し直す */
  reopenServer(limits: World['limits'] = this.w.limits): void {
    this.w.limits = limits;
    this.w.restore(this.w.backup());
    // 起動し直しただけなら、届いた部分の記録は残り、端末は続きから送る
    if (this.w.app.db.get('SELECT 1 FROM parts')) tally.resumed++;
  }
  /** ファイルの置き場所も写しておく。戻すときに使うかは、そのとき決める */
  backup(): { db: string; files: string } {
    const db = this.w.backup();
    const files = `${db}-files`;
    cpSync(this.w.files, files, { recursive: true, preserveTimestamps: true });
    return { db, files };
  }
  restore({ db, files }: { db: string; files: string }): void {
    if (this.r.chance(0.5)) {
      this.lostDisk = true;
      rmSync(this.w.files, { recursive: true });
      cpSync(files, this.w.files, { recursive: true, preserveTimestamps: true });
    }
    this.w.restore(db);
    // 本番の戻すコマンド（server の room::restored）と同じく、送りかけは、はじめから送ってもらう。ディスクの送りかけは、別の時点のものかもしれない
    this.w.app.db.run('DELETE FROM parts');
  }

  // ---- ファイル ----

  /** そのファイルを使う版のどれかが、その人に見えてよいか */
  maySeeFile(person: string, id: string): boolean {
    for (const [key, ids] of this.uses) {
      const [group, token] = key.split(' ') as [string, string];
      if (ids.includes(id) && (ownerOf(group) === person || this.by.get(token) === person || this.allowed.has(token))) return true;
    }
    return false;
  }
  /** 新しいファイルと、いまの版が使っているものを混ぜる */
  async someFiles(d: Device, group: string, id: string): Promise<string[]> {
    const { r } = this;
    if (r.chance(0.6)) return [];
    const out: string[] = [];
    for (const f of (await flat(SERVICES.map((s) => d.cloud.items(s, group)))).find((i) => i.id === id)?.files ?? []) if (r.chance(0.7)) out.push(f.id);
    for (let i = r.int(3); i > 0; i--) {
      const text = `fil${this.n++}x${'.'.repeat(r.pick([0, r.int(8), r.int(40)]))}`.slice(0, r.chance(0.05) ? 0 : undefined);
      const file = await d.cloud.addFile(group, new Blob([text])).catch((e: unknown) => {
        if (e instanceof CloudError && e.code === 'device_full') return null;
        throw e;
      });
      if (file === null) continue;
      this.promise(d, group, file, text);
      out.push(file);
    }
    // 前に足しておいたもの
    for (const [id, x] of this.loose) {
      if (x.store !== d.store || x.group !== group || !r.chance(0.5)) continue;
      this.loose.delete(id);
      if (!out.includes(id)) out.push(id);
    }
    return out;
  }
  promise(d: Device, group: string, id: string, text: string): void {
    this.texts.set(id, text);
    this.promised.set(id, { store: d.store, group, id, person: d.person, at: this.w.now + d.skew });
  }
  used(d: Device, files: Iterable<string>): void {
    for (const id of files) {
      const p = this.promised.get(id);
      if (p) p.at = this.w.now + d.skew;
    }
  }
  /** 開き直すと、7日使わなかった、まだ送っていないものを片づける */
  async reopen(d: Device): Promise<void> {
    const using = await d.store.tx('readonly', async (tx) =>
      new Set([...(await tx.all('outbox')).flatMap(({ op }) => (op.kind === 'put' ? (op.files ?? []) : [])), ...(await tx.all('held')).flatMap((h) => h.files ?? [])]));
    for (const [id, p] of this.promised) {
      if (p.store !== d.store || using.has(id) || this.w.now + d.skew - p.at < 7 * DAY) continue;
      this.promised.delete(id);
      this.loose.delete(id);
    }
    await d.reopen();
  }
  /** 件を書かずに、ファイルだけを足しておく。書くまでに、ほかの操作や同期が入る */
  async addLoose(d: Device, group: string): Promise<void> {
    const text = `fil${this.n++}x`;
    const id = await d.cloud.addFile(group, new Blob([text])).catch((e: unknown) => {
      if (e instanceof CloudError && e.code === 'device_full') return null;
      throw e;
    });
    if (id === null) return;
    this.promise(d, group, id, text);
    if (!this.online.has(d)) this.loose.set(id, { store: d.store, group });
  }
  /** 続けて、付ける、外す、付け直す（別の件に移すこともある） */
  async relink(d: Device, group: string, id: string): Promise<void> {
    const all = [...this.loose].filter(([, x]) => x.store === d.store && x.group === group).map(([k]) => k);
    if (all.length === 0) return;
    const file = this.r.pick(all);
    await this.put(d, group, id, [file]);
    await this.put(d, group, id, []);
    if (this.r.chance(0.3)) id = this.make('itm', d, group);
    this.loose.delete(file);
    await this.put(d, group, id, [file]);
  }
  /** ID を返した中身は、本人が消すまで、端末かサーバーのどちらかから取り出せる。サーバーが預かったら、あとは版の決まりで見る */
  async checkPromised(): Promise<void> {
    const stores = new Map<Device['store'], Map<string, StoredFile>>();
    for (const [key, p] of this.promised) {
      if (!stores.has(p.store)) stores.set(p.store, new Map((await p.store.tx('readonly', (tx) => tx.all('files'))).map((f) => [`${f.group} ${f.id}`, f])));
      const f = stores.get(p.store)!.get(`${p.group} ${p.id}`);
      if (f?.state === 'unsent' || f?.state === 'adding') {
        const body = await p.store.bodies.get(`${f.body}#000000`);
        assert.equal(await body?.text(), this.texts.get(p.id), `${p.id} の中身が端末にない`);
        continue;
      }
      const kept = this.w.app.db.get('SELECT 1 FROM files WHERE group_id = ? AND id = ? AND person = ? AND done = 1', p.group, p.id, p.person);
      // 控えに戻した直後は、端末がまだそのことを知らない。知れば、残っているかを尋ねて、なければ送り直す
      if (!kept && f?.state === 'here' && this.rewound) continue;
      assert.ok(kept, `${p.id} が、端末にもサーバーにもない ${JSON.stringify(f ?? null)}`);
      this.promised.delete(key);
      this.loose.delete(p.id);
    }
  }
  async openSome(d: Device): Promise<void> {
    const items = (await flat(SERVICES.map((s) => d.cloud.items(s)))).filter((i) => i.files);
    if (items.length === 0) return;
    const i = this.r.pick(items);
    await this.open(d, i.group, this.r.pick(i.files!).id);
  }
  async open(d: Device, group: string, id: string): Promise<boolean> {
    try {
      const body = await d.cloud.openFile(group, id);
      assert.equal(await body.text(), this.texts.get(id));
      return true;
    } catch (e) {
      if (e instanceof CloudError && ['no_file', 'offline', 'not_found', 'unregistered', 'server'].includes(e.code)) return false;
      throw e;
    }
  }
  async stop(d: Device): Promise<void> {
    const waiting = (await d.cloud.files()).filter((f) => f.state !== 'here');
    if (waiting.length === 0) return;
    const f = this.r.pick(waiting);
    const using = async () => d.store.tx('readonly', async (tx) =>
      (await tx.all('outbox')).flatMap(({ op }) => (op.kind === 'put' && op.files?.includes(f.id) ? [String(op.data)] : [])));
    for (const t of await using()) this.mayVanish.add(t);
    this.stopped.add(f.group);
    const siblings = await d.store.tx('readonly', async (tx) =>
      (await tx.all('outbox')).flatMap(({ op }) => (op.kind === 'put' && op.group === f.group && op.files?.includes(f.id) ? op.files : [])));
    this.used(d, siblings);
    if (await d.cloud.stopFile(f.group, f.id)) {
      this.promised.delete(f.id);
      this.loose.delete(f.id);
    }
  }
  /**
   * ライブラリを通さずに、サーバーに直接尋ねる。それぞれの人が、サーバーにある全部のファイルを、まとまり、ID、ハッシュまで
   * 知っているとしても、受け取れるのは、その人の画面、履歴、ゴミ箱に出る版が使うものだけ。出る版のものは、必ず受け取れる。
   * 見えないものは、自分の件に付けることもできない
   */
  probe(): void {
    const { w } = this;
    // 作り直したあと、まだつないでいない人がいる
    if (this.screens.some((d) => !w.app.accounts.has(d.person))) return;
    const anyone = this.screens[0]!.person;
    const usage = w.call('/v1/register', null, { code: w.app.accounts.issueCode(anyone)!.code, name: 'probe' }).body as { key: string };
    const { used } = w.call('/v1/files/usage', usage.key, {}).body as { used: number };
    // 預かったものはディスクの上の大きさ、送りかけは申告した大きさ
    const whole = join(w.files, 'whole');
    const real = readdirSync(whole).reduce((sum, name) => sum + statSync(join(whole, name)).size, 0);
    const coming = w.app.db.get<{ n: number }>(
      'SELECT (SELECT coalesce(sum(size), 0) FROM files WHERE done = 0) + (SELECT coalesce(sum(size), 0) FROM strays WHERE whole = 0) AS n',
    )!.n;
    assert.equal(used, real + coming, '使っている量の数え方が、実際と違う');
    const all = w.app.db.all<{ group_id: string; id: string; hash: string; person: string }>('SELECT group_id, id, hash, person FROM files WHERE done = 1');
    if (all.length === 0) return;
    const live = w.app.db.all<{ group_id: string; id: string; ver: string }>('SELECT group_id, id, ver FROM items WHERE deleted = 0');
    const items = w.app.db.all<{ group_id: string; id: string }>('SELECT group_id, id FROM items');
    const groups = w.app.db.all<{ id: string; owner: string; scope: string }>('SELECT id, owner, scope FROM groups');
    for (const person of new Set(this.screens.map((d) => d.person))) {
      const { code } = w.app.accounts.issueCode(person)!;
      const { key } = w.call('/v1/register', null, { code, name: 'probe' }).body as { key: string };
      const mine = new Set(groups.filter((g) => g.owner === person || g.scope === 'family').map((g) => g.id));
      const seen = new Set<string>();
      for (const { group_id, id, ver } of live) {
        if (!mine.has(group_id)) continue;
        for (const f of w.app.db.all<{ id: string; hash: string }>('SELECT id, hash FROM uses WHERE group_id = ? AND item = ? AND ver = ?', group_id, id, ver)) seen.add(`${group_id} ${f.id} ${f.hash}`);
      }
      for (const { group_id: group, id } of items) {
        for (let before: number | null = null; ;) {
          const page = w.call('/v1/history', key, { group, id, before }).body as HistoryResponse;
          for (const v of page.versions) for (const f of v.files ?? []) seen.add(`${group} ${f.id} ${f.hash}`);
          if ((before = page.next) === null) break;
        }
      }
      for (const f of all) {
        const visible = seen.has(`${f.group_id} ${f.id} ${f.hash}`);
        const { status } = w.getFile(key, { group: f.group_id, id: f.id, hash: f.hash });
        assert.equal(status, visible ? 200 : 404, visible ? '見える版のファイルを受け取れない' : '見えないファイルを受け取れた');
      }
      const sent = new Set(all.filter((f) => f.person === person).map((f) => `${f.group_id} ${f.id}`));
      const others = all.filter((f) => mine.has(f.group_id) && !sent.has(`${f.group_id} ${f.id}`) && ![...seen].some((s) => s.startsWith(`${f.group_id} ${f.id} `)));
      if (others.length === 0) continue;
      const f = this.r.pick(others);
      const op: Op = {
        kind: 'put', uid: w.bytes(16).toString('hex'), group: f.group_id, id: 'probe', at: w.now, base: 0, baseVer: null, data: 0,
        scope: groups.find((g) => g.id === f.group_id)!.scope as 'private' | 'family', files: [f.id],
      };
      const { results } = w.call('/v1/sync', key, { token: null, tab: null, now: w.now, ops: [op] }).body as { results: OpResult[] };
      assert.equal(results[0]!.status, 'no_file', '見えないファイルを、自分の件に付けられた');
    }
  }
  /** 控えに記録のないファイルは、戻した日から180日だけ残る（docs/design.md の「片づける」） */
  sweep(): void {
    const { w } = this;
    if (w.now - this.restoredAt >= 180 * DAY) for (const { name } of w.app.db.all<{ name: string }>('SELECT name FROM strays WHERE whole = 1 AND till <= ?', w.now)) this.expired.add(name);
    w.app.room.sweep();
  }
  /** 期限で消えてよいものか。名前は server/src/files.rs の whole_name と同じ */
  mayExpire(u: { group: string; id: string; size: number; hash: string }): boolean {
    const people = this.w.app.db.all<{ id: string }>('SELECT id FROM people');
    return people.some((p) => this.expired.has(createHash('sha256').update([u.group, p.id, u.id, u.size, u.hash].join('\n')).digest('hex').slice(0, 32)));
  }
  /** 記録とディスクが、いつも合っている。使っている量は、上限を超えない */
  checkDisk(): void {
    const { db } = this.w.app;
    const dir = this.w.files;
    const sizes = (sub: string) => Object.fromEntries(readdirSync(join(dir, sub)).sort().map((n) => [n, statSync(join(dir, sub, n)).size]));
    const rows = db.all<{ name: string; size: number }>(
      'SELECT name, size FROM files WHERE done = 1 UNION ALL SELECT name, size FROM strays WHERE whole = 1 ORDER BY name',
    );
    assert.deepEqual(sizes('whole'), Object.fromEntries(rows.map((r) => [r.name, r.size])), '記録とディスクが違う');
    const coming = new Map(db.all<{ name: string; size: number }>('SELECT name, size FROM files WHERE done = 0 UNION ALL SELECT name, size FROM strays WHERE whole = 0').map((r) => [r.name, r.size]));
    for (const [name, size] of Object.entries(sizes('part'))) assert.ok(size <= (coming.get(name) ?? -1), '記録のない送りかけがある');
    const used = db.get<{ n: number }>('SELECT (SELECT coalesce(sum(size), 0) FROM files) + (SELECT coalesce(sum(size), 0) FROM strays) AS n')!.n;
    if (this.w.limits.limit !== undefined && !this.rewound) assert.ok(used <= this.w.limits.limit, '上限を超えた');
    assert.deepEqual(db.all('SELECT 1 FROM parts WHERE file NOT IN (SELECT n FROM files WHERE done = 0)'), []);
    assert.deepEqual(db.all('SELECT 1 FROM uses WHERE file IS NOT NULL AND file NOT IN (SELECT n FROM files WHERE done = 1)'), []);
    assert.deepEqual(db.all(`SELECT 1 FROM uses u WHERE NOT EXISTS (SELECT 1 FROM items i WHERE i.group_id = u.group_id AND i.id = u.item AND i.ver = u.ver)
      AND NOT EXISTS (SELECT 1 FROM versions v WHERE v.group_id = u.group_id AND v.id = u.item AND v.ver = u.ver)`), [], '版のない記録が残っている');
  }
  /** 全部つないだあと。見える件のファイルは、どの端末でも開けて、中身が同じ */
  async assertFiles(): Promise<void> {
    const holders = new Set<string>();
    for (const d of this.screens) {
      const groups = new Set(await d.groups());
      const [files, held] = await d.store.tx('readonly', async (tx) => [await tx.all('files'), await tx.all('held')] as const);
      for (const f of files) {
        assert.ok(!f.gone && f.state !== 'adding' && f.lost === null, `片づいていないファイルがある ${JSON.stringify(f)}`);
        const holding = held.some((h) => h.group === f.group && h.files?.includes(f.id));
        const mine = f.added && f.state === 'unsent' && !f.resend; // 自分が足して、まだ送っていないもの
        assert.ok(groups.has(f.group) || holding || mine, `見えないまとまりのファイルが端末に残っている ${JSON.stringify([d.person, f, held])}`);
        if (f.state === 'here' && groups.has(f.group)) holders.add(f.id);
      }
      const bodies = new Set(files.map((f) => f.body));
      for (const k of await d.store.bodies.keys()) assert.ok(bodies.has(k.slice(0, k.lastIndexOf('#'))), '使っていない中身が端末に残っている');
    }
    for (const d of this.screens) {
      const { fault } = d;
      d.fault = () => 'none';
      for (const i of await flat(SERVICES.map((s) => d.cloud.items(s)))) {
        assert.deepEqual((i.files ?? []).map((f) => f.id), this.uses.get(`${i.group} ${String(i.data)}`) ?? [], '件の使うファイルが違う');
        for (const f of i.files ?? []) {
          const row = this.w.app.db.get<{ group: string; id: string; size: number; hash: string }>('SELECT group_id AS "group", id, size, hash FROM uses WHERE group_id = ? AND id = ? AND file IS NULL', i.group, f.id);
          if (f.missing) assert.ok((this.lostDisk || (row !== undefined && this.mayExpire(row))) && !holders.has(f.id), `${f.id} の中身を持つ端末があるのに、サーバーにない`);
          else assert.ok(await this.open(d, i.group, f.id), `${f.id} を開けない`);
        }
      }
      d.fault = fault;
    }
    // 履歴とゴミ箱の版のファイルも、預かったなら取り出せる（中身がないのは、置き場所ごと戻したときと、戻してから180日たったものだけ）
    const missing = this.w.app.db.all<{ group: string; id: string; size: number; hash: string }>('SELECT group_id AS "group", id, size, hash FROM uses WHERE file IS NULL');
    if (!this.lostDisk) assert.deepEqual(missing.filter((u) => !this.mayExpire(u)), []);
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
    for (const v of this.dropped.get(key) ?? []) if (v.startsWith(`${group}/`)) this.dropped.get(key)!.delete(v);
  }
  /** その件の、いままでに画面に出た中身を、押した画面から外す。now は、いま書いた中身 */
  replaced(d: Device, group: string, id: string, now?: string): void {
    const gone = this.dropped.get(d.store) ?? new Set();
    this.dropped.set(d.store, gone);
    for (const v of this.shown.get(d.store) ?? []) if (v.startsWith(`${group}/${id}/`)) gone.add(v);
    if (now !== undefined) gone.delete(`${group}/${id}/${now}`);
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
    const { db } = this.w.app;
    const touched = [...new Map(body.ops.flatMap((op) => (op.kind === 'put' || op.kind === 'delete' ? [[`${op.group}/${op.id}`, op] as const] : [])))];
    const uids = new Set(body.ops.map((op) => op.uid));
    const losers = new Set<string>();
    const before = new Map<string, { family: boolean; seq: number | undefined; screen: Set<string> }>();
    for (const op of body.ops) {
      if (!before.has(op.group)) before.set(op.group, { family: false, seq: undefined, screen: await this.onScreen(d, op.group) });
    }
    for (const [g, b] of before) {
      b.family = isFamily(g);
      b.seq = now(g)?.seq;
    }
    const stood = new Map(touched.map(([at, op]) => [at, db.get<{ ver: string; since: number }>(
      'SELECT ver, CASE recovered WHEN 1 THEN rev ELSE born END AS since FROM items WHERE group_id = ? AND id = ? AND deleted = 0', op.group, op.id)]));
    for (const [at, op] of touched) for (const v of db.all<{ ver: string }>('SELECT ver FROM versions WHERE group_id = ? AND id = ? AND lost = 1', op.group, op.id)) losers.add(`${at} ${v.ver}`);
    return (reply) => {
      const results = (reply as { results?: OpResult[] }).results;
      if (!results) return;
      // 番号が付くのは、書いた版が入ったときと、負けて履歴にあった版が、消されていまの版に戻ったときだけ。送り直しでは覚えない
      for (const [at, op] of touched) {
        const i = db.get<{ ver: string; born: number }>('SELECT ver, born FROM items WHERE group_id = ? AND id = ? AND deleted = 0', op.group, op.id);
        const key = `${at} ${i?.ver}`;
        if (i && ((uids.has(i.ver) && !this.borns.has(key)) || (op.kind === 'delete' && losers.has(key)))) this.borns.set(key, (this.borns.get(key) ?? new Set()).add(i.born));
      }
      body.ops.forEach((op, i) => {
        // 断りすぎない。断るのは、押した画面になかった中身が本当にあるときだけ（控えから戻したあとは、それだけで断ることがある）。
        // 断った返事が届かず、同じ共有がもう一度来たら、前と同じ結果を返すだけなので見ない。
        // ここで例外を投げると、端末には「つながらない」と見えてしまうので、記録しておいて、あとで調べる
        if (op.kind === 'share' && results[i]?.status === 'unseen' && !this.rewound && !this.refused.has(op.uid) && !this.stopped.has(op.group)) {
          this.refused.add(op.uid);
          const atPress = this.pressed.get(d.store)?.get(op.group) ?? new Set();
          const live = this.w.app.db.all<{ id: string; data: string }>('SELECT id, data FROM items WHERE group_id = ? AND deleted = 0', op.group);
          const seen = (v: string) => atPress.has(v) && before.get(op.group)!.screen.has(v);
          const dropped = (x: { id: string; data: string }) => this.dropped.get(d.store)?.has(`${op.group}/${x.id}/${JSON.parse(x.data) as string}`);
          if (live.every((x) => seen(JSON.parse(x.data) as string) && !dropped(x))) this.tooStrict.push(op.uid);
        }
        if (results[i] && results[i].status !== 'no_file') this.inOrder(d, op);
        if (results[i]?.status !== 'ok') return;
        if (op.kind === 'delete' && this.rewound) {
          const at = `${op.group}/${op.id}` as const;
          const cur = stood.get(at);
          this.removedLater.set(op.uid, { at, rev: op.base, ver: op.baseVer, stood: [...(this.removedLater.get(op.uid)?.stood ?? []), ...(cur ? [cur] : [])] });
        }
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
  /** 同じ端末が同じ件に書いた変更は、書いた順にしか入らない */
  inOrder(d: Device, op: Op): void {
    if (this.rewound || this.online.has(d) || (op.kind !== 'put' && op.kind !== 'delete')) return;
    if (!this.applied.has(d.store)) this.applied.set(d.store, { uids: new Set(), last: new Map() });
    const { uids, last } = this.applied.get(d.store)!;
    if (uids.has(op.uid)) return;
    uids.add(op.uid);
    const key = `${op.group}/${op.id}`;
    if (op.at < (last.get(key) ?? -Infinity)) this.outOfOrder.push(op.uid);
    else last.set(key, op.at);
  }
  checkReplies(probe = true): void {
    assert.deepEqual(this.outOfOrder, [], '同じ件の変更が、書いた順と違う順で入った');
    assert.deepEqual(this.tooStrict, [], '押した画面にある中身だけなのに、共有を断った');
    this.checkDisk();
    if (probe) this.probe();
    const secrets = this.w.app.db.all<{ secret: string }>('SELECT secret FROM people WHERE secret IS NOT NULL').map((p) => p.secret);
    for (const { person, path, text: raw } of this.w.replies.splice(0)) {
      for (const s of secrets) assert.ok(!raw.includes(s), `人の秘密が ${path} の返事に出た`);
      this.summary.update(raw);
      const text = raw.replace(SIGNATURE, '$1');
      const made = (v: string) => this.inGroups.has(v);
      const mine = (v: string) => this.by.get(v) === person || [...this.inGroups.get(v)!].some((g) => ownerOf(g) === person);
      for (const v of [...(text.match(TOKEN) ?? []), ...(text.match(ITEM) ?? [])].filter(made)) assert.ok(this.allowed.has(v) || mine(v), `${path}: ${v} が漏れた`);
      for (const f of (text.match(/[0-9a-f]{32}/g) ?? []).filter((v) => this.texts.has(v))) assert.ok(this.maySeeFile(person, f), `${path}: ファイルの ID が漏れた`);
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
  async put(d: Device, group: string, id: string, given?: string[]): Promise<void> {
    const waiting = async () =>
      d.store.tx('readonly', async (tx) => (await tx.all('outbox')).flatMap(({ op }) => (op.kind === 'put' ? [String(op.data)] : [])));
    const before = await waiting();
    const token = this.make('tok', d, group);
    this.mayVanish.add(token);
    const files = given ?? (await this.someFiles(d, group, id));
    this.uses.set(`${group} ${token}`, files);
    // 「家族」で作ろうとして失敗し、送り直した場合は、作ったときに ID が分からず、まだ記録していない
    const views = await flat(SERVICES.map((s) => d.cloud.groups(s)));
    if (!this.pressed.get(d.store)?.has(group) && views.some((v) => v.group === group && v.scope === 'family')) this.press(d, group, new Set());
    this.wrote(d, group, id, token);
    this.w.now += 11;
    const now = await d.cloud.item(group, id);
    const seen = now.state === 'here' ? now.item.ver : null;
    if (this.r.chance(0.3)) {
      // 見ていた版と違えば、何も書かない
      await assert.rejects(d.cloud.write((x) => { x.put(group, id, token, files); x.removeIf(group, `${id}-`, 'x'); }), { code: 'changed' });
      await d.cloud.write((x) => x.putIf(group, id, token, seen, files));
    } else await d.cloud.write((x) => x.put(group, id, token, files));
    this.show(d, `${group}/${id}/${token}`);
    this.replaced(d, group, id, token);
    this.mayVanish.delete(token); // ここまで来たら「書けた」と返している
    const after = new Set(await waiting());
    this.used(d, files);
    for (const t of before) {
      if (after.has(t)) continue;
      this.mayVanish.add(t); // 60秒以内の書き直しで、まとめられた
      this.used(d, this.uses.get(`${group} ${t}`) ?? []);
    }
  }
  async share(d: Device, group: string, scope: 'private' | 'family'): Promise<void> {
    if (scope === 'family') this.press(d, group, await this.onScreen(d, group));
    await d.share(group, scope);
    if (scope === 'private') this.pressed.get(d.store)?.delete(group);
  }
  async sync(d: Device): Promise<void> {
    if ((await d.cloud.sync()) !== 'unregistered') {
      if (this.r.chance(0.6)) await d.cloud.sendFiles();
      return;
    }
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
    // 「消した印を見た」と言うのは、だれかが消した件だけ。見えなくなっただけのものを、消えたと言わない
    const old = [...(this.shown.get(d.store) ?? [])];
    if (old.length > 0) {
      const [group, id] = r.pick(old).split('/') as [string, string];
      const got = await d.cloud.item(group, id);
      if (got.state === 'removed') assert.ok([...this.removed].some((v) => v.startsWith(`${group}/${id}/`)), `${group}/${id} は、だれも消していない`);
      assert.equal(got.state === 'here', items.some((i) => i.group === group && i.id === id));
    }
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
      await this.remove(d, i.group, i.id);
    } else if (roll < 64 && g.mine) {
      await this.share(d, g.group, g.scope === 'family' ? 'private' : 'family');
    } else if (roll < 66) {
      const [group] = await d.cloud.blockedShares();
      if (group && views.some((v) => v.group === group && v.scope === 'private')) await this.share(d, group, 'family');
    } else if (roll < 69) {
      if (!this.online.has(d)) await this.reopen(d);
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
    } else if (roll < 85 && this.r.chance(0.7)) {
      await (this.r.chance(0.8) ? this.openSome(d) : this.stop(d));
    } else if (roll < 86) {
      const i = r.chance(0.5) && items.length > 0 ? r.pick(items) : null;
      if (r.chance(0.5)) await this.addLoose(d, i?.group ?? g.group);
      else await this.relink(d, i?.group ?? g.group, i?.id ?? this.make('itm', d, g.group));
    } else if (roll < 87) {
      this.reopenServer();
    } else if (this.opts.longGaps && roll < 89) {
      w.now += r.int(45) * DAY;
      this.sweep();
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
    if ((h.reason === 'scope_changed' || h.reason === 'no_file') && at) {
      this.wrote(d, h.group, h.id, token);
      this.used(d, h.files ?? []);
      await this.resend(token, () => d.cloud.resendHeld(h.k, at.scope));
    } else if (h.reason === 'not_found') {
      // 同期の途中のいろいろな時点で押す
      const syncing = this.r.chance(0.6) && !this.online.has(d) ? d.cloud.sync() : null;
      for (let i = syncing ? this.r.int(40) : 0; i > 0; i--) await null;
      const kept: string[] = [];
      await this.resend(token, async () => {
        const fresh = await d.cloud.saveHeldAsNew(h.k, (data, ids) => {
          for (const [from, to] of ids) {
            if (to === null) continue;
            this.promise(d, '', to, this.texts.get(from)!);
            kept.push(to);
          }
          return data;
        });
        this.uses.set(`${fresh} ${token}`, kept);
        for (const id of kept) this.promised.set(id, { ...this.promised.get(id)!, group: fresh });
        // 元のまとまりの分は、入れ直したので消えてよい
        for (const id of h.files ?? []) this.promised.delete(id);
        this.groups.push(fresh);
        for (const v of [token, h.id]) this.inGroups.get(v)!.add(fresh);
      }).catch((e: unknown) => {
        for (const id of kept) this.promised.delete(id);
        throw e;
      }).finally(() => syncing);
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
    for (const all of [this.promised, this.loose]) for (const [id, x] of all) if (x.store === d.store) all.delete(id);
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
        this.checkReplies(i % 5 === 0);
        await this.checkPromised();
      }
      d.offline = false;
    }
  }
  async settle(): Promise<void> {
    const faults = this.screens.map((d) => d.fault);
    for (const d of this.screens) d.fault = () => 'none';
    if (this.w.limits.limit !== undefined) this.reopenServer({}); // 場所を足した
    for (let i = 0; i < 4; i++) {
      for (const d of this.screens) {
        await this.sync(d);
        assert.equal(await d.cloud.sendFiles(), 'ok');
      }
    }
    this.checkReplies();
    await this.checkPromised();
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
      const extra = (this.opts.rewind || this.opts.backup ? this.resent : this.unsure).get(t) ?? 0;
      assert.ok(c <= 1 + extra, `${t} が ${c} つある（本人が送り直したのは ${extra} 回）`);
    }

    // 消えている件は、その中身が画面に出たことのある人が消したものだけ。
    // 「書けていない」と返したが届いていた分は、画面にないまま、同じ画面の削除で消えることがある
    // 控えから戻したときは、失われた新しい版を画面で見て消した操作が、残っていた古い版に効くこともある。
    // 認めるのは、消えた版がゴミ箱にあるときだけ。消した人が見ていない、あとから書かれた版は、認めない
    for (const x of db.all<{ g: string; id: string; data: string; by: string; ver: string; trash: number }>(
      `SELECT i.group_id AS g, i.id, i.ver AS by, v.data, v.ver, v.trash
         FROM items i JOIN versions v ON v.group_id = i.group_id AND v.id = i.id AND v.ver = i.was WHERE i.deleted = 1`,
    )) {
      const data = JSON.parse(x.data) as string;
      const press = this.removedLater.get(x.by);
      const sawNewer = press?.at === `${x.g}/${x.id}` && press.ver !== x.ver && press.stood.some((s) => s.ver === x.ver && press.rev >= s.since) && x.trash > 0;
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

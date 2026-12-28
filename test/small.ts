import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { copyFileSync } from 'node:fs';
import { MemoryStore, type Store, TABLES, type Table, type Tx } from '../src/client/store.ts';
import { Device, World, random, testing } from './harness.ts';
import { RustSnapStore } from './rust-client.ts';
import { Server } from './testkit.ts';

/**
 * 小さな場面を、手順の短いものから全部調べる。1つのまとまりの1つの件に、2〜3台の端末が、書く、消す、同期する、
 * 共有を切り替える、控えを取る、控えに戻す、控えなしで作り直す、を好きな順でする。どの手順のあとからでも、全部の端末をつなげば、あるべき姿になる。
 *
 * 端末もサーバーも本物を動かす。番号、時刻、ID の値だけが違い、順番と等しさが同じ状態は、同じ状態として1回だけ調べる。
 */
export interface SmallOptions {
  devices: readonly Name[];
  /** 控えたときの件。「遅れ」は、控えにある版より先に書いた変更が、最後の端末に送られないまま残っている */
  start: 'なし' | 'あり' | '印' | '遅れ';
  scope: 'private' | 'family';
  steps: number;
  /** 控えなしの作り直しも、手順に入れる */
  rebuild?: boolean;
  /** ID と鍵を作る種。同じ種なら、通り数も手数も、いつも同じになる。端末の版が違っても同じ */
  seed?: number;
  /** 終わる時刻。過ぎたら、そこまでの数を返す */
  until?: number;
}
export type Name = 'phone' | 'mac' | 'other';
/** 「！」は、すぐに送る。付いていなければ、つながらないまま手元に残す */
export type Step = `${Name}:${'書く' | '消す' | '書く！' | '消す！' | '同期' | '自分だけ' | '家族'}` | '控え' | '戻す' | '作り直す';

type Value = string | number | null;
type Rows = Record<string, Value[][]>;
type Tables = Record<Table, Map<string | number, unknown>>;

/** 中身を、丸ごと取り出したり差し替えたりできる置き場所。入れた値は、あとから変えない */
class SnapStore implements Store {
  tables: Tables = SnapStore.empty();
  readonly bodies = new MemoryStore().bodies;
  #queue: Promise<unknown> = Promise.resolve();
  static empty(): Tables {
    return Object.fromEntries(TABLES.map((t) => [t, new Map()])) as unknown as Tables;
  }
  tx<T>(_mode: 'readonly' | 'readwrite', fn: (tx: Tx) => Promise<T>): Promise<T> {
    const run = this.#queue.then(async () => {
      const before = this.tables;
      this.tables = Object.fromEntries(TABLES.map((t) => [t, new Map(before[t])])) as unknown as Tables;
      const all = (t: Table) => [...this.tables[t].entries()].sort(([a], [b]) => (a < b ? -1 : 1)).map(([, v]) => structuredClone(v));
      try {
        return await fn({
          get: async (t, k) => structuredClone(this.tables[t].get(k)) as never,
          all: async (t) => all(t) as never,
          itemsOf: async (group) => all('items').filter((i) => (i as { group: string }).group === group) as never,
          put: (t, v) => void this.tables[t].set(v.k, structuredClone(v)),
          del: (t, k) => void this.tables[t].delete(k),
        });
      } catch (e) {
        this.tables = before;
        throw e;
      }
    });
    this.#queue = run.catch(() => undefined);
    return run;
  }
  close(): void {}
}

/** 試験の側だけが知っていること */
interface Truth {
  /** 中身 → その中身を書いたとき、画面にあった中身と、その前の中身の全部 */
  before: Map<string, readonly string[]>;
  /** 画面で見て消した中身。見て消したことで一緒に消えた、残っていた前の中身も */
  removed: Set<string>;
  /** 家族が書いた中身 */
  byFamily: Set<string>;
  /** 家族に見えてよい中身 */
  allowed: Set<string>;
  /**
   * 「前の版 書き直した版」の組。書き直した版が控えから戻して失われていた間に、別の版が消されて、前の版がいまの版に戻った。
   * サーバーは、2つのつながりを知らず、消したほうが後なので、前の版が残ってよい。書き直した版を、さらに書き直した版も同じ
   */
  back: Set<string>;
  /**
   * 「負けた版 勝った版」の組。サーバーで、勝った版がいまの版になり、負けた版が履歴に入っていたことがある。
   * そのあと控えに戻って、負けた版だけがいまの版として残っていても、勝った版を見て消せば、戻さなかったときと同じく、件は消える
   */
  beaten: Set<string>;
  /** 送っていない削除の uid → 押した画面にあった中身 */
  pressed: Map<string, string>;
}
interface State {
  /** いま動いているサーバー（#apps の名前）と、そこまでに戻したり作り直したりした回数 */
  app: string;
  turn: number;
  /** 控えに戻した回数 */
  restored: number;
  rows: Rows;
  /** 控えたときの表の中身 */
  backup: Rows | null;
  stores: Tables[];
  truth: Truth;
}
const copy = (t: Truth): Truth => ({ before: new Map(t.before), removed: new Set(t.removed), byFamily: new Set(t.byFamily), allowed: new Set(t.allowed), back: new Set(t.back), beaten: new Set(t.beaten), pressed: new Map(t.pressed) });

interface Item { data: unknown; deleted: boolean | number; ver: string; was: string | null }
interface Pending { op: { kind: string; uid: string; data?: unknown } }

export class Small {
  readonly #w: World;
  readonly #o: SmallOptions;
  #devices: Device[] = [];
  #stores: (SnapStore | RustSnapStore)[] = [];
  #group = '';
  #columns: Record<string, string[]> = {};
  #state!: State;
  /** 控えから起動し直したサーバー。毎回起動すると遅いので、世代と中身を入れ直して、何度も使う */
  readonly #apps = new Map<string, { app: Server; boot: string; rows: Rows }>();
  /** 使い回すサーバーの元にする控えと、その中身。サーバーの目印ごと */
  readonly #bases = new Map<string, { file: string; rows: Rows }>();
  /** 世代の名前 → それを始めたサーバーの目印 */
  readonly #boots = new Map<string, string>();
  #texts = 0;
  /** 調べ終えた状態 */
  readonly #checked = new Set<string>();
  readonly #level = new Set<string>();
  /** 状態 → 着いたときの、残りの手数と、控えに戻した回数（2回以上は2） */
  readonly #reached = new Map<string, [left: number, restored: number][]>();
  /** 2回以上戻したあとなので認めた場面のある状態。戻した回数が少ない手順で着いたら、もう一度調べる */
  readonly #leaned = new Set<string>();
  /** 「前の版が残ってよい」を、間に同時の書き込みが入った場面にも広げて認めた回数 */
  eased = 0;
  transitions = 0;

  private constructor(o: SmallOptions) {
    this.#w = new World(o.seed === undefined ? null : random(o.seed));
    this.#o = o;
  }
  static async open(o: SmallOptions): Promise<Small> {
    const s = new Small(o);
    await s.#setup();
    return s;
  }
  get states(): number {
    return this.#checked.size;
  }

  async #setup(): Promise<void> {
    const w = this.#w;
    const [one, two] = [w.person('one'), w.person('two')];
    for (const name of this.#o.devices) {
      // 混ぜるときは、1台おきに Rust 版にする
      const rust = testing.client === 'rust' || (testing.client === 'mix' && this.#stores.length % 2 === 0);
      const store = rust ? new RustSnapStore() : new SnapStore();
      this.#stores.push(store);
      this.#devices.push(await w.device(name === 'other' ? two : one, { store }));
    }
    const phone = this.#devices[0]!;
    this.#group = await phone.create('notes', this.#o.scope);
    for (const { name } of w.app.db.all<{ name: string }>("SELECT name FROM sqlite_master WHERE type = 'table'")) {
      this.#columns[name] = w.app.db.all<{ name: string }>(`SELECT name FROM pragma_table_info('${name}')`).map((c) => c.name);
    }
    w.app.db.exec('PRAGMA foreign_keys = OFF');
    // 控えから戻したサーバーは、ほかのサーバーのデータを持つ端末も受け入れる。起動の写しを簡単にするため、はじめから入れておく
    w.app.db.exec("INSERT INTO meta VALUES ('moved', 1)");
    this.#apps.set('', { app: w.app, boot: '', rows: {} });
    this.#state = { app: '', turn: 0, restored: 0, rows: {}, backup: null, stores: this.#stores.map((s) => s.tables), truth: { before: new Map(), removed: new Set(), byFamily: new Set(), allowed: new Set(), back: new Set(), beaten: new Set(), pressed: new Map() } };
    this.#keepBase();
    // はじめは、全部の端末がそろっていて、控えがある
    await this.#settle([...this.#devices.keys()]);
    if (this.#o.start === '遅れ') await this.#do(`${this.#o.devices.at(-1)!}:書く`);
    if (this.#o.start !== 'なし') await this.#do('phone:書く！');
    if (this.#o.start === '印') await this.#do('phone:消す！');
    await this.#settle([...this.#devices.keys()].slice(0, this.#o.start === '遅れ' ? -1 : undefined));
    await this.#do('控え');
  }
  end(): void {
    for (const { app } of this.#apps.values()) if (app !== this.#w.app) app.close();
    for (const d of this.#devices) d.cloud.close();
    for (const s of this.#stores) s.close();
    this.#w.end();
  }

  // ---- 状態を取り出し、入れ直す ----

  #dump(): Rows {
    const parts = Object.entries(this.#columns).map(([t, c]) => `'${t}', (SELECT json_group_array(json_array(${c.join()})) FROM ${t})`);
    // 番号は 2^53 より小さい
    const { v } = this.#w.app.db.get<{ v: string }>(`SELECT json_object(${parts.join()}) AS v`)!;
    return Object.fromEntries(Object.entries(JSON.parse(v) as Record<string, string | Value[][]>).map(([t, r]) => [t, typeof r === 'string' ? (JSON.parse(r) as Value[][]) : r]));
  }
  #load(s: State): void {
    this.#state = { ...s, truth: copy(s.truth) };
    this.#stores.forEach((store, i) => (store.tables = s.stores[i]!));
    const at = this.#apps.get(s.app)!;
    this.#w.app = at.app;
    if (at.rows === s.rows) return;
    const quote = (v: Value) => (v === null ? 'NULL' : typeof v === 'number' ? String(v) : `'${v.replaceAll("'", "''")}'`);
    const changed = Object.entries(s.rows).filter(([t, rows]) => JSON.stringify(at.rows[t]) !== JSON.stringify(rows));
    at.app.db.exec(`BEGIN; ${changed.map(([t, rows]) =>
      `DELETE FROM ${t}; ${rows.length > 0 ? `INSERT INTO ${t} VALUES ${rows.map((r) => `(${r.map(quote).join()})`).join()};` : ''}`).join('')} COMMIT;`);
    at.rows = s.rows;
  }
  #save(server: boolean): State {
    if (server) this.#state.rows = this.#dump();
    this.#apps.get(this.#state.app)!.rows = this.#state.rows;
    this.#state = { ...this.#state, stores: this.#stores.map((s) => s.tables) };
    return this.#state;
  }

  /**
   * 状態の、値によらない姿。番号と時刻は大きさの順、ID と中身は出てきた順に置き換える。
   * これから先の動きが変わらないものは、含めない（受け取り済みの変更の記録、だれも指していない世代、項目の並び順など）
   */
  #shape(s: State): string {
    const numbers = new Set<number>();
    const times = new Set<number>();
    const seqs = new Set(['rev', 'seq', 'born', 'base', 'from_seq', 'to_seq', 'value']);
    const clocks = new Set(['stamp', 'at', 'since', 'wroteAt']);
    const n = (v: number): string => (numbers.add(v), `#${v}#`);
    const t = (v: number): string => (times.add(v), `@${v}@`);
    const token = (v: string): string => {
      const [boot, seq, high, floor, device] = v.split(':');
      return `$${this.#boots.get(boot!)}$$${boot}$${n(Number(seq))}${n(Number(high))}${n(Number(floor))}$${device}$`;
    };
    const plain = (v: unknown): v is boolean | null | undefined => v === null || v === undefined || typeof v === 'boolean';
    const value = (name: string, v: unknown): unknown => {
      if (Array.isArray(v)) return v.map((x) => value('', x));
      if (plain(v)) return v ?? null;
      if (typeof v === 'number') return seqs.has(name) ? n(v) : clocks.has(name) ? t(v) : v;
      if (typeof v === 'object') return Object.entries(v).filter(([k]) => !['mark', 'sweep', 'n'].includes(k)).sort(([a], [b]) => (a < b ? -1 : 1)).map(([k, x]) => [k, value(k, x)]);
      if (name === 'seen' || name === 'token') return token(String(v));
      return ['kind', 'scope', 'service', 'reason', 'status', 'id'].includes(name) ? v : `$${String(v).replaceAll('"', '')}$`;
    };
    const waiting = new Set(s.stores.flatMap((x) => [...x.outbox.values()].map((p) => (p as Pending).op.uid)));
    const server = (rows: Rows) => {
      const read = (table: string) => this.#read(table, rows);
      return [
        ...['meta', 'groups', 'items', 'seen'].map((x) => read(x).map((r) => value('', r))),
        read('versions').map(({ kept_at: _k, n: _n, ...r }) => value('', r)),
        read('ops').filter((r) => waiting.has(r['uid'] as string)).map((r) => value('', { device: r['device'], uid: r['uid'], status: r['status'] })).sort(),
      ];
    };
    // 作り直すと、登録、人、サーバーの目印が変わる
    const signed = (x: Tables) => new Set([(x.meta.get('token') as { v: string | null } | undefined)?.v, ...[...x.outbox.values()].map((p) => (p as { op: { seen?: string } }).op.seen)].map((t) => this.#boots.get(String(t).split(':')[0]!)));
    const people = (rows: Rows) => {
      const read = (table: string) => this.#read(table, rows);
      return [
        `$${this.#boots.get(String(rows['boots']![0]![0]))}$`,
        read('people').map((r) => [r['id'] === this.#devices[0]!.person, r['waiting']]).sort(),
        s.stores.map((x) => {
          const me = (x.meta.get('me') as { v: { device: string } }).v;
          return [`$${me.device}$`, read('devices').find((d) => d['id'] === me.device)?.['moved'] ?? null];
        }),
      ];
    };
    const past = s.stores.map((x) => {
      const me = (x.meta.get('me') as { v: { server: string; past?: string[] } }).v;
      return [me.server, ...(me.past ?? [])].filter((id) => signed(x).has(id)).map((id) => `$${id}$`);
    });
    const boots = (rows: Rows) => rows['boots']!.map(([id, from, to]) => ({ id: id as string, from: from as number, to: to as number | null })).sort((a, b) => a.from - b.from);
    const body = [
      s.stores.map((x) => (['groups', 'items', 'outbox', 'held', 'meta'] as const).map((table) =>
        [...x[table].entries()].sort(([a], [b]) => (a < b ? -1 : 1)).filter(([k]) => !['n', 'mark', 'sweep', 'me'].includes(String(k)))
          .map(([k, v]) => (table === 'meta' ? value(String(k), (v as { v: unknown }).v) : value('', { ...(v as object), k: null }))))),
      // どちらのタブの mark も、いまの受け取りの回と同じかどうかだけが効く
      s.stores.map((x) => [...x.groups.values(), ...x.items.values()].map((v) => (v as { mark: number }).mark === (x.meta.get('mark') as { v: number } | undefined)?.v)),
      server(s.rows),
      s.backup && server(s.backup),
      people(s.rows), s.backup && people(s.backup), past,
    ];
    let text = JSON.stringify(body);
    // 世代は、出てきた番号か印が指すものだけ
    const ranges = (rows: Rows) => boots(rows).filter((b) => text.includes(`$${b.id}$`) || [...numbers].some((x) => x >= b.from && x <= (b.to ?? Infinity)));
    const known = [s.rows, ...(s.backup ? [s.backup] : [])].map((rows) => ranges(rows).map((b) => [`$${b.id}$`, b.from, b.to]));
    text += JSON.stringify(known.map((list) => list.map(([id, from, to]) => [id, n(from as number), to === null ? null : n(to as number)])));
    const alive = [...s.truth.before.keys()].filter((x) => text.includes(`$${x}$`));
    const facts = alive.map((x) => [`$${x}$`, s.truth.before.get(x)!.filter((y) => alive.includes(y)).map((y) => `$${y}$`), s.truth.removed.has(x), s.truth.byFamily.has(x), s.truth.allowed.has(x), alive.filter((y) => s.truth.back.has(`${x} ${y}`)).map((y) => `$${y}$`), alive.filter((y) => s.truth.beaten.has(`${x} ${y}`)).map((y) => `$${y}$`)]);
    const pressed = [...s.truth.pressed].filter(([uid]) => waiting.has(uid)).map(([uid, x]) => [`$${uid}$`, `$${x}$`]);
    const ids = new Map<string, number>();
    const place = (all: Set<number>) => new Map([...all].sort((a, b) => a - b).map((v, i) => [String(v), i]));
    const [p, q] = [place(numbers), place(times)];
    const rename = (x: string) =>
      x.replace(/\$([^$"]*)\$/g, (_, v: string) => `$${ids.get(v) ?? (ids.set(v, ids.size), ids.size - 1)}`)
        .replace(/#(\d+)#/g, (_, v: string) => `#${p.get(v)}`).replace(/@(\d+)@/g, (_, v: string) => `@${q.get(v)}`);
    const main = rename(text);
    // 中身ごとの事実は、置き換えたあとの名前で並べる
    return createHash('sha256').update(main).update(JSON.stringify(facts.map((f) => rename(JSON.stringify(f))).sort())).update(JSON.stringify(pressed.map((f) => rename(JSON.stringify(f))).sort())).digest('base64');
  }

  /**
   * 控えに戻して起動し直す。サーバーの起動（room.rs の Room::open）は、いまの世代を閉じて、時刻から番号が始まる世代を足すだけ。
   * 1回目だけ本当に起動し、あとは同じ世代の名前で、表の中身だけを入れ直す
   */
  #restart(): State {
    return this.#start(this.#boots.get(String(this.#state.backup!['boots']![0]![0]))!, this.#state.backup!);
  }
  /** 控えなしで、空のサーバーを作り直す。端末の登録はなくなり、次の同期で登録し直す */
  #rebuild(): State {
    return this.#start(null, null);
  }
  /** id は、控えのサーバーの目印。null なら、新しいサーバー */
  #start(id: string | null, backup: Rows | null): State {
    const w = this.#w;
    const turn = this.#state.turn + 1;
    const key = `${turn}/${id}`;
    w.now += 1000;
    if (!this.#apps.has(key)) {
      const file = w.file();
      const base = id === null ? null : this.#bases.get(id)!;
      if (base) copyFileSync(base.file, file);
      const app = new Server(file, w, { files: `${w.dir}/files` });
      if (!base) app.db.exec("INSERT INTO meta VALUES ('moved', 1)");
      app.db.exec('PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF');
      w.app = app;
      const rows = this.#dump();
      const boot = String(rows['boots']!.find(([, , to]) => to === null)![0]);
      this.#apps.set(key, { app, boot, rows });
      this.#boots.set(boot, app.id);
      if (base) assert.deepEqual({ ...rows, boots: [...rows['boots']!].sort() }, this.#reborn(base.rows, boot, w.now * 1000), '起動のしかたが、試験の写しと違う');
      else this.#keepBase();
    }
    const { app, boot } = this.#apps.get(key)!;
    const from = w.now * 1000;
    const rows = backup ? this.#reborn(backup, boot, from) : { ...this.#bases.get(app.id)!.rows, meta: [['moved', 1], ['seq', from]], boots: [[boot, from, null]] };
    this.#load({ ...this.#state, app: key, turn, restored: this.#state.restored + (backup ? 1 : 0), rows, stores: this.#stores.map((s) => s.tables) });
    return this.#state;
  }
  /** いまのサーバーを、同じ目印のサーバーを起動するときの元にする */
  #keepBase(): void {
    const w = this.#w;
    const rows = this.#dump();
    this.#bases.set(w.app.id, { file: w.backup(), rows });
    for (const [boot] of rows['boots']!) this.#boots.set(String(boot), w.app.id);
  }
  #reborn(rows: Rows, boot: string, from: number): Rows {
    const last = rows['meta']!.find(([key]) => key === 'seq')![1]!;
    return {
      ...rows,
      meta: rows['meta']!.map(([key, v]) => [key!, key === 'seq' ? from : v!]),
      boots: [...rows['boots']!.map(([id, first, to]) => [id!, first!, to ?? last]), [boot, from, null]].sort() as Value[][],
    };
  }

  // ---- 手順 ----

  #steps(s: State): Step[] {
    const out: Step[] = [];
    this.#o.devices.forEach((name, i) => {
      const [g] = [...s.stores[i]!.groups.values()] as { scope: string }[];
      const waiting = s.stores[i]!.outbox.size > 0;
      if (g || waiting) {
        out.push(`${name}:書く`, `${name}:書く！`);
        if (this.#screen(s.stores[i]!) !== undefined) out.push(`${name}:消す`, `${name}:消す！`);
      }
      if (name === 'phone') out.push('phone:自分だけ', 'phone:家族');
      out.push(`${name}:同期`);
    });
    if (s.rows !== s.backup) out.push('控え');
    if (s.backup) out.push('戻す');
    if (this.#o.rebuild) out.push('作り直す');
    return out;
  }
  /** 画面にある中身。送っていない変更も重ねる */
  #screen(x: Tables): string | undefined {
    const [item] = [...x.items.values()] as Item[];
    let now = item && !item.deleted ? String(item.data) : undefined;
    for (const p of [...x.outbox.entries()].sort(([a], [b]) => (a as number) - (b as number))) {
      const { op } = p[1] as Pending;
      if (op.kind === 'put') now = String(op.data);
      if (op.kind === 'delete') now = undefined;
    }
    return now;
  }
  async #do(step: Step): Promise<State> {
    this.transitions++;
    if (step === '控え') {
      const s = this.#save(false);
      return (this.#state = { ...s, backup: s.rows });
    }
    if (step === '戻す') return this.#restart();
    if (step === '作り直す') return this.#rebuild();
    const [name, act] = step.split(':') as [Name, string];
    const i = this.#o.devices.indexOf(name);
    const d = this.#devices[i]!;
    const { truth } = this.#state;
    await d.reopen();
    const g = this.#group;
    const what = act.replace('！', '');
    const now = this.#screen(this.#stores[i]!.tables);
    if (what === '書く') {
      const text = `t${this.#texts++}`;
      const [view] = await d.cloud.groups('notes');
      if (!view) return this.#state;
      truth.before.set(text, now === undefined ? [] : [now, ...(truth.before.get(now) ?? [])]);
      if (view.scope === 'family') truth.allowed.add(text);
      if (name === 'other') truth.byFamily.add(text);
      await d.put(g, 'x', text);
    } else if (what === '消す') {
      await d.remove(g, 'x');
      const last = [...this.#stores[i]!.tables.outbox.values()].map((p) => (p as Pending).op).filter((op) => op.kind === 'delete').at(-1);
      if (last && now !== undefined) truth.pressed.set(last.uid, now);
      if (now !== undefined) truth.removed.add(now);
    } else if (what === '自分だけ' || what === '家族') {
      const [view] = await d.cloud.groups('notes');
      if (!view) return this.#state;
      if (what === '家族' && now !== undefined) truth.allowed.add(now);
      await d.share(g, what === '家族' ? 'family' : 'private');
    }
    if (act === '書く' || act === '消す') return this.#save(false);
    await this.#sync(i);
    return this.#save(true);
  }
  async #sync(i: number): Promise<void> {
    const { truth } = this.#state;
    const waiting = new Set([...this.#stores[i]!.tables.outbox.values()].map((p) => (p as Pending).op.uid));
    const d = this.#devices[i]!;
    if (!d.cloud) await d.reopen();
    // 送り直しだけで消えることがあるのは、画面で見て消した版だけ
    const before = waiting.size === 0 && this.#rewound(i) ? this.#w.app.db.get<{ data: string }>('SELECT data FROM items WHERE deleted = 0') : undefined;
    // 作り直されていたら、登録し直す
    if ((await d.cloud.sync()) === 'unregistered') await d.register();
    await d.sync();
    this.#beat();
    if (before && !this.#w.app.db.get('SELECT 1 FROM items WHERE deleted = 0')) {
      const text = JSON.parse(before.data) as string;
      assert.ok(truth.removed.has(text), `${text} は、だれも消していないのに、送り直しで消えた`);
    }
    // 押した画面より古い版が残っていたら、それも消える。見ていない版まで消えていたら、ここでは認めず、最後に見つける
    if (![...waiting].some((uid) => truth.pressed.has(uid))) return;
    const [again] = this.#w.app.db.all<{ data: string }>('SELECT data FROM items WHERE deleted = 0 AND device IS NULL AND recovered = 0');
    if (again) {
      const text = JSON.parse(again.data) as string;
      const known = this.#w.app.db.all<{ data: string }>('SELECT data FROM items UNION ALL SELECT data FROM versions').map((v) => JSON.parse(v.data) as string);
      for (const s of this.#stores) for (const item of s.tables.items.values()) {
        const x = String((item as Item).data);
        if (!truth.before.get(x)?.includes(text) || known.includes(x)) continue;
        for (const [y, before] of truth.before) if (y === x || before.includes(x)) truth.back.add(`${text} ${y}`);
      }
    }
    const [cur] = this.#w.app.db.all<{ ver: string; was: string }>('SELECT ver, was FROM items WHERE deleted = 1');
    const seen = cur && waiting.has(cur.ver) ? truth.pressed.get(cur.ver) : undefined;
    if (seen === undefined) return;
    const old = this.#w.app.db.get<{ data: string }>('SELECT data FROM versions WHERE ver = ?', cur!.was);
    const text = old && (JSON.parse(old.data) as string);
    if (text && [seen, ...truth.before.get(seen)!].some((x) => x === text || truth.beaten.has(`${text} ${x}`))) truth.removed.add(text);
  }
  /** いまの版が、履歴の版に勝ったことを覚える */
  #beat(): void {
    const { beaten } = this.#state.truth;
    for (const { a, b } of this.#w.app.db.all<{ a: string; b: string }>('SELECT v.data AS a, i.data AS b FROM versions v, items i WHERE i.deleted = 0')) beaten.add(`${JSON.parse(a)} ${JSON.parse(b)}`);
  }
  /** 端末の印が、いまのサーバーの世代のものでないか */
  #rewound(i: number): boolean {
    const token = String((this.#stores[i]!.tables.meta.get('token') as { v: unknown } | undefined)?.v);
    return this.#state.turn > 0 && !token.startsWith(`${this.#apps.get(this.#state.app)!.boot}:`);
  }
  /** その順で、変わらなくなるまでつなぐ */
  async #settle(order: number[]): Promise<State> {
    for (const i of order) await this.#devices[i]!.reopen();
    // 同期の印には、サーバーの最後の番号が入っている
    const high = () => String((this.#stores[order.at(-1)!]!.tables.meta.get('token') as { v: unknown } | undefined)?.v).split(':')[2];
    for (let round = 0; ; round++) {
      const before = high();
      for (const i of order) await this.#sync(i);
      if (high() === before && round > 0) return this.#save(true);
      assert.ok(round < 6, '同期が終わらない');
    }
  }

  // ---- あるべき姿 ----

  /** いま、どこかの端末の画面、送信待ち、送れなかった分にある中身 */
  #held(s: State): Set<string> {
    const out = new Set<string>();
    for (const x of s.stores) {
      const now = this.#screen(x);
      if (now !== undefined) out.add(now);
      for (const p of x.outbox.values()) if ((p as Pending).op.kind === 'put') out.add(String((p as Pending).op.data));
      for (const h of x.held.values()) if ((h as { kind: string }).kind === 'put') out.add(String((h as { data: unknown }).data));
    }
    return out;
  }
  #read(table: string, rows = this.#state.rows): Record<string, Value>[] {
    return rows[table]!.map((r) => Object.fromEntries(this.#columns[table]!.map((c, i) => [c, r[i]!])));
  }
  #live(): { data: string | null; was: Value; ver: Value; deleted: boolean } | undefined {
    const [cur] = this.#read('items');
    return cur && { data: cur['data'] === null ? null : (JSON.parse(cur['data'] as string) as string), was: cur['was']!, ver: cur['ver']!, deleted: cur['deleted'] === 1 };
  }
  /** 端末の「送れなかった分」にある中身 */
  #stuck(): Set<string> {
    return new Set(this.#stores.flatMap((s) => [...s.tables.held.values()].map((h) => String((h as { data: unknown }).data))));
  }
  /** 全部つないだあと。had は、つなぐ前に、どこかの端末にあった中身 */
  async #right(had: Set<string>): Promise<void> {
    const { truth } = this.#state;
    const w = this.#w;
    const cur = this.#live();
    const [group] = this.#read('groups');
    const kept = this.#read('versions').map((v) => ({ ver: v['ver']!, data: JSON.parse(v['data'] as string) as string, lost: v['lost'] === 1 }));
    const stuck = this.#stuck();
    this.#o.devices.forEach((name, i) => {
      const { tables } = this.#stores[i]!;
      assert.equal(tables.outbox.size, 0, `${name} に送っていない変更が残っている`);
      const sees = name !== 'other' || group!['scope'] === 'family';
      assert.equal(this.#screen(tables), sees ? (cur?.data ?? undefined) : undefined, `${name} の画面が、サーバーと違う`);
    });
    const vers = [...kept.map((v) => v.ver), ...(cur && !cur.deleted ? [cur.ver] : [])];
    assert.equal(new Set(vers).size, vers.length, '同じ版が2つある');
    const texts = [...kept.map((v) => v.data), ...(cur?.data ? [cur.data] : []), ...stuck];
    for (const x of had) assert.ok(texts.includes(x), `${x} が、どこにもない`);
    if (cur?.deleted) {
      const gone = kept.find((v) => v.ver === cur.was);
      assert.ok(!gone || truth.removed.has(gone.data), `${gone?.data} は、だれも消していないのに消えた`);
    }
    // 見て書き直した前の版が、書き直した版に勝っていない。さらに書き直したものを見て消したなら、消したのと同じ。
    // 見えなくなったまとまりに家族が書いた版は、持ち主の履歴に入るだけ。
    const gone = new Set([...truth.removed].flatMap((x) => [x, ...(truth.before.get(x) ?? [])]));
    for (const x of had) {
      if (group!['scope'] === 'private' && truth.byFamily.has(x)) continue;
      if (cur?.data && truth.back.has(`${cur.data} ${x}`)) continue;
      if (!cur?.data || x === cur.data || gone.has(x) || stuck.has(x) || !truth.before.get(x)!.includes(cur.data)) continue;
      // x は、同時に書いた z に時刻で負けて履歴にあり、その z に、上の理由で前の版が番号で勝った（docs/design.md の弱点）。
      // 続けて2回戻さなければ起きない
      const between = kept.some((v) => v.data === x && v.lost) && kept.some((z) => truth.beaten.has(`${x} ${z.data}`) && truth.back.has(`${cur.data} ${z.data}`));
      assert.ok(between && this.#state.restored >= 2, `${cur.data} が、それを見て書いた ${x} に勝った`);
      this.eased++;
    }
    for (const { text } of w.replies.filter((r) => r.person === this.#devices[this.#o.devices.indexOf('other')]?.person)) {
      for (const x of text.match(/"t\d+"/g) ?? []) assert.ok(truth.allowed.has(x.slice(1, -1)), `${x} が家族に漏れた`);
    }
  }
  /** この状態から、どの順でつないでも、もう一度戻しても、あるべき姿になる */
  async #check(s: State): Promise<void> {
    const w = this.#w;
    const all = [...this.#o.devices.keys()];
    const orders = [all, [...all].reverse()];
    const had = this.#held(s);
    const run = async (from: State, ...acts: (number[] | '戻す' | '作り直す')[]): Promise<State> => {
      this.#load(from);
      w.replies.length = 0;
      try {
        for (const a of acts) {
          if (typeof a === 'string') await this.#do(a);
          else if (a.length < all.length) {
            for (const i of a) await this.#do(`${this.#o.devices[i]!}:同期`);
          } else await this.#settle(a);
        }
        await this.#right(had);
      } catch (e) {
        throw new Error(`そのあと ${acts.map((a) => (typeof a === 'string' ? a : `つなぐ（${a.map((i) => this.#o.devices[i]).join('→')}）`)).join('、')}`, { cause: e });
      }
      return this.#state;
    };
    for (const order of orders) {
      const settled = await run(s, order);
      const live = this.#live();
      // 全部の端末の画面にあるものは、だれも書かなければ、何回戻しても、間にどの端末がつながらなくても、いまの版のまま
      if (!s.backup || !live?.data) continue;
      const shape = this.#shape(settled);
      if (this.#level.has(shape)) continue;
      this.#level.add(shape);
      had.clear();
      had.add(live.data);
      // 作り直して「自分だけ」になったまま、だれも切り替えていないのに、控えでは「家族」のとき。
      // 「自分だけ」の間の中身かもしれないので、家族には渡らず、持ち主の「送れなかった分」に入る
      const [now, then] = [settled.rows, s.backup].map((rows) => this.#read('groups', rows)[0]);
      const narrowed = now?.['scope'] === 'private' && then?.['scope'] === 'family' && now['stamp'] === 0;
      for (const acts of [[order], ...all.map((i) => [[i], '戻す' as const, order])]) {
        await run(settled, '戻す', ...acts);
        if (narrowed && this.#live()?.data !== live.data) {
          // 控えで、もう見て書き直されていたものは、履歴にある
          const kept = this.#read('versions').some((v) => v['data'] === JSON.stringify(live.data));
          assert.ok(kept || this.#stuck().has(live.data), `${live.data} が、履歴にも「送れなかった分」にもない`);
          continue;
        }
        assert.equal(this.#live()?.data, live.data, `だれも書いていないのに、${live.data} がいまの版でなくなった（戻す、${JSON.stringify(acts)}）`);
      }
      // 控えがなくても、作り直してつなげば、同じ
      if (this.#o.rebuild) for (const acts of [[order], ...all.map((i) => [[i], '作り直す' as const, order])]) {
        await run(settled, '作り直す', ...acts);
        assert.equal(this.#live()?.data, live.data, `だれも書いていないのに、${live.data} がいまの版でなくなった（作り直す、${JSON.stringify(acts)}）`);
      }
      for (const x of this.#held(s)) had.add(x);
    }
  }

  /** 決まった手順を試す。失敗したら例外 */
  async play(steps: readonly Step[]): Promise<void> {
    const first = this.#state;
    for (const step of steps) {
      const next = await this.#do(step);
      await this.#check(next);
      this.#load(next);
    }
    this.#load(first);
  }
  /** steps 回までの手順を、短いほうから全部調べる。「戻す」は、回数に数えない */
  async explore(found: (steps: Step[], e: unknown) => void): Promise<{ steps: number; states: number; done: boolean }> {
    const first = this.#save(true);
    const { until = Infinity } = this.#o;
    let late = false;
    const visit = async (s: State, left: number, path: Step[]): Promise<void> => {
      if (Date.now() > until) late = true;
      if (late) return;
      const shape = this.#shape(s);
      const restored = Math.min(s.restored, 2);
      const reached = this.#reached.get(shape) ?? [];
      if (reached.some(([l, n]) => l >= left && n <= restored)) return;
      this.#reached.set(shape, [...reached, [left, restored]]);
      if (!this.#checked.has(shape) || (restored < 2 && this.#leaned.delete(shape))) {
        this.#checked.add(shape);
        const { eased } = this;
        try {
          await this.#check(s);
          if (this.eased > eased) this.#leaned.add(shape);
        } catch (e) {
          found(path, e);
          return; // この先は、同じ失敗ばかりになる
        }
      }
      for (const step of this.#steps(s)) {
        if (left === 0 && step !== '戻す') continue;
        this.#load(s);
        let next: State;
        try {
          next = await this.#do(step);
        } catch (e) {
          found([...path, step], e);
          continue;
        }
        await visit(next, step === '戻す' ? left : left - 1, [...path, step]);
      }
    };
    let depth = 0;
    for (; depth <= this.#o.steps && !late; depth++) {
      this.#reached.clear();
      await visit(first, depth, []);
      if (process.env['SMALL_LOG']) console.log(`${depth} 手まで: ${this.states} 通り、${this.transitions} 手、${((Date.now() - started) / 1000).toFixed(0)} 秒`);
    }
    return { steps: late ? depth - 2 : depth - 1, states: this.states, done: !late };
  }
}
const started = Date.now();

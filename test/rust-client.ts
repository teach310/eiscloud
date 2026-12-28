import { Cloud, CloudError, type CloudErrorCode, type CloudOptions, type SyncOutcome, type Writer } from '../src/client/index.ts';
import { type Bodies, type Store, type StoredItem, TABLES, type Table, type Tables, type Tx } from '../src/client/store.ts';
import { askClient } from './testkit.ts';

/** TypeScript 版の Cloud と同じ窓口 */
export type Client = Pick<Cloud, keyof Cloud>;
type Row = Record<string, unknown>;

let stores = 0;
let clouds = 0;
let tasks = 0;
/** 終わりを待っている頼みごと */
const waiting = new Map<number, { resolve: (v: unknown) => void; reject: (e: unknown) => void }>();
const opened = new Map<number, RustCloud>();

/** TypeScript 版では項目ごと省くものを、同じように省く */
function tidy(table: Table, row: Row): Row {
  const drop = (from: Row, ...keys: string[]) => keys.forEach((k) => (from[k] === null || (Array.isArray(from[k]) && from[k].length === 0)) && delete from[k]);
  if (table === 'items') drop(row, 'known', 'foreign', 'files');
  if (table === 'held') drop(row, 'files');
  if (table === 'outbox') {
    const op = row['op'] as Row;
    drop(row, 'misses');
    if (op['kind'] !== 'share' || op['scope'] !== 'family') drop(row, 'shown');
    drop(op, 'files');
  }
  return row;
}

/** Rust 版の手元の記録。試験の側からは、TypeScript 版の表と同じ形に見える */
export class RustStore implements Store {
  readonly id = stores++;
  readonly bodies: Bodies = { put: async () => undefined, get: async () => undefined, keys: async () => [], del: async () => undefined };
  /** dir を渡すと、ディスクに置く */
  constructor(dir?: string) {
    const { error } = JSON.parse(askClient('store', { id: this.id, ...(dir !== undefined && { dir }) }).text) as { error?: CloudErrorCode };
    if (error) throw new CloudError(error);
  }
  text(table: Table): string {
    return askClient('table', { id: this.id, table }).text;
  }
  rows(table: Table, text = this.text(table)): Row[] {
    return (JSON.parse(text) as Row[]).map((r) => tidy(table, r));
  }
  load(tables: string): void {
    askClient('load', { id: this.id }, tables);
  }
  /** 手元の記録を、直接さわる */
  sql(sql: string): boolean {
    return (JSON.parse(askClient('sql', { id: this.id }, sql).text) as { ok: boolean }).ok;
  }
  async tx<T>(_mode: 'readonly' | 'readwrite', fn: (tx: Tx) => Promise<T>): Promise<T> {
    const save = (table: Table, rows: Row[]) => this.load(JSON.stringify({ [table]: rows }));
    return fn({
      get: async <K extends Table>(table: K, key: string | number) => this.rows(table).find((r) => r['k'] === key) as Tables[K] | undefined,
      all: async <K extends Table>(table: K) => this.rows(table) as unknown as Tables[K][],
      itemsOf: async (group) => this.rows('items').filter((i) => i['group'] === group) as unknown as StoredItem[],
      put: (table, value) => save(table, [...this.rows(table).filter((r) => r['k'] !== value.k), value as unknown as Row]),
      del: (table, key) => save(table, this.rows(table).filter((r) => r['k'] !== key)),
    });
  }
  close(): void {
    askClient('closeStore', { id: this.id });
  }
}

/** 中身を、丸ごと取り出したり差し替えたりできる置き場所（test/small.ts） */
export class RustSnapStore extends RustStore {
  readonly #texts = new Map<Table, string>();
  readonly #json = new WeakMap<object, string>();
  #tables = Object.fromEntries(TABLES.map((t) => [t, new Map()])) as unknown as Record<Table, Map<string | number, unknown>>;
  #stale = true;
  touched(): void {
    this.#stale = true;
  }
  get tables(): Record<Table, Map<string | number, unknown>> {
    if (!this.#stale) return this.#tables;
    this.#stale = false;
    const next = { ...this.#tables };
    for (const t of TABLES) {
      const text = this.text(t);
      if (this.#texts.get(t) === text) continue;
      this.#texts.set(t, text);
      next[t] = new Map(this.rows(t, text).map((r) => [r['k'] as string | number, r]));
    }
    return (this.#tables = next);
  }
  set tables(to: Record<Table, Map<string | number, unknown>>) {
    const now = this.tables;
    const changed = TABLES.filter((t) => now[t] !== to[t]);
    if (changed.length === 0) return;
    const json = (rows: Map<string | number, unknown>): string => {
      const known = this.#json.get(rows) ?? JSON.stringify([...rows.values()]);
      this.#json.set(rows, known);
      return known;
    };
    this.load(`{${changed.map((t) => `"${t}":${json(to[t])}`).join()}}`);
    changed.forEach((t) => this.#texts.delete(t));
    this.#tables = to;
  }
}

type Event =
  | { t: 'call'; cloud: number; call: number; path: string; key: string | null; body: unknown }
  | { t: 'done'; task: number; value?: unknown; error?: CloudErrorCode }
  | { t: 'changed'; cloud: number };

/**
 * Rust 版（client/）を、TypeScript 版と同じ窓口で動かす。通信は、試験が渡した transport を通る。
 * 乱数は、World と同じ1本の並びを使う
 */
export class RustCloud implements Client {
  readonly id = clouds++;
  readonly #o: CloudOptions;
  readonly #random: { state: number } | null;
  readonly #store: RustStore;
  readonly #listeners = new Set<() => void>();
  readonly #tasks = new Set<number>();
  #person: string | null = null;
  #rebuilt = false;
  #dead = false;

  constructor(store: RustStore, o: CloudOptions, random: { state: number } | null) {
    this.#store = store;
    this.#o = o;
    this.#random = random;
    opened.set(this.id, this);
    const text = askClient('open', { id: this.id, store: store.id, now: this.#now(), mergeMs: o.mergeMs ?? 60_000 }).text;
    this.#state(text);
  }
  #now(): number {
    return (this.#o.now ?? Date.now)();
  }
  #state(text: string): void {
    const s = JSON.parse(text) as { error?: CloudErrorCode; person: string | null; rebuilt: boolean; events: Event[] };
    if (s.error) throw new CloudError(s.error);
    [this.#person, this.#rebuilt] = [s.person, s.rebuilt];
    for (const e of s.events) {
      const cloud = e.t === 'done' ? undefined : opened.get(e.cloud);
      if (e.t === 'call') {
        if (cloud) void cloud.#send(e);
      } else if (e.t === 'changed') {
        if (cloud) cloud.#listeners.forEach((fn) => fn());
      } else {
        const task = waiting.get(e.task);
        waiting.delete(e.task);
        if (e.error) task?.reject(new CloudError(e.error));
        else task?.resolve(e.value);
      }
    }
  }
  #ask(op: string, header: object, body: string): void {
    const r = askClient(op, { id: this.id, now: this.#now(), random: this.#random?.state ?? null, ...header }, body);
    if (this.#random) this.#random.state = r.random;
    if (this.#store instanceof RustSnapStore) this.#store.touched();
    this.#state(r.text);
  }
  async #send({ call, path, key, body }: Extract<Event, { t: 'call' }>): Promise<void> {
    const reply = await this.#o.transport!(path, key, body).catch(() => null);
    if (this.#dead) return;
    this.#ask('reply', { call, ...(reply && { status: reply.status, ...(reply.server && { server: reply.server }) }) }, reply ? JSON.stringify(reply.body) : '');
  }
  #do<T>(what: string, args: object = {}): Promise<T> {
    const task = tasks++;
    this.#tasks.add(task);
    const done = new Promise<T>((resolve, reject) => waiting.set(task, { resolve: resolve as (v: unknown) => void, reject }));
    try {
      this.#ask('start', { task }, JSON.stringify({ do: what, ...args }));
    } catch (e) {
      waiting.delete(task);
      return Promise.reject(e as Error);
    }
    return done.finally(() => this.#tasks.delete(task));
  }
  /** アプリが落ちたのと同じ。していたことは、途中のまま終わる */
  kill(): void {
    if (this.#dead) return;
    this.#dead = true;
    this.#tasks.forEach((t) => waiting.delete(t));
    opened.delete(this.id);
    askClient('kill', { id: this.id });
  }

  get person(): string | null {
    return this.#person;
  }
  get rebuilt(): boolean {
    return this.#rebuilt;
  }
  register(code: string, name: string): Promise<void> {
    return this.#do('register', { code, name });
  }
  /** 最後の forget で、ディスクからも消し切れたか */
  erased: boolean | null = null;
  async forget(): Promise<void> {
    this.erased = await this.#do<boolean>('forget');
  }
  groups: Client['groups'] = (service) => this.#do('groups', { service });
  items: Client['items'] = (service, group) => this.#do('items', { service, ...(group !== undefined && { group }) });
  pendingCount: Client['pendingCount'] = () => this.#do('pendingCount');
  onChange(fn: () => void): () => void {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  }
  async write<T>(fn: (w: Writer) => T): Promise<T> {
    if (this.#person === null) throw new CloudError('unregistered');
    const changes: object[] = [];
    let made = 0;
    const out = fn({
      // ID は Rust 版が作る。分かるまでは、何番目に作ったものかで指す
      createGroup: (service, scope) => (changes.push({ kind: 'createGroup', service, scope }), `#${made++}`),
      put: (group, id, data, files) => void changes.push({ kind: 'put', group, id, data: JSON.stringify(data) ?? '', files: files ?? [] }),
      remove: (group, id) => void changes.push({ kind: 'remove', group, id }),
      share: (group, scope) => void changes.push({ kind: 'share', group, scope }),
    });
    const ids = await this.#do<string[]>('write', { changes });
    const fill = (v: unknown): unknown =>
      typeof v === 'string' ? (/^#\d+$/.test(v) ? ids[Number(v.slice(1))] : v) : Array.isArray(v) ? v.map(fill) : v;
    return fill(out) as T;
  }
  held: Client['held'] = (service) => this.#do('held', { ...(service !== undefined && { service }) });
  blockedShares: Client['blockedShares'] = (service) => this.#do('blockedShares', { ...(service !== undefined && { service }) });
  resendHeld: Client['resendHeld'] = (key, scope) => this.#do('resendHeld', { key, scope });
  saveHeldAsNew: Client['saveHeldAsNew'] = (key) => this.#do('saveHeldAsNew', { key });
  discardHeld: Client['discardHeld'] = (key) => this.#do('discardHeld', { key });
  history: Client['history'] = (group, id, before = null) => this.#do('history', { group, id, before });
  trash: Client['trash'] = (before = null) => this.#do('trash', { before });
  restore: Client['restore'] = ({ group, id, data, files }, scope) => this.#do('restore', { group, id, data, scope, files: (files ?? []).map((f) => f.id) });
  me: Client['me'] = () => this.#do('me');
  devices: Client['devices'] = () => this.#do('devices');
  removeDevice: Client['removeDevice'] = (id) => this.#do('removeDevice', { id });
  addPerson: Client['addPerson'] = (name) => this.#do('addPerson', { name });
  issueCode: Client['issueCode'] = (id) => this.#do('issueCode', { id });
  sync(): Promise<SyncOutcome> {
    return this.#do('sync');
  }
  close(): void {
    this.kill();
  }

  // まだない
  files: Client['files'] = async () => [];
  sendFiles: Client['sendFiles'] = async () => 'ok';
  addFile: Client['addFile'] = () => none();
  openFile: Client['openFile'] = () => none();
  stopFile: Client['stopFile'] = () => none();
  fileUsage: Client['fileUsage'] = () => none();
  start(): void {
    void none();
  }
  stop(): void {
    void none();
  }
}
const none = (): Promise<never> => Promise.reject(new Error('Rust 版には、まだない'));

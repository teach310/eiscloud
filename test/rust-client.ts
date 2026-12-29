import { existsSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ChangedError, Cloud, CloudError, type CloudErrorCode, type CloudOptions, type SyncOutcome, type Writer } from '../src/client/index.ts';
import type { FileRef } from '../src/shared/protocol.ts';
import type { Reply } from '../src/client/transport.ts';
import { type Bodies, type Store, type StoredItem, TABLES, type Table, type Tables, type Tx } from '../src/client/store.ts';
import { askClient } from './testkit.ts';

/** TypeScript 版の Cloud と同じ窓口 */
export type Client = Pick<Cloud, keyof Cloud>;
type Row = Record<string, unknown>;
export interface Added { id: string; size: number; hash: string }

let stores = 0;
let clouds = 0;
let tasks = 0;
/** 終わりを待っている頼みごと */
const waiting = new Map<number, { resolve: (v: unknown) => void; reject: (e: unknown) => void }>();
const opened = new Map<number, RustCloud>();
/** 記録を残さない端末の、ファイルの中身を置く所。Linux ではメモリ。ディスクへ書き切るのを、試験のあいだ何万回も待たずに済む */
const MEMORY = existsSync('/dev/shm') ? '/dev/shm' : tmpdir();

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
  /** 中身のフォルダ。使うまでは、ない */
  readonly #bodies: string;
  /** 中身の、全部の大きさの上限 */
  readonly limit: number | null;
  /** 名前は、TypeScript 版の「中身#何番目」に合わせる。Rust 版は、1つのファイルを分けない */
  readonly bodies: Bodies = {
    put: () => none(),
    get: async (k) => {
      const path = join(this.#bodies, k.replace(/#0{6}$/, ''));
      return existsSync(path) ? new Blob([readFileSync(path)]) : undefined;
    },
    keys: async () => (existsSync(this.#bodies) ? readdirSync(this.#bodies).map((name) => `${name}#000000`) : []),
    del: () => none(),
  };
  /** dir を渡すと、記録をディスクに置く。なければ、ファイルの中身だけを置く */
  constructor({ dir, limit = null }: { dir?: string; limit?: number | null } = {}) {
    this.limit = limit;
    this.#bodies = dir === undefined ? join(MEMORY, `eiscloud-bodies-${process.pid}-${this.id}`) : join(dir, 'bodies');
    const { error } = JSON.parse(askClient('store', { id: this.id, ...(dir === undefined ? { bodies: this.#bodies } : { dir }) }).text) as { error?: CloudErrorCode };
    if (error) throw new CloudError(error);
    this.#temporary = dir === undefined;
  }
  readonly #temporary: boolean;
  /** 受け取ったものと、送り終えたものを、置き場に残すか */
  keepFiles = true;
  /** 中身のファイルの場所。試験で、読めなくするのに使う */
  bodyPath(name: string): string {
    return join(this.#bodies, name);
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
    const save = (table: Table, rows: Row[]) => {
      if (table === 'files' || table === 'hashes') throw new Error('まだ書けない');
      this.load(JSON.stringify({ [table]: rows }));
    };
    return fn({
      get: async <K extends Table>(table: K, key: string | number) => this.rows(table).find((r) => r['k'] === key) as Tables[K] | undefined,
      all: async <K extends Table>(table: K) => this.rows(table) as unknown as Tables[K][],
      itemsOf: async (group) => this.rows('items').filter((i) => i['group'] === group) as unknown as StoredItem[],
      put: (table, value) => save(table, [...this.rows(table).filter((r) => r['k'] !== value.k), value as unknown as Row]),
      del: (table, key) => save(table, this.rows(table).filter((r) => r['k'] !== key)),
    });
  }
  close(): void {
    // 端末が残っていると、試験の世界が、丸ごとメモリに残る
    for (const cloud of opened.values()) if (cloud.store === this) cloud.kill();
    askClient('closeStore', { id: this.id });
    if (this.#temporary) rmSync(this.#bodies, { recursive: true, force: true });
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
  | { t: 'changed'; cloud: number }
  | { t: 'part'; cloud: number; call: number; key: string; group: string; id: string; part: number; hash: string; hex: string }
  | { t: 'get'; cloud: number; call: number; key: string; group: string; id: string; hash: string; from: number }
  | { t: 'next'; cloud: number; call: number; stream: number }
  | { t: 'sleep'; cloud: number; call: number; ms: number }
  | { t: 'offload'; cloud: number; call: number }
  | { t: 'stop'; call: number }
  | { t: 'close'; stream: number }
  | { t: 'progress'; task: number; done: number; size: number };
type Call = Extract<Event, { cloud: number; call: number }>;
/** 途中でやめられるもの。通信と、待っている時間 */
const going = new Map<number, AbortController>();
const streams = new Map<number, AsyncIterator<Uint8Array>>();
const watching = new Map<number, (done: number, size: number) => void>();

/**
 * Rust 版（client/）を、TypeScript 版と同じ窓口で動かす。通信は、試験が渡した transport を通る。
 * 乱数は、World と同じ1本の並びを使う
 */
export class RustCloud implements Client {
  readonly id = clouds++;
  readonly #o: CloudOptions;
  readonly #random: { state: number } | null;
  readonly store: RustStore;
  readonly #listeners = new Set<() => void>();
  readonly #tasks = new Set<number>();
  #person: string | null = null;
  #rebuilt = false;
  #dead = false;

  constructor(store: RustStore, o: CloudOptions, random: { state: number } | null) {
    this.store = store;
    this.#o = o;
    this.#random = random;
    opened.set(this.id, this);
    const text = askClient('open', { id: this.id, store: store.id, now: this.#now(), mergeMs: o.mergeMs ?? 60_000, partBytes: o.partBytes ?? 4 * 1024 * 1024, keepFiles: String(store.keepFiles), ...(store.limit !== null && { keepBytes: store.limit }) }).text;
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
      if (e.t === 'done') {
        const task = waiting.get(e.task);
        waiting.delete(e.task);
        if (e.error) task?.reject(new CloudError(e.error));
        else task?.resolve(e.value);
      } else if (e.t === 'progress') watching.get(e.task)?.(e.done, e.size);
      else if (e.t === 'stop') {
        going.get(e.call)?.abort();
        going.delete(e.call);
      } else if (e.t === 'close') {
        void streams.get(e.stream)?.return?.();
        streams.delete(e.stream);
      } else {
        const cloud = opened.get(e.cloud);
        if (!cloud) continue;
        if (e.t === 'changed') cloud.#listeners.forEach((fn) => fn());
        else void cloud.#answer(e);
      }
    }
  }
  #ask(op: string, header: object, body: string): void {
    const r = askClient(op, { id: this.id, now: this.#now(), random: this.#random?.state ?? null, ...header }, body);
    if (this.#random) this.#random.state = r.random;
    if (this.store instanceof RustSnapStore) this.store.touched();
    this.#state(r.text);
  }
  /** 頼まれた通信をして、返事を渡す。失敗したら、届かなかったことにする */
  async #answer(e: Call): Promise<void> {
    const stop = new AbortController();
    going.set(e.call, stop);
    const got = await this.#serve(e, stop.signal).catch(() => ({ header: {}, body: '' }));
    going.delete(e.call);
    if (this.#dead || stop.signal.aborted) return;
    this.#ask('reply', { call: e.call, ...got.header }, got.body);
  }
  async #serve(e: Call, signal: AbortSignal): Promise<{ header: { status?: number; server?: string }; body: string }> {
    const reply = ({ status, body, server }: Reply) => ({ header: { status, ...(server && { server }) }, body: JSON.stringify(body) });
    switch (e.t) {
      case 'call': return reply(await this.#o.transport!(e.path, e.key, e.body));
      case 'part': {
        const { key, group, id, part, hash } = e;
        const sent = (bytes: number) => void (this.#dead || signal.aborted || this.#ask('sent', { call: e.call, bytes }, ''));
        return reply(await this.#o.files!.send(key, { group, id, part, hash }, new Blob([Buffer.from(e.hex, 'hex')]), sent, signal));
      }
      case 'get': {
        const { key, group, id, hash, from } = e;
        const { status, body } = await this.#o.files!.receive(key, { group, id, hash }, from, signal);
        if (body) streams.set(e.call, body[Symbol.asyncIterator]());
        return { header: { status }, body: body ? 'stream' : '' };
      }
      case 'next': {
        const got = await streams.get(e.stream)!.next();
        return { header: { status: got.done ? 204 : 200 }, body: got.done ? '' : Buffer.from(got.value).toString('hex') };
      }
      case 'offload':
        await this.#paused?.();
        return { header: { status: 200 }, body: '' };
      case 'sleep':
        await new Promise<void>((done) => {
          const timer = setTimeout(done, e.ms);
          signal.addEventListener('abort', () => (clearTimeout(timer), done()));
        });
        return { header: { status: 200 }, body: '' };
    }
  }
  /** 読み書きが1つ終わるたびに、then を待ってから続ける。null で、やめる */
  #paused: (() => unknown) | null = null;
  pause(then: (() => unknown) | null): void {
    this.#paused = then;
    this.#ask('pause', { on: String(then !== null) }, '');
  }
  #do<T>(what: string, args: object = {}, task = tasks++): Promise<T> {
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
    this.#state(askClient('kill', { id: this.id }).text);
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
  item: Client['item'] = (group, id) => this.#do('item', { group, id });
  /** Rust 版だけにある（each_state）。件の ID と、版か、消した印なら null */
  states = (group: string): Promise<{ whole: boolean; states: [id: string, ver: string | null][] }> => this.#do('states', { group });
  eachRemoved: Client['eachRemoved'] = async (group, each) => {
    const got = await this.#do<{ whole: boolean; removed: [id: string, ver: string, was: string | null][] }>('removed', { group });
    for (const r of got.removed) each(...r);
    return got.whole;
  };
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
      put: (group, id, data, files) => (changes.push({ kind: 'put', group, id, data: JSON.stringify(data) ?? '', files: files ?? [] }), `#${made++}`),
      putIf: (group, id, data, seen, files) =>
        (changes.push({ kind: 'putIf', group, id, data: JSON.stringify(data) ?? '', files: files ?? [], ...(seen !== null && { seen }) }), `#${made++}`),
      removeIf: (group, id, seen) => void changes.push({ kind: 'removeIf', group, id, seen }),
      removeIfAs: (group, id, seen, uid) => void changes.push({ kind: 'removeIfAs', group, id, seen, uid }),
      remove: (group, id) => void changes.push({ kind: 'remove', group, id }),
      share: (group, scope) => void changes.push({ kind: 'share', group, scope }),
    });
    const ids = await this.#do<string[] | { changed: { group: string; id: string }[] }>('write', { changes });
    if (!Array.isArray(ids)) throw new ChangedError(ids.changed);
    const fill = (v: unknown): unknown =>
      typeof v === 'string' ? (/^#\d+$/.test(v) ? ids[Number(v.slice(1))] : v) : Array.isArray(v) ? v.map(fill) : v;
    return fill(out) as T;
  }
  held: Client['held'] = (service) => this.#do('held', { ...(service !== undefined && { service }) });
  blockedShares: Client['blockedShares'] = (service) => this.#do('blockedShares', { ...(service !== undefined && { service }) });
  resendHeld: Client['resendHeld'] = (key, scope) => this.#do('resendHeld', { key, scope });
  saveHeldAsNew: Client['saveHeldAsNew'] = async (key, fix) => {
    const held = this.store.rows('held').find((h) => h['k'] === key) as { group: string; data: unknown; files?: string[] } | undefined;
    if (!fix || !held) return this.#do('saveHeldAsNew', { key });
    // 新しい ID を先に決めておき、fix が書き直した中身と一緒に渡す。順番は、まとまり、ファイル
    const newId = () => this.#o.newId!();
    const group = newId();
    const there = new Set(this.store.rows('files').filter((f) => f['state'] === 'here' || f['state'] === 'unsent').map((f) => f['k']));
    const ids = new Map((held.files ?? []).map((id) => [id, there.has(`${held.group}/${id}`) ? newId() : null]));
    return this.#do('saveHeldAsNew', { key, ids: [group, ...[...ids.values()].filter((id) => id !== null)], data: JSON.stringify(fix(held.data, ids)) });
  };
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

  files: Client['files'] = (group) => this.#do('files', { ...(group !== undefined && { group }) });
  sendFiles: Client['sendFiles'] = () => this.#do('sendFiles');
  addFile: Client['addFile'] = async (group, blob) => this.#do('addFile', { group, hex: Buffer.from(await blob.arrayBuffer()).toString('hex') });
  openFile: Client['openFile'] = async (group, id, { ref, onProgress, signal } = {}) => {
    if (signal?.aborted) throw new CloudError('offline');
    const task = tasks++;
    if (onProgress) watching.set(task, onProgress);
    const stop = () => {
      const wait = waiting.get(task);
      waiting.delete(task);
      if (!wait || this.#dead) return;
      this.#ask('cancel', { task }, '');
      wait.reject(new CloudError('offline'));
    };
    signal?.addEventListener('abort', stop);
    try {
      return new Blob([Buffer.from(await this.#do<string>('openFile', { group, id, ...(ref && { ref }) }, task), 'hex')]);
    } finally {
      watching.delete(task);
      signal?.removeEventListener('abort', stop);
    }
  };
  // Rust 版だけにあるもの（client/src/folder.rs）
  staging = (): Promise<string> => this.#do('staging');
  addPlaced = (group: string, path: string): Promise<Added> => this.#placed('addPlaced', { group, path });
  giveFile = (group: string, id: string, path: string): Promise<boolean> => this.#placed('giveFile', { group, id, path });
  /** 渡したファイルが戻らなかったときは、例外の left に、いまある場所が入る */
  async #placed<T>(what: string, args: object): Promise<T> {
    const got = await this.#do<T | { error: CloudErrorCode; left: string }>(what, args);
    if (typeof got === 'object' && got !== null && 'left' in got) throw Object.assign(new CloudError(got.error), { left: got.left });
    return got as T;
  }
  saveFile = (group: string, id: string, to: string, ref?: FileRef, onProgress?: (done: number, size: number) => void): Promise<Added> => {
    const task = tasks++;
    if (onProgress) watching.set(task, onProgress);
    return this.#do<Added>('saveFile', { group, id, to, ...(ref && { ref }) }, task).finally(() => watching.delete(task));
  };
  /** 見えている件が使うファイルの ID とハッシュ */
  fileHashes = (service: string, group: string): Promise<[id: string, hash: string | null][]> => this.#do('fileHashes', { service, group });
  stopFile: Client['stopFile'] = (group, id) => this.#do('stopFile', { group, id });
  fileUsage: Client['fileUsage'] = () => this.#do('fileUsage');

  /** 動かし続けている頼みごと */
  #running: number | null = null;
  start(everyMs = 15_000): void {
    if (this.#running !== null) return;
    this.#running = tasks++;
    void this.#do('run', { every: everyMs }, this.#running);
  }
  stop(): void {
    if (this.#running === null || this.#dead) return;
    waiting.delete(this.#running);
    this.#ask('cancel', { task: this.#running }, '');
    this.#running = null;
  }
}
const none = (): Promise<never> => Promise.reject(new Error('中身は、Rust 版が書く'));

import {
  type CodeResponse, type DeviceInfo, type GroupRow, type HistoryResponse, type ItemRow, LIMITS, type MeResponse,
  type Op, type Person, type RecoverItem, type RecoverResponse, type RegisterResponse, type Scope, type SyncResponse,
  type TrashResponse, type VersionRow, byteLength, encodeData, isGroupId, isItemId, isScope, isService, ownerOf,
} from '../shared/protocol.ts';
import { IdbStore } from './idb.ts';
import {
  type Held, type HeldReason, type MetaValue, MemoryStore, type Pending, type Store, type StoredGroup, type StoredItem,
  type Tx, itemKey,
} from './store.ts';

export type CloudErrorCode =
  | 'offline' // つながらない。オンラインだけの動きでは「書けていない」の意味
  | 'unregistered' // 登録していないか、外された
  | 'bad_code' // 登録番号が違うか、期限切れ
  | 'try_later' // 登録番号の間違いが続いている
  | 'wrong_person' // この端末には別の人のデータが残っている
  | 'scope' // 確認した共有の状態と、いまの状態が違う
  | 'too_large'
  | 'server'
  | HeldReason;

export class CloudError extends Error {
  readonly code: CloudErrorCode;
  constructor(code: CloudErrorCode) {
    super(code);
    this.name = 'CloudError';
    this.code = code;
  }
}
/** 「オンラインだけ」の動きで書けなかった */
export class NotSavedError extends CloudError {
  /** 送ったが返事がなかった。サーバーには入っているかもしれない */
  readonly maybeSaved: boolean;
  /** 同じ変更をもう一度送る。前の分が届いていても二重にならない */
  readonly retry: () => Promise<void>;
  constructor(code: CloudErrorCode, maybeSaved: boolean, retry: () => Promise<void>) {
    super(code);
    this.name = 'NotSavedError';
    this.maybeSaved = maybeSaved;
    this.retry = retry;
  }
}

export interface GroupView {
  group: string;
  service: string;
  owner: string;
  mine: boolean;
  scope: Scope;
}
export interface ItemView {
  group: string;
  id: string;
  data: unknown;
  service: string;
  owner: string;
  scope: Scope;
  /** 書いた時刻 */
  updatedAt: number;
  /** まだ送れていない変更がある */
  pending: boolean;
}
export type SyncOutcome = 'ok' | 'offline' | 'unregistered' | 'error';

export interface Writer {
  createGroup(service: string, scope: Scope): string;
  put(group: string, id: string, data: unknown): void;
  remove(group: string, id: string): void;
  /** 共有を切り替える。持ち主だけができる */
  share(group: string, scope: Scope): void;
}

export interface Reply {
  status: number;
  body: unknown;
}
/** つながらなければ例外を投げる */
export type Transport = (path: string, key: string | null, body: unknown) => Promise<Reply>;

interface Me {
  key: string;
  device: string;
  person: string;
}
export interface KeyStore {
  load(): Me | null;
  save(me: Me | null): void;
}

export interface CloudOptions {
  /** サーバーの場所。省くと、いま開いているサイト */
  url?: string;
  /** offline: 端末に残してあとで送る（既定）。online: 端末に残さず、送れなければ書けない */
  mode?: 'offline' | 'online';
  /** 端末の中での名前。同じサイトの全サービスで同じにすると、登録とデータを共有する */
  name?: string;
  /** 同じ件を続けて書いたとき、まだ送っていない分を1つにまとめる長さ */
  mergeMs?: number;
  // 以下はテスト用の差し替え口
  store?: Store;
  keys?: KeyStore;
  transport?: Transport;
  now?: () => number;
}

type Change =
  | { kind: 'group'; group: string; service: string; scope: Scope }
  | { kind: 'put'; group: string; id: string; data: unknown; approved?: Scope }
  | { kind: 'delete'; group: string; id: string }
  | { kind: 'share'; group: string; scope: Scope };

/** crypto.randomUUID は http のページでは使えないので、自分で作る */
export function newId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function httpTransport(url: string): Transport {
  return async (path, key, body) => {
    const res = await fetch(url + path, {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...(key ? { authorization: `Bearer ${key}` } : {}) },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(30_000),
      credentials: 'omit',
      redirect: 'error',
      cache: 'no-store',
    });
    return { status: res.status, body: await res.json() };
  };
}
function localKeys(name: string): KeyStore {
  return {
    load: () => JSON.parse(localStorage.getItem(name) ?? 'null') as Me | null,
    save: (me) => (me ? localStorage.setItem(name, JSON.stringify(me)) : localStorage.removeItem(name)),
  };
}

async function meta<T>(tx: Tx, k: MetaValue['k'], or: T): Promise<T> {
  return ((await tx.get('meta', k))?.v as T | undefined) ?? or;
}

/** 配列を、件数と量の上限で切り分ける */
function* chunks<T>(list: T[]): Generator<T[]> {
  let out: T[] = [];
  let bytes = 0;
  for (const v of list) {
    const size = byteLength(JSON.stringify(v));
    if (out.length > 0 && (out.length >= LIMITS.opsPerRequest || bytes + size > LIMITS.sendBytes)) {
      yield out;
      out = [];
      bytes = 0;
    }
    out.push(v);
    bytes += size;
  }
  if (out.length > 0) yield out;
}

export class Cloud {
  readonly #store: Store;
  readonly #keys: KeyStore | null;
  readonly #send: Transport;
  readonly #now: () => number;
  readonly #online: boolean;
  readonly #mergeMs: number;
  readonly #channel: BroadcastChannel | null;
  #me: Me | null = null;
  #listeners = new Set<() => void>();
  #running: Promise<SyncOutcome> | null = null;
  #again = false;
  #stop: (() => void) | null = null;

  private constructor(o: CloudOptions, store: Store) {
    const name = o.name ?? 'eiscloud';
    this.#store = store;
    this.#online = o.mode === 'online';
    this.#keys = this.#online ? (o.keys ?? localKeys(`${name}-key`)) : null;
    this.#send = o.transport ?? httpTransport(o.url ?? '');
    this.#now = o.now ?? Date.now;
    this.#mergeMs = this.#online ? 0 : (o.mergeMs ?? 60_000);
    // 同じ端末のほかのタブに、変わったことを伝える
    this.#channel = !this.#online && !o.store && 'BroadcastChannel' in globalThis ? new BroadcastChannel(name) : null;
    if (this.#channel) this.#channel.onmessage = () => this.#emit(false);
  }

  static async open(o: CloudOptions = {}): Promise<Cloud> {
    const store = o.store ?? (o.mode === 'online' ? new MemoryStore() : await IdbStore.open(o.name ?? 'eiscloud'));
    const cloud = new Cloud(o, store);
    cloud.#me = cloud.#keys ? cloud.#keys.load() : await store.tx('readonly', (tx) => meta<Me | null>(tx, 'me', null));
    // ブラウザが空き容量のために勝手に消さないよう頼む（断られても動く）
    if (!o.store && o.mode !== 'online') void globalThis.navigator?.storage?.persist?.().catch(() => false);
    return cloud;
  }

  // ---- 登録 ----

  get person(): string | null {
    return this.#me?.person ?? null;
  }

  /**
   * 番号でこの端末を登録する。外されたあとなどに登録し直しても、端末に残っているデータはそのまま使う。
   */
  async register(code: string, deviceName: string): Promise<void> {
    const reply = await this.#call('/v1/register', { code, name: deviceName }, null);
    if (reply.status === 401) throw new CloudError('bad_code');
    if (reply.status === 429) throw new CloudError('try_later');
    if (reply.status !== 200) throw new CloudError('server');
    const me = reply.body as RegisterResponse;
    const before = this.#me ?? (await this.#store.tx('readonly', (tx) => meta<Me | null>(tx, 'me', null)));
    if (before && before.person !== me.person) {
      await this.#call('/v1/devices/remove', { device: me.device }, me.key).catch(() => undefined);
      throw new CloudError('wrong_person');
    }
    await this.#store.tx('readwrite', async (tx) => tx.put('meta', { k: 'me', v: me }));
    this.#keys?.save(me);
    this.#me = me;
  }

  /** この端末に残っているものを全部消す。送れていない変更と、送れなかった分も消える */
  async forget(): Promise<void> {
    await this.#store.tx('readwrite', async (tx) => {
      for (const t of ['groups', 'items', 'outbox', 'held', 'meta'] as const) {
        for (const row of await tx.all(t)) tx.del(t, row.k);
      }
    });
    this.#keys?.save(null);
    this.#me = null;
    this.#emit();
  }

  // ---- 読む ----

  async groups(service: string): Promise<GroupView[]> {
    return this.#store.tx('readonly', async (tx) =>
      [...(await this.#view(tx)).values()].filter((g) => g.service === service),
    );
  }

  /** サービスの件を全部。group を渡すと、そのまとまりだけ */
  async items(service: string, group?: string): Promise<ItemView[]> {
    return this.#store.tx('readonly', async (tx) => {
      const pending = await tx.all('outbox');
      const out: ItemView[] = [];
      for (const g of (await this.#view(tx, pending)).values()) {
        if (g.service !== service || (group !== undefined && g.group !== group)) continue;
        const live = new Map<string, ItemView>();
        const base = { group: g.group, service, owner: g.owner, scope: g.scope };
        for (const i of await tx.itemsOf(g.group)) {
          if (!i.deleted) live.set(i.id, { ...base, id: i.id, data: i.data, updatedAt: i.stamp, pending: false });
        }
        for (const { op } of pending) {
          if (op.group !== g.group) continue;
          if (op.kind === 'put') live.set(op.id, { ...base, id: op.id, data: op.data, updatedAt: op.at, pending: true });
          if (op.kind === 'delete') live.delete(op.id);
        }
        out.push(...live.values());
      }
      return out;
    });
  }

  /** まだ送れていない変更の数 */
  async pendingCount(): Promise<number> {
    return this.#store.tx('readonly', async (tx) => (await tx.all('outbox')).length);
  }

  /** 届いたまとまりに、まだ送れていない変更を重ねたもの */
  async #view(tx: Tx, pending?: Pending[]): Promise<Map<string, GroupView>> {
    const out = new Map<string, GroupView>();
    for (const g of await tx.all('groups')) {
      if (g.ready) out.set(g.k, { group: g.k, service: g.service, owner: g.owner, mine: g.owner === this.person, scope: g.scope });
    }
    for (const { op } of pending ?? (await tx.all('outbox'))) {
      const g = out.get(op.group);
      if (op.kind === 'share' && g) g.scope = op.scope;
      if (op.kind === 'group' && !g) {
        out.set(op.group, { group: op.group, service: op.service, owner: ownerOf(op.group), mine: true, scope: op.scope });
      }
    }
    return out;
  }

  /** 変わったら呼ぶ。返り値を呼ぶとやめる */
  onChange(fn: () => void): () => void {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  }
  #emit(tellOthers = true): void {
    for (const fn of this.#listeners) fn();
    if (tellOthers) this.#channel?.postMessage(0);
  }

  // ---- 書く ----

  /**
   * まとめて書く。fn の中で頼んだことは、端末の中では全部入るか、全部入らないかのどちらか。
   * オフラインでも書けて、つながったら送る。online の動きでは、サーバーが受け取るまで待ち、だめなら NotSavedError を投げる。
   */
  async write<T>(fn: (w: Writer) => T): Promise<T> {
    if (!this.#me) throw new CloudError('unregistered');
    const person = this.#me.person;
    const changes: Change[] = [];
    const out = fn({
      createGroup: (service, scope) => {
        const group = `${person}.${newId()}`;
        changes.push({ kind: 'group', group, service, scope });
        return group;
      },
      put: (group, id, data) => void changes.push({ kind: 'put', group, id, data }),
      remove: (group, id) => void changes.push({ kind: 'delete', group, id }),
      share: (group, scope) => void changes.push({ kind: 'share', group, scope }),
    });
    await this.#commit(changes);
    return out;
  }

  async #commit(changes: Change[], also?: (tx: Tx) => Promise<void>): Promise<void> {
    if (this.#online) {
      const first = await this.#store.tx('readonly', (tx) => meta<string | null>(tx, 'token', null));
      if (first === null) this.#assertSynced(await this.sync());
    }
    const added = await this.#store.tx('readwrite', async (tx) => {
      await also?.(tx);
      return this.#enqueue(tx, changes);
    });
    this.#emit();
    if (this.#online) await this.#flush(added);
    else if (this.#stop) void this.sync();
  }
  #assertSynced(outcome: SyncOutcome): void {
    if (outcome !== 'ok') throw new CloudError(outcome === 'error' ? 'server' : outcome);
  }

  async #enqueue(tx: Tx, changes: Change[]): Promise<Pending[]> {
    const at = this.#now();
    const outbox = await tx.all('outbox');
    const view = await this.#view(tx, outbox);
    let n = await meta(tx, 'n', 0);
    const added: Pending[] = [];

    for (const c of changes) {
      if (!isGroupId(c.group) || ((c.kind === 'group' || c.kind === 'share') && !isScope(c.scope))) throw new CloudError('invalid');
      const common = { uid: newId(), group: c.group, at };
      let op: Op;
      let since = at;
      let service: string;
      if (c.kind === 'group') {
        if (!isService(c.service)) throw new CloudError('invalid');
        service = c.service;
        op = { ...common, kind: 'group', service, scope: c.scope };
        view.set(c.group, { group: c.group, service, owner: ownerOf(c.group), mine: true, scope: c.scope });
      } else {
        const g = view.get(c.group);
        if (!g) throw new CloudError('not_found');
        service = g.service;
        if (c.kind === 'share') {
          if (!g.mine) throw new CloudError('forbidden');
          if (g.scope === c.scope) continue;
          op = { ...common, kind: 'share', scope: c.scope, base: (await tx.get('groups', c.group))?.rev ?? 0 };
          g.scope = c.scope;
        } else {
          if (!isItemId(c.id)) throw new CloudError('invalid');
          const last = outbox.findLast((p) => 'id' in p.op && p.op.group === c.group && p.op.id === c.id);
          const stored = await tx.get('items', itemKey(c.group, c.id));
          // 送れていない変更の上に書くときは、その変更を書いたときに見ていた版を引き継ぐ
          const from = last && 'baseVer' in last.op ? last.op : { base: stored?.rev ?? 0, baseVer: stored?.ver ?? null };
          const seen = { base: from.base, baseVer: from.baseVer };
          if (c.kind === 'delete') {
            op = { ...common, kind: 'delete', id: c.id, ...seen };
          } else {
            const encoded = encodeData(c.data);
            if ('bad' in encoded) throw new CloudError(encoded.bad);
            op = { ...common, kind: 'put', id: c.id, data: JSON.parse(encoded.json), scope: c.approved ?? g.scope, ...seen };
            // 続けて書いた分をまとめる。古いほうを抜いて後ろに足すので、間にある共有の切り替えを追い越して早く送ることはない
            if (last && last.op.kind === 'put' && !last.tried && Math.abs(at - last.since) < this.#mergeMs) {
              since = last.since;
              tx.del('outbox', last.k);
              outbox.splice(outbox.indexOf(last), 1);
              if (added.includes(last)) added.splice(added.indexOf(last), 1);
            }
          }
        }
      }
      const p: Pending = { k: ++n, service, op, tried: false, since };
      tx.put('outbox', p);
      outbox.push(p);
      added.push(p);
    }
    tx.put('meta', { k: 'n', v: n });
    return added;
  }

  /** online の動き：サーバーが受け取るまで待つ。だめなら取り消して、はっきり断る */
  async #flush(added: Pending[]): Promise<void> {
    const outcome = await this.sync();
    const mine = new Set(added.map((p) => p.op.uid));
    const { left, held } = await this.#store.tx('readwrite', async (tx) => {
      const left = (await tx.all('outbox')).filter((p) => mine.has(p.op.uid));
      const held = (await tx.all('held')).filter((h) => mine.has(h.k));
      left.forEach((p) => tx.del('outbox', p.k));
      held.forEach((h) => tx.del('held', h.k));
      return { left, held };
    });
    if (left.length > 0 || held.length > 0) this.#emit();
    if (held[0]) throw new CloudError(held[0].reason);
    if (left.length === 0) return;
    const code = outcome === 'offline' || outcome === 'unregistered' ? outcome : 'server';
    const retry = async (): Promise<void> => {
      await this.#store.tx('readwrite', async (tx) => left.forEach((p) => tx.put('outbox', p)));
      this.#emit();
      await this.#flush(left);
    };
    throw new NotSavedError(code, left.some((p) => p.tried), retry);
  }

  // ---- 送れなかった分 ----

  /**
   * クラウドに入れられず、この端末だけに残っている、自分が書いた分。本人が選ぶまで消えない。
   * reason が scope_changed なら resendHeld、not_found なら saveHeldAsNew で救える。
   */
  async held(service?: string): Promise<Held[]> {
    return this.#store.tx('readonly', async (tx) =>
      (await tx.all('held')).filter((h) => service === undefined || h.service === service),
    );
  }
  /**
   * 元のまとまりに送り直す。scope には、本人が確認した「いまの共有の状態」を渡す。
   * 実際と違えば送らない（家族に見えることを知らないまま送るのを防ぐ）。
   */
  async resendHeld(key: string, scope: Scope): Promise<void> {
    const h = await this.#getHeld(key);
    if (h.reason !== 'scope_changed') throw new CloudError(h.reason);
    await this.#commitAs(h.group, h.id, h.data, scope, async (tx) => tx.del('held', key));
  }
  /** 新しい「自分だけ」のまとまりに入れ直す。新しいまとまりの ID を返す */
  async saveHeldAsNew(key: string): Promise<string> {
    if (!this.#me) throw new CloudError('unregistered');
    const h = await this.#getHeld(key);
    const group = `${this.#me.person}.${newId()}`;
    await this.#commit(
      [
        { kind: 'group', group, service: h.service, scope: 'private' },
        { kind: 'put', group, id: h.id, data: h.data },
      ],
      async (tx) => tx.del('held', key),
    );
    return group;
  }
  async discardHeld(key: string): Promise<void> {
    await this.#store.tx('readwrite', async (tx) => tx.del('held', key));
    this.#emit();
  }
  async #getHeld(key: string): Promise<Held> {
    const h = await this.#store.tx('readonly', (tx) => tx.get('held', key));
    if (!h) throw new CloudError('not_found');
    return h;
  }
  async #commitAs(group: string, id: string, data: unknown, scope: Scope, also?: (tx: Tx) => Promise<void>): Promise<void> {
    await this.#commit([{ kind: 'put', group, id, data, approved: scope }], async (tx) => {
      const g = (await this.#view(tx)).get(group);
      if (!g) throw new CloudError('not_found');
      if (g.scope !== scope) throw new CloudError('scope');
      await also?.(tx);
    });
  }

  // ---- 履歴とゴミ箱（つながっているときだけ） ----

  async history(group: string, id: string, before: number | null = null): Promise<HistoryResponse> {
    return this.#ask('/v1/history', { group, id, before });
  }
  async trash(before: number | null = null): Promise<TrashResponse> {
    return this.#ask('/v1/trash', { before });
  }
  /** 前の版や消したものを戻す。scope には、本人が確認した「いまの共有の状態」を渡す */
  async restore(version: VersionRow, scope: Scope): Promise<void> {
    await this.#commitAs(version.group, version.id, version.data, scope);
  }

  // ---- 人と端末 ----

  me(): Promise<MeResponse> {
    return this.#ask('/v1/me', {});
  }
  async devices(): Promise<DeviceInfo[]> {
    return (await this.#ask<{ devices: DeviceInfo[] }>('/v1/devices', {})).devices;
  }
  async removeDevice(device: string): Promise<void> {
    await this.#ask('/v1/devices/remove', { device });
  }
  addPerson(name: string): Promise<Person> {
    return this.#ask('/v1/people/add', { name });
  }
  issueCode(person: string): Promise<CodeResponse> {
    return this.#ask('/v1/codes', { person });
  }

  async #call(path: string, body: unknown, key: string | null): Promise<Reply> {
    let reply: Reply;
    try {
      reply = await this.#send(path, key, body);
    } catch {
      throw new CloudError('offline');
    }
    if (typeof reply.body !== 'object' || reply.body === null) throw new CloudError('server');
    return reply;
  }
  async #ask<T>(path: string, body: unknown): Promise<T> {
    if (!this.#me) throw new CloudError('unregistered');
    const reply = await this.#call(path, body, this.#me.key);
    if (reply.status === 200) return reply.body as T;
    const code = { 400: 'invalid', 401: 'unregistered', 403: 'forbidden', 404: 'not_found' }[reply.status];
    throw new CloudError((code as CloudErrorCode | undefined) ?? 'server');
  }

  // ---- 同期 ----

  /** 画面を開いている間、定期的に、また、つながったときや画面に戻ったときに同期する */
  start(everyMs = 15_000): void {
    if (this.#stop) return;
    const tick = (): void => void this.sync();
    const timer = setInterval(tick, everyMs);
    globalThis.addEventListener?.('online', tick);
    globalThis.document?.addEventListener('visibilitychange', tick);
    this.#stop = () => {
      clearInterval(timer);
      globalThis.removeEventListener?.('online', tick);
      globalThis.document?.removeEventListener('visibilitychange', tick);
    };
    tick();
  }
  stop(): void {
    this.#stop?.();
    this.#stop = null;
  }
  close(): void {
    this.stop();
    this.#channel?.close();
    this.#store.close();
  }

  /** 送って、受け取る。例外は投げない。動いている最中に呼ぶと、その時点までの変更も送り終えてから返る */
  sync(): Promise<SyncOutcome> {
    if (this.#running) {
      this.#again = true;
      return this.#running;
    }
    return (this.#running = this.#syncAll());
  }
  async #syncAll(): Promise<SyncOutcome> {
    try {
      do {
        this.#again = false;
        while (await this.#round());
      } while (this.#again);
      return 'ok';
    } catch (e) {
      if (e instanceof CloudError && (e.code === 'offline' || e.code === 'unregistered')) return e.code;
      return 'error';
    } finally {
      this.#running = null; // 終わる判断と同じ瞬間に戻す。間に入った sync() を取りこぼさない
    }
  }

  /** 1往復。まだ続きがあれば true */
  async #round(): Promise<boolean> {
    if (!this.#me) throw new CloudError('unregistered');
    const { token, sent, rest } = await this.#store.tx('readwrite', async (tx) => {
      // 別のタブで登録し直していたら、新しい鍵を使う
      if (!this.#keys) this.#me = await meta(tx, 'me', this.#me);
      const outbox = await tx.all('outbox');
      const sent = (chunks(outbox).next().value as Pending[] | undefined) ?? [];
      for (const p of sent) if (!p.tried) tx.put('outbox', { ...p, tried: true });
      return { token: await meta<string | null>(tx, 'token', null), sent, rest: outbox.length - sent.length };
    });
    const res = await this.#ask<SyncResponse>('/v1/sync', { token, now: this.#now(), ops: sent.map((p) => p.op) });
    if (res.status === 'rewound') {
      if (token === null) throw new CloudError('server');
      await this.#recover(token);
      return true;
    }
    if (res.status === 'resync') {
      await this.#restart(token, res.token);
      return true;
    }
    if (res.status !== 'ok') throw new CloudError('server');
    await this.#store.tx('readwrite', (tx) => this.#receive(tx, token, res));
    if (res.results.length > 0 || res.rows.length > 0) this.#emit();
    return res.more || rest > 0;
  }

  async #receive(tx: Tx, asked: string | null, res: Extract<SyncResponse, { status: 'ok' }>): Promise<void> {
    const mark = await meta(tx, 'mark', 0);
    const outbox = new Map((await tx.all('outbox')).map((p) => [p.op.uid, p]));
    for (const r of res.results) {
      const p = outbox.get(r.uid);
      if (!p) continue; // 別のタブが先に受け取った
      const { op } = p;
      tx.del('outbox', p.k);
      if (r.status !== 'ok' && op.kind === 'put') {
        tx.put('held', {
          k: op.uid, service: p.service, group: op.group, id: op.id, data: op.data, scope: op.scope, reason: r.status, wroteAt: op.at,
        });
      }
      if (r.group) await this.#putGroup(tx, r.group, mark, true);
      if (r.item) await this.#putItem(tx, r.item, mark, true);
      else if (op.kind === 'delete' && r.status === 'ok') tx.del('items', itemKey(op.group, op.id));
    }

    // 別のタブが先に進めていたら、変わった分はそちらに任せる
    if ((await meta<string | null>(tx, 'token', null)) !== asked) return;
    for (const row of res.rows) {
      if (row.t === 'group') await this.#putGroup(tx, row, mark, false);
      else if (row.t === 'item') await this.#putItem(tx, row, mark, false);
      else await this.#dropGroup(tx, row.group);
    }
    tx.put('meta', { k: 'token', v: res.token });
    if (res.more) return;

    // ここまで来たら、サーバーのある時点の姿が全部そろっている
    const sweep = await meta(tx, 'sweep', false);
    for (const g of await tx.all('groups')) {
      if (sweep && g.mark !== mark) await this.#dropGroup(tx, g.k);
      else if (!g.ready) tx.put('groups', { ...g, ready: true });
    }
    if (sweep) {
      for (const i of await tx.all('items')) if (i.mark !== mark) tx.del('items', i.k);
      tx.put('meta', { k: 'sweep', v: false });
    }
  }

  async #putGroup(tx: Tx, row: GroupRow, mark: number, fromResult: boolean): Promise<void> {
    const old = await tx.get('groups', row.group);
    if (old && row.seq <= old.seq) return tx.put('groups', { ...old, mark });
    const mine = row.owner === this.person;
    // 家族のまとまりは、共有され直すたびに中身を丸ごと受け取り直す。
    // 「自分だけ」の間に消えた件は、そのことが家族には届かないため
    if (old && !mine) await this.#dropGroup(tx, row.group);
    const next: StoredGroup = {
      k: row.group, service: row.service, owner: row.owner, scope: row.scope, stamp: row.stamp, seq: row.seq, rev: row.seq,
      ready: mine && (old ? old.ready : fromResult), mark,
    };
    tx.put('groups', next);
  }
  async #putItem(tx: Tx, row: ItemRow, mark: number, fromResult: boolean): Promise<void> {
    if (fromResult) {
      const g = await tx.get('groups', row.group);
      if (!g || (g.owner !== this.person && row.seq < g.seq)) return;
    }
    const k = itemKey(row.group, row.id);
    const old = await tx.get('items', k);
    if (old && row.seq <= old.seq) return tx.put('items', { ...old, mark });
    const { t: _, ...rest } = row;
    tx.put('items', { ...rest, k, mark });
  }
  async #dropGroup(tx: Tx, group: string): Promise<void> {
    for (const i of await tx.itemsOf(group)) tx.del('items', i.k);
    tx.del('groups', group);
  }

  /**
   * サーバーが古い時点に戻っていたとき。この端末が持っているものを全部送り直してから、はじめから受け取り直す。
   * 途中で切れたら最初からやり直す（同じものを2回送っても1回分になる）。
   */
  async #recover(token: string): Promise<void> {
    const { groups, items } = await this.#store.tx('readonly', async (tx) => ({
      groups: await tx.all('groups'),
      items: await tx.all('items'),
    }));
    const scopes = new Map(groups.map((g) => [g.k, g]));
    let start = '';
    const send = async (part: { groups: object[]; items: object[] }): Promise<RecoverResponse> => {
      const reply = await this.#call('/v1/recover', { token, ...part }, this.#me!.key);
      if (reply.status === 401) throw new CloudError('unregistered');
      if (reply.status !== 200) throw new CloudError('server');
      const res = reply.body as RecoverResponse;
      start = res.token;
      return res;
    };
    // 共有の状態を先に全部戻す。中身が先だと、「自分だけ」に戻したはずのまとまりに入って家族に見えてしまう
    const groupList = groups.map((g) => ({ group: g.k, service: g.service, scope: g.scope, stamp: g.stamp, rev: g.rev }));
    for (const part of chunks(groupList)) await send({ groups: part, items: [] });

    const stuck: Held[] = [];
    const known = items.filter((i) => scopes.has(i.group));
    for (const part of chunks(known)) {
      const list: RecoverItem[] = part.map((i: StoredItem) => ({
        group: i.group, id: i.id, deleted: i.deleted, data: i.data, ver: i.ver, stamp: i.stamp, rev: i.rev, scope: scopes.get(i.group)!.scope,
      }));
      const res = await send({ groups: [], items: list });
      res.items.forEach((status, n) => {
        const i = list[n]!;
        if (status === 'ok' || i.deleted) return;
        const service = scopes.get(i.group)!.service;
        stuck.push({ k: `r-${i.ver}`, service, group: i.group, id: i.id, data: i.data, scope: i.scope, reason: status, wroteAt: i.stamp });
      });
    }
    if (start === '') start = (await send({ groups: [], items: [] })).token;
    await this.#restart(token, start, stuck);
  }

  /** はじめから受け取り直す。受け取り終えるまで、いまあるものは画面に出し続け、最後に、届かなかったものを消す */
  async #restart(from: string | null, token: string, stuck: Held[] = []): Promise<void> {
    await this.#store.tx('readwrite', async (tx) => {
      if ((await meta<string | null>(tx, 'token', null)) !== from) return;
      for (const h of stuck) tx.put('held', h);
      for (const g of await tx.all('groups')) tx.put('groups', { ...g, seq: 0 });
      for (const i of await tx.all('items')) tx.put('items', { ...i, seq: 0 });
      tx.put('meta', { k: 'mark', v: (await meta(tx, 'mark', 0)) + 1 });
      tx.put('meta', { k: 'sweep', v: true });
      tx.put('meta', { k: 'token', v: token });
    });
    this.#emit();
  }
}

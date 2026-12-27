import {
  type CodeResponse, type DeviceInfo, type GroupRow, type HistoryResponse, type ItemRow, LIMITS,
  type MeResponse,
  type Op, type Person, type RecoverGroup, type RecoverItem, type RecoverRequest, type RecoverResponse, type RegisterResponse, type Scope, type SyncResponse,
  type TrashResponse, type VersionRow, byteLength, encodeData, isGroupId, isItemId, isScope, isService, ownerOf,
} from '../shared/protocol.ts';
import { IdbStore } from './idb.ts';
import {
  type Held, type HeldReason, type MetaValue, MemoryStore, type Pending, type Store, type StoredGroup, type StoredItem,
  TABLES, type Tx, itemKey,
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
  newId?: () => string;
}

type Change =
  | { kind: 'group'; group: string; service: string }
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

const toOp = ({ op, shown }: Pending): Op => (op.kind === 'share' ? { ...op, shown: (shown ?? []).map(([, ver]) => ver) } : op);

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
  readonly #newId: () => string;
  readonly #online: boolean;
  readonly #mergeMs: number;
  readonly #channel: BroadcastChannel | null;
  /** 端末にデータを残さない動きでは、画面の中身はタブごとに違う */
  readonly #tab: string | null;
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
    this.#newId = o.newId ?? newId;
    this.#tab = this.#online ? this.#newId() : null;
    this.#mergeMs = this.#online ? 0 : (o.mergeMs ?? 60_000);
    // 同じ端末のほかのタブに、変わったことを伝える
    this.#channel = !this.#online && !o.store && 'BroadcastChannel' in globalThis ? new BroadcastChannel(name) : null;
    if (this.#channel) {
      this.#channel.onmessage = () => {
        // 別のタブが登録したり、全部消したりしたかもしれない
        void this.#store.tx('readonly', (tx) => this.#registered(tx)).then((me) => {
          this.#me = me;
          this.#emit(false);
        }, () => undefined);
      };
    }
  }

  static async open(o: CloudOptions = {}): Promise<Cloud> {
    const store = o.store ?? (o.mode === 'online' ? new MemoryStore() : await IdbStore.open(o.name ?? 'eiscloud'));
    const cloud = new Cloud(o, store);
    cloud.#me = await store.tx('readonly', (tx) => cloud.#registered(tx));
    // ブラウザが空き容量のために勝手に消さないよう頼む（断られても動く）
    if (!o.store && o.mode !== 'online') void globalThis.navigator?.storage?.persist?.().catch(() => false);
    return cloud;
  }

  // ---- 登録 ----

  /** いま保存されている登録。別のタブが変えることがあるので、覚えている分（#me）ではなく、いつもこちらを正とする */
  async #registered(tx: Tx): Promise<Me | null> {
    return this.#keys ? this.#keys.load() : meta<Me | null>(tx, 'me', null);
  }
  /**
   * 登録が me のままのときだけ書く。変わっていたら何も書かずに unregistered を投げる。
   * 消したあとのデータに、送信中だった返事や、別のタブの書き込みが混ざるのを防ぐ。
   */
  #writeAs<T>(me: Me, fn: (tx: Tx) => Promise<T>): Promise<T> {
    return this.#store.tx('readwrite', async (tx) => {
      if ((await this.#registered(tx))?.key !== me.key) throw new CloudError('unregistered');
      return fn(tx);
    });
  }
  async #wipe(tx: Tx): Promise<void> {
    for (const t of TABLES) for (const row of await tx.all(t)) tx.del(t, row.k);
  }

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
    const ok = await this.#store.tx('readwrite', async (tx) => {
      const before = await this.#registered(tx);
      if (before && before.person !== me.person) return false;
      // 端末に残さない動きでは、別のタブが消したあとも、このタブの中に前の人のデータが残っている
      if (this.#keys && this.#me?.person !== me.person) await this.#wipe(tx);
      tx.put('meta', { k: 'me', v: me });
      this.#keys?.save(me);
      return true;
    });
    if (!ok) {
      await this.#call('/v1/devices/remove', { device: me.device }, me.key).catch(() => undefined);
      throw new CloudError('wrong_person');
    }
    this.#me = me;
    this.#emit();
  }

  /** この端末に残っているものを全部消す。送れていない変更と、送れなかった分も消える */
  async forget(): Promise<void> {
    await this.#store.tx('readwrite', async (tx) => {
      await this.#wipe(tx);
      this.#keys?.save(null);
    });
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
        out.set(op.group, { group: op.group, service: op.service, owner: ownerOf(op.group), mine: true, scope: 'private' });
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
    const me = this.#me;
    const changes: Change[] = [];
    const out = fn({
      createGroup: (service, scope) => {
        const group = `${me.person}.${this.#newId()}`;
        changes.push({ kind: 'group', group, service });
        if (scope !== 'private') changes.push({ kind: 'share', group, scope });
        return group;
      },
      put: (group, id, data) => void changes.push({ kind: 'put', group, id, data }),
      remove: (group, id) => void changes.push({ kind: 'delete', group, id }),
      share: (group, scope) => void changes.push({ kind: 'share', group, scope }),
    });
    await this.#commit(me, changes);
    return out;
  }

  /**
   * check は書く直前に、同じトランザクションで呼ぶ。used は、この書き込みで用が済む「送れなかった分」のキー。
   * online の動きでは、サーバーが受け取ってから消す。先に消すと、失敗したときに中身がなくなる
   */
  async #commit(me: Me, changes: Change[], check?: (tx: Tx) => Promise<void>, used?: string): Promise<void> {
    if (this.#online) {
      const first = await this.#store.tx('readonly', (tx) => meta<string | null>(tx, 'token', null));
      if (first === null) this.#assertSynced(await this.sync());
    }
    const { now, added } = await this.#store.tx('readwrite', async (tx) => {
      // 同じ人が別のタブで登録し直しただけなら、続けて書ける
      const now = await this.#registered(tx);
      if (now?.person !== me.person) throw new CloudError('unregistered');
      await check?.(tx);
      if (used !== undefined && !this.#online) tx.del('held', used);
      return { now, added: await this.#enqueue(tx, changes) };
    });
    this.#emit();
    if (this.#online) await this.#flush(now, added, used);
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
    const added = new Set<Pending>();
    const append = (p: Omit<Pending, 'k'>): Pending => {
      const q = Object.assign(p, { k: ++n });
      tx.put('outbox', q);
      outbox.push(q);
      added.add(q);
      return q;
    };
    const remove = (p: Pending): void => {
      tx.del('outbox', p.k);
      outbox.splice(outbox.indexOf(p), 1);
      added.delete(p);
    };
    const moveToEnd = (p: Pending): void => {
      const mine = added.has(p);
      remove(p);
      append(p);
      if (!mine) added.delete(p);
    };
    const lastShare = (group: string) => outbox.findLast((p) => p.op.kind === 'share' && p.op.group === group);
    /** まだ送れていない「家族にする」に付ける、押した画面の版（件の ID → 版）。この書き込みで変わる分だけ */
    const shown = new Map<string, Map<string, string>>();

    for (const c of changes) {
      if (!isGroupId(c.group)) throw new CloudError('invalid');
      const common = { uid: this.#newId(), group: c.group, at };
      if (c.kind === 'group') {
        if (!isService(c.service)) throw new CloudError('invalid');
        append({ service: c.service, op: { ...common, kind: 'group', service: c.service }, tried: false, since: at });
        view.set(c.group, { group: c.group, service: c.service, owner: ownerOf(c.group), mine: true, scope: 'private' });
        continue;
      }
      const g = view.get(c.group);
      if (!g) throw new CloudError('not_found');
      const { service } = g;

      if (c.kind === 'share') {
        if (!isScope(c.scope)) throw new CloudError('invalid');
        if (!g.mine) throw new CloudError('forbidden');
        for (const h of await tx.all('held')) if (h.kind === 'share' && h.group === c.group) tx.del('held', h.k);
        if (g.scope === c.scope) continue;
        g.scope = c.scope;
        const base = await tx.get('groups', c.group);
        const seen = await meta<string | null>(tx, 'seen', null);
        const share = (cancels: string[]) =>
          append({ service, tried: false, since: at, op: { ...common, kind: 'share', scope: c.scope, base: base?.rev ?? 0, seen, cancels } });
        const last = lastShare(c.group);
        if (c.scope === 'private' && last?.op.kind === 'share' && last.op.scope === 'family') {
          // まだ届いたと分かっていない「家族にする」を取り消す。残して後ろに「自分だけ」を足すと、
          // その2つの間だけ「家族」になり、いまの中身が家族の履歴に残ってしまう
          remove(last);
          shown.delete(c.group);
          const before = lastShare(c.group);
          const after = outbox.filter((p) => p.op.group === c.group && p.k > (before?.k ?? 0) && 'id' in p.op);
          const scope = before?.op.kind === 'share' ? before.op.scope : (base?.scope ?? 'private');
          if (last.tried || scope === 'family') share([last.op.uid, ...last.op.cancels].slice(0, LIMITS.cancels));
          for (const p of after) {
            if (p.op.kind === 'put') p.op.scope = 'private';
            moveToEnd(p);
          }
        } else {
          share([]);
          if (c.scope === 'family') {
            const now = await this.#shown(tx, c.group, outbox);
            if (now.size > LIMITS.shown) throw new CloudError('too_large');
            shown.set(c.group, now);
          }
        }
        continue;
      }

      if (!isItemId(c.id)) throw new CloudError('invalid');
      const last = outbox.findLast((p) => 'id' in p.op && p.op.group === c.group && p.op.id === c.id);
      const stored = await tx.get('items', itemKey(c.group, c.id));
      // 送れていない変更の上に書くときは、その変更を書いたときに見ていた版を引き継ぐ
      const from = last && 'baseVer' in last.op ? last.op : { base: stored?.rev ?? 0, baseVer: stored?.ver ?? null };
      const seen = { base: from.base, baseVer: from.baseVer };
      let op: Pending['op'];
      let since = at;
      if (c.kind === 'delete') {
        op = { ...common, kind: 'delete', id: c.id, ...seen };
      } else {
        const encoded = encodeData(c.data);
        if ('bad' in encoded) throw new CloudError(encoded.bad);
        op = { ...common, kind: 'put', id: c.id, data: JSON.parse(encoded.json), scope: c.approved ?? g.scope, ...seen };
        // 続けて書いた分をまとめる。古いほうを抜いて後ろに足すので、間にある「自分だけ」への切り替えを追い越さない
        // 本人が選んで送り直した分や、履歴から戻した分はまとめない。前後の版も履歴に残す
        if (c.approved !== undefined) since = 0;
        else if (last && last.op.kind === 'put' && !last.tried && Math.abs(at - last.since) < this.#mergeMs) {
          since = last.since;
          remove(last);
        }
      }
      append({ service, op, tried: false, since });
      // 共有を押したあとに書いた分は、新しい版に入れ替え、消した分は抜く。別の端末から届いた版は足さない
      const pressed = lastShare(c.group);
      if (pressed?.op.kind === 'share' && pressed.op.scope === 'family') {
        const now = shown.get(c.group) ?? new Map(pressed.shown);
        if (op.kind === 'put') now.set(c.id, op.uid);
        else now.delete(c.id);
        shown.set(c.group, now);
      }
    }
    // 「家族にする」は、いつもまとまりの変更の最後に送る。届いたときの画面にない中身を、家族に見せないため。
    // 一度送ろうとしたものも動かしてよい（先に届いていれば、uid で見分けて2回目は無視される）
    for (const [group, now] of shown) {
      const p = lastShare(group)!;
      // 押したあとに上限を超えたら、入らない分は付けない。サーバーが断るので、本人に伝わる
      p.shown = [...now].slice(0, LIMITS.shown);
      moveToEnd(p);
    }
    tx.put('meta', { k: 'n', v: n });
    return [...added];
  }

  /** いま画面にある、そのまとまりの件の版。まだ送れていない書き込みは、その uid が版になる */
  async #shown(tx: Tx, group: string, outbox: Pending[]): Promise<Map<string, string>> {
    const out = new Map<string, string>();
    for (const i of await tx.itemsOf(group)) if (!i.deleted) out.set(i.id, i.ver);
    for (const { op } of outbox) {
      if (op.group !== group) continue;
      if (op.kind === 'put') out.set(op.id, op.uid);
      if (op.kind === 'delete') out.delete(op.id);
    }
    return out;
  }

  /** online の動き：サーバーが受け取るまで待つ。だめなら取り消して、はっきり断る */
  async #flush(me: Me, added: Pending[], used?: string): Promise<void> {
    const outcome = await this.sync();
    const mine = new Set(added.map((p) => p.op.uid));
    // 登録が変わっていても取り消す。「書けなかった」と返した変更が残ると、登録し直したあとに送られてしまう
    const { left, held, same } = await this.#store.tx('readwrite', async (tx) => {
      const same = (await this.#registered(tx))?.key === me.key;
      const left = (await tx.all('outbox')).filter((p) => mine.has(p.op.uid));
      const held = (await tx.all('held')).filter((h) => mine.has(h.k));
      left.forEach((p) => tx.del('outbox', p.k));
      held.forEach((h) => tx.del('held', h.k));
      if (same && used !== undefined && left.length === 0 && held.length === 0) tx.del('held', used);
      return { left, held, same };
    });
    if (left.length > 0 || held.length > 0) this.#emit();
    if (!same) throw new CloudError('unregistered');
    if (held[0]) throw new CloudError(held[0].reason);
    if (left.length === 0) return;
    const code = outcome === 'offline' || outcome === 'unregistered' ? outcome : 'server';
    const retry = async (): Promise<void> => {
      await this.#writeAs(me, async (tx) => left.forEach((p) => tx.put('outbox', p)));
      this.#emit();
      await this.#flush(me, left, used);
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
      (await tx.all('held')).filter((h) => h.kind === 'put' && (service === undefined || h.service === service)),
    );
  }
  /**
   * 「家族にする」を取りやめたまとまりの ID。押したときの画面になかった中身（別の端末で書いた分）があったか、
   * サーバーを控えから戻したので、「自分だけ」のままにしてある。本人が中身を見て、もう一度 share すると共有される。
   */
  async blockedShares(service?: string): Promise<string[]> {
    return this.#store.tx('readonly', async (tx) => {
      const held = (await tx.all('held')).filter((h) => h.kind === 'share' && (service === undefined || h.service === service));
      return [...new Set(held.map((h) => h.group))];
    });
  }
  /**
   * 元のまとまりに送り直す。scope には、本人が確認した「いまの共有の状態」を渡す。
   * 実際と違えば送らない（家族に見えることを知らないまま送るのを防ぐ）。
   */
  async resendHeld(key: string, scope: Scope): Promise<void> {
    const h = await this.#getHeld(key);
    if (h.reason !== 'scope_changed') throw new CloudError(h.reason);
    await this.#commitAs(h.group, h.id, h.data, scope, key);
  }
  /** 新しい「自分だけ」のまとまりに入れ直す。新しいまとまりの ID を返す */
  async saveHeldAsNew(key: string): Promise<string> {
    const me = this.#me;
    if (!me) throw new CloudError('unregistered');
    const h = await this.#getHeld(key);
    const group = `${me.person}.${this.#newId()}`;
    await this.#commit(
      me,
      [
        { kind: 'group', group, service: h.service },
        { kind: 'put', group, id: h.id, data: h.data },
      ],
      undefined,
      key,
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
  async #commitAs(group: string, id: string, data: unknown, scope: Scope, used?: string): Promise<void> {
    if (!this.#me) throw new CloudError('unregistered');
    await this.#commit(this.#me, [{ kind: 'put', group, id, data, approved: scope }], async (tx) => {
      const g = (await this.#view(tx)).get(group);
      if (!g) throw new CloudError('not_found');
      if (g.scope !== scope) throw new CloudError('scope');
    }, used);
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
  async #ask<T>(path: string, body: unknown, key = this.#me?.key): Promise<T> {
    if (!key) throw new CloudError('unregistered');
    const reply = await this.#call(path, body, key);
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
    const { me, token, sent, rest } = await this.#store.tx('readwrite', async (tx) => {
      // 別のタブが登録し直したり、全部消したりしていたら、それに合わせる
      const me = await this.#registered(tx);
      if (this.#keys && this.#me && me?.person !== this.#me.person) await this.#wipe(tx);
      this.#me = me;
      if (!me) return { me, token: null, sent: [], rest: 0 };
      const outbox = await tx.all('outbox');
      const sent = (chunks(outbox).next().value as Pending[] | undefined) ?? [];
      for (const p of sent) if (!p.tried) tx.put('outbox', { ...p, tried: true });
      return { me, token: await meta<string | null>(tx, 'token', null), sent, rest: outbox.length - sent.length };
    });
    if (!me) {
      this.#emit(false);
      throw new CloudError('unregistered');
    }
    const res = await this.#ask<SyncResponse>('/v1/sync', { token, now: this.#now(), ops: sent.map(toOp), tab: this.#tab }, me.key);
    if (res.status === 'rewound') {
      if (token === null) throw new CloudError('server');
      await this.#recover(me, token);
      return true;
    }
    if (res.status === 'resync') {
      await this.#restart(me, token, res.token);
      return true;
    }
    if (res.status !== 'ok') throw new CloudError('server');
    const received = await this.#writeAs(me, (tx) => this.#receive(tx, token, res));
    if (res.results.length > 0 || res.rows.length > 0) this.#emit();
    return res.more || rest > 0 || !received;
  }

  async #receive(tx: Tx, asked: string | null, res: Extract<SyncResponse, { status: 'ok' }>): Promise<boolean> {
    // 別のタブが先に進めていたら、何も反映しない。結果だけ入れると、中身は新しいのに印が古いままになり、
    // その間の控えに戻されても気づけない。変更は送信待ちに残り、もう一度送っても1回分になる
    if ((await meta<string | null>(tx, 'token', null)) !== asked) return false;
    const mark = await meta(tx, 'mark', 0);
    const outbox = new Map((await tx.all('outbox')).map((p) => [p.op.uid, p]));
    for (const r of res.results) {
      const p = outbox.get(r.uid);
      if (!p) continue; // 別のタブが先に受け取った
      const { op } = p;
      tx.del('outbox', p.k);
      if (r.status !== 'ok') {
        const why = { k: op.uid, service: p.service, group: op.group, reason: r.status, wroteAt: op.at };
        if (op.kind === 'put') tx.put('held', { ...why, kind: 'put', id: op.id, data: op.data, scope: op.scope });
        if (op.kind === 'share' && op.scope === 'family') tx.put('held', { ...why, kind: 'share', id: '', data: null, scope: op.scope });
      }
      if (r.group) await this.#putGroup(tx, r.group, mark, true);
      if (r.item) await this.#putItem(tx, r.item, mark, true);
      else if (op.kind === 'delete' && r.status === 'ok') tx.del('items', itemKey(op.group, op.id));
    }

    for (const row of res.rows) {
      if (row.t === 'group') await this.#putGroup(tx, row, mark, false);
      else if (row.t === 'item') await this.#putItem(tx, row, mark, false);
      else await this.#dropGroup(tx, row.group);
    }
    tx.put('meta', { k: 'token', v: res.token });
    if (res.more) return true;
    // 途中のページでは、まだ届いていない件があるので、「ここまで見た」とは言わない
    tx.put('meta', { k: 'seen', v: res.token });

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
    return true;
  }

  async #putGroup(tx: Tx, row: GroupRow, mark: number, fromResult: boolean): Promise<void> {
    const old = await tx.get('groups', row.group);
    if (old && row.seq <= old.seq) return tx.put('groups', { ...old, mark });
    if (row.scope === 'family') {
      // 別の端末から共有された。取りやめたことを、もう伝えなくてよい
      for (const h of await tx.all('held')) if (h.kind === 'share' && h.group === row.group) tx.del('held', h.k);
      // 中の件は、このあと全部届き直す。それまでは「自分だけ」のころの中身かもしれないので、印を外しておく
      for (const i of await tx.itemsOf(row.group)) tx.put('items', { ...i, mark: -1 });
    }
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
  async #recover(me: Me, token: string): Promise<void> {
    const { groups, items } = await this.#store.tx('readonly', async (tx) => ({
      groups: await tx.all('groups'),
      items: await tx.all('items'),
    }));
    const known = new Map(groups.map((g) => [g.k, g]));
    const stuck: Held[] = [];
    const send = async (part: Partial<RecoverRequest>): Promise<RecoverResponse> => {
      const body: RecoverRequest = { token, groups: [], items: [], tab: this.#tab, ...part };
      const reply = await this.#call('/v1/recover', body, me.key);
      if (reply.status === 401) throw new CloudError('unregistered');
      if (reply.status !== 200) throw new CloudError('server');
      return reply.body as RecoverResponse;
    };

    for (const part of chunks(groups)) {
      const res = await send({
        groups: part.map((g): RecoverGroup => ({ group: g.k, service: g.service, scope: g.scope, stamp: g.stamp, rev: g.rev })),
      });
      res.groups.forEach((status, n) => {
        const g = part[n]!;
        if (status !== 'unseen') return;
        stuck.push({
          k: `r-${g.k}`, kind: 'share', service: g.service, group: g.k, id: '', data: null, scope: 'family', reason: status, wroteAt: g.stamp,
        });
      });
    }

    for (const part of chunks(items.filter((i) => known.has(i.group)))) {
      const list = part.map((i: StoredItem): RecoverItem => {
        const g = known.get(i.group)!;
        return {
          group: i.group, id: i.id, deleted: i.deleted, data: i.data, ver: i.ver, was: i.was, stamp: i.stamp, rev: i.rev,
          // 受け取りの途中で、まとまりだけが新しいと、この件が「家族」になる前のものか分からない
          scope: g.mark === i.mark ? g.scope : 'private',
        };
      });
      const res = await send({ items: list });
      res.items.forEach((status, n) => {
        const i = list[n]!;
        if (status === 'ok' || i.deleted) return;
        const { service } = known.get(i.group)!;
        stuck.push({
          k: `r-${i.ver}`, kind: 'put', service, group: i.group, id: i.id, data: i.data, scope: i.scope, reason: status, wroteAt: i.stamp,
        });
      });
    }

    await this.#restart(me, token, (await send({})).token, { stuck });
  }

  /** はじめから受け取り直す。受け取り終えるまで、いまあるものは画面に出し続け、最後に、届かなかったものを消す */
  async #restart(me: Me, from: string | null, token: string, rewound?: { stuck: Held[] }): Promise<void> {
    await this.#writeAs(me, async (tx) => {
      if ((await meta<string | null>(tx, 'token', null)) !== from) return;
      if (rewound) {
        for (const h of rewound.stuck) tx.put('held', h);
        // いま画面にあるのは、失われた時点の姿。まだ届いていない共有も、受け取り終える前に押す共有も、
        // 失われた時点の印を付けて、サーバーに断ってもらう。seen は受け取りの途中だと古く、失われていないことがある
        tx.put('meta', { k: 'seen', v: from });
        for (const p of await tx.all('outbox')) if (p.op.kind === 'share') tx.put('outbox', { ...p, op: { ...p.op, seen: from } });
      }
      for (const g of await tx.all('groups')) tx.put('groups', { ...g, seq: 0 });
      for (const i of await tx.all('items')) tx.put('items', { ...i, seq: 0 });
      tx.put('meta', { k: 'mark', v: (await meta(tx, 'mark', 0)) + 1 });
      tx.put('meta', { k: 'sweep', v: true });
      tx.put('meta', { k: 'token', v: token });
    });
    this.#emit();
  }
}
